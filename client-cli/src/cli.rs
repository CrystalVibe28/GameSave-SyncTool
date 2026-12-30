//! 命令列參數解析、說明文件與結構化退出碼。

use std::fmt;
use std::path::PathBuf;

use savehub_core::Error as CoreError;
use savehub_core::scanner::Kind;
use serde::{Deserialize, Serialize};

use crate::credentials::TokenStorePreference;

/// CLI 標準化退出碼，便於腳本與 systemd 判斷狀態。
pub mod exit_code {
    pub const OK: u8 = 0;
    pub const GENERAL: u8 = 1;
    pub const USAGE: u8 = 2;
    pub const ACTION_REQUIRED: u8 = 3;
    pub const OFFLINE: u8 = 4;
    pub const AUTH: u8 = 5;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliError {
    pub code: u8,
    pub message: String,
    /// 若呼叫端已以 `--json` 印出含錯誤資訊的結構化 JSON，設為 `true` 避免重複輸出。
    pub json_emitted: bool,
}

impl CliError {
    pub fn general(message: impl Into<String>) -> Self {
        Self {
            code: exit_code::GENERAL,
            message: message.into(),
            json_emitted: false,
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            code: exit_code::USAGE,
            message: message.into(),
            json_emitted: false,
        }
    }

    pub fn action_required(message: impl Into<String>) -> Self {
        Self {
            code: exit_code::ACTION_REQUIRED,
            message: message.into(),
            json_emitted: false,
        }
    }

    pub fn offline(message: impl Into<String>) -> Self {
        Self {
            code: exit_code::OFFLINE,
            message: message.into(),
            json_emitted: false,
        }
    }

    pub fn auth(message: impl Into<String>) -> Self {
        Self {
            code: exit_code::AUTH,
            message: message.into(),
            json_emitted: false,
        }
    }

    pub fn with_json_emitted(mut self) -> Self {
        self.json_emitted = true;
        self
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<CoreError> for CliError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::LoggedOut => CliError::auth("尚未登入或登入狀態已失效，請先執行 `savehub login`"),
            CoreError::Network(msg) => CliError::offline(format!("無法連線到伺服器：{msg}")),
            // 預覽後內容又變了，沒有寫入任何東西
            err @ (CoreError::LocalChanged | CoreError::HistoryChanged) => CliError::action_required(err.to_string()),
            CoreError::Api { ref code, .. } if code == "game_archived" => CliError::action_required(
                "遊戲已封存（唯讀），沒有做任何變更；要修改請先執行 `savehub game unarchive <遊戲>`（game_archived）",
            ),
            CoreError::Api {
                ref code,
                ref message,
                ..
            } if matches!(
                code.as_str(),
                "latest_changed" | "conflict_open" | "snapshot_conflict" | "target_link_required" | "empty_target_unconfirmed"
            ) =>
            {
                CliError::action_required(format!("{message}（{code}）"))
            }
            other => CliError::general(other.to_string()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GlobalOptions {
    pub data_dir: Option<PathBuf>,
    pub json: bool,
    pub yes: bool,
    /// 使用者確認遊戲已完全關閉，可以替換它的存檔。`yes` 不能代替。
    pub game_closed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChooseSide {
    Local,
    Remote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    KeepLocal,
    KeepRemote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterruptedAction {
    KeepCurrent,
    RestoreSafe,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreSource {
    Snapshot(String),
    Backup(String),
    /// 只還原 snapshot 中的一個檔案；`target` 省略時由該版本的內容判斷，檔案目標的 `path` 是 `.`。
    File {
        snapshot: String,
        target: Option<String>,
        path: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub global: GlobalOptions,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Help(Option<String>),
    Version,
    Login {
        server: Option<String>,
        username: Option<String>,
        device_name: Option<String>,
        password_stdin: bool,
        token_store: Option<TokenStorePreference>,
    },
    Logout,
    Status {
        game: Option<String>,
    },
    Password,
    Device(DeviceCommand),
    Storage,
    /// 這台裝置的設定；全部省略時只檢視。
    Options {
        /// 背景同步上傳與下載合計的限速（KiB/s），0 為不限。
        background_kib: Option<u32>,
    },
    Game(GameCommand),
    Target(TargetCommand),
    Sync {
        game: Option<String>,
        all: bool,
        choose: Option<ChooseSide>,
        recover_remote: bool,
        confirm_empty_token: Option<String>,
        interrupted: Option<InterruptedAction>,
        start_token: Option<String>,
        /// 使用者比對過的 NAS 版本歷史，須與 `choose` 一起使用。
        history_token: Option<String>,
        resume_token: Option<String>,
    },
    Play(PlayCommand),
    Upload {
        game: Option<String>,
        all: bool,
        from_held: bool,
        choose_local: bool,
        confirm_empty_token: Option<String>,
        keep_interrupted: bool,
    },
    Pull {
        game: Option<String>,
        all: bool,
        use_remote: bool,
        choose_remote: bool,
        restore_interrupted: bool,
    },
    History {
        game: String,
        page: u32,
        all_pages: bool,
        status: String,
    },
    Backup(BackupCommand),
    Restore {
        game: String,
        source: RestoreSource,
        dry_run: bool,
        publish: bool,
    },
    Publish {
        game: String,
        snapshot_id: String,
        expected_latest: Option<String>,
    },
    Pin {
        snapshot_id: String,
        pinned: bool,
    },
    /// `note` 為空字串表示清除。
    Note {
        snapshot_id: String,
        note: String,
    },
    /// 未指定 `snapshot_id` 時匯出伺服器最新版。
    Export {
        game: String,
        snapshot_id: Option<String>,
        output: String,
    },
    Conflict(ConflictCommand),
    Watch {
        games: Vec<String>,
        interval_secs: u64,
        debounce_secs: u64,
        poll_secs: u64,
        once: bool,
        include_disabled: bool,
    },
    Daemon(DaemonCommand),
    Catalog(CatalogCommand),
    /// 預覽或匯出去識別診斷檔。未加 `--confirm` 時不落檔。
    Diagnostics {
        output: Option<String>,
        confirm: bool,
    },
    /// 明確手動檢查或安裝 GitHub 最新穩定版。`--check` 只查詢、不下載。
    Update {
        check: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayCommand {
    Status,
    Start { game: String, take_over: bool },
    End { game: String },
}

/// `savehub daemon` 子命令，同時是控制 socket 的要求格式。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "camelCase")]
pub enum DaemonCommand {
    Status,
    Sync { games: Vec<String> },
    Stop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogCommand {
    Status {
        offline: bool,
        refresh: bool,
    },
    Search {
        query: String,
        platform: Option<String>,
        offline: bool,
        page: u32,
    },
    Detect {
        game_roots: Vec<String>,
        library_roots: Vec<String>,
        steam_roots: Vec<String>,
        include_proton: bool,
        offline: bool,
    },
    Suggest {
        catalog_id: String,
        profile: Option<String>,
        anchor: String,
        offline: bool,
    },
    Apply {
        catalog_id: String,
        profile: Option<String>,
        anchor: String,
        name: Option<String>,
        game: Option<String>,
        select: Vec<String>,
        deselect: Vec<String>,
        plan_token: Option<String>,
        confirm: bool,
        apply: bool,
        offline: bool,
    },
    Submit {
        file: String,
        confirm: bool,
    },
    Submissions {
        status: Option<String>,
        page: u32,
    },
    Submission {
        submission_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceCommand {
    List,
    Revoke { device_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GameCommand {
    Add { name: String },
    List { deleted: bool },
    Rename { game: String, name: String },
    Archive { game: String },
    /// 固定或解除固定這台裝置的本機版本。
    Fix { game: String, fixed: bool },
    Unarchive { game: String },
    Delete { game: String },
    Restore { game_id: String },
    Options {
        game: String,
        auto_sync: Option<bool>,
        backup_keep: Option<u32>,
    },
    Retention {
        game: String,
        max_snapshots: Option<u32>,
        keep_daily_days: Option<u32>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetCommand {
    Add {
        game: String,
        key: String,
        kind: Kind,
        path: String,
    },
    List {
        game: String,
    },
    Bind {
        game: String,
        target: String,
        path: String,
    },
    Unbind {
        game: String,
        target: String,
    },
    Rules {
        game: String,
        target: String,
        include: Option<Vec<String>>,
        exclude: Option<Vec<String>>,
    },
    Remove {
        game: String,
        target: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupCommand {
    List { game: String },
    Pin { backup_id: String, pinned: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictCommand {
    List {
        game: Option<String>,
    },
    Show {
        game: String,
        conflict_id: Option<String>,
    },
    Resolve {
        game: String,
        conflict_id: Option<String>,
        choice: Option<ConflictChoice>,
        expected_latest: Option<String>,
    },
}

const PASSWORD_FLAG_ERROR: &str = "基於安全考量，禁止透過命令列參數傳遞密碼（可能留存在 shell 歷史與程序清單中）。\n\
請直接執行以互動式隱藏輸入，或改用 --password-stdin 從標準輸入傳入密碼。";

/// 解析命令列參數（不含 argv[0]）。
pub fn parse_args<I, S>(iter: I) -> Result<Invocation, CliError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let raw: Vec<String> = iter.into_iter().map(Into::into).collect();
    let mut global = GlobalOptions::default();
    let mut rest = Vec::new();
    let mut i = 0;

    // 先抽出出現在任意位置的全域參數，並攔截不安全的密碼參數
    while i < raw.len() {
        let arg = &raw[i];
        if arg == "--" {
            rest.extend(raw[i..].iter().cloned());
            break;
        }
        if is_forbidden_password_flag(arg) {
            return Err(CliError::usage(PASSWORD_FLAG_ERROR));
        }
        match arg.as_str() {
            "--json" => global.json = true,
            "-y" | "--yes" => global.yes = true,
            "--game-closed" => global.game_closed = true,
            "--data-dir" => {
                i += 1;
                let value = raw
                    .get(i)
                    .ok_or_else(|| CliError::usage("--data-dir 缺少目錄路徑"))?;
                global.data_dir = Some(PathBuf::from(value));
            }
            s if s.starts_with("--data-dir=") => {
                let value = &s["--data-dir=".len()..];
                if value.is_empty() {
                    return Err(CliError::usage("--data-dir 不可為空"));
                }
                global.data_dir = Some(PathBuf::from(value));
            }
            _ => rest.push(arg.clone()),
        }
        i += 1;
    }

    if rest.is_empty() {
        return Ok(Invocation {
            global,
            command: Command::Help(None),
        });
    }

    let first = rest[0].as_str();
    if matches!(first, "-h" | "--help") {
        return Ok(Invocation {
            global,
            command: Command::Help(None),
        });
    }
    if matches!(first, "-V" | "--version" | "version") {
        return Ok(Invocation {
            global,
            command: Command::Version,
        });
    }
    if first == "help" {
        let topic = if rest.len() > 1 {
            Some(rest[1..].join(" "))
        } else {
            None
        };
        return Ok(Invocation {
            global,
            command: Command::Help(topic),
        });
    }

    let sub = &rest[1..];
    // 任一子命令內帶 -h / --help 時直接顯示該子命令說明
    if has_help_flag(sub) {
        let topic = help_topic_for(first, sub);
        return Ok(Invocation {
            global,
            command: Command::Help(Some(topic)),
        });
    }

    let command = match first {
        "login" => parse_login(sub)?,
        "logout" => {
            expect_no_args("logout", sub)?;
            Command::Logout
        }
        "status" | "whoami" => parse_status(sub)?,
        "password" => {
            expect_no_args("password", sub)?;
            Command::Password
        }
        "device" | "devices" => Command::Device(parse_device(sub)?),
        "storage" => {
            expect_no_args("storage", sub)?;
            Command::Storage
        }
        "options" => parse_options(sub)?,
        "game" | "games" => Command::Game(parse_game(sub)?),
        "target" | "targets" => Command::Target(parse_target(sub)?),
        "sync" => parse_sync(sub)?,
        "play" => Command::Play(parse_play(sub)?),
        "upload" => parse_upload(sub)?,
        "pull" => parse_pull(sub)?,
        "history" => parse_history(sub)?,
        "backup" | "backups" => Command::Backup(parse_backup(sub)?),
        "restore" => parse_restore(sub)?,
        "publish" => parse_publish(sub)?,
        "pin" => parse_pin(sub)?,
        "note" => parse_note(sub)?,
        "export" => parse_export(sub)?,
        "conflict" | "conflicts" => Command::Conflict(parse_conflict(sub)?),
        "watch" => parse_watch(sub)?,
        "daemon" => Command::Daemon(parse_daemon(sub)?),
        "catalog" => Command::Catalog(parse_catalog(sub)?),
        "diagnostics" | "diag" => parse_diagnostics(sub)?,
        "update" => parse_update(sub)?,
        other => {
            return Err(CliError::usage(format!(
                "未知的命令「{other}」。請執行 `savehub --help` 查看可用命令。"
            )));
        }
    };

    if global.game_closed
        && matches!(
            command,
            Command::Watch { .. }
                | Command::Daemon(_)
                | Command::Sync { game: None, .. }
                | Command::Upload { game: None, .. }
                | Command::Pull { game: None, .. }
        )
    {
        return Err(CliError::usage(
            "--game-closed 只能確認一款明確指定的遊戲，不可用於背景監看或整批同步",
        ));
    }
    Ok(Invocation { global, command })
}

/// 解析 `savehubd` 的參數（不含 argv[0]）；排程選項與 `savehub watch` 相同。
pub fn parse_daemon_args(iter: impl IntoIterator<Item = String>) -> Result<Invocation, CliError> {
    let raw: Vec<String> = iter.into_iter().collect();
    if matches!(raw.as_slice(), [arg] if arg == "-V" || arg == "--version") {
        return parse_args(raw);
    }
    let mut inv = parse_args(std::iter::once("watch".to_string()).chain(raw))?;
    match &inv.command {
        Command::Watch {
            games,
            once: false,
            include_disabled: false,
            ..
        } if games.is_empty() => {}
        Command::Help(_) => inv.command = Command::Help(Some("savehubd".into())),
        _ => {
            return Err(CliError::usage(
                "savehubd 只接受 --interval、--debounce、--poll、--data-dir 與 --json；\
                 要同步的遊戲由 `savehub game options <遊戲> --auto-sync true|false` 決定",
            ));
        }
    }
    Ok(inv)
}

fn is_forbidden_password_flag(arg: &str) -> bool {
    matches!(arg, "--password" | "-p" | "--pass" | "--passwd")
        || arg.starts_with("--password=")
        || arg.starts_with("--pass=")
        || arg.starts_with("--passwd=")
        || (arg.starts_with("-p") && arg.len() > 2)
}

fn has_help_flag(args: &[String]) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if matches!(arg.as_str(), "-h" | "--help") {
            return true;
        }
    }
    false
}

fn help_topic_for(cmd: &str, sub: &[String]) -> String {
    let canonical = match cmd {
        "whoami" => "status",
        "devices" => "device",
        "games" => "game",
        "targets" => "target",
        "backups" => "backup",
        "conflicts" => "conflict",
        "diag" => "diagnostics",
        "update" => "update",
        other => other,
    };
    if matches!(canonical, "device" | "game" | "target" | "backup" | "conflict" | "catalog")
        && let Some(first_sub) = sub.first()
        && !first_sub.starts_with('-')
    {
        return format!("{canonical} {first_sub}");
    }
    canonical.to_string()
}

fn expect_no_args(name: &str, args: &[String]) -> Result<(), CliError> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(CliError::usage(format!(
            "`savehub {name}` 不接受多餘參數：{}",
            args.join(" ")
        )))
    }
}

fn next_val<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, CliError> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| CliError::usage(format!("{flag} 需要指定值")))
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((k, v)) if k.starts_with("--") => (k, Some(v)),
        _ => (arg, None),
    }
}

fn take_val<'a>(args: &'a [String], i: &mut usize, flag: &str, inline: Option<&'a str>) -> Result<&'a str, CliError> {
    match inline {
        Some(v) => Ok(v),
        None => next_val(args, i, flag),
    }
}

fn parse_login(args: &[String]) -> Result<Command, CliError> {
    let mut server = None;
    let mut username = None;
    let mut device_name = None;
    let mut password_stdin = false;
    let mut token_store = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--server" | "-s" => server = Some(take_val(args, &mut i, "--server", inline)?.to_string()),
            "--username" | "--user" | "-u" => {
                username = Some(take_val(args, &mut i, "--username", inline)?.to_string());
            }
            "--device-name" | "--device" | "-d" => {
                device_name = Some(take_val(args, &mut i, "--device-name", inline)?.to_string());
            }
            "--password-stdin" => password_stdin = true,
            "--token-store" => {
                let raw = take_val(args, &mut i, "--token-store", inline)?;
                token_store = Some(TokenStorePreference::parse(raw).map_err(CliError::usage)?);
            }
            other => {
                return Err(CliError::usage(format!(
                    "`savehub login` 不認識參數「{other}」。請執行 `savehub login --help`。"
                )));
            }
        }
        i += 1;
    }
    Ok(Command::Login {
        server,
        username,
        device_name,
        password_stdin,
        token_store,
    })
}

fn parse_status(args: &[String]) -> Result<Command, CliError> {
    if args.is_empty() {
        return Ok(Command::Status { game: None });
    }
    if args.len() == 1 && !args[0].starts_with('-') {
        return Ok(Command::Status {
            game: Some(args[0].clone()),
        });
    }
    Err(CliError::usage("用法：savehub status [<遊戲 ID 或名稱>]"))
}

fn parse_options(args: &[String]) -> Result<Command, CliError> {
    let mut background_kib = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--background-kib" => {
                let raw = take_val(args, &mut i, "--background-kib", inline)?;
                background_kib = Some(raw.parse::<u32>().map_err(|_| {
                    CliError::usage(format!("--background-kib 必須為 0 到 {} 的整數（KiB/s，0 為不限）", u32::MAX))
                })?);
            }
            other => {
                return Err(CliError::usage(format!(
                    "`savehub options` 不認識參數「{other}」。用法：savehub options [--background-kib <KiB/s>]"
                )));
            }
        }
        i += 1;
    }
    Ok(Command::Options { background_kib })
}

fn parse_device(args: &[String]) -> Result<DeviceCommand, CliError> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(DeviceCommand::List);
    };
    match first.as_str() {
        "list" | "ls" => {
            expect_no_args("device list", rest)?;
            Ok(DeviceCommand::List)
        }
        "revoke" | "remove" | "rm" => {
            if rest.len() != 1 || rest[0].starts_with('-') {
                return Err(CliError::usage("用法：savehub device revoke <裝置 ID> [--yes]"));
            }
            Ok(DeviceCommand::Revoke {
                device_id: rest[0].clone(),
            })
        }
        other => Err(CliError::usage(format!(
            "未知的 device 子命令「{other}」。可用：list、revoke"
        ))),
    }
}

fn parse_game(args: &[String]) -> Result<GameCommand, CliError> {
    let Some((first, rest)) = args.split_first() else {
        return Err(CliError::usage(
            "請指定 game 子命令：add、list、rename、archive、unarchive、delete、restore、options、retention",
        ));
    };
    match first.as_str() {
        "add" | "create" => {
            let mut name = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag(&rest[i]);
                match flag {
                    "--name" | "-n" => name = Some(take_val(rest, &mut i, "--name", inline)?.to_string()),
                    other if other.starts_with('-') => {
                        return Err(CliError::usage(format!("`savehub game add` 不認識參數「{other}」")));
                    }
                    pos => {
                        if name.is_some() {
                            return Err(CliError::usage("`savehub game add` 只能指定一個遊戲名稱"));
                        }
                        name = Some(pos.to_string());
                    }
                }
                i += 1;
            }
            let name = name
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CliError::usage("用法：savehub game add <遊戲名稱>"))?;
            Ok(GameCommand::Add { name })
        }
        "list" | "ls" => {
            let mut deleted = false;
            for arg in rest {
                match arg.as_str() {
                    "--deleted" => deleted = true,
                    other => {
                        return Err(CliError::usage(format!(
                            "`savehub game list` 不認識參數「{other}」"
                        )));
                    }
                }
            }
            Ok(GameCommand::List { deleted })
        }
        "rename" => {
            let mut game = None;
            let mut name = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag(&rest[i]);
                match flag {
                    "--name" | "-n" => name = Some(take_val(rest, &mut i, "--name", inline)?.to_string()),
                    other if other.starts_with('-') => {
                        return Err(CliError::usage(format!("`savehub game rename` 不認識參數「{other}」")));
                    }
                    pos => {
                        if game.is_none() {
                            game = Some(pos.to_string());
                        } else if name.is_none() {
                            name = Some(pos.to_string());
                        } else {
                            return Err(CliError::usage(
                                "用法：savehub game rename <遊戲> <新名稱>",
                            ));
                        }
                    }
                }
                i += 1;
            }
            let game = game.ok_or_else(|| CliError::usage("用法：savehub game rename <遊戲> <新名稱>"))?;
            let name = name
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CliError::usage("用法：savehub game rename <遊戲> <新名稱>"))?;
            if name.chars().count() > 128 {
                return Err(CliError::usage("遊戲名稱不可超過 128 個字元"));
            }
            Ok(GameCommand::Rename { game, name })
        }
        "archive" | "unarchive" | "fix" | "unfix" => {
            if rest.len() != 1 || rest[0].starts_with('-') {
                return Err(CliError::usage(format!("用法：savehub game {first} <遊戲 ID 或名稱>")));
            }
            let game = rest[0].clone();
            Ok(match first.as_str() {
                "archive" => GameCommand::Archive { game },
                "unarchive" => GameCommand::Unarchive { game },
                _ => GameCommand::Fix { game, fixed: first == "fix" },
            })
        }
        "delete" | "rm" => {
            if rest.len() != 1 || rest[0].starts_with('-') {
                return Err(CliError::usage("用法：savehub game delete <遊戲 ID 或名稱> [--yes]"));
            }
            Ok(GameCommand::Delete {
                game: rest[0].clone(),
            })
        }
        "restore" => {
            if rest.len() != 1 || rest[0].starts_with('-') {
                return Err(CliError::usage("用法：savehub game restore <已刪除遊戲 ID>"));
            }
            Ok(GameCommand::Restore {
                game_id: rest[0].clone(),
            })
        }
        "options" | "config" => {
            let mut game = None;
            let mut auto_sync = None;
            let mut backup_keep = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag(&rest[i]);
                match flag {
                    "--auto-sync" => {
                        let raw = take_val(rest, &mut i, "--auto-sync", inline)?;
                        auto_sync = Some(parse_bool(raw, "--auto-sync")?);
                    }
                    "--backup-keep" => {
                        let raw = take_val(rest, &mut i, "--backup-keep", inline)?;
                        let n: u32 = raw
                            .parse()
                            .map_err(|_| CliError::usage("--backup-keep 必須為 1 到 100 的整數"))?;
                        if !(1..=100).contains(&n) {
                            return Err(CliError::usage("--backup-keep 範圍必須為 1 到 100"));
                        }
                        backup_keep = Some(n);
                    }
                    other if other.starts_with('-') => {
                        return Err(CliError::usage(format!(
                            "`savehub game options` 不認識參數「{other}」"
                        )));
                    }
                    pos => {
                        if game.is_some() {
                            return Err(CliError::usage("`savehub game options` 只能指定一款遊戲"));
                        }
                        game = Some(pos.to_string());
                    }
                }
                i += 1;
            }
            let game = game.ok_or_else(|| {
                CliError::usage(
                    "用法：savehub game options <遊戲> [--auto-sync true|false] [--backup-keep 1..100]",
                )
            })?;
            Ok(GameCommand::Options {
                game,
                auto_sync,
                backup_keep,
            })
        }
        "retention" => {
            let mut game = None;
            let mut max_snapshots = None;
            let mut keep_daily_days = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag(&rest[i]);
                match flag {
                    "--max-snapshots" => {
                        let raw = take_val(rest, &mut i, "--max-snapshots", inline)?;
                        let n: u32 = raw
                            .parse()
                            .map_err(|_| CliError::usage("--max-snapshots 必須為 1 到 1000 的整數"))?;
                        if !(1..=1000).contains(&n) {
                            return Err(CliError::usage("--max-snapshots 範圍必須為 1 到 1000"));
                        }
                        max_snapshots = Some(n);
                    }
                    "--keep-daily-days" => {
                        let raw = take_val(rest, &mut i, "--keep-daily-days", inline)?;
                        let n: u32 = raw
                            .parse()
                            .map_err(|_| CliError::usage("--keep-daily-days 必須為 0 到 365 的整數"))?;
                        if n > 365 {
                            return Err(CliError::usage("--keep-daily-days 範圍必須為 0 到 365"));
                        }
                        keep_daily_days = Some(n);
                    }
                    other if other.starts_with('-') => {
                        return Err(CliError::usage(format!(
                            "`savehub game retention` 不認識參數「{other}」"
                        )));
                    }
                    pos => {
                        if game.is_some() {
                            return Err(CliError::usage("`savehub game retention` 只能指定一款遊戲"));
                        }
                        game = Some(pos.to_string());
                    }
                }
                i += 1;
            }
            let game = game.ok_or_else(|| {
                CliError::usage(
                    "用法：savehub game retention <遊戲> [--max-snapshots 1..1000] [--keep-daily-days 0..365]",
                )
            })?;
            Ok(GameCommand::Retention {
                game,
                max_snapshots,
                keep_daily_days,
            })
        }
        other => Err(CliError::usage(format!(
            "未知的 game 子命令「{other}」。可用：add、list、archive、unarchive、fix、unfix、delete、restore、options、retention"
        ))),
    }
}

fn parse_target(args: &[String]) -> Result<TargetCommand, CliError> {
    let Some((first, rest)) = args.split_first() else {
        return Err(CliError::usage(
            "請指定 target 子命令：add、list、bind、unbind、rules、remove",
        ));
    };
    match first.as_str() {
        "add" => {
            let mut game = None;
            let mut key = None;
            let mut kind = None;
            let mut path = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag(&rest[i]);
                match flag {
                    "--game" | "-g" => game = Some(take_val(rest, &mut i, "--game", inline)?.to_string()),
                    "--key" | "-k" => key = Some(take_val(rest, &mut i, "--key", inline)?.to_string()),
                    "--kind" | "--type" => {
                        let raw = take_val(rest, &mut i, "--kind", inline)?;
                        kind = Some(parse_kind(raw)?);
                    }
                    "--path" => path = Some(take_val(rest, &mut i, "--path", inline)?.to_string()),
                    other if other.starts_with('-') => {
                        return Err(CliError::usage(format!(
                            "`savehub target add` 不認識參數「{other}」"
                        )));
                    }
                    pos => {
                        if game.is_none() {
                            game = Some(pos.to_string());
                        } else if path.is_none() {
                            path = Some(pos.to_string());
                        } else {
                            return Err(CliError::usage(format!(
                                "`savehub target add` 多餘的位置參數「{pos}」"
                            )));
                        }
                    }
                }
                i += 1;
            }
            let game = game.ok_or_else(|| {
                CliError::usage(
                    "用法：savehub target add <遊戲> --key <名稱> --kind <file|directory> --path <路徑>",
                )
            })?;
            let key = key.ok_or_else(|| CliError::usage("請以 --key 指定同步目標名稱（例如 save）"))?;
            validate_target_key(&key)?;
            let kind = kind.ok_or_else(|| CliError::usage("請以 --kind 指定類型（file 或 directory）"))?;
            let path = path.ok_or_else(|| CliError::usage("請以 --path 指定本機存檔路徑"))?;
            Ok(TargetCommand::Add { game, key, kind, path })
        }
        "list" | "ls" => {
            if rest.len() != 1 || rest[0].starts_with('-') {
                return Err(CliError::usage("用法：savehub target list <遊戲>"));
            }
            Ok(TargetCommand::List {
                game: rest[0].clone(),
            })
        }
        "bind" => {
            let mut game = None;
            let mut target = None;
            let mut path = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag(&rest[i]);
                match flag {
                    "--path" => path = Some(take_val(rest, &mut i, "--path", inline)?.to_string()),
                    other if other.starts_with('-') => {
                        return Err(CliError::usage(format!(
                            "`savehub target bind` 不認識參數「{other}」"
                        )));
                    }
                    pos => {
                        if game.is_none() {
                            game = Some(pos.to_string());
                        } else if target.is_none() {
                            target = Some(pos.to_string());
                        } else if path.is_none() {
                            path = Some(pos.to_string());
                        } else {
                            return Err(CliError::usage(format!(
                                "`savehub target bind` 多餘的位置參數「{pos}」"
                            )));
                        }
                    }
                }
                i += 1;
            }
            let (Some(game), Some(target), Some(path)) = (game, target, path) else {
                return Err(CliError::usage(
                    "用法：savehub target bind <遊戲> <目標 key 或 ID> --path <本機路徑>",
                ));
            };
            Ok(TargetCommand::Bind { game, target, path })
        }
        "unbind" => {
            if rest.len() != 2 || rest.iter().any(|a| a.starts_with('-')) {
                return Err(CliError::usage(
                    "用法：savehub target unbind <遊戲> <目標 key 或 ID> [--yes]",
                ));
            }
            Ok(TargetCommand::Unbind {
                game: rest[0].clone(),
                target: rest[1].clone(),
            })
        }
        "rules" => {
            let mut game = None;
            let mut target = None;
            let mut include: Vec<String> = Vec::new();
            let mut exclude: Vec<String> = Vec::new();
            let mut has_include = false;
            let mut has_exclude = false;
            let mut clear_include = false;
            let mut clear_exclude = false;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag(&rest[i]);
                match flag {
                    "--include" => {
                        has_include = true;
                        include.push(take_val(rest, &mut i, "--include", inline)?.to_string());
                    }
                    "--exclude" => {
                        has_exclude = true;
                        exclude.push(take_val(rest, &mut i, "--exclude", inline)?.to_string());
                    }
                    "--clear-include" => {
                        has_include = true;
                        clear_include = true;
                    }
                    "--clear-exclude" => {
                        has_exclude = true;
                        clear_exclude = true;
                    }
                    other if other.starts_with('-') => {
                        return Err(CliError::usage(format!(
                            "`savehub target rules` 不認識參數「{other}」"
                        )));
                    }
                    pos => {
                        if game.is_none() {
                            game = Some(pos.to_string());
                        } else if target.is_none() {
                            target = Some(pos.to_string());
                        } else {
                            return Err(CliError::usage(format!(
                                "`savehub target rules` 多餘的位置參數「{pos}」"
                            )));
                        }
                    }
                }
                i += 1;
            }
            let (Some(game), Some(target)) = (game, target) else {
                return Err(CliError::usage(
                    "用法：savehub target rules <遊戲> <目標> [--include <glob>...] [--exclude <glob>...]",
                ));
            };
            if clear_include {
                include.clear();
            }
            if clear_exclude {
                exclude.clear();
            }
            Ok(TargetCommand::Rules {
                game,
                target,
                include: has_include.then_some(include),
                exclude: has_exclude.then_some(exclude),
            })
        }
        "remove" | "delete" | "rm" => {
            if rest.len() != 2 || rest.iter().any(|a| a.starts_with('-')) {
                return Err(CliError::usage(
                    "用法：savehub target remove <遊戲> <目標 key 或 ID> [--yes]",
                ));
            }
            Ok(TargetCommand::Remove {
                game: rest[0].clone(),
                target: rest[1].clone(),
            })
        }
        other => Err(CliError::usage(format!(
            "未知的 target 子命令「{other}」。可用：add、list、bind、unbind、rules、remove"
        ))),
    }
}

fn parse_play(args: &[String]) -> Result<PlayCommand, CliError> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["status"] => Ok(PlayCommand::Status),
        ["start", game] if !game.starts_with('-') => Ok(PlayCommand::Start {
            game: game.into(),
            take_over: false,
        }),
        ["start", game, "--take-over"] | ["start", "--take-over", game] if !game.starts_with('-') => {
            Ok(PlayCommand::Start {
                game: game.into(),
                take_over: true,
            })
        }
        ["end", game] if !game.starts_with('-') => Ok(PlayCommand::End { game: game.into() }),
        _ => Err(CliError::usage(
            "用法：savehub play status、savehub play start <遊戲> [--take-over]，或 savehub play end <遊戲>",
        )),
    }
}

fn parse_sync(args: &[String]) -> Result<Command, CliError> {
    let mut game = None;
    let mut all = false;
    let mut choose = None;
    let mut recover_remote = false;
    let mut confirm_empty_token = None;
    let mut interrupted = None;
    let mut start_token = None;
    let mut history_token = None;
    let mut resume_token = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--all" => all = true,
            "--choose" => {
                let raw = take_val(args, &mut i, "--choose", inline)?;
                choose = Some(match raw.to_ascii_lowercase().as_str() {
                    "local" => ChooseSide::Local,
                    "remote" => ChooseSide::Remote,
                    _ => return Err(CliError::usage("--choose 僅接受 local 或 remote")),
                });
            }
            "--recover-remote" => recover_remote = true,
            "--confirm-empty-token" => {
                let raw = take_val(args, &mut i, "--confirm-empty-token", inline)?.trim();
                if raw.is_empty() {
                    return Err(CliError::usage("--confirm-empty-token 不可為空"));
                }
                confirm_empty_token = Some(raw.to_string());
            }
            "--confirm-empty" => {
                return Err(CliError::usage(
                    "禁止使用無條件布林確認 `--confirm-empty`。\n\
                     請先執行 `savehub sync <遊戲>` 取得本次清空確認 token，再改用 `--confirm-empty-token <TOKEN>`，\n\
                     或改用 `--recover-remote` 從伺服器安全取回存檔。",
                ));
            }
            "--start-token" => {
                let raw = take_val(args, &mut i, "--start-token", inline)?.trim();
                if raw.is_empty() {
                    return Err(CliError::usage("--start-token 不可為空"));
                }
                start_token = Some(raw.to_string());
            }
            "--resume-token" => {
                let raw = take_val(args, &mut i, "--resume-token", inline)?.trim();
                if raw.is_empty() || resume_token.is_some() {
                    return Err(CliError::usage("--resume-token 不可為空或重複指定"));
                }
                resume_token = Some(raw.to_string());
            }
            "--history-token" => {
                let raw = take_val(args, &mut i, "--history-token", inline)?.trim();
                if raw.is_empty() {
                    return Err(CliError::usage("--history-token 不可為空"));
                }
                history_token = Some(raw.to_string());
            }
            "--interrupted" => {
                let raw = take_val(args, &mut i, "--interrupted", inline)?;
                interrupted = Some(parse_interrupted_action(raw)?);
            }
            "--keep-interrupted" => interrupted = Some(InterruptedAction::KeepCurrent),
            "--restore-interrupted" => interrupted = Some(InterruptedAction::RestoreSafe),
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("`savehub sync` 不認識參數「{other}」")));
            }
            pos => {
                if game.is_some() {
                    return Err(CliError::usage("`savehub sync` 一次只能指定一款遊戲，或改用 --all"));
                }
                game = Some(pos.to_string());
            }
        }
        i += 1;
    }
    if game.is_some() && all {
        return Err(CliError::usage("不可同時指定遊戲名稱與 --all"));
    }
    if confirm_empty_token.is_some() && game.is_none() {
        return Err(CliError::usage(
            "--confirm-empty-token 綁定單一遊戲與當時狀態，必須明確指定一款遊戲",
        ));
    }
    if start_token.is_some() && game.is_none() {
        return Err(CliError::usage(
            "--start-token 綁定單一遊戲與當時預覽，必須明確指定一款遊戲",
        ));
    }
    if start_token.is_some() && confirm_empty_token.is_some() {
        return Err(CliError::usage(
            "不可同時使用 --start-token 與 --confirm-empty-token；請先開始首次同步再依結果處理",
        ));
    }
    if start_token.is_some() && interrupted.is_some() {
        return Err(CliError::usage(
            "不可同時使用 --start-token 與 --interrupted；請先處理中斷復原後再開始首次同步",
        ));
    }
    if resume_token.is_some()
        && (game.is_none() || all || choose.is_some() || recover_remote || interrupted.is_some()
            || start_token.is_some() || confirm_empty_token.is_some() || history_token.is_some())
    {
        return Err(CliError::usage("--resume-token 只用於恢復單一遊戲的同步，不可搭配其他確認選項"));
    }
    if history_token.is_some()
        && (game.is_none()
            || choose.is_none()
            || start_token.is_some()
            || confirm_empty_token.is_some()
            || interrupted.is_some())
    {
        return Err(CliError::usage(
            "--history-token 綁定單一遊戲的 NAS 版本比對，必須指定一款遊戲與 --choose local|remote，不可搭配其他確認選項",
        ));
    }
    if interrupted.is_some() && game.is_none() {
        return Err(CliError::usage(
            "--interrupted 處理中斷復原時，必須明確指定一款遊戲",
        ));
    }
    Ok(Command::Sync {
        game,
        all,
        choose,
        recover_remote,
        confirm_empty_token,
        interrupted,
        start_token,
        history_token,
        resume_token,
    })
}

fn parse_upload(args: &[String]) -> Result<Command, CliError> {
    let mut game = None;
    let mut all = false;
    let mut from_held = false;
    let mut choose_local = false;
    let mut confirm_empty_token = None;
    let mut keep_interrupted = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--all" => all = true,
            "--from-held" => from_held = true,
            "--choose" => {
                let raw = take_val(args, &mut i, "--choose", inline)?;
                match raw.to_ascii_lowercase().as_str() {
                    "local" => choose_local = true,
                    _ => {
                        return Err(CliError::usage(
                            "`savehub upload` 的 --choose 僅接受 local（欲改用遠端請用 `savehub pull --choose remote`）",
                        ));
                    }
                }
            }
            "--choose-local" => choose_local = true,
            "--confirm-empty-token" => {
                let raw = take_val(args, &mut i, "--confirm-empty-token", inline)?.trim();
                if raw.is_empty() {
                    return Err(CliError::usage("--confirm-empty-token 不可為空"));
                }
                confirm_empty_token = Some(raw.to_string());
            }
            "--confirm-empty" => {
                return Err(CliError::usage(
                    "禁止使用無條件布林確認 `--confirm-empty`。\n\
                     請先執行 `savehub upload <遊戲>` 取得本次清空確認 token，再改用 `--confirm-empty-token <TOKEN>`，\n\
                     或改用 `savehub pull <遊戲> --use-remote` 從伺服器取回存檔。",
                ));
            }
            "--keep-interrupted" => keep_interrupted = true,
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("`savehub upload` 不認識參數「{other}」")));
            }
            pos => {
                if game.is_some() {
                    return Err(CliError::usage("`savehub upload` 一次只能指定一款遊戲，或改用 --all"));
                }
                game = Some(pos.to_string());
            }
        }
        i += 1;
    }
    if game.is_some() && all {
        return Err(CliError::usage("不可同時指定遊戲名稱與 --all"));
    }
    if confirm_empty_token.is_some() && game.is_none() {
        return Err(CliError::usage(
            "--confirm-empty-token 綁定單一遊戲與當時狀態，必須明確指定一款遊戲",
        ));
    }
    if keep_interrupted && game.is_none() {
        return Err(CliError::usage("--keep-interrupted 必須明確指定一款遊戲"));
    }
    Ok(Command::Upload {
        game,
        all,
        from_held,
        choose_local,
        confirm_empty_token,
        keep_interrupted,
    })
}

fn parse_pull(args: &[String]) -> Result<Command, CliError> {
    let mut game = None;
    let mut all = false;
    let mut use_remote = false;
    let mut choose_remote = false;
    let mut restore_interrupted = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--all" => all = true,
            "--use-remote" => use_remote = true,
            "--choose" => {
                let raw = take_val(args, &mut i, "--choose", inline)?;
                match raw.to_ascii_lowercase().as_str() {
                    "remote" => choose_remote = true,
                    _ => {
                        return Err(CliError::usage(
                            "`savehub pull` 的 --choose 僅接受 remote（欲改用本機請用 `savehub upload --choose local`）",
                        ));
                    }
                }
            }
            "--choose-remote" => choose_remote = true,
            "--restore-interrupted" => restore_interrupted = true,
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("`savehub pull` 不認識參數「{other}」")));
            }
            pos => {
                if game.is_some() {
                    return Err(CliError::usage("`savehub pull` 一次只能指定一款遊戲，或改用 --all"));
                }
                game = Some(pos.to_string());
            }
        }
        i += 1;
    }
    if game.is_some() && all {
        return Err(CliError::usage("不可同時指定遊戲名稱與 --all"));
    }
    if restore_interrupted && game.is_none() {
        return Err(CliError::usage("--restore-interrupted 必須明確指定一款遊戲"));
    }
    Ok(Command::Pull {
        game,
        all,
        use_remote,
        choose_remote,
        restore_interrupted,
    })
}

fn parse_interrupted_action(raw: &str) -> Result<InterruptedAction, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "keep" | "keep-current" | "current" => Ok(InterruptedAction::KeepCurrent),
        "restore" | "restore-backup" | "safe" => Ok(InterruptedAction::RestoreSafe),
        other => Err(CliError::usage(format!(
            "不支援的 --interrupted 選項「{other}」，請指定 keep 或 restore"
        ))),
    }
}

fn parse_history(args: &[String]) -> Result<Command, CliError> {
    let mut game = None;
    let mut page = 1u32;
    let mut all_pages = false;
    let mut status = "completed".to_string();
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--page" => {
                let raw = take_val(args, &mut i, "--page", inline)?;
                page = raw
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or_else(|| CliError::usage("--page 必須為大於等於 1 的整數"))?;
            }
            "--all" => all_pages = true,
            "--status" => {
                let raw = take_val(args, &mut i, "--status", inline)?;
                status = parse_history_status(raw)?;
            }
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("`savehub history` 不認識參數「{other}」")));
            }
            pos => {
                if game.is_some() {
                    return Err(CliError::usage("`savehub history` 只能指定一款遊戲"));
                }
                game = Some(pos.to_string());
            }
        }
        i += 1;
    }
    let game = game.ok_or_else(|| {
        CliError::usage("用法：savehub history <遊戲> [--status completed|conflicted|trashed] [--page <頁碼>] [--all]")
    })?;
    Ok(Command::History {
        game,
        page,
        all_pages,
        status,
    })
}

fn parse_history_status(raw: &str) -> Result<String, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "completed" | "conflicted" | "trashed" => Ok(raw.trim().to_ascii_lowercase()),
        _ => Err(CliError::usage("--status 僅接受 completed、conflicted 或 trashed")),
    }
}

fn parse_backup(args: &[String]) -> Result<BackupCommand, CliError> {
    let Some((first, rest)) = args.split_first() else {
        return Err(CliError::usage("請指定 backup 子命令：list、pin"));
    };
    match first.as_str() {
        "list" | "ls" => {
            if rest.len() != 1 || rest[0].starts_with('-') {
                return Err(CliError::usage("用法：savehub backup list <遊戲>"));
            }
            Ok(BackupCommand::List {
                game: rest[0].clone(),
            })
        }
        "pin" => {
            let mut backup_id = None;
            let mut pinned = true;
            for arg in rest {
                match arg.as_str() {
                    "--unpin" => pinned = false,
                    other if other.starts_with('-') => {
                        return Err(CliError::usage(format!(
                            "`savehub backup pin` 不認識參數「{other}」"
                        )));
                    }
                    pos => {
                        if backup_id.is_some() {
                            return Err(CliError::usage("`savehub backup pin` 只能指定一個備份 ID"));
                        }
                        backup_id = Some(pos.to_string());
                    }
                }
            }
            let backup_id =
                backup_id.ok_or_else(|| CliError::usage("用法：savehub backup pin <備份 ID> [--unpin]"))?;
            Ok(BackupCommand::Pin { backup_id, pinned })
        }
        other => Err(CliError::usage(format!(
            "未知的 backup 子命令「{other}」。可用：list、pin"
        ))),
    }
}

fn parse_restore(args: &[String]) -> Result<Command, CliError> {
    let mut game = None;
    let mut snapshot = None;
    let mut backup = None;
    let mut target = None;
    let mut path = None;
    let mut dry_run = false;
    let mut publish = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--snapshot" => snapshot = Some(take_val(args, &mut i, "--snapshot", inline)?.to_string()),
            "--backup" => backup = Some(take_val(args, &mut i, "--backup", inline)?.to_string()),
            "--path" => path = Some(take_val(args, &mut i, "--path", inline)?.to_string()),
            "--target" => target = Some(take_val(args, &mut i, "--target", inline)?.to_string()),
            "--dry-run" | "--preview" => dry_run = true,
            "--publish" => publish = true,
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("`savehub restore` 不認識參數「{other}」")));
            }
            pos => {
                if game.is_none() {
                    game = Some(pos.to_string());
                } else if snapshot.is_none() && backup.is_none() {
                    snapshot = Some(pos.to_string());
                } else {
                    return Err(CliError::usage(format!(
                        "`savehub restore` 多餘的位置參數「{pos}」"
                    )));
                }
            }
        }
        i += 1;
    }
    let game = game.ok_or_else(|| {
        CliError::usage(
            "用法：savehub restore <遊戲> (--snapshot <ID> | --backup <ID> | <Snapshot ID>) [--path <檔案> [--target <key>]] [--dry-run] [--publish] [--yes]",
        )
    })?;
    if target.is_some() && path.is_none() {
        return Err(CliError::usage("--target 只能搭配 --path 使用"));
    }
    if path.is_some() && backup.is_some() {
        return Err(CliError::usage("--path 只支援伺服器 snapshot，不支援本機備份"));
    }
    if path.is_some() && publish {
        return Err(CliError::usage(
            "單檔還原不可搭配 --publish（會發布整個舊版本）；請先還原到本機，再以 `savehub upload <遊戲> --from-held` 上傳",
        ));
    }
    let source = match (snapshot, backup) {
        (Some(snapshot), None) if path.is_some() => RestoreSource::File {
            snapshot,
            target,
            path: path.unwrap_or_default(),
        },
        (Some(id), None) => RestoreSource::Snapshot(id),
        (None, Some(id)) => {
            if publish {
                return Err(CliError::usage(
                    "本機備份無法直接搭配 --publish；請先還原到本機，再以 `savehub upload <遊戲> --from-held` 上傳",
                ));
            }
            RestoreSource::Backup(id)
        }
        (Some(_), Some(_)) => return Err(CliError::usage("--snapshot 與 --backup 只能二選一")),
        (None, None) => {
            return Err(CliError::usage(
                "請指定要還原的 --snapshot <ID> 或 --backup <ID>",
            ));
        }
    };
    Ok(Command::Restore {
        game,
        source,
        dry_run,
        publish,
    })
}

fn parse_publish(args: &[String]) -> Result<Command, CliError> {
    let mut game = None;
    let mut snapshot_id = None;
    let mut expected_latest = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--expected-latest" => {
                expected_latest = Some(take_val(args, &mut i, "--expected-latest", inline)?.to_string());
            }
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("`savehub publish` 不認識參數「{other}」")));
            }
            pos => {
                if game.is_none() {
                    game = Some(pos.to_string());
                } else if snapshot_id.is_none() {
                    snapshot_id = Some(pos.to_string());
                } else {
                    return Err(CliError::usage(format!(
                        "`savehub publish` 多餘的位置參數「{pos}」"
                    )));
                }
            }
        }
        i += 1;
    }
    let (Some(game), Some(snapshot_id)) = (game, snapshot_id) else {
        return Err(CliError::usage(
            "用法：savehub publish <遊戲> <Snapshot ID> [--expected-latest <ID>] [--yes]",
        ));
    };
    Ok(Command::Publish {
        game,
        snapshot_id,
        expected_latest,
    })
}

fn parse_pin(args: &[String]) -> Result<Command, CliError> {
    let mut snapshot_id = None;
    let mut pinned = true;
    for arg in args {
        match arg.as_str() {
            "--unpin" => pinned = false,
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("`savehub pin` 不認識參數「{other}」")));
            }
            pos => {
                if snapshot_id.is_some() {
                    return Err(CliError::usage("`savehub pin` 只能指定一個 Snapshot ID"));
                }
                snapshot_id = Some(pos.to_string());
            }
        }
    }
    let snapshot_id =
        snapshot_id.ok_or_else(|| CliError::usage("用法：savehub pin <Snapshot ID> [--unpin]"))?;
    Ok(Command::Pin { snapshot_id, pinned })
}

fn parse_note(args: &[String]) -> Result<Command, CliError> {
    const USAGE: &str = "用法：savehub note <Snapshot ID> (<備註文字> | --text <備註文字> | --clear)";
    let mut snapshot_id = None;
    let mut text = None;
    let mut clear = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        let value = match flag {
            "--clear" => {
                clear = true;
                None
            }
            "--text" => Some(take_val(args, &mut i, "--text", inline)?),
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("`savehub note` 不認識參數「{other}」")));
            }
            pos if snapshot_id.is_none() => {
                snapshot_id = Some(pos.to_string());
                None
            }
            pos => Some(pos),
        };
        if let Some(value) = value
            && text.replace(value.trim().to_string()).is_some()
        {
            return Err(CliError::usage("備註只能指定一次；含空白時請加上引號"));
        }
        i += 1;
    }
    let snapshot_id = snapshot_id.ok_or_else(|| CliError::usage(USAGE))?;
    let note = match (text, clear) {
        (Some(text), false) if text.is_empty() => {
            return Err(CliError::usage("備註不可為空；要清除備註請使用 --clear"));
        }
        (Some(text), false) => text,
        (None, true) => String::new(),
        _ => return Err(CliError::usage(USAGE)),
    };
    // 與 server 相同，以 Unicode 碼點計算
    if note.chars().count() > 500 {
        return Err(CliError::usage("備註不可超過 500 個字元"));
    }
    Ok(Command::Note { snapshot_id, note })
}

fn parse_export(args: &[String]) -> Result<Command, CliError> {
    let mut game = None;
    let mut snapshot_id = None;
    let mut output = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--output" | "-o" => output = Some(take_val(args, &mut i, "--output", inline)?.to_string()),
            "--snapshot" => snapshot_id = Some(take_val(args, &mut i, "--snapshot", inline)?.to_string()),
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("`savehub export` 不認識參數「{other}」")));
            }
            pos if game.is_none() => game = Some(pos.to_string()),
            pos if snapshot_id.is_none() => snapshot_id = Some(pos.to_string()),
            pos => {
                return Err(CliError::usage(format!("`savehub export` 多餘的位置參數「{pos}」")));
            }
        }
        i += 1;
    }
    let (Some(game), Some(output)) = (game, output) else {
        return Err(CliError::usage(
            "用法：savehub export <遊戲> [--snapshot <ID>] --output <檔案.zip>",
        ));
    };
    Ok(Command::Export {
        game,
        snapshot_id,
        output,
    })
}

fn parse_conflict(args: &[String]) -> Result<ConflictCommand, CliError> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(ConflictCommand::List { game: None });
    };
    match first.as_str() {
        "list" | "ls" => {
            if rest.is_empty() {
                Ok(ConflictCommand::List { game: None })
            } else if rest.len() == 1 && !rest[0].starts_with('-') {
                Ok(ConflictCommand::List {
                    game: Some(rest[0].clone()),
                })
            } else {
                Err(CliError::usage("用法：savehub conflict list [<遊戲>]"))
            }
        }
        "show" | "inspect" => {
            if rest.is_empty() || rest.len() > 2 || rest.iter().any(|a| a.starts_with('-')) {
                return Err(CliError::usage("用法：savehub conflict show <遊戲> [<衝突 ID>]"));
            }
            Ok(ConflictCommand::Show {
                game: rest[0].clone(),
                conflict_id: rest.get(1).cloned(),
            })
        }
        "resolve" => {
            let mut game = None;
            let mut conflict_id = None;
            let mut choice = None;
            let mut expected_latest = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag(&rest[i]);
                match flag {
                    "--keep-local" => {
                        if choice.is_some() {
                            return Err(CliError::usage("--keep-local 與 --keep-remote 不可同時指定"));
                        }
                        choice = Some(ConflictChoice::KeepLocal);
                    }
                    "--keep-remote" => {
                        if choice.is_some() {
                            return Err(CliError::usage("--keep-local 與 --keep-remote 不可同時指定"));
                        }
                        choice = Some(ConflictChoice::KeepRemote);
                    }
                    "--expected-latest" => {
                        expected_latest = Some(take_val(rest, &mut i, "--expected-latest", inline)?.to_string());
                    }
                    other if other.starts_with('-') => {
                        return Err(CliError::usage(format!(
                            "`savehub conflict resolve` 不認識參數「{other}」"
                        )));
                    }
                    pos => {
                        if game.is_none() {
                            game = Some(pos.to_string());
                        } else if conflict_id.is_none() {
                            conflict_id = Some(pos.to_string());
                        } else {
                            return Err(CliError::usage(format!(
                                "`savehub conflict resolve` 多餘的位置參數「{pos}」"
                            )));
                        }
                    }
                }
                i += 1;
            }
            let game = game.ok_or_else(|| {
                CliError::usage(
                    "用法：savehub conflict resolve <遊戲> [<衝突 ID>] [--keep-local | --keep-remote] [--expected-latest <ID>] [--yes]",
                )
            })?;
            Ok(ConflictCommand::Resolve {
                game,
                conflict_id,
                choice,
                expected_latest,
            })
        }
        other => Err(CliError::usage(format!(
            "未知的 conflict 子命令「{other}」。可用：list、show、resolve"
        ))),
    }
}

fn parse_catalog(args: &[String]) -> Result<CatalogCommand, CliError> {
    let Some((first, rest)) = args.split_first() else {
        return Err(CliError::usage(
            "請指定 catalog 子命令：status、search、detect、suggest、apply、submit、submissions、submission",
        ));
    };
    match first.as_str() {
        "status" => parse_catalog_status(rest),
        "search" => parse_catalog_search(rest),
        "detect" => parse_catalog_detect(rest),
        "suggest" | "preview" => parse_catalog_suggest(rest),
        "apply" => parse_catalog_apply(rest),
        "submit" => parse_catalog_submit(rest),
        "submissions" | "mine" => parse_catalog_submissions(rest),
        "submission" => parse_catalog_submission(rest),
        other => Err(CliError::usage(format!(
            "未知的 catalog 子命令「{other}」。可用：status、search、detect、suggest、apply、submit、submissions、submission"
        ))),
    }
}

fn parse_catalog_status(args: &[String]) -> Result<CatalogCommand, CliError> {
    let mut offline = false;
    let mut refresh = false;
    for arg in args {
        match arg.as_str() {
            "--offline" => offline = true,
            "--refresh" => refresh = true,
            other => {
                return Err(CliError::usage(format!(
                    "`savehub catalog status` 不認識參數「{other}」"
                )));
            }
        }
    }
    if offline && refresh {
        return Err(CliError::usage("不可同時使用 --offline 與 --refresh"));
    }
    Ok(CatalogCommand::Status { offline, refresh })
}

fn parse_catalog_search(args: &[String]) -> Result<CatalogCommand, CliError> {
    let mut query = String::new();
    let mut platform = None;
    let mut offline = false;
    let mut page = 1u32;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--platform" => {
                let raw = take_val(args, &mut i, "--platform", inline)?;
                platform = Some(parse_catalog_platform(raw)?);
            }
            "--offline" => offline = true,
            "--page" => {
                let raw = take_val(args, &mut i, "--page", inline)?;
                page = parse_page_u32(raw, "--page")?;
            }
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!(
                    "`savehub catalog search` 不認識參數「{other}」"
                )));
            }
            pos => {
                if !query.is_empty() {
                    query.push(' ');
                }
                query.push_str(pos);
            }
        }
        i += 1;
    }
    Ok(CatalogCommand::Search {
        query,
        platform,
        offline,
        page,
    })
}

fn parse_catalog_detect(args: &[String]) -> Result<CatalogCommand, CliError> {
    let mut game_roots = Vec::new();
    let mut library_roots = Vec::new();
    let mut steam_roots = Vec::new();
    let mut include_proton = true;
    let mut offline = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--game-root" => {
                let raw = take_val(args, &mut i, "--game-root", inline)?;
                game_roots.push(require_non_blank_path(raw, "--game-root")?);
            }
            "--library-root" => {
                let raw = take_val(args, &mut i, "--library-root", inline)?;
                library_roots.push(require_non_blank_path(raw, "--library-root")?);
            }
            "--steam-root" => {
                let raw = take_val(args, &mut i, "--steam-root", inline)?;
                steam_roots.push(require_non_blank_path(raw, "--steam-root")?);
            }
            "--no-proton" => include_proton = false,
            "--offline" => offline = true,
            other => {
                return Err(CliError::usage(format!(
                    "`savehub catalog detect` 不認識參數「{other}」"
                )));
            }
        }
        i += 1;
    }
    Ok(CatalogCommand::Detect {
        game_roots,
        library_roots,
        steam_roots,
        include_proton,
        offline,
    })
}

fn parse_catalog_suggest(args: &[String]) -> Result<CatalogCommand, CliError> {
    let mut catalog_id = None;
    let mut profile = None;
    let mut anchor = None;
    let mut offline = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--profile" => {
                let raw = take_val(args, &mut i, "--profile", inline)?;
                profile = Some(require_non_empty_trimmed(raw, "--profile")?);
            }
            "--anchor" => {
                let raw = take_val(args, &mut i, "--anchor", inline)?;
                anchor = Some(require_non_blank_path(raw, "--anchor")?);
            }
            "--offline" => offline = true,
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!(
                    "`savehub catalog suggest` 不認識參數「{other}」"
                )));
            }
            pos => {
                if catalog_id.is_some() {
                    return Err(CliError::usage("`savehub catalog suggest` 一次只能指定一個清單 ID"));
                }
                catalog_id = Some(require_non_empty_trimmed(pos, "清單 ID")?);
            }
        }
        i += 1;
    }
    let catalog_id = catalog_id.ok_or_else(|| {
        CliError::usage("用法：savehub catalog suggest <清單 ID> --anchor <路徑> [--profile <ID>]")
    })?;
    let anchor = anchor.ok_or_else(|| CliError::usage("`savehub catalog suggest` 必須指定 --anchor <路徑>"))?;
    Ok(CatalogCommand::Suggest {
        catalog_id,
        profile,
        anchor,
        offline,
    })
}

fn parse_catalog_apply(args: &[String]) -> Result<CatalogCommand, CliError> {
    let mut catalog_id = None;
    let mut profile = None;
    let mut anchor = None;
    let mut name = None;
    let mut game = None;
    let mut select = Vec::new();
    let mut deselect = Vec::new();
    let mut plan_token = None;
    let mut confirm = false;
    let mut apply = false;
    let mut offline = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--profile" => {
                let raw = take_val(args, &mut i, "--profile", inline)?;
                profile = Some(require_non_empty_trimmed(raw, "--profile")?);
            }
            "--anchor" => {
                let raw = take_val(args, &mut i, "--anchor", inline)?;
                anchor = Some(require_non_blank_path(raw, "--anchor")?);
            }
            "--name" => {
                let raw = take_val(args, &mut i, "--name", inline)?;
                name = Some(require_non_empty_trimmed(raw, "--name")?);
            }
            "--game" => {
                let raw = take_val(args, &mut i, "--game", inline)?;
                game = Some(require_non_empty_trimmed(raw, "--game")?);
            }
            "--select" => {
                let raw = take_val(args, &mut i, "--select", inline)?;
                select.push(require_non_empty_trimmed(raw, "--select")?);
            }
            "--deselect" => {
                let raw = take_val(args, &mut i, "--deselect", inline)?;
                deselect.push(require_non_empty_trimmed(raw, "--deselect")?);
            }
            "--plan-token" => {
                let raw = take_val(args, &mut i, "--plan-token", inline)?;
                plan_token = Some(require_non_empty_trimmed(raw, "--plan-token")?);
            }
            "--confirm" => confirm = true,
            "--apply" => apply = true,
            "--offline" => offline = true,
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!(
                    "`savehub catalog apply` 不認識參數「{other}」"
                )));
            }
            pos => {
                if catalog_id.is_some() {
                    return Err(CliError::usage("`savehub catalog apply` 一次只能指定一個清單 ID"));
                }
                catalog_id = Some(require_non_empty_trimmed(pos, "清單 ID")?);
            }
        }
        i += 1;
    }
    if apply && !confirm {
        return Err(CliError::usage(
            "`--apply` 必須同時加上 `--confirm`。套用只建立設定，不會開始首次同步。",
        ));
    }
    if plan_token.is_some() && !apply {
        return Err(CliError::usage("`--plan-token` 只能搭配 `--confirm --apply` 使用"));
    }
    if game.is_some() && name.is_some() {
        return Err(CliError::usage("不可同時指定 `--game` 與 `--name`；加入既有遊戲不會修改遊戲名稱"));
    }
    if let Some(dup) = select.iter().find(|key| deselect.iter().any(|d| d == *key)) {
        return Err(CliError::usage(format!(
            "目標「{dup}」不可同時指定 `--select` 與 `--deselect`"
        )));
    }
    let catalog_id = catalog_id.ok_or_else(|| {
        CliError::usage(
            "用法：savehub catalog apply <清單 ID> --anchor <路徑> [--profile <ID>] [--confirm] [--apply] [--plan-token <TOKEN>]",
        )
    })?;
    let anchor = anchor.ok_or_else(|| CliError::usage("`savehub catalog apply` 必須指定 --anchor <路徑>"))?;
    Ok(CatalogCommand::Apply {
        catalog_id,
        profile,
        anchor,
        name,
        game,
        select,
        deselect,
        plan_token,
        confirm,
        apply,
        offline,
    })
}

fn parse_catalog_submit(args: &[String]) -> Result<CatalogCommand, CliError> {
    let mut file = None;
    let mut confirm = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--file" => {
                let raw = take_val(args, &mut i, "--file", inline)?;
                file = Some(require_non_blank_path(raw, "--file")?);
            }
            "--confirm" => confirm = true,
            other => {
                return Err(CliError::usage(format!(
                    "`savehub catalog submit` 不認識參數「{other}」"
                )));
            }
        }
        i += 1;
    }
    let file = file.ok_or_else(|| CliError::usage("用法：savehub catalog submit --file <CatalogGame JSON> [--confirm]"))?;
    Ok(CatalogCommand::Submit { file, confirm })
}

fn parse_catalog_submissions(args: &[String]) -> Result<CatalogCommand, CliError> {
    let mut status = None;
    let mut page = 1u32;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--status" => {
                let raw = take_val(args, &mut i, "--status", inline)?;
                status = Some(parse_submission_status(raw)?);
            }
            "--page" => {
                let raw = take_val(args, &mut i, "--page", inline)?;
                page = parse_page_u32(raw, "--page")?;
            }
            other => {
                return Err(CliError::usage(format!(
                    "`savehub catalog submissions` 不認識參數「{other}」"
                )));
            }
        }
        i += 1;
    }
    Ok(CatalogCommand::Submissions { status, page })
}

fn parse_catalog_submission(args: &[String]) -> Result<CatalogCommand, CliError> {
    if args.len() != 1 || args[0].starts_with('-') {
        return Err(CliError::usage("用法：savehub catalog submission <投稿 ID>"));
    }
    Ok(CatalogCommand::Submission {
        submission_id: require_non_empty_trimmed(&args[0], "投稿 ID")?,
    })
}

fn parse_catalog_platform(raw: &str) -> Result<String, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "linux" | "windows" | "all" => Ok(raw.trim().to_ascii_lowercase()),
        _ => Err(CliError::usage("--platform 僅接受 linux、windows 或 all")),
    }
}

fn parse_submission_status(raw: &str) -> Result<String, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pending" | "approved" | "rejected" => Ok(raw.trim().to_ascii_lowercase()),
        _ => Err(CliError::usage("--status 僅接受 pending、approved 或 rejected")),
    }
}

fn parse_page_u32(raw: &str, flag: &str) -> Result<u32, CliError> {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|&n| n >= 1)
        .ok_or_else(|| CliError::usage(format!("{flag} 必須為大於等於 1 的整數")))
}

fn require_non_empty_trimmed(raw: &str, label: &str) -> Result<String, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage(format!("{label} 不可為空")));
    }
    Ok(trimmed.to_string())
}

fn require_non_blank_path(raw: &str, label: &str) -> Result<String, CliError> {
    if raw.trim().is_empty() {
        return Err(CliError::usage(format!("{label} 不可為空")));
    }
    Ok(raw.to_string())
}

fn parse_watch(args: &[String]) -> Result<Command, CliError> {
    let mut games = Vec::new();
    let mut interval_secs = 5u64;
    let mut debounce_secs = 10u64;
    let mut poll_secs = 60u64;
    let mut once = false;
    let mut include_disabled = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--interval" => {
                let raw = take_val(args, &mut i, "--interval", inline)?;
                interval_secs = parse_positive_u64(raw, "--interval", 1)?;
            }
            "--debounce" => {
                let raw = take_val(args, &mut i, "--debounce", inline)?;
                debounce_secs = parse_positive_u64(raw, "--debounce", 0)?;
            }
            "--poll" => {
                let raw = take_val(args, &mut i, "--poll", inline)?;
                poll_secs = parse_positive_u64(raw, "--poll", 5)?;
            }
            "--once" => once = true,
            "--include-disabled" => include_disabled = true,
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("`savehub watch` 不認識參數「{other}」")));
            }
            pos => games.push(pos.to_string()),
        }
        i += 1;
    }
    Ok(Command::Watch {
        games,
        interval_secs,
        debounce_secs,
        poll_secs,
        once,
        include_disabled,
    })
}

fn parse_diagnostics(args: &[String]) -> Result<Command, CliError> {
    let mut output = None;
    let mut confirm = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--output" | "-o" => {
                let raw = take_val(args, &mut i, "--output", inline)?;
                if raw.trim().is_empty() {
                    return Err(CliError::usage("--output 不可為空"));
                }
                if output.is_some() {
                    return Err(CliError::usage("`savehub diagnostics` 只能指定一個 --output"));
                }
                output = Some(raw.to_string());
            }
            "--confirm" => {
                if inline.is_some() {
                    return Err(CliError::usage("`--confirm` 不接受值；確認寫檔請只加 `--confirm`"));
                }
                confirm = true;
            }
            other => {
                return Err(CliError::usage(format!(
                    "`savehub diagnostics` 不認識參數「{other}」。請執行 `savehub diagnostics --help`。"
                )));
            }
        }
        i += 1;
    }
    if confirm && output.is_none() {
        return Err(CliError::usage(
            "`--confirm` 必須搭配 `--output <檔案>`。未指定輸出時只預覽、不寫檔。",
        ));
    }
    Ok(Command::Diagnostics { output, confirm })
}

fn parse_update(args: &[String]) -> Result<Command, CliError> {
    let mut check = false;
    for arg in args {
        match arg.as_str() {
            "--check" => {
                if check {
                    return Err(CliError::usage("`savehub update` 只能指定一次 --check"));
                }
                check = true;
            }
            other => {
                return Err(CliError::usage(format!(
                    "`savehub update` 不認識參數「{other}」。請執行 `savehub update --help`。"
                )));
            }
        }
    }
    Ok(Command::Update { check })
}

fn parse_daemon(args: &[String]) -> Result<DaemonCommand, CliError> {
    match args.split_first().map(|(sub, rest)| (sub.as_str(), rest)) {
        None | Some(("status", [])) => Ok(DaemonCommand::Status),
        Some(("stop", [])) => Ok(DaemonCommand::Stop),
        Some(("sync", games)) if !games.iter().any(|g| g.starts_with('-')) => Ok(DaemonCommand::Sync {
            games: games.to_vec(),
        }),
        _ => Err(CliError::usage(
            "`savehub daemon` 只接受 status、sync [<遊戲>...] 或 stop；啟動請用 `systemctl --user start savehubd`",
        )),
    }
}

fn parse_kind(raw: &str) -> Result<Kind, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "file" | "f" => Ok(Kind::File),
        "directory" | "dir" | "d" => Ok(Kind::Directory),
        other => Err(CliError::usage(format!(
            "不支援的目標類型「{other}」，請指定 file 或 directory"
        ))),
    }
}

fn parse_bool(raw: &str, flag: &str) -> Result<bool, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(CliError::usage(format!("{flag} 必須為 true 或 false"))),
    }
}

fn parse_positive_u64(raw: &str, flag: &str, min: u64) -> Result<u64, CliError> {
    let val = raw
        .parse::<u64>()
        .map_err(|_| CliError::usage(format!("{flag} 必須為非負整數（秒）")))?;
    if val < min {
        return Err(CliError::usage(format!("{flag} 不可小於 {min} 秒")));
    }
    Ok(val)
}

/// 依 OpenAPI `SyncTargetKey` 規則驗證：`^[a-z0-9][a-z0-9_-]{0,63}$`。
pub fn validate_target_key(key: &str) -> Result<(), CliError> {
    let mut chars = key.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !first_ok || !rest_ok || key.len() > 64 {
        return Err(CliError::usage(format!(
            "目標 key「{key}」格式錯誤：必須為 1-64 字元，以小寫英文或數字開頭，僅允許小寫英文、數字、- 與 _"
        )));
    }
    Ok(())
}

/// 輸出主說明或各子命令的詳細說明。
pub fn help_text(topic: Option<&str>) -> &'static str {
    match topic.map(str::trim) {
        None | Some("") => MAIN_HELP,
        Some("login") => HELP_LOGIN,
        Some("logout") => HELP_LOGOUT,
        Some("status") | Some("whoami") => HELP_STATUS,
        Some("password") => HELP_PASSWORD,
        Some("device") | Some("device list") | Some("device revoke") => HELP_DEVICE,
        Some("storage") => HELP_STORAGE,
        Some("options") => HELP_OPTIONS,
        Some("game")
        | Some("game add")
        | Some("game list")
        | Some("game rename")
        | Some("game archive")
        | Some("game unarchive")
        | Some("game fix")
        | Some("game unfix")
        | Some("game delete")
        | Some("game restore")
        | Some("game options")
        | Some("game retention") => HELP_GAME,
        Some("target")
        | Some("target add")
        | Some("target list")
        | Some("target bind")
        | Some("target unbind")
        | Some("target rules")
        | Some("target remove") => HELP_TARGET,
        Some("play") => HELP_PLAY,
        Some("sync") => HELP_SYNC,
        Some("upload") => HELP_UPLOAD,
        Some("pull") => HELP_PULL,
        Some("history") => HELP_HISTORY,
        Some("backup") | Some("backup list") | Some("backup pin") => HELP_BACKUP,
        Some("restore") => HELP_RESTORE,
        Some("publish") => HELP_PUBLISH,
        Some("pin") => HELP_PIN,
        Some("note") => HELP_NOTE,
        Some("export") => HELP_EXPORT,
        Some("conflict")
        | Some("conflict list")
        | Some("conflict show")
        | Some("conflict resolve") => HELP_CONFLICT,
        Some("watch") => HELP_WATCH,
        Some("daemon") => HELP_DAEMON,
        Some("savehubd") => HELP_SAVEHUBD,
        Some("catalog")
        | Some("catalog status")
        | Some("catalog search")
        | Some("catalog detect")
        | Some("catalog suggest")
        | Some("catalog preview")
        | Some("catalog apply")
        | Some("catalog submit")
        | Some("catalog submissions")
        | Some("catalog submission")
        | Some("catalog mine") => HELP_CATALOG,
        Some("diagnostics") | Some("diag") => HELP_DIAGNOSTICS,
        Some("update") => HELP_UPDATE,
        _ => MAIN_HELP,
    }
}

const MAIN_HELP: &str = "\
SaveHub Linux CLI — 個人自架遊戲存檔同步管理工具

用法：
  savehub [全域選項] <命令> [參數...]

全域選項：
  --data-dir <目錄>     指定本機狀態目錄（預設 $SAVEHUB_DATA_DIR、$XDG_DATA_HOME/savehub 或 ~/.local/share/savehub）
  --json                以 JSON 格式輸出結果
  -y, --yes             確認一般提示（不自動跳過衝突、版本選擇、清空保護或關閉遊戲的確認）
  --game-closed         確認這款遊戲已完全關閉，可以替換這台電腦的存檔（須指定單款遊戲）
  -h, --help            顯示說明
  -V, --version         顯示版本

帳號與裝置：
  login                 登入自架 SaveHub 伺服器（HTTPS；密碼僅支援互動輸入或 --password-stdin）
  logout                登出目前裝置並清除本機 refresh token
  status [<遊戲>]       檢視登入狀態、資料目錄與遊戲同步概況（別名：whoami）
  password              修改帳號密碼（其他裝置會立即登出）
  device list|revoke    列出或撤銷已登入裝置
  storage               檢視伺服器儲存空間狀態
  options               檢視或設定這台裝置的背景同步限速

遊戲與同步目標：
  game add|list|rename|archive|unarchive|fix|unfix|delete|restore|options|retention
                        管理遊戲、固定本機版本、本機備份與自動同步選項、伺服器保留策略
  target add|list|bind|unbind|rules|remove
                        管理遊戲的檔案與目錄同步目標、本機綁定與過濾規則
  catalog status|search|detect|suggest|apply|submit|submissions|submission
                        搜尋自架遊戲清單、預覽 Linux/Proton 路徑、確認套用與投稿

同步、歷史與還原：
  upload [<遊戲>]       執行三方同步上傳本機變更（--from-held 可上傳還原後的存檔）
  pull [<遊戲>]         執行三方同步拉取遠端更新（--use-remote 可改回伺服器最新版）
  play status          列出本機遊玩中的遊戲與完整 ID
  play start|end <遊戲> 開始或結束遊玩保護（期間只備份本機，不上傳也不替換存檔）
  sync [<遊戲>]         雙向三方同步，並處理待套用的新版、版本選擇或衝突
  history <遊戲>        檢視伺服器 snapshot 版本歷史
  backup list|pin       管理本機還原前自動備份
  restore <遊戲> ...    還原歷史版本或本機備份（預設僅影響本機，還原前自動備份）
  publish <遊戲> <ID>   將歷史 snapshot 發布為新的伺服器最新版
  pin <Snapshot ID>     釘選或取消釘選伺服器 snapshot
  note <Snapshot ID> .. 設定或清除伺服器 snapshot 的備註
  export <遊戲> ...     將整款遊戲的指定版本匯出成驗證過的 ZIP（不覆寫既有檔案）
  conflict list|show|resolve
                        檢視並解決跨裝置衝突（顯示雙方時間與裝置，高亮伺服器最新版）
  watch [<遊戲>...]     前景監看本機變更並定時輪詢伺服器自動同步
  daemon status|sync|stop
                        查詢或控制常駐同步 savehubd（執行期間其他命令須先停止它）
  diagnostics           預覽並在確認後匯出去識別診斷檔（不含路徑、帳號、網址或金鑰）
  update [--check]      檢查或安裝 GitHub 最新穩定版的 savehub 與 savehubd

退出碼：
  0 成功 | 1 一般錯誤 | 2 參數錯誤 | 3 需使用者選擇或確認 | 4 離線/網路失敗 | 5 未登入或憑證失效

使用 `savehub <命令> --help` 查看各命令詳細用法。";

const HELP_LOGIN: &str = "\
用法：
  savehub login [--server <URL>] [--username <帳號>] [--device-name <名稱>]
                [--password-stdin] [--token-store auto|secret-service|file]

說明：
  登入自架 SaveHub 伺服器並取得裝置 session。非本機位址必須使用 https://。
  基於安全原則，不接受 --password 命令列參數；密碼一律以終端機無回顯輸入，
  或搭配 --password-stdin 由標準輸入傳入（例如從密碼管理器管線傳入）。

憑證儲存（--token-store / SAVEHUB_TOKEN_STORE）：
  auto            預設：優先使用系統 Secret Service（secret-tool），不可用時拒絕靜默明文落盤
  secret-service  強制使用 Freedesktop Secret Service
  file            明確同意在無桌面環境下以 0600 權限檔案保存 refresh token 於本機資料目錄";

const HELP_LOGOUT: &str = "\
用法：
  savehub logout [--yes]

說明：
  通知伺服器撤銷目前 session 並清除本機保存的 refresh token。
  本機遊戲存檔與備份不會被刪除。";

const HELP_STATUS: &str = "\
用法：
  savehub status [<遊戲 ID 或名稱>]

說明：
  顯示伺服器位址、登入帳號、裝置名稱、Linux 資料目錄、憑證後端與各遊戲同步狀態。
  離線時仍會顯示本機資料庫中的已綁定路徑與待處理狀態。";

const HELP_PASSWORD: &str = "\
用法：
  savehub password

說明：
  互動式無回顯輸入目前密碼與新密碼（至少 8 字元）。
  修改成功後，其他裝置會立即登出，目前裝置維持登入。";

const HELP_DEVICE: &str = "\
用法：
  savehub device list
  savehub device revoke <裝置 ID> [--yes]

說明：
  檢視或撤銷帳號下已登入的裝置。撤銷後該裝置立即登出，本機存檔與歷史 snapshot 仍保留。";

const HELP_STORAGE: &str = "\
用法：
  savehub storage

說明：
  顯示伺服器端 NAS 儲存空間使用量、剩餘空間與健康狀態（ok / low_space / unavailable），
  以及目前帳號的儲存配額。配額只能由 NAS 管理員在本機調整；用量包含寬限期內的版本，
  因此刪除遊戲或降低保留版數後，要等寬限期結束才會釋放。";

const HELP_OPTIONS: &str = "\
用法：
  savehub options [--background-kib <KiB/s>]

選項：
  --background-kib <KiB/s>  背景同步上傳與下載合計的限速（0 到 4294967295，預設 0 為不限）

說明：
  檢視或變更這台裝置的設定，不影響其他裝置；不帶選項時只檢視。不需要登入或連線。
  限速適用於 watch 與 savehubd 的自動同步。sync、upload、pull、`watch --once` 與
  `daemon sync` 等手動操作不受限。savehubd 執行期間須先停止它才能變更。";

const HELP_GAME: &str = "\
用法：
  savehub game add <遊戲名稱>
  savehub game list [--deleted]
  savehub game rename <遊戲> <新名稱>
  savehub game archive <遊戲> [--yes]
  savehub game unarchive <遊戲>
  savehub game fix <遊戲>
  savehub game unfix <遊戲>
  savehub game delete <遊戲> [--yes]
  savehub game restore <已刪除遊戲 ID>
  savehub game options <遊戲> [--auto-sync true|false] [--backup-keep 1..100]
  savehub game retention <遊戲> [--max-snapshots 1..1000] [--keep-daily-days 0..365]

說明：
  <遊戲> 可輸入完整 UUID、唯一 UUID 前綴或完整遊戲名稱。
  刪除遊戲採軟刪除（預設 7 天寬限期內可用 game restore 救回），不會刪除本機存檔。
  `game list --deleted` 只列出仍帶有刪除時間、可救回的遊戲；舊版伺服器若忽略 deleted 查詢，不會把現存遊戲當成可救回。
  `game rename` 只更新伺服器上的遊戲名稱，不改本機綁定、不同步，也不啟動首次同步。封存中的遊戲不能改名。
  封存後遊戲變成唯讀，並停止自動清理版本：所有裝置都不能上傳、發布、釘選、加備註或刪除，
  這台裝置也不會自動下載；歷史、匯出與還原到本機照常。解封後才恢復同步，CLI 不會自動解封。
  解封時會接著重新比對並同步；已用 game options 關閉自動同步的遊戲只解封，需自行執行 savehub sync。
  `game fix` 固定這台裝置的本機版本：不上傳也不下載，繼續遊玩時由 sync、watch 或 savehubd 備份本機進度。
  `game unfix` 解除固定並列出與伺服器最新版的差異，不會直接套用任一邊；之後以
  `savehub upload <遊戲> --from-held` 上傳本機，或 `savehub pull <遊戲> --use-remote` 改用伺服器版本。";

const HELP_PLAY: &str = "\
用法：
  savehub play status
  savehub play start <遊戲> [--take-over] [--yes]
  savehub play end <遊戲> [--game-closed]

說明：
  status 列出這台裝置正在保護的遊戲與完整 ID。遠端已找不到時，只能用完整 ID 結束，
  先在本機備份，救回後仍暫停同步。
  start 先比對本機與伺服器，確認後才開始遊玩保護。遊玩期間只備份本機進度，
  不上傳、不下載，也不替換存檔，直到執行 end。離線時仍可開始，但無法確認其他裝置的進度。
  - 其他裝置正在遊玩時須加上 --take-over（或互動確認）；`--yes` 不能代替。
    接管只解除占用，兩台裝置的進度可能分岔，之後會保留兩份供選擇。
  - watch 或 savehubd 執行時，每 5 分鐘備份本機進度並向伺服器續期。沒有續期時，
    其他裝置約 15 分鐘後會看到已無人占用；這台裝置的保護不受影響。
  - 忘記結束時保護會一直保留，重新開機也一樣。
  end 須先完全關閉遊戲（互動確認，或加上 --game-closed；`--yes` 不能代替）。
  會先備份本機，再依開始遊玩時的基準比對並同步；兩邊都有新進度時保留雙版本。";

const HELP_TARGET: &str = "\
用法：
  savehub target add <遊戲> --key <名稱> --kind <file|directory> --path <本機路徑>
  savehub target list <遊戲>
  savehub target bind <遊戲> <目標> --path <本機路徑>
  savehub target unbind <遊戲> <目標> [--yes]
  savehub target rules <遊戲> <目標> [--include <glob>...] [--exclude <glob>...]
                       [--clear-include] [--clear-exclude]
  savehub target remove <遊戲> <目標> [--yes]

說明：
  --key 僅允許小寫英文、數字、- 與 _（開頭須為小寫英文或數字），供跨裝置對應同一份存檔。
  新增 --exclude 規則只會停止同步符合的檔案，絕不刪除既有本機檔案。";

const HELP_CATALOG: &str = "\
用法：
  savehub catalog status [--offline] [--refresh]
  savehub catalog search [<關鍵字>] [--platform linux|windows|all] [--offline] [--page <頁碼>]
  savehub catalog detect [--game-root <目錄>] [--library-root <目錄>] [--steam-root <目錄>]
                         [--no-proton] [--offline]
  savehub catalog suggest <清單 ID> --anchor <路徑> [--profile <ID>] [--offline]
  savehub catalog apply <清單 ID> --anchor <路徑> [--profile <ID>] [--name <遊戲名稱>]
                       [--game <既有遊戲>] [--select <key>] [--deselect <key>]
                       [--confirm] [--apply] [--plan-token <TOKEN>] [--offline]
  savehub catalog submit --file <CatalogGame JSON> [--confirm]
  savehub catalog submissions [--status pending|approved|rejected] [--page <頁碼>]
  savehub catalog submission <投稿 ID>

說明：
  搜尋、偵測與預覽只讀取清單與本機路徑，不寫入設定，也不上傳或下載存檔。
  `--confirm` 會產生綁定目前規則、路徑、對象遊戲與登入範圍的計劃 token（不寫入）；
  非互動或 `--json` 模式執行 `--confirm --apply` 時必須傳入該 `--plan-token <TOKEN>`，
  若內容已變動則拒絕套用，絕不靜默重算。套用後遊戲停在等待首次同步，
  請另執行 `savehub sync <遊戲>` 檢視預覽，再以 `--start-token` 明確開始。
  投稿前會印出即將送出的 JSON；未加 --confirm 不會送出。投稿只含規則 metadata，
  不含本機絕對路徑、權杖或存檔。審核只由 NAS 管理員在本機執行，CLI 不提供遠端審核。
  離線、舊版伺服器或清單驗證失敗時，沿用同帳號快取，沒有快取才用內建清單。";

const HELP_SYNC: &str = "\
用法：
  savehub sync [<遊戲> | --all] [--choose local|remote] [--recover-remote]
               [--confirm-empty-token <TOKEN>] [--start-token <TOKEN>]
               [--resume-token <TOKEN>] [--history-token <TOKEN>] [--interrupted keep|restore] [--yes] [--game-closed]

說明：
  以共用核心執行安全三方比對同步；省略遊戲時同步所有本機已綁定的遊戲。
  - 伺服器有新版：只下載到暫存區，列出兩個方向的變動後等待確認（退出碼 3）。關閉遊戲後以
    `savehub pull <遊戲> --game-closed` 套用，或以 --choose local 保留本機存檔並上傳。
  - 雙方不同且無法判斷該以哪份為準（首次連結、檔案規則變更或缺少同步基準）：
    顯示兩個方向的變動，並要求以 --choose local|remote（或互動確認）決定。
  - 會替換本機存檔的選擇須另加 --game-closed（或互動確認）；`--yes` 不能代替。
  - 雙方皆有變更：上傳本機版本供保留並回報衝突（退出碼 3），不覆蓋任一方。
  - 本機目標為空而遠端仍有檔案：回傳綁定當時狀態的確認 token；可用 --recover-remote 安全取回，
    或明確傳入 `--confirm-empty-token <TOKEN>`（若內容或遠端已變更，token 會自動失效）。
  - 上次換檔中斷、尚未復原：暫停同步並保留現狀。完全關閉遊戲後以 `--game-closed --yes`
    （或互動確認）復原；中斷後的新寫入會保留。單獨使用 `--yes` 不會復原。
  - 替換中斷且混入其他變更（Interrupted）：暫停同步，請檢視差異後以 `--interrupted restore`
    改回中斷前備份／伺服器最新版，或以 `--interrupted keep` 確認沿用目前存檔繼續同步。
  - 套用清單規則後遊戲停在等待首次同步：先列出 `Engine::first_sync` 預覽與 token。
    非互動模式須另一次執行並傳入 `--start-token <TOKEN>`；預覽已改變時拒絕開始。
    `--yes` 不會代替這次同意。
  - 無法確認 NAS 版本歷史（例如 NAS 還原過備份）：停止自動寫入，列出兩個方向的變動與 token。
    比對後以 `--choose local|remote --history-token <TOKEN>` 選版；沒有 token 的 --choose 不會執行。
  「稍後決定」會保留兩端進度，sync 僅列出差異。以 sync <遊戲> --resume-token <TOKEN>
    確認恢復後沿用原基準判斷分岔，套用新版仍須確認已關閉遊戲。";

const HELP_UPLOAD: &str = "\
用法：
  savehub upload [<遊戲> | --all] [--from-held] [--choose local]
                 [--confirm-empty-token <TOKEN>] [--keep-interrupted] [--yes]

說明：
  以共用核心三方同步流程上傳本機存檔變更。
  - 若遊戲處於本機還原後的保留狀態（Held），加上 --from-held 可將目前本機存檔上傳為新版本。
  - 需要選擇版本，或伺服器新版等待套用時，加上 --choose local 可明確選擇以本機內容為準。
  - 清空保護需傳入 `--confirm-empty-token <TOKEN>`（禁止無條件布林確認）。
  - 中斷復原後若確認沿用目前存檔，可加上 `--keep-interrupted`。";

const HELP_PULL: &str = "\
用法：
  savehub pull [<遊戲> | --all] [--use-remote] [--choose remote]
               [--restore-interrupted] [--yes] [--game-closed]

說明：
  以共用核心三方同步流程拉取遠端最新存檔（寫入前自動備份本機）。
  新版先下載到暫存區；確認遊戲已完全關閉（互動確認，或加上 --game-closed）後才會替換本機存檔。
  - 加上 --use-remote 可在還原保留狀態（Held）或空目標保護時，備份本機後改回伺服器最新版。
  - 加上 --choose remote 可在需要選擇版本時改用伺服器版本。
  - 加上 --restore-interrupted 可於中斷復原暫停時改回中斷前備份或伺服器最新版。";

const HELP_HISTORY: &str = "\
用法：
  savehub history <遊戲> [--status completed|conflicted|trashed] [--page <頁碼>] [--all]

說明：
  由新到舊列出伺服器上的 snapshot 歷史，標示最新版、已釘選、最後存檔時間、上傳時間與裝置名稱。
  預設 `--status completed`。`conflicted` 列出尚未淘汰的衝突版本；`trashed` 列出寬限期內版本，
  可用 `savehub pin <SNAPSHOT_ID>` 救回。`--all` 會依頁抓完該狀態的全部結果。";

const HELP_BACKUP: &str = "\
用法：
  savehub backup list <遊戲>
  savehub backup pin <備份 ID> [--unpin]

說明：
  列出或釘選本機在下載/還原前自動建立的備份；已釘選備份不會因數量上限被自動清理。";

const HELP_RESTORE: &str = "\
用法：
  savehub restore <遊戲> (--snapshot <ID> | --backup <ID> | <Snapshot ID>)
                  [--dry-run] [--publish] [--yes] [--game-closed]
  savehub restore <遊戲> --snapshot <ID> --path <檔案> [--target <key>]
                  [--dry-run] [--yes] [--game-closed]

說明：
  先預覽檔案差異並確認本機內容未變，備份目前本機存檔後再套用目標版本。
  - 須先完全關閉遊戲：非互動模式要同時加上 --game-closed 與 --yes。
  - 預設只還原到本機（不改動伺服器最新版與其他裝置）。
  - --path 只還原該版本中的一個檔案，其他檔案不變；路徑相對於同步目標，區分大小寫，
    單檔類型的目標請用 `.`。多個目標都有這個檔案時，以 --target 指定目標 key。
  - 還原後進入保留狀態（Held），不會自動上傳，也不會被遠端新版覆蓋；
    確認後以 `savehub upload <遊戲> --from-held` 上傳。
  - --dry-run 僅顯示差異不寫入磁碟。
  - --publish（僅限 snapshot）將指定版本同時發布為新的伺服器最新版，其他裝置會跟進。";

const HELP_PUBLISH: &str = "\
用法：
  savehub publish <遊戲> <Snapshot ID> [--expected-latest <ID>] [--yes]

說明：
  將指定的歷史 snapshot 發布為伺服器最新完成版本，不需重新上傳 blob，所有裝置會跟進。";

const HELP_PIN: &str = "\
用法：
  savehub pin <Snapshot ID> [--unpin]

說明：
  釘選或取消釘選伺服器上的 snapshot；釘選版本不會被保留策略自動清除。";

const HELP_NOTE: &str = "\
用法：
  savehub note <Snapshot ID> (<備註文字> | --text <備註文字> | --clear)

說明：
  設定伺服器上 snapshot 的備註（最多 500 字，會去除前後空白），或以 --clear 清除。
  既有備註會被取代；備註顯示於 `savehub history`，不影響保留策略，要長期保留版本請用 `savehub pin`。
  文字以 - 開頭時請使用 --text。";

const HELP_EXPORT: &str = "\
用法：
  savehub export <遊戲> [--snapshot <ID>] --output <檔案.zip>

說明：
  將整款遊戲的一個版本匯出成 ZIP；省略 --snapshot 時匯出伺服器最新版。已封存的遊戲也可匯出。
  先下載到目的地旁的暫存檔，逐項核對清單、大小與 SHA-256 全部通過後才產生檔案。
  - 絕不覆寫既有檔案，也拒絕寫進同步中的存檔位置（否則 ZIP 會被當成存檔上傳）。
  - 版本沒有涵蓋目前所有同步目標時會提出警告。
  - 匯出不影響本機存檔、同步狀態與伺服器最新版；不支援續傳，中斷後請重新執行。";

const HELP_CONFLICT: &str = "\
用法：
  savehub conflict list [<遊戲>]
  savehub conflict show <遊戲> [<衝突 ID>]
  savehub conflict resolve <遊戲> [<衝突 ID>] [--keep-local | --keep-remote]
                           [--expected-latest <ID>] [--yes] [--game-closed]

說明：
  檢視或解決跨裝置同步衝突。系統會顯示雙方最後存檔時間、上傳時間、裝置名稱與差異，
  並高亮標示伺服器最新版，絕不依時間戳記自動覆蓋。
  --keep-remote 會替換這台電腦的存檔，須先完全關閉遊戲並確認（或加上 --game-closed）。";

const HELP_WATCH: &str = "\
用法：
  savehub watch [<遊戲>...] [--interval <秒>] [--debounce <秒>] [--poll <秒>]
                [--once] [--include-disabled]

選項：
  --interval <秒>      本機檔案中繼資料掃描間隔（預設 5 秒，最少 1 秒）
  --debounce <秒>      偵測到存檔變動後的靜止等待時間（預設 10 秒）
  --poll <秒>          遠端伺服器輪詢間隔（預設 60 秒，最少 5 秒）
  --once               執行單輪檢查與同步後立即結束
  --include-disabled   一併監看本機關閉 auto_sync 的遊戲

說明：
  於前景監看本機已綁定存檔路徑並定時輪詢伺服器，遇到衝突、版本選擇或空目標保護時會暫停該遊戲並提示。
  伺服器新版只下載到暫存區，不會替換存檔；關閉遊戲後請以 `savehub pull <遊戲>` 確認套用。
  按 Ctrl-C 或送出 SIGTERM 會等待目前同步動作安全結束後退出。
  需要常駐同步時請改用 savehubd，見 `savehub daemon --help`。";

const HELP_DAEMON: &str = "\
用法：
  savehub daemon [status]
  savehub daemon sync [<遊戲>...]
  savehub daemon stop

說明：
  透過只有目前使用者可存取的本機 socket 控制執行中的 savehubd。
  sync 不指定遊戲時，同步所有開啟自動同步的遊戲；指定的遊戲即使關閉自動同步也會同步一次。
  sync 只送出要求，結果以 status 檢視；遇到衝突、版本選擇、空目標或待套用的新版時同樣暫停，不會代為選擇。
  stop 會等目前的同步安全結束。登入、還原、解決衝突等其他命令須在停止後執行。
  啟動請用 `systemctl --user start savehubd`。";

const HELP_SAVEHUBD: &str = "\
用法：
  savehubd [--data-dir <目錄>] [--interval <秒>] [--debounce <秒>] [--poll <秒>] [--json]

選項：
  --interval <秒>      inotify 無法涵蓋所有目錄時的掃描間隔（預設 5 秒；可用時每 30 秒備援掃描）
  --debounce <秒>      偵測到存檔變動後的靜止等待時間（預設 10 秒）
  --poll <秒>          遠端伺服器輪詢間隔（預設 60 秒，最少 5 秒）
  --json               以每行一個 JSON 物件輸出事件

說明：
  常駐同步所有開啟自動同步且已綁定本機路徑的遊戲，一般由 systemd --user 啟動。
  須先以 `savehub login` 登入。控制 socket 路徑可用 SAVEHUB_DAEMON_SOCKET 指定。";

const HELP_DIAGNOSTICS: &str = "\
用法：
  savehub diagnostics
  savehub diagnostics --output <檔案.json> --confirm

說明：
  整理本機去識別診斷資料。第一次執行只預覽全部內容，不寫入任何檔案。
  確認預覽後，須同時指定 --output 與 --confirm 才會建立新檔。
  `--yes` 不會代替 `--confirm`。非互動或 --json 模式同樣必須明確確認。
  未登入、離線或舊資料目錄仍可匯出；只讀本機狀態，不建立目錄、不遷移資料庫、
  不新建 WAL/SHM、不讀取憑證、不連線、不同步、不上傳。登入狀態固定為 unknown。
  有內容的 WAL 必須搭配既有 SHM；無法一致讀取時回報 unreadable 並拒絕寫檔。
  內容不含帳號、裝置、遊戲名稱、識別碼、伺服器網址、絕對路徑、原始錯誤、權杖或存檔。
  遊戲以清單序號表示，含未綁定但仍有本機狀態或備份的遊戲。不含跨行程 lastError。
  絕不覆寫既有檔案，拒絕路徑上任一層符號連結，也不寫進資料目錄、資料庫或已綁定存檔。
  單檔目標只阻擋同一個檔名。新檔權限為 0600。唯讀預覽不必停止 savehubd。";

const HELP_UPDATE: &str = "\
用法：
  savehub update --check
  savehub update

說明：
  只在使用者明確執行時檢查或安裝更新，不會在背景自動下載或重啟。
  向 https://api.github.com/repos/CrystalVibe28/GameSave-SyncTool/releases/latest
  查詢最新穩定版，只接受 Linux x86_64 資產 savehub-cli-linux-amd64.tar.gz。
  必須使用 GitHub Release API 提供的 digest（sha256），並以 HTTPS 下載；
  缺少 digest、版本或平台不符、轉址離開 HTTPS 或校驗失敗時拒絕安裝。
  --check 只回報目前版本、最新穩定版與 savehubd 是否正在運作，不下載也不替換檔案。
  savehub update 會下載、校驗並替換目前 savehub 所在目錄的 savehub 與 savehubd。
  替換在安裝目錄的私有暫存子目錄完成，並拒絕同時進行的另一次更新。
  savehubd 正在運作時拒絕安裝，請先停止後再更新，完成後再重新啟動。
  不登入、不讀取憑證。已是最新版或本機版本較新時不會降級。";

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Invocation, CliError> {
        parse_args(args.iter().copied())
    }

    #[test]
    fn rejects_password_on_command_line_everywhere() {
        for case in [
            vec!["login", "--password", "secret"],
            vec!["login", "--password=secret"],
            vec!["login", "-p", "secret"],
            vec!["login", "-psecret"],
            vec!["password", "--pass", "12345678"],
            vec!["--passwd=abc", "login"],
        ] {
            let err = parse(&case).unwrap_err();
            assert_eq!(err.code, exit_code::USAGE, "{case:?}");
            assert!(err.message.contains("禁止透過命令列參數傳遞密碼"));
        }
    }

    #[test]
    fn rejects_unconditional_confirm_empty_flag_and_accepts_token() {
        for case in [vec!["sync", "g1", "--confirm-empty"], vec!["upload", "g1", "--confirm-empty"]] {
            let err = parse(&case).unwrap_err();
            assert_eq!(err.code, exit_code::USAGE, "{case:?}");
        }
        assert!(parse(&["sync", "--all", "--confirm-empty-token", "abc"]).is_err());
        assert!(parse(&["sync", "--all", "--start-token", "abc"]).is_err());
        assert!(matches!(
            parse(&["sync", "g1", "--start-token", "tok-start"]).unwrap().command,
            Command::Sync { start_token: Some(ref t), .. } if t == "tok-start"
        ));
        assert!(matches!(
            parse(&["sync", "g1", "--confirm-empty-token", "tok123"]).unwrap().command,
            Command::Sync { confirm_empty_token: Some(ref t), .. } if t == "tok123"
        ));
        assert!(matches!(
            parse(&["sync", "g1", "--interrupted", "keep"]).unwrap().command,
            Command::Sync { interrupted: Some(InterruptedAction::KeepCurrent), .. }
        ));
        assert!(matches!(
            parse(&["sync", "g1", "--interrupted", "restore"]).unwrap().command,
            Command::Sync { interrupted: Some(InterruptedAction::RestoreSafe), .. }
        ));
        assert!(matches!(
            parse(&["upload", "g1", "--keep-interrupted"]).unwrap().command,
            Command::Upload { keep_interrupted: true, .. }
        ));
        assert!(matches!(
            parse(&["pull", "g1", "--restore-interrupted"]).unwrap().command,
            Command::Pull { restore_interrupted: true, .. }
        ));
    }

    #[test]
    fn parses_global_options_before_or_after_subcommand() {
        let inv = parse(&["--data-dir", "/tmp/sh", "game", "add", "Hollow Knight", "--json"]).unwrap();
        assert_eq!(inv.global.data_dir, Some(PathBuf::from("/tmp/sh")));
        assert!(inv.global.json);
        assert_eq!(
            inv.command,
            Command::Game(GameCommand::Add {
                name: "Hollow Knight".into()
            })
        );
    }

    #[test]
    fn parses_all_plan_commands() {
        assert!(matches!(
            parse(&["login", "--server", "https://sh.example", "--username", "amy", "--password-stdin", "--token-store", "file"]).unwrap().command,
            Command::Login { password_stdin: true, token_store: Some(TokenStorePreference::File), .. }
        ));
        assert!(matches!(
            parse(&["target", "add", "g1", "--key", "save", "--kind", "dir", "--path", "/saves/g1"]).unwrap().command,
            Command::Target(TargetCommand::Add { kind: Kind::Directory, .. })
        ));
        assert!(matches!(
            parse(&["upload", "g1", "--from-held"]).unwrap().command,
            Command::Upload { from_held: true, .. }
        ));
        assert!(matches!(
            parse(&["pull", "g1", "--use-remote"]).unwrap().command,
            Command::Pull { use_remote: true, .. }
        ));
        assert!(matches!(
            parse(&["restore", "g1", "--snapshot", "s1", "--dry-run"]).unwrap().command,
            Command::Restore { source: RestoreSource::Snapshot(_), dry_run: true, publish: false, .. }
        ));
        assert!(matches!(
            parse(&["history", "g1", "--page", "2"]).unwrap().command,
            Command::History { page: 2, all_pages: false, .. }
        ));
        assert!(matches!(
            parse(&["history", "g1", "--status", "trashed", "--all"]).unwrap().command,
            Command::History { status, all_pages: true, .. } if status == "trashed"
        ));
        assert!(parse(&["history", "g1", "--status", "deleted"]).is_err());
        assert!(matches!(
            parse(&["conflict", "resolve", "g1", "--keep-remote"]).unwrap().command,
            Command::Conflict(ConflictCommand::Resolve { choice: Some(ConflictChoice::KeepRemote), .. })
        ));
        assert!(matches!(
            parse(&["watch", "g1", "--interval", "2", "--debounce", "4", "--poll", "30", "--once"]).unwrap().command,
            Command::Watch { interval_secs: 2, debounce_secs: 4, poll_secs: 30, once: true, .. }
        ));
    }

    #[test]
    fn parses_daemon_control_and_savehubd_options() {
        let daemon = |args: &[&str]| parse(args).map(|inv| inv.command);
        assert_eq!(daemon(&["daemon"]).unwrap(), Command::Daemon(DaemonCommand::Status));
        assert_eq!(daemon(&["daemon", "stop"]).unwrap(), Command::Daemon(DaemonCommand::Stop));
        assert_eq!(
            daemon(&["daemon", "sync", "g1", "g2"]).unwrap(),
            Command::Daemon(DaemonCommand::Sync {
                games: vec!["g1".into(), "g2".into()]
            })
        );
        // 不可藉由 daemon 代為選擇版本
        assert!(daemon(&["daemon", "sync", "g1", "--choose=local"]).is_err());
        assert!(daemon(&["daemon", "start"]).is_err());
        assert_eq!(daemon(&["daemon", "sync", "--help"]).unwrap(), Command::Help(Some("daemon".into())));

        let savehubd = |args: &[&str]| parse_daemon_args(args.iter().map(|a| a.to_string()));
        assert!(matches!(
            savehubd(&["--poll", "30", "--debounce=4"]).unwrap().command,
            Command::Watch { poll_secs: 30, debounce_secs: 4, .. }
        ));
        assert_eq!(savehubd(&["--version"]).unwrap().command, Command::Version);
        assert_eq!(savehubd(&["--help"]).unwrap().command, Command::Help(Some("savehubd".into())));
        for bad in [&["g1"][..], &["--once"], &["--include-disabled"], &["--password=x"]] {
            assert!(savehubd(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn parses_archive_commands_and_maps_archived_errors() {
        assert_eq!(
            parse(&["game", "archive", "g1"]).unwrap().command,
            Command::Game(GameCommand::Archive { game: "g1".into() })
        );
        assert_eq!(
            parse(&["game", "unarchive", "g1"]).unwrap().command,
            Command::Game(GameCommand::Unarchive { game: "g1".into() })
        );
        assert!(parse(&["game", "archive"]).is_err());
        let err = CliError::from(CoreError::Api {
            status: 409,
            code: "game_archived".into(),
            message: "x".into(),
            conflict_id: None,
        });
        assert_eq!(err.code, exit_code::ACTION_REQUIRED);
    }

    #[test]
    fn note_requires_text_or_explicit_clear() {
        let note = |args: &[&str]| -> Result<(String, String), CliError> {
            match parse(args)?.command {
                Command::Note { snapshot_id, note } => Ok((snapshot_id, note)),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(note(&["note", "s1", " 通關 前 "]).unwrap(), ("s1".into(), "通關 前".into()));
        assert_eq!(note(&["note", "s1", "--text=--x"]).unwrap().1, "--x");
        assert_eq!(note(&["note", "--clear", "s1"]).unwrap(), ("s1".into(), String::new()));
        assert!(note(&["note", "s1", &"字".repeat(500)]).is_ok());
        for bad in [
            vec!["note", "s1"],
            vec!["note", "s1", " "],
            vec!["note", "s1", "a", "b"],
            vec!["note", "s1", "a", "--clear"],
            vec!["note", "s1", &"字".repeat(501)],
        ] {
            assert_eq!(note(&bad).unwrap_err().code, exit_code::USAGE, "{bad:?}");
        }
    }

    #[test]
    fn export_requires_output_and_defaults_to_latest() {
        assert_eq!(
            parse(&["export", "g1", "-o", "a.zip"]).unwrap().command,
            Command::Export {
                game: "g1".into(),
                snapshot_id: None,
                output: "a.zip".into(),
            }
        );
        assert!(matches!(
            parse(&["export", "g1", "s1", "--output=a.zip"]).unwrap().command,
            Command::Export { snapshot_id: Some(_), .. }
        ));
        assert!(parse(&["export", "g1", "s1"]).is_err());
        assert!(parse(&["export", "g1", "s1", "a.zip", "-o", "b.zip"]).is_err());
    }

    #[test]
    fn diagnostics_preview_does_not_imply_write() {
        assert_eq!(
            parse(&["diagnostics"]).unwrap().command,
            Command::Diagnostics {
                output: None,
                confirm: false
            }
        );
        assert_eq!(
            parse(&["diag", "--output", "a.json"]).unwrap().command,
            Command::Diagnostics {
                output: Some("a.json".into()),
                confirm: false
            }
        );
        assert_eq!(
            parse(&["diagnostics", "-o", "a.json", "--confirm"]).unwrap().command,
            Command::Diagnostics {
                output: Some("a.json".into()),
                confirm: true
            }
        );
        assert!(parse(&["diagnostics", "--confirm"]).is_err());
        assert!(parse(&["diagnostics", "--output"]).is_err());
        assert!(parse(&["diagnostics", "--output", "a.json", "--confirm=false"]).is_err());
        assert!(parse(&["diagnostics", "--output", "a.json", "--confirm=true"]).is_err());
        let yes_preview = parse(&["--yes", "diagnostics", "--output", "a.json"]).unwrap();
        assert!(yes_preview.global.yes);
        assert_eq!(
            yes_preview.command,
            Command::Diagnostics {
                output: Some("a.json".into()),
                confirm: false
            }
        );
    }

    #[test]
    fn options_accepts_only_a_u32_background_limit() {
        for ok in [
            &["options"][..],
            &["options", "--background-kib", "0"],
            &["options", "--background-kib=4294967295"],
        ] {
            assert!(parse(ok).is_ok(), "{ok:?}");
        }
        for bad in ["-1", "4294967296", "1.5", "1M", ""] {
            let err = parse(&["options", "--background-kib", bad]).unwrap_err();
            assert_eq!(err.code, exit_code::USAGE);
            assert!(err.message.contains("--background-kib"), "{bad:?}：{err}");
        }
        assert!(parse(&["options", "g1"]).is_err());
        assert!(help_text(Some("options")).contains("--background-kib"));
        assert!(help_text(None).contains("options"));
    }

    #[test]
    fn update_accepts_only_optional_check_flag() {
        assert_eq!(
            parse(&["update"]).unwrap().command,
            Command::Update { check: false }
        );
        assert_eq!(
            parse(&["update", "--check"]).unwrap().command,
            Command::Update { check: true }
        );
        assert!(parse(&["update", "--check=true"]).is_err());
        assert!(parse(&["update", "--force"]).is_err());
        assert!(parse(&["update", "--check", "--check"]).is_err());
        assert!(help_text(Some("update")).contains("--check"));
        assert!(help_text(None).contains("update"));
    }

    #[test]
    fn validates_target_keys_per_openapi() {
        assert!(validate_target_key("save").is_ok());
        assert!(validate_target_key("slot_1-a").is_ok());
        for bad in ["", "Save", "-save", "_save", "a/b", "a.b", &"a".repeat(65)] {
            assert!(validate_target_key(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn single_file_restore_needs_a_snapshot_and_never_publishes() {
        assert!(matches!(
            parse(&["restore", "g1", "s1", "--path", "sub/a.sav", "--target=save"]).unwrap().command,
            Command::Restore { source: RestoreSource::File { target: Some(ref t), ref path, .. }, .. }
                if t == "save" && path == "sub/a.sav"
        ));
        for bad in [
            vec!["restore", "g1", "s1", "--path", "a", "--publish"],
            vec!["restore", "g1", "--backup", "b1", "--path", "a"],
            vec!["restore", "g1", "s1", "--target", "save"],
            vec!["restore", "g1", "--path", "a"],
        ] {
            assert_eq!(parse(&bad).unwrap_err().code, exit_code::USAGE, "{bad:?}");
        }
    }

    #[test]
    fn backup_restore_disallows_publish() {
        let err = parse(&["restore", "g1", "--backup", "b1", "--publish"]).unwrap_err();
        assert_eq!(err.code, exit_code::USAGE);
    }
}
