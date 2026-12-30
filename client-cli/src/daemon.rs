//! 常駐同步 `savehubd` 與 `savehub daemon` 的本機控制 socket。
//!
//! 每個連線傳送一行 JSON 要求並收到一行 JSON 回應。socket 只提供狀態、要求同步與停止，
//! 不傳送憑證，也不提供會選擇版本的操作；衝突等選擇仍由 `savehub` 在 daemon 停止後處理。

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::{AppContext, bound_games, resolve_game_from_list};
use crate::cli::{CliError, DaemonCommand, GlobalOptions};
use crate::inotify::Inotify;
use crate::paths::{DataPaths, InstanceLock, ensure_private_dir};
use crate::ui;
use crate::watch::{self, TerminalSink, WatchConfig, WatchControl};

const MAX_REQUEST: u64 = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// 與 `savehubd.service` 的 `TimeoutStopSec` 一致。
const STOP_TIMEOUT: Duration = Duration::from_secs(240);
/// 遊戲連續寫檔時合併喚醒，避免反覆掃描。
/// shortcut: 檔案目標會監看整個所在目錄，該目錄很忙碌時最多每 2 秒掃描一次；造成負擔時再依檔名過濾
const WAKE_GAP: Duration = Duration::from_secs(2);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    /// 同一個 socket 可能屬於另一個資料目錄的 daemon，不符時必須拒絕。
    data_dir: String,
    #[serde(flatten)]
    command: DaemonCommand,
}

fn data_dir_id(paths: &DataPaths) -> String {
    let root = fs::canonicalize(&paths.root).unwrap_or_else(|_| paths.root.clone());
    root.to_string_lossy().into_owned()
}

/// 執行 daemon 直到收到結束訊號、`stop` 要求或登入失效。
pub fn run(global: GlobalOptions, mut config: WatchConfig) -> Result<(), CliError> {
    watch::signals::install();
    let ctx = Arc::new(AppContext::open(global, None)?);
    ctx.require_logged_in()?;
    let socket = ControlSocket::bind(ctx.paths.daemon_socket_path().map_err(CliError::general)?)
        .map_err(CliError::general)?;
    config.daemon_socket = Some(socket.path.clone());
    let control = Arc::new(WatchControl::default());

    let listener = socket
        .listener
        .try_clone()
        .map_err(|e| CliError::general(format!("無法啟動控制 socket：{e}")))?;
    {
        let (ctx, control) = (ctx.clone(), control.clone());
        thread::spawn(move || serve(&listener, &ctx, &control));
    }

    let inotify = match Inotify::new() {
        Ok(inotify) => Some(Arc::new(inotify)),
        Err(e) => {
            eprintln!("savehubd：無法使用 inotify，改以定期掃描偵測變更：{e}");
            None
        }
    };
    if let Some(inotify) = inotify.clone() {
        let control = control.clone();
        thread::spawn(move || {
            loop {
                match inotify.wait() {
                    Ok(true) => control.local_changed(),
                    Ok(false) => {}
                    Err(e) => {
                        eprintln!("savehubd：inotify 讀取失敗，只保留定期掃描：{e}");
                        // 立即重新掃描，並改用較短的掃描間隔
                        control.local_changed();
                        return;
                    }
                }
                thread::sleep(WAKE_GAP);
            }
        });
    }

    let mut sink = TerminalSink { json: ctx.global.json };
    let realtime = watch::start_realtime(ctx.engine.clone(), control.clone(), config.once);
    let renewal = watch::start_play_renewal(ctx.engine.clone(), watch::PLAY_RENEWAL);
    let result = watch::run_with_sink(
        &ctx,
        config,
        &mut sink,
        &control,
        inotify.as_deref().map(|i| i as &dyn watch::DirWatcher),
    );
    watch::stop_play_renewal(renewal);
    watch::stop_realtime(realtime);
    watch::finish(&mut sink, result, control.stopping())
}

/// 已綁定的控制 socket；結束時移除 socket 檔。
struct ControlSocket {
    path: PathBuf,
    listener: UnixListener,
    _lock: InstanceLock,
}

impl ControlSocket {
    fn bind(path: PathBuf) -> Result<Self, String> {
        let dir = path.parent().ok_or("控制 socket 路徑沒有所在目錄")?;
        // 不替使用者收緊既有目錄的權限，否則 SAVEHUB_DAEMON_SOCKET 指到家目錄時會改掉家目錄
        if let Ok(meta) = fs::symlink_metadata(dir)
            && !meta.file_type().is_symlink()
            && meta.permissions().mode() & 0o077 != 0
        {
            return Err(format!(
                "控制 socket 所在目錄 {} 可被其他使用者存取，請改用權限為 0700 的專用目錄",
                dir.display()
            ));
        }
        ensure_private_dir(dir)?;
        // 不同資料目錄的 daemon 可能使用同一個 socket 路徑；持有鎖才能判定既有的 socket 是殘留檔
        let lock = InstanceLock::acquire(&path.with_extension("lock")).map_err(|_| {
            format!(
                "控制 socket {} 正由另一個 savehubd 使用；多個資料目錄請以 SAVEHUB_DAEMON_SOCKET 分別指定路徑",
                path.display()
            )
        })?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_socket() => {
                fs::remove_file(&path).map_err(|e| format!("無法移除殘留的 {}：{e}", path.display()))?;
            }
            Ok(_) => return Err(format!("{} 已存在且不是 socket，拒絕覆寫", path.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("無法檢查 {}：{e}", path.display())),
        }
        let listener =
            UnixListener::bind(&path).map_err(|e| format!("無法建立控制 socket {}：{e}", path.display()))?;
        let socket = Self {
            path,
            listener,
            _lock: lock,
        };
        fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("無法設定控制 socket 權限為 0600：{e}"))?;
        Ok(socket)
    }
}

impl Drop for ControlSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn serve(listener: &UnixListener, ctx: &AppContext, control: &WatchControl) {
    loop {
        let result = listener.accept().and_then(|(stream, _)| handle(&stream, ctx, control));
        if let Err(e) = result {
            eprintln!("savehubd：控制連線失敗：{e}");
            // accept 持續失敗（例如檔案描述子用盡）時不可空轉
            thread::sleep(Duration::from_millis(200));
        }
    }
}

/// 對方是否與目前程序屬於同一個使用者。
fn same_user(stream: &UnixStream) -> bool {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    };
    rc == 0 && cred.uid == unsafe { libc::geteuid() }
}

fn handle(mut stream: &UnixStream, ctx: &AppContext, control: &WatchControl) -> io::Result<()> {
    if !same_user(stream) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "拒絕其他使用者的要求"));
    }
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut line = String::new();
    BufReader::new(stream.take(MAX_REQUEST)).read_line(&mut line)?;
    let reply = match respond(&line, ctx, control) {
        Ok(result) => json!({ "result": result }),
        Err(e) => json!({ "error": e.message, "exitCode": e.code }),
    };
    stream.write_all(format!("{reply}\n").as_bytes())
}

fn respond(line: &str, ctx: &AppContext, control: &WatchControl) -> Result<Value, CliError> {
    let request: Request =
        serde_json::from_str(line).map_err(|e| CliError::usage(format!("無法解析控制要求：{e}")))?;
    let own = data_dir_id(&ctx.paths);
    if request.data_dir != own {
        return Err(CliError::usage(format!(
            "執行中的 savehubd 使用資料目錄 {own}，與指定的 {} 不同",
            request.data_dir
        )));
    }
    match request.command {
        DaemonCommand::Status => status(ctx, control),
        DaemonCommand::Sync { games } => {
            let known = bound_games(ctx)?;
            let selected = games
                .iter()
                .map(|query| resolve_game_from_list(&known, query))
                .collect::<Result<Vec<_>, CliError>>()?;
            if let Some(game) = selected.iter().find(|game| game.is_archived()) {
                return Err(crate::app::archived_error(game));
            }
            let ids = selected.into_iter().map(|game| game.id).collect();
            control.request_sync(ids);
            Ok(json!({ "queued": true }))
        }
        DaemonCommand::Stop => {
            control.request_stop();
            Ok(json!({ "stopping": true }))
        }
    }
}

fn status(ctx: &AppContext, control: &WatchControl) -> Result<Value, CliError> {
    let (online, realtime) = control.health();
    let games = bound_games(ctx)?
        .into_iter()
        .map(|g| {
            Ok(json!({
                "id": g.id,
                "name": g.name,
                "autoSync": ctx.engine.store.game(&g.id)?.auto_sync,
                "archived": g.is_archived(),
                "fixed": ctx.engine.fixed(&g.id)?,
                "status": ctx.engine.status(&g.id),
            }))
        })
        .collect::<Result<Vec<_>, CliError>>()?;
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "dataDir": ctx.paths.root,
        "online": online,
        "changeDetection": if realtime { "inotify" } else { "polling" },
        "games": games,
    }))
}

/// 執行 `savehub daemon` 子命令。不開啟資料庫，因此 daemon 執行中也能使用。
pub fn control(global: &GlobalOptions, command: DaemonCommand) -> Result<(), CliError> {
    let paths = DataPaths::resolve(global.data_dir.as_deref()).map_err(CliError::general)?;
    let result = request(&paths, command.clone())?;
    if command == DaemonCommand::Stop {
        wait_stopped(&paths)?;
    }
    if global.json {
        return ui::print_json(&result);
    }
    match command {
        DaemonCommand::Status => print_status(&result),
        DaemonCommand::Sync { .. } => println!("已要求同步，可用 `savehub daemon status` 檢視結果。"),
        DaemonCommand::Stop => println!("savehubd 已安全停止。"),
    }
    Ok(())
}

fn request(paths: &DataPaths, command: DaemonCommand) -> Result<Value, CliError> {
    let path = paths.daemon_socket_path().map_err(CliError::general)?;
    let stream = match UnixStream::connect(&path) {
        Ok(stream) => stream,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {
            return Err(CliError::general(format!(
                "savehubd 沒有執行（控制 socket：{}）。可用 `systemctl --user start savehubd` 啟動。",
                path.display()
            )));
        }
        Err(e) => return Err(CliError::general(format!("無法連線到 savehubd（{}）：{e}", path.display()))),
    };
    let message = json!(Request {
        data_dir: data_dir_id(paths),
        command,
    });
    let reply = exchange(&stream, &message.to_string())
        .map_err(|e| CliError::general(format!("與 savehubd 通訊失敗：{e}")))?;
    let mut reply: Value =
        serde_json::from_str(&reply).map_err(|e| CliError::general(format!("savehubd 的回應無法解析：{e}")))?;
    if let Some(message) = reply["error"].as_str() {
        return Err(CliError {
            code: reply["exitCode"].as_u64().and_then(|c| u8::try_from(c).ok()).unwrap_or(1),
            ..CliError::general(message)
        });
    }
    Ok(reply["result"].take())
}

fn exchange(mut stream: &UnixStream, message: &str) -> io::Result<String> {
    if !same_user(stream) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "socket 屬於其他使用者"));
    }
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(format!("{message}\n").as_bytes())?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
}

/// 等到 daemon 釋放資料目錄，後續的 `savehub` 命令才能執行。
fn wait_stopped(paths: &DataPaths) -> Result<(), CliError> {
    let start = Instant::now();
    while InstanceLock::acquire(&paths.lock_path).is_err() {
        if start.elapsed() > STOP_TIMEOUT {
            return Err(CliError::general("已要求 savehubd 停止，但目前的同步尚未結束，請稍後再試"));
        }
        thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn print_status(result: &Value) {
    let text = |key: &str| result[key].as_str().unwrap_or_default();
    println!("savehubd {} 執行中（PID {}）", text("version"), result["pid"]);
    println!("資料目錄：{}", text("dataDir"));
    println!("伺服器：{}", if result["online"] == true { "已連線" } else { "離線或尚未連線" });
    println!(
        "變更偵測：{}",
        if result["changeDetection"] == "inotify" { "inotify，並定期掃描" } else { "定期掃描" }
    );
    let games = result["games"].as_array().map(Vec::as_slice).unwrap_or_default();
    if games.is_empty() {
        println!("沒有已綁定本機路徑的遊戲。");
    }
    for game in games {
        println!(
            "  - {} ({})：{}{}",
            game["name"].as_str().unwrap_or_default(),
            game["id"].as_str().unwrap_or_default(),
            if game["archived"] == true {
                "已封存，暫停同步".into()
            } else if game["fixed"] == true && game["status"]["state"] == "held" {
                "已固定本機版本，只備份不上下傳".into()
            } else {
                describe(&game["status"])
            },
            if game["autoSync"] == false { "（自動同步已關閉）" } else { "" }
        );
    }
}

fn describe(status: &Value) -> String {
    let choose = |what: &str| {
        ui::warn_badge(&format!("{what}，已暫停；請先 `savehub daemon stop` 再以 `savehub sync <遊戲>` 處理"))
    };
    match status["state"].as_str() {
        None => "尚未同步".into(),
        Some("synced") => ui::ok_badge("已同步"),
        Some("syncing") => "同步中".into(),
        Some("noTargets") => "尚未綁定本機路徑".into(),
        Some("recoveryRequired") => choose("上次換檔中斷，需關閉遊戲後確認復原"),
        Some("historyChanged") => choose("請先核對 NAS 版本歷史"),
        Some("playing") => format!(
            "遊玩保護中，已暫停同步{}；關閉遊戲後先 `savehub daemon stop`，再執行 `savehub play end <遊戲>`",
            if status["localOnly"] == true { "（伺服器尚未確認占用）" } else { "" }
        ),
        Some("awaitingStart") => choose("等待確認後才開始首次同步"),
        Some("offline") if status["pending"] == true => "離線，有變更等待上傳".into(),
        Some("offline") => "離線".into(),
        Some("held") => "保留本機進度。若已選擇稍後決定，請先停止 daemon 再執行 savehub sync <遊戲> 比對".into(),
        Some("conflict") => choose("版本衝突"),
        Some("staged") => choose("伺服器新版已下載到暫存區，待確認套用"),
        Some("choose") => choose("兩邊存檔不同，需選擇版本"),
        Some("confirmEmpty") => choose("本機目標為空，需確認"),
        Some("interrupted") => choose("上次更新存檔中斷，需選擇內容"),
        Some("missingBlobs" | "error") => ui::warn_badge(status["message"].as_str().unwrap_or("同步失敗")),
        Some("archived") if status["pending"] == true => "已封存，暫停同步，有變更尚未上傳".into(),
        Some("archived") => "已封存，暫停同步".into(),
        Some(other) => other.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::credentials::TokenBackend;

    fn private_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn context(dir: &Path) -> AppContext {
        let global = GlobalOptions {
            data_dir: Some(dir.join("data")),
            ..Default::default()
        };
        AppContext::open(global, Some(TokenBackend::File)).unwrap()
    }

    fn bind_game(ctx: &AppContext, id: &str, name: &str) {
        let game = json!([{
            "id": id, "name": name, "configVersion": 1, "latest": null, "openConflictCount": 0, "deletedAt": null
        }]);
        ctx.engine.store.set_setting("games", &game.to_string()).unwrap();
        ctx.engine.store.set_path(id, "t1", "/saves/g1", "{}").unwrap();
    }

    #[test]
    fn socket_is_private_exclusive_and_replaces_only_stale_sockets() {
        let dir = private_dir();
        let path = dir.path().join("savehubd.sock");
        let socket = ControlSocket::bind(path.clone()).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(ControlSocket::bind(path.clone()).is_err(), "執行中的 socket 不可被取代");
        assert!(path.exists());
        drop(socket);
        assert!(!path.exists());

        // 程序被強制結束後留下的 socket 檔沒有鎖，可以取代
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        drop(ControlSocket::bind(path.clone()).unwrap());

        fs::write(&path, "save").unwrap();
        assert!(ControlSocket::bind(path.clone()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "save");
    }

    #[test]
    fn socket_rejects_shared_directory_without_changing_it() {
        let dir = private_dir();
        let shared = dir.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ControlSocket::bind(shared.join("savehubd.sock")).is_err());
        assert_eq!(fs::metadata(&shared).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn requests_are_checked_before_reaching_the_watch_loop() {
        let dir = private_dir();
        let ctx = context(dir.path());
        bind_game(&ctx, "g1", "Hollow Knight");
        let control = WatchControl::default();
        let ask = |data_dir: String, command: DaemonCommand| {
            respond(&json!(Request { data_dir, command }).to_string(), &ctx, &control)
        };
        let own = data_dir_id(&ctx.paths);

        assert!(respond("not json", &ctx, &control).is_err());
        assert!(respond(&json!({ "dataDir": own, "command": "login" }).to_string(), &ctx, &control).is_err());
        assert!(ask("/other".into(), DaemonCommand::Stop).is_err(), "不可控制其他資料目錄的 daemon");
        let unknown = DaemonCommand::Sync {
            games: vec!["Celeste".into()],
        };
        assert!(ask(own.clone(), unknown).is_err());

        let known = DaemonCommand::Sync {
            games: vec!["hollow knight".into()],
        };
        assert_eq!(ask(own.clone(), known).unwrap()["queued"], true);
        assert_eq!(ask(own, DaemonCommand::Stop).unwrap()["stopping"], true);
    }

    #[test]
    fn held_status_does_not_promise_an_automatic_upload() {
        let text = describe(&json!({ "state": "held" }));
        assert!(text.contains("稍後決定") && text.contains("sync") && !text.contains("檔案改變後才上傳"), "{text}");
    }

    #[test]
    fn staged_status_tells_the_user_to_confirm() {
        let text = describe(&json!({ "state": "staged", "keys": ["save"] }));
        assert!(text.contains("待確認套用") && text.contains("daemon stop"), "{text}");
    }

    #[test]
    fn named_sync_refuses_archived_games() {
        let dir = private_dir();
        let ctx = context(dir.path());
        let game = json!([{
            "id": "g1", "name": "Hollow Knight", "configVersion": 1, "latest": null,
            "openConflictCount": 0, "deletedAt": null, "archivedAt": "2026-12-27T01:00:00Z"
        }]);
        ctx.engine.store.set_setting("games", &game.to_string()).unwrap();
        ctx.engine.store.set_path("g1", "t1", "/saves/g1", "{}").unwrap();
        let control = WatchControl::default();
        let own = data_dir_id(&ctx.paths);
        let err = respond(
            &json!(Request {
                data_dir: own,
                command: DaemonCommand::Sync {
                    games: vec!["Hollow Knight".into()],
                },
            })
            .to_string(),
            &ctx,
            &control,
        )
        .unwrap_err();
        assert_eq!(err.code, crate::cli::exit_code::ACTION_REQUIRED);
        assert!(err.message.contains("已封存"));
        assert!(!control.stopping());
    }

    #[test]
    fn status_over_socket_lists_bound_games_without_credentials() {
        let dir = private_dir();
        let ctx = context(dir.path());
        bind_game(&ctx, "g1", "Hollow Knight");
        fs::write(&ctx.paths.token_file_path, "refresh-secret").unwrap();
        fs::set_permissions(&ctx.paths.token_file_path, fs::Permissions::from_mode(0o600)).unwrap();
        let control = WatchControl::default();
        let (client, server) = UnixStream::pair().unwrap();
        let message = json!(Request {
            data_dir: data_dir_id(&ctx.paths),
            command: DaemonCommand::Status,
        });
        let reply = thread::scope(|s| {
            s.spawn(|| {
                handle(&server, &ctx, &control).unwrap();
                server.shutdown(std::net::Shutdown::Both).unwrap();
            });
            exchange(&client, &message.to_string()).unwrap()
        });
        assert!(!reply.contains("refresh-secret"));
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["result"]["games"][0]["name"], "Hollow Knight");
        assert_eq!(reply["result"]["games"][0]["autoSync"], true);
        assert_eq!(reply["result"]["games"][0]["archived"], false);
        assert_eq!(reply["result"]["games"][0]["status"], Value::Null);
        assert_eq!(reply["result"]["changeDetection"], "polling");
    }
}
