//! Linux CLI 行為與安全性測試（不依賴外部網路與真實憑證）。

use std::fs;
use std::path::{Path, PathBuf};

use savehub_cli::app::{execute, AppContext};
use savehub_cli::cli::{
    CatalogCommand, ChooseSide, Command, ConflictChoice, ConflictCommand, GameCommand, GlobalOptions,
    InterruptedAction, RestoreSource, TargetCommand, exit_code, help_text, parse_args,
};
use savehub_cli::credentials::{
    LinuxTokenStore, SecretString, TokenBackend, TokenStorePreference, load_token_file, save_token_file,
};
use savehub_cli::paths::{DataPaths, InstanceLock, resolve_daemon_socket_with, resolve_data_dir_with};
use savehub_cli::watch::{WatchTarget, fingerprint_target};
use savehub_core::api::TokenStore;
use savehub_core::scanner::Kind;

#[test]
fn covers_all_planned_cli_commands_and_help_topics() {
    let topics = [
        None,
        Some("login"),
        Some("logout"),
        Some("status"),
        Some("password"),
        Some("device"),
        Some("storage"),
        Some("options"),
        Some("game"),
        Some("play"),
        Some("target"),
        Some("sync"),
        Some("upload"),
        Some("pull"),
        Some("history"),
        Some("backup"),
        Some("restore"),
        Some("publish"),
        Some("pin"),
        Some("note"),
        Some("export"),
        Some("conflict"),
        Some("watch"),
        Some("daemon"),
        Some("savehubd"),
        Some("catalog"),
        Some("diagnostics"),
        Some("update"),
    ];
    for topic in topics {
        let text = help_text(topic);
        assert!(text.contains("用法："), "說明應含用法：{topic:?}");
    }

    let inv = parse_args(["game", "add", "--help"]).unwrap();
    assert_eq!(inv.command, Command::Help(Some("game add".into())));

    let inv = parse_args(["login", "--server=https://savehub.example", "-u", "player", "--password-stdin"]).unwrap();
    assert_eq!(
        inv.command,
        Command::Login {
            server: Some("https://savehub.example".into()),
            username: Some("player".into()),
            device_name: None,
            password_stdin: true,
            token_store: None,
        }
    );

    let inv = parse_args([
        "target",
        "add",
        "elden-ring",
        "--key=save",
        "--kind=directory",
        "--path=/tmp/saves",
    ])
    .unwrap();
    assert_eq!(
        inv.command,
        Command::Target(TargetCommand::Add {
            game: "elden-ring".into(),
            key: "save".into(),
            kind: Kind::Directory,
            path: "/tmp/saves".into(),
        })
    );

    let inv = parse_args(["sync", "elden-ring", "--choose=local", "--interrupted=keep"]).unwrap();
    assert_eq!(
        inv.command,
        Command::Sync {
            game: Some("elden-ring".into()),
            all: false,
            choose: Some(ChooseSide::Local),
            recover_remote: false,
            confirm_empty_token: None,
            interrupted: Some(InterruptedAction::KeepCurrent),
            start_token: None,
            history_token: None,
            resume_token: None,
        }
    );

    let inv = parse_args(["restore", "elden-ring", "snap-1", "--publish"]).unwrap();
    assert_eq!(
        inv.command,
        Command::Restore {
            game: "elden-ring".into(),
            source: RestoreSource::Snapshot("snap-1".into()),
            dry_run: false,
            publish: true,
        }
    );

    let inv = parse_args(["conflict", "resolve", "elden-ring", "c-1", "--keep-local"]).unwrap();
    assert_eq!(
        inv.command,
        Command::Conflict(ConflictCommand::Resolve {
            game: "elden-ring".into(),
            conflict_id: Some("c-1".into()),
            choice: Some(ConflictChoice::KeepLocal),
            expected_latest: None,
        })
    );

    let inv = parse_args(["game", "options", "elden-ring", "--auto-sync=false", "--backup-keep=10"]).unwrap();
    assert_eq!(
        inv.command,
        Command::Game(GameCommand::Options {
            game: "elden-ring".into(),
            auto_sync: Some(false),
            backup_keep: Some(10),
        })
    );
}

#[test]
fn enforces_security_guards_on_password_and_empty_confirmation() {
    for bad in [
        vec!["login", "--password", "12345678"],
        vec!["login", "-p", "12345678"],
        vec!["login", "--password=12345678"],
        vec!["password", "--passwd", "12345678"],
    ] {
        let err = parse_args(bad).unwrap_err();
        assert_eq!(err.code, exit_code::USAGE);
    }

    // 禁止無條件布林確認清空，必須帶入核心核發的確認 token
    let err = parse_args(["sync", "g1", "--confirm-empty"]).unwrap_err();
    assert_eq!(err.code, exit_code::USAGE);
    let err = parse_args(["upload", "g1", "--confirm-empty"]).unwrap_err();
    assert_eq!(err.code, exit_code::USAGE);

    // Token 必須綁定單一遊戲
    let err = parse_args(["sync", "--confirm-empty-token", "tok"]).unwrap_err();
    assert_eq!(err.code, exit_code::USAGE);

    // SecretString 不可透過 Debug 洩漏
    let secret = SecretString::new("top-secret".into());
    assert_eq!(format!("{secret:?}"), "[REDACTED]");

    assert_eq!(
        TokenStorePreference::parse("secret-service").unwrap(),
        TokenStorePreference::SecretService
    );
}

#[test]
fn xdg_paths_and_daemon_socket_follow_linux_conventions() {
    let cwd = Path::new("/tmp");
    let home = Path::new("/home/player");
    let root = resolve_data_dir_with(None, None, Some(Path::new("/var/data")), Some(home), cwd).unwrap();
    assert_eq!(root, PathBuf::from("/var/data/savehub"));

    let sock = resolve_daemon_socket_with(Some(Path::new("/run/user/1000")), &root);
    assert_eq!(sock, PathBuf::from("/run/user/1000/savehub/savehubd.sock"));
}

#[cfg(unix)]
#[test]
fn app_context_initializes_private_data_dir_and_enforces_single_instance_and_token_perms() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("savehub-data");
    let global = GlobalOptions {
        data_dir: Some(data_dir.clone()),
        json: false,
        yes: true,
        ..Default::default()
    };

    let ctx = AppContext::open(global.clone(), Some(TokenBackend::File)).unwrap();
    assert!(!ctx.engine.api.logged_in());
    assert!(ctx.paths.db_path.exists());
    let dir_mode = fs::metadata(&data_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let db_mode = fs::metadata(&ctx.paths.db_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(db_mode, 0o600);

    // 同一個資料目錄同時開啟第二個 AppContext 必須被單實例鎖擋下
    let second = AppContext::open(global, Some(TokenBackend::File));
    assert!(second.is_err());

    let paths = DataPaths::from_root(data_dir.clone());
    assert!(InstanceLock::acquire(&paths.lock_path).is_err());
    drop(ctx);

    // 關閉後測試檔案憑證後端與權限防護
    let store = LinuxTokenStore::new(&data_dir, paths.token_file_path.clone(), TokenBackend::File);
    store.save(Some("refresh-token-value")).unwrap();
    assert_eq!(store.load().as_deref(), Some("refresh-token-value"));
    assert_eq!(
        load_token_file(&paths.token_file_path).unwrap().as_deref(),
        Some("refresh-token-value")
    );
    fs::set_permissions(&paths.token_file_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store.verify_storage().is_err());
    fs::set_permissions(&paths.token_file_path, fs::Permissions::from_mode(0o600)).unwrap();
    save_token_file(&paths.token_file_path, None).unwrap();
    assert!(!paths.token_file_path.exists());
}

/// 同時確認 `savehubd` 入口存在；參數錯誤時不會開啟資料目錄或連線。
#[test]
fn savehubd_reports_startup_errors_as_one_json_line() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_savehubd"))
        .args(["--json", "--once"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(i32::from(exit_code::USAGE)));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1);
    let error: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(error["exitCode"], exit_code::USAGE);
    assert!(error["error"].is_string());
}

#[test]
fn watch_fingerprint_tracks_save_files_without_reading_savehub_internals() {
    let temp = tempfile::tempdir().unwrap();
    let save = temp.path().join("game-save");
    fs::create_dir_all(save.join(".savehub/backups")).unwrap();
    fs::write(save.join("save01.dat"), "abc").unwrap();
    fs::write(save.join(".savehub/backups/old"), "123").unwrap();

    let target = WatchTarget::new(save.clone(), Kind::Directory, &[], &[]).unwrap();
    let before = fingerprint_target(&target).unwrap();
    fs::write(save.join(".savehub/backups/new"), "456").unwrap();
    assert_eq!(before, fingerprint_target(&target).unwrap());

    fs::write(save.join("save01.dat"), "abcdef").unwrap();
    assert_ne!(before, fingerprint_target(&target).unwrap());
}

#[test]
fn catalog_commands_require_explicit_confirm_apply_and_start_token() {
    let inv = parse_args(["catalog", "search", "Witcher", "--offline"]).unwrap();
    assert_eq!(
        inv.command,
        Command::Catalog(CatalogCommand::Search {
            query: "Witcher".into(),
            platform: None,
            offline: true,
            page: 1,
        })
    );

    let inv = parse_args([
        "catalog",
        "apply",
        "rpg-maker-mv",
        "--anchor",
        "/games/mv",
        "--confirm",
        "--apply",
    ])
    .unwrap();
    assert!(matches!(
        inv.command,
        Command::Catalog(CatalogCommand::Apply {
            confirm: true,
            apply: true,
            ..
        })
    ));

    let err = parse_args(["catalog", "apply", "rpg-maker-mv", "--anchor", "/games/mv", "--apply"]).unwrap_err();
    assert_eq!(err.code, exit_code::USAGE);

    let err = parse_args(["sync", "--all", "--start-token", "abc"]).unwrap_err();
    assert_eq!(err.code, exit_code::USAGE);

    let inv = parse_args(["sync", "g1", "--start-token", "tok-start"]).unwrap();
    assert!(matches!(
        inv.command,
        Command::Sync {
            start_token: Some(ref t),
            ..
        } if t == "tok-start"
    ));

    let inv = parse_args(["catalog", "submit", "--file", "rule.json"]).unwrap();
    assert_eq!(
        inv.command,
        Command::Catalog(CatalogCommand::Submit {
            file: "rule.json".into(),
            confirm: false,
        })
    );

    let inv = parse_args(["history", "g1", "--status", "conflicted", "--page", "2"]).unwrap();
    assert!(matches!(
        inv.command,
        Command::History {
            status,
            page: 2,
            ..
        } if status == "conflicted"
    ));
    assert!(parse_args(["history", "g1", "--status", "deleted"]).is_err());

    let inv = parse_args(["game", "rename", "g1", "新名稱"]).unwrap();
    assert_eq!(
        inv.command,
        Command::Game(GameCommand::Rename {
            game: "g1".into(),
            name: "新名稱".into(),
        })
    );
    assert!(parse_args(["sync", "g1", "--start-token", "a", "--confirm-empty-token", "b"]).is_err());
    assert!(matches!(
        parse_args(["upload", "g1", "--from-held"]).unwrap().command,
        Command::Upload { from_held: true, .. }
    ));
}

#[test]
fn diagnostics_requires_explicit_confirm_and_help_lists_privacy() {
    let inv = parse_args(["diagnostics"]).unwrap();
    assert_eq!(
        inv.command,
        Command::Diagnostics {
            output: None,
            confirm: false,
        }
    );
    let inv = parse_args(["diagnostics", "--output", "savehub-diagnostics.json"]).unwrap();
    assert_eq!(
        inv.command,
        Command::Diagnostics {
            output: Some("savehub-diagnostics.json".into()),
            confirm: false,
        }
    );
    assert!(parse_args(["diagnostics", "--confirm"]).is_err());
    assert!(parse_args(["diagnostics", "--output", "a.json", "--confirm=false"]).is_err());
    let help = help_text(Some("diagnostics"));
    assert!(help.contains("--confirm"));
    assert!(help.contains("不寫入任何檔案") || help.contains("只預覽"));
    assert!(help.contains("0600"));
    assert!(help.contains("unknown"));
}

#[cfg(unix)]
#[test]
fn diagnostics_preview_via_execute_is_readonly_and_private() {
    use savehub_cli::cli::Invocation;
    use savehub_cli::diagnostics;

    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("missing-data");
    execute(Invocation {
        global: GlobalOptions {
            data_dir: Some(missing.clone()),
            json: true,
            yes: false,
            ..Default::default()
        },
        command: Command::Diagnostics {
            output: None,
            confirm: false,
        },
    })
    .unwrap();
    assert!(!missing.exists(), "預覽不可建立資料目錄");

    let data_dir = temp.path().join("savehub-data");
    let save_dir = temp.path().join("private-saves");
    fs::create_dir_all(&save_dir).unwrap();
    {
        let ctx = AppContext::open(
            GlobalOptions {
                data_dir: Some(data_dir.clone()),
                json: true,
                yes: true,
                ..Default::default()
            },
            Some(TokenBackend::File),
        )
        .unwrap();
        ctx.engine
            .store
            .set_path(
                "private-game-id",
                "private-target-id",
                save_dir.to_str().unwrap(),
                r#"{"id":"private-target-id","key":"save","kind":"directory","includePatterns":[],"excludePatterns":[],"bindings":[]}"#,
            )
            .unwrap();
        ctx.engine.store.game("unbound-state").unwrap();
    }
    let db_path = data_dir.join("client.db");
    let before = fs::read(&db_path).unwrap();
    let wal_before = fs::read(data_dir.join("client.db-wal")).ok();

    execute(Invocation {
        global: GlobalOptions {
            data_dir: Some(data_dir.clone()),
            json: true,
            yes: false,
            ..Default::default()
        },
        command: Command::Diagnostics {
            output: None,
            confirm: false,
        },
    })
    .unwrap();
    assert_eq!(fs::read(&db_path).unwrap(), before);
    assert_eq!(fs::read(data_dir.join("client.db-wal")).ok(), wal_before);
    assert!(!data_dir.join("client.db-wal").exists());
    assert!(!data_dir.join("client.db-shm").exists());

    let prepared = diagnostics::prepare(&GlobalOptions {
        data_dir: Some(data_dir.clone()),
        json: true,
        yes: false,
        ..Default::default()
    })
    .unwrap();
    let value = serde_json::to_value(&prepared.report).unwrap();
    let text = value.to_string();
    assert_eq!(value["loginState"], "unknown");
    assert_eq!(value["gameCount"], 2);
    assert_eq!(value["dbState"], "ready");
    for secret in [
        "private-game-id",
        "private-target-id",
        "unbound-state",
        "private-saves",
        data_dir.to_str().unwrap(),
        save_dir.to_str().unwrap(),
    ] {
        assert!(!text.contains(secret), "診斷報告不可含 {secret}");
    }

    let output = temp.path().join("savehub-diagnostics.json");
    let denied = execute(Invocation {
        global: GlobalOptions {
            data_dir: Some(data_dir.clone()),
            json: true,
            yes: false,
            ..Default::default()
        },
        command: Command::Diagnostics {
            output: Some(output.to_str().unwrap().into()),
            confirm: false,
        },
    })
    .unwrap_err();
    assert_eq!(denied.code, exit_code::ACTION_REQUIRED);
    assert!(denied.json_emitted);
    assert!(!output.exists());

    execute(Invocation {
        global: GlobalOptions {
            data_dir: Some(data_dir.clone()),
            json: true,
            yes: false,
            ..Default::default()
        },
        command: Command::Diagnostics {
            output: Some(output.to_str().unwrap().into()),
            confirm: true,
        },
    })
    .unwrap();
    let written = fs::read_to_string(&output).unwrap();
    assert!(!written.contains("private-saves"));
    assert!(!written.contains("private-game-id"));

    let db_out = data_dir.join("leak.json");
    let blocked = execute(Invocation {
        global: GlobalOptions {
            data_dir: Some(data_dir.clone()),
            json: true,
            yes: false,
            ..Default::default()
        },
        command: Command::Diagnostics {
            output: Some(db_out.to_str().unwrap().into()),
            confirm: true,
        },
    });
    assert!(blocked.is_err());
    assert!(!db_out.exists());

    let real = temp.path().join("real-out");
    fs::create_dir_all(real.join("nested")).unwrap();
    let link = temp.path().join("link-out");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let nested = link.join("nested").join("diag.json");
    assert!(execute(Invocation {
        global: GlobalOptions {
            data_dir: Some(data_dir),
            json: true,
            yes: false,
            ..Default::default()
        },
        command: Command::Diagnostics {
            output: Some(nested.to_str().unwrap().into()),
            confirm: true,
        },
    })
    .is_err());
    assert!(!real.join("nested").join("diag.json").exists());
}

#[test]
fn game_closed_flag_is_separate_from_yes_and_needs_one_named_game() {
    let inv = parse_args(["pull", "g1", "--yes"]).unwrap();
    assert!(inv.global.yes && !inv.global.game_closed, "--yes 不能代表遊戲已關閉");
    for args in [
        &["pull", "g1", "--game-closed"][..],
        &["sync", "g1", "--choose", "remote", "--game-closed"],
        &["restore", "g1", "--snapshot", "s1", "--game-closed"],
        &["conflict", "resolve", "g1", "--keep-remote", "--game-closed"],
    ] {
        assert!(parse_args(args.iter().copied()).unwrap().global.game_closed, "{args:?}");
    }
    // 背景監看與整批操作無法確認每一款遊戲都已關閉
    for args in [
        &["watch", "g1", "--game-closed"][..],
        &["daemon", "sync", "g1", "--game-closed"],
        &["pull", "--game-closed"],
        &["pull", "--all", "--game-closed"],
        &["sync", "--all", "--game-closed"],
        &["upload", "--game-closed"],
    ] {
        let err = parse_args(args.iter().copied()).unwrap_err();
        assert_eq!(err.code, exit_code::USAGE, "{args:?}");
    }
    for topic in ["sync", "pull", "restore", "conflict"] {
        assert!(help_text(Some(topic)).contains("--game-closed"), "{topic}");
    }
}

/// 對真正的 server 執行 CLI 的裝置。
struct Cli {
    dir: tempfile::TempDir,
}

impl Cli {
    fn new(url: &str, user: &str) -> Self {
        let cli = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(cli.path("save")).unwrap();
        let login = ["login", "--server", url, "--username", user, "--device-name", "cli-test"];
        let (code, out) = cli.input(&[&login[..], &["--password-stdin", "--token-store", "file"]].concat(), E2E_PASSWORD);
        assert_eq!(code, 0, "{out}");
        cli
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn write(&self, rel: &str, text: &str) {
        fs::write(self.path("save").join(rel), text).unwrap();
    }

    fn read(&self, rel: &str) -> Option<String> {
        fs::read_to_string(self.path("save").join(rel)).ok()
    }

    fn input(&self, args: &[&str], stdin: &str) -> (i32, String) {
        use std::io::Write;
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_savehub"))
            .arg("--data-dir")
            .arg(self.path("data"))
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        (output.status.code().unwrap(), String::from_utf8(output.stdout).unwrap())
    }

    fn json(&self, args: &[&str]) -> (i32, serde_json::Value) {
        let (code, out) = self.input(&[args, &["--json"]].concat(), "");
        (code, serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}：{out}")))
    }

    fn latest(&self, game: &str) -> String {
        let (_, games) = self.json(&["game", "list"]);
        let games = games.as_array().unwrap();
        games.iter().find(|g| g["id"] == game).unwrap()["latest"]["id"].as_str().unwrap().into()
    }
}

const E2E_PASSWORD: &str = "password-for-test";

/// 註冊隨機帳號並讓第一台裝置上傳 `a=1`、`old=1`；未設定 `SAVEHUB_TEST_URL` 時略過。
fn two_devices() -> Option<(Cli, Cli, String)> {
    use std::io::{Read, Write};
    let Ok(url) = std::env::var("SAVEHUB_TEST_URL") else {
        eprintln!("未設定 SAVEHUB_TEST_URL，略過");
        return None;
    };
    let one_dir = tempfile::Builder::new().prefix("cli").rand_bytes(16).tempdir().unwrap();
    let user = one_dir.path().file_name().unwrap().to_str().unwrap().to_ascii_lowercase();
    let host = url.trim_end_matches('/').strip_prefix("http://").unwrap();
    let body = serde_json::json!({ "username": user, "password": E2E_PASSWORD }).to_string();
    let mut stream = std::net::TcpStream::connect(host).unwrap();
    write!(
        stream,
        "POST /api/v1/auth/register HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 2"), "{reply}");

    let one = Cli::new(&url, &user);
    one.write("a", "1");
    one.write("old", "1");
    let game = one.json(&["game", "add", "Hades"]).1["id"].as_str().unwrap().to_string();
    let save = one.path("save");
    let add = ["target", "add", &game, "--key", "save", "--kind", "directory", "--path", save.to_str().unwrap()];
    assert_eq!(one.json(&add).0, 0);
    assert_eq!(one.json(&["sync", &game]).0, 0);
    let two = Cli::new(&url, &user);
    let save = two.path("save");
    assert_eq!(two.json(&["target", "bind", &game, "save", "--path", save.to_str().unwrap()]).0, 0);
    Some((one, two, game))
}

const ACTION: i32 = exit_code::ACTION_REQUIRED as i32;

#[test]
fn staged_download_is_applied_only_after_the_game_is_confirmed_closed() {
    let Some((one, two, game)) = two_devices() else { return };
    let game = game.as_str();
    // 同步、監看與 --yes 都停在已暫存，不寫入存檔位置
    for args in [
        &["sync", game][..],
        &["sync", game, "--yes"],
        &["pull", game, "--yes"],
        &["pull", "--all", "--yes"],
        &["sync", game, "--choose", "remote", "--yes"],
    ] {
        let (code, out) = two.json(args);
        assert_eq!(code, ACTION, "{args:?} {out}");
        assert!(two.read("a").is_none(), "{args:?}");
    }
    let (_, out) = two.json(&["sync", game]);
    assert_eq!(out["results"][0]["status"], serde_json::json!({ "state": "staged", "keys": ["save"] }));
    assert_eq!(out["results"][0]["preview"]["targets"]["save"]["added"].as_array().unwrap().len(), 2);
    assert_eq!(two.input(&["watch", game, "--once", "--yes"], "").0, ACTION);
    assert!(two.read("a").is_none());

    let (code, out) = two.json(&["pull", game, "--yes", "--game-closed"]);
    assert_eq!((code, two.read("a").as_deref()), (0, Some("1")), "{out}");

    // 兩個方向的變動都要列出，尤其是選本機時會從伺服器移除的檔案
    fs::remove_file(one.path("save").join("old")).unwrap();
    one.write("a", "2");
    one.write("new", "2");
    assert_eq!(one.json(&["sync", game]).0, 0);
    let (code, text) = two.input(&["sync", game], "");
    assert_eq!(code, ACTION);
    let (apply, keep) = text.split_once("若保留這台電腦").unwrap_or_else(|| panic!("{text}"));
    assert!(apply.contains("[移除] save/old") && apply.contains("[新增] save/new"), "{text}");
    assert!(keep.contains("[移除] save/new") && keep.contains("[新增] save/old"), "{text}");
    assert_eq!(two.read("a").as_deref(), Some("1"));

    // 選本機不會換檔，因此不需要關閉遊戲
    let before = two.latest(game);
    assert_eq!(two.json(&["sync", game, "--choose", "local"]).0, 0);
    assert_ne!(two.latest(game), before);
    assert_eq!((two.read("a").as_deref(), two.read("new")), (Some("1"), None));
}

#[test]
fn restore_and_conflict_resolution_need_the_game_closed() {
    let Some((one, two, game)) = two_devices() else { return };
    let game = game.as_str();
    let first = one.latest(game);
    assert_eq!(two.json(&["pull", game, "--yes", "--game-closed"]).0, 0);
    one.write("a", "one");
    assert_eq!(one.json(&["sync", game]).0, 0);
    two.write("a", "two");
    assert_eq!(two.json(&["sync", game]).0, ACTION);

    let resolve = ["conflict", "resolve", game, "--keep-remote", "--yes"];
    assert_eq!(two.json(&resolve).0, ACTION);
    assert_eq!(two.json(&["conflict", "list", game]).1[0]["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(two.read("a").as_deref(), Some("two"));
    let (code, out) = two.json(&[&resolve[..], &["--game-closed"]].concat());
    assert_eq!((code, two.read("a").as_deref()), (0, Some("one")), "{out}");

    let restore = ["restore", game, "--snapshot", &first, "--yes"];
    assert_eq!(two.json(&restore).0, ACTION);
    assert_eq!(two.read("a").as_deref(), Some("one"));
    assert_eq!(two.json(&[&restore[..], &["--game-closed"]].concat()).0, 0);
    assert_eq!(two.read("a").as_deref(), Some("1"));
    // 從還原的版本改回最新版也會換檔
    assert_eq!(two.json(&["pull", game, "--use-remote", "--yes"]).0, ACTION);
    assert_eq!(two.read("a").as_deref(), Some("1"));
    assert_eq!(two.json(&["pull", game, "--use-remote", "--yes", "--game-closed"]).0, 0);
    assert_eq!(two.read("a").as_deref(), Some("one"));
}

/// 直接改寫裝置的本機設定，模擬離線或 NAS 換發世代。
fn set_setting(cli: &Cli, key: &str, value: &str) {
    let store = savehub_core::store::Store::open(&cli.path("data").join("client.db")).unwrap();
    store.set_setting(key, value).unwrap();
}

#[test]
fn play_and_history_options_must_be_explicit() {
    for args in [
        &["sync", "g1", "--history-token", "t"][..],
        &["sync", "--choose", "local", "--history-token", "t"],
        &["sync", "g1", "--choose", "local", "--history-token", "t", "--start-token", "s"],
        &["play", "start"],
        &["play", "pause", "g1"],
        &["play", "end", "g1", "--take-over"],
        &["game", "fix"],
    ] {
        assert_eq!(parse_args(args.iter().copied()).unwrap_err().code, exit_code::USAGE, "{args:?}");
    }
    assert!(parse_args(["play", "end", "g1", "--game-closed"]).unwrap().global.game_closed);
    for (topic, text) in [("play", "--take-over"), ("game", "game unfix"), ("sync", "--history-token")] {
        assert!(help_text(Some(topic)).contains(text), "{topic}");
    }
}

#[test]
fn playing_blocks_sync_until_the_game_is_confirmed_closed() {
    let Some((one, two, game)) = two_devices() else { return };
    let game = game.as_str();
    assert_eq!(two.json(&["pull", game, "--yes", "--game-closed"]).0, 0);
    // 開始前要確認比對結果
    assert_eq!(one.json(&["play", "start", game]).0, ACTION);
    let (code, out) = one.json(&["play", "start", game, "--yes"]);
    assert_eq!((code, &out["localOnly"], &out["preview"]["differs"]), (0, &false.into(), &false.into()), "{out}");
    let before = one.latest(game);
    one.write("a", "playing");
    assert_eq!(one.json(&["sync", game, "--yes"]).0, ACTION);
    assert_eq!(one.json(&["game", "delete", game, "--yes"]).0, ACTION);
    assert_eq!(one.latest(game), before);
    let (_, status) = one.json(&["status", game]);
    assert!(status["games"][0]["playing"]["startedAt"].is_string(), "{status}");

    // --yes 不能代替明確接管
    let (code, out) = two.json(&["play", "start", game, "--yes"]);
    assert_eq!(code, ACTION);
    assert!(out["error"].as_str().unwrap().contains("--take-over"), "{out}");
    assert_eq!(two.json(&["play", "start", game, "--yes", "--take-over"]).0, 0);

    // 被接管後仍保留自己的基準與進度；--yes 不能代替關閉遊戲
    assert_eq!(one.json(&["play", "end", game, "--yes"]).0, ACTION);
    assert_eq!(one.latest(game), before);
    let (code, out) = one.json(&["play", "end", game, "--game-closed"]);
    assert_eq!((code, &out["ended"], &out["status"]["state"]), (0, &true.into(), &"synced".into()), "{out}");
    assert_ne!(one.latest(game), before);

    // 兩台都有新進度時保留雙版本
    two.write("a", "two");
    let (code, out) = two.json(&["play", "end", game, "--game-closed"]);
    assert_eq!((code, &out["ended"], &out["status"]["state"]), (ACTION, &true.into(), &"conflict".into()), "{out}");
    assert_eq!(two.read("a").as_deref(), Some("two"));
}

#[test]
fn playing_works_offline_and_keeps_the_original_progress() {
    let Some((one, _two, game)) = two_devices() else { return };
    let server = std::env::var("SAVEHUB_TEST_URL").unwrap();
    let game = game.as_str();
    let before = one.latest(game);
    set_setting(&one, "server", "http://127.0.0.1:1");
    let (code, out) = one.json(&["play", "start", "Hades", "--yes"]);
    assert_eq!((code, &out["localOnly"], &out["preview"]["offline"]), (0, &true.into(), &true.into()), "{out}");
    one.write("a", "offline");
    let (code, out) = one.json(&["play", "end", "Hades", "--game-closed"]);
    assert_eq!((code, &out["ended"]), (exit_code::OFFLINE as i32, &true.into()), "{out}");
    set_setting(&one, "server", &server);
    assert_eq!(one.latest(game), before);
    assert_eq!(one.json(&["sync", game]).0, 0);
    assert_ne!(one.latest(game), before);
}

#[test]
fn fixed_local_version_is_never_uploaded_until_chosen() {
    let Some((one, _two, game)) = two_devices() else { return };
    let game = game.as_str();
    let before = one.latest(game);
    let (code, out) = one.json(&["game", "fix", game]);
    assert_eq!((code, &out["fixed"]), (0, &true.into()), "{out}");
    one.write("a", "fixed");
    let (code, out) = one.json(&["sync", game]);
    assert_eq!(code, ACTION);
    assert!(out["error"].as_str().unwrap().contains("game unfix"), "{out}");
    assert_eq!(one.json(&["upload", game, "--from-held"]).0, ACTION);
    assert_eq!(one.json(&["pull", game, "--use-remote", "--yes", "--game-closed"]).0, ACTION);
    assert_eq!((one.latest(game), one.read("a").as_deref()), (before.clone(), Some("fixed")));
    assert_eq!(one.json(&["backup", "list", game]).1[0]["reason"], "play");
    assert_eq!(one.json(&["status", game]).1["games"][0]["fixed"], true);

    // 解除固定只列出差異，不套用任何一邊
    let (code, out) = one.json(&["game", "unfix", game]);
    assert_eq!((code, &out["fixed"]), (0, &false.into()), "{out}");
    assert_eq!(out["preview"]["targets"]["save"]["changed"][0]["path"], "a", "{out}");
    assert_eq!(one.json(&["sync", game]).0, ACTION);
    assert_eq!(one.latest(game), before);
    assert_eq!(one.json(&["upload", game, "--from-held"]).0, 0);
    assert_ne!(one.latest(game), before);
}

/// 讓 NAS 的歷史不再接續本機記錄，並留下本機新進度 `a=mine`。
fn changed_history() -> Option<(Cli, String, String)> {
    let (one, _two, game) = two_devices()?;
    let before = one.latest(&game);
    one.write("a", "mine");
    let changed = serde_json::json!({
        "generation": "11111111-1111-4111-8111-111111111111", "revision": 9, "latest": before
    });
    set_setting(&one, &format!("history:{game}"), &changed.to_string());
    Some((one, game, before))
}

fn history_token(cli: &Cli, game: &str) -> String {
    let (code, out) = cli.json(&["sync", game, "--yes"]);
    assert_eq!((code, &out["results"][0]["status"]["state"]), (ACTION, &"historyChanged".into()), "{out}");
    let preview = &out["results"][0]["preview"];
    assert_eq!(preview["targets"]["save"]["changed"][0]["path"], "a", "{out}");
    preview["token"].as_str().unwrap().into()
}

#[test]
fn changed_nas_history_needs_a_compared_choice_before_uploading() {
    let Some((one, game, before)) = changed_history() else { return };
    let game = game.as_str();
    // 沒有看過這次比對時，一般的 --choose 不能代替選版
    for args in [
        &["sync", game, "--choose", "local", "--yes"][..],
        &["sync", game, "--choose", "local", "--history-token", "stale", "--yes"],
    ] {
        let (code, out) = one.json(args);
        assert_eq!(code, ACTION, "{args:?} {out}");
        assert_eq!(one.latest(game), before, "{args:?}");
    }
    let seen = history_token(&one, game);
    let (code, out) = one.json(&["sync", game, "--choose", "local", "--history-token", &seen]);
    assert_eq!(code, 0, "{out}");
    assert_ne!(one.latest(game), before);
    assert_eq!(one.read("a").as_deref(), Some("mine"));
}

#[test]
fn changed_nas_history_needs_the_game_closed_before_downloading() {
    let Some((one, game, before)) = changed_history() else { return };
    let game = game.as_str();
    let unseen = ["pull", game, "--choose", "remote", "--yes", "--game-closed"];
    assert_eq!(one.json(&unseen).0, ACTION);
    let seen = history_token(&one, game);
    let remote = ["sync", game, "--choose", "remote", "--history-token", &seen, "--yes"];
    assert_eq!(one.json(&remote).0, ACTION, "--yes 不能代替關閉遊戲");
    assert_eq!(one.read("a").as_deref(), Some("mine"));
    let (code, out) = one.json(&[&remote[..], &["--game-closed"]].concat());
    assert_eq!((code, one.read("a").as_deref()), (0, Some("1")), "{out}");
    assert_eq!(one.latest(game), before);
}

/// 將 `a` 換成 `half` 後中斷，留下還沒復原的紀錄。
fn crash_during_swap(cli: &Cli, game: &str) {
    use savehub_core::{backup_restore as restore, scanner};
    let store = savehub_core::store::Store::open(&cli.path("data").join("client.db")).unwrap();
    let target = scanner::Target {
        id: String::new(),
        key: "save".into(),
        kind: Kind::Directory,
        path: cli.path("save"),
        rules: scanner::Rules::new(&[], &[]).unwrap(),
    };
    let local = scanner::scan(&target, &mut scanner::HashCache::new()).unwrap();
    let mut remote = local.clone();
    let a = remote.iter_mut().find(|e| e.path == "a").unwrap();
    (a.hash, a.size) = (savehub_core::hashing::hash_bytes(b"half"), 4);
    let change = [restore::Change { target, local, remote }];
    let staged = restore::stage(&change, &mut |_, _, to| {
        fs::write(to, "half").unwrap();
        Ok(())
    })
    .unwrap();
    restore::backup(&change, "crash").unwrap();
    store.begin_apply(game, None, &restore::journal(&staged, "crash")).unwrap();
    restore::swap(&staged).unwrap();
}

#[test]
fn interrupted_swap_is_recovered_only_after_the_game_is_confirmed_closed() {
    let Some((one, _two, game)) = two_devices() else { return };
    let game = game.as_str();
    let before = one.latest(game);
    crash_during_swap(&one, game);
    for args in [
        &["sync", game, "--yes"][..],
        &["pull", game, "--yes"],
        &["sync", "--yes"],
        &["sync", game, "--game-closed"],
        &["sync", game, "--interrupted", "keep", "--yes"],
    ] {
        let (code, out) = one.json(args);
        assert_eq!((code, &out["results"][0]["status"]["state"]), (ACTION, &"recoveryRequired".into()), "{args:?} {out}");
        assert_eq!(one.read("a").as_deref(), Some("half"), "{args:?} 未確認關閉遊戲不得復原");
    }
    assert_eq!(one.input(&["watch", game, "--once", "--yes"], "").0, ACTION);
    assert_eq!(one.json(&["play", "start", game, "--yes"]).0, exit_code::GENERAL as i32);
    assert_eq!(one.read("a").as_deref(), Some("half"));
    let (code, out) = one.json(&["sync", game, "--yes", "--game-closed"]);
    assert_eq!((code, one.read("a").as_deref()), (0, Some("1")), "{out}");
    assert_eq!(one.latest(game), before);
}

#[test]
fn recovery_keeps_writes_made_after_the_interruption() {
    let Some((one, _two, game)) = two_devices() else { return };
    let game = game.as_str();
    let before = one.latest(game);
    crash_during_swap(&one, game);
    one.write("a", "played");
    // 同一次命令的 --interrupted 是在看到差異前給的，不可直接沿用
    let (code, out) = one.json(&["sync", game, "--interrupted", "restore", "--yes", "--game-closed"]);
    assert_eq!((code, &out["results"][0]["status"]["state"]), (ACTION, &"interrupted".into()), "{out}");
    assert_eq!((one.read("a").as_deref(), one.latest(game)), (Some("played"), before));
}

#[test]
fn watch_and_daemon_back_up_running_play_sessions() {
    use std::io::{BufRead, BufReader};
    let Some((one, _two, game)) = two_devices() else { return };
    let game = game.as_str();
    let before = one.latest(game);
    assert_eq!(one.json(&["play", "start", game, "--yes"]).0, 0);
    let runs = [
        (env!("CARGO_BIN_EXE_savehub"), &["watch"][..]),
        (env!("CARGO_BIN_EXE_savehubd"), &[]),
    ];
    for (i, (bin, args)) in runs.into_iter().enumerate() {
        one.write("a", &format!("playing-{i}"));
        let mut child = std::process::Command::new(bin)
            .args(args)
            .arg("--json")
            .arg("--data-dir")
            .arg(one.path("data"))
            .env("SAVEHUB_DAEMON_SOCKET", one.path("data").join("d.sock"))
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap().contains(r#""state":"playing""#)), "{bin}");
        let pid = child.id().to_string();
        assert!(std::process::Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
        lines.for_each(drop);
        assert!(child.wait().unwrap().success(), "{bin}");
        let (_, backups) = one.json(&["backup", "list", game]);
        assert_eq!((backups.as_array().unwrap().len(), &backups[0]["reason"]), (i + 1, &"play".into()), "{bin}");
    }
    assert_eq!(one.latest(game), before);
    assert!(one.json(&["status", game]).1["games"][0]["playing"].is_object());
}

#[test]
fn deleted_game_can_only_end_locally_by_full_id_and_stays_paused_after_rescue() {
    let Some((one, two, game)) = two_devices() else { return };
    let game = game.as_str();
    let before = one.latest(game);
    assert_eq!(one.json(&["play", "start", game, "--yes"]).0, 0);
    one.write("a", "unpublished");
    assert_eq!(two.json(&["game", "delete", game, "--yes"]).0, 0);
    // 另一個指令已更新快取，遊戲只剩本機綁定與遊玩紀錄。
    set_setting(&one, "games", "[]");
    let (code, out) = one.json(&["play", "status"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["games"][0]["gameId"], game, "{out}");
    assert_eq!(out["games"][0]["remoteMissing"], true, "{out}");
    assert_eq!(one.json(&["game", "list"]).1, serde_json::json!([]));
    for query in ["Hades", &game[..8]] {
        assert_ne!(one.json(&["play", "end", query, "--game-closed"]).0, 0);
    }
    assert_eq!(one.json(&["play", "end", game, "--yes"]).0, ACTION);
    let (code, out) = one.json(&["play", "end", game, "--game-closed"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["ended"], true);
    assert_eq!(out["status"]["state"], "held");
    assert_eq!(one.json(&["play", "status"]).1["games"], serde_json::json!([]));
    assert_eq!(two.json(&["game", "restore", game]).0, 0);
    assert_eq!(one.json(&["status", game]).1["games"][0]["deferred"], true);
    assert_eq!(one.json(&["backup", "list", game]).1[0]["reason"], "play");
    assert_eq!(one.json(&["sync", game]).0, ACTION);
    assert_eq!(one.read("a").as_deref(), Some("unpublished"));
    assert_eq!(one.latest(game), before);
}

#[test]
fn resume_token_requires_a_fresh_comparison_and_keeps_the_original_base() {
    let Some((one, two, game)) = two_devices() else { return };
    let game = game.as_str();
    assert_eq!(two.json(&["pull", game, "--yes", "--game-closed"]).0, 0);
    set_setting(&one, &format!("deferred:{game}"), "true");
    one.write("a", "mine");
    let compare = || {
        let (code, out) = one.json(&["sync", game, "--yes"]);
        assert_eq!(code, ACTION, "{out}");
        let preview = &out["results"][0]["preview"];
        assert_eq!(preview["targets"]["save"]["changed"][0]["path"], "a", "{out}");
        preview["token"].as_str().unwrap().to_owned()
    };
    let resume = |token: &str| one.json(&["sync", game, "--resume-token", token]);
    let first = compare();
    one.write("a", "mine again");
    assert_eq!(resume(&first).0, ACTION);
    let second = compare();
    assert_ne!(first, second);
    two.write("a", "theirs");
    assert_eq!(two.json(&["sync", game]).0, 0);
    let latest = two.latest(game);
    assert_eq!(resume(&second).0, ACTION);
    assert_eq!(one.latest(game), latest);
    assert_eq!(one.read("a").as_deref(), Some("mine again"));
    let third = compare();
    assert_ne!(second, third);
    let (code, out) = resume(&third);
    assert_eq!((code, &out["results"][0]["status"]["state"]), (ACTION, &"conflict".into()), "{out}");
    assert_eq!(one.latest(game), latest);
    assert_eq!(one.read("a").as_deref(), Some("mine again"));
    assert_ne!(resume(&third).0, 0);
}

#[test]
fn resume_token_cannot_be_combined_with_another_decision() {
    assert!(parse_args(["sync", "g1", "--resume-token", "t"]).is_ok());
    for args in [
        &["sync", "--resume-token", "t"][..],
        &["sync", "g1", "--resume-token", ""],
        &["sync", "g1", "--resume-token", "t", "--choose", "local"],
        &["sync", "g1", "--resume-token", "t", "--start-token", "s"],
        &["sync", "g1", "--resume-token", "t", "--recover-remote"],
    ] {
        assert!(parse_args(args.iter().copied()).is_err(), "{args:?}");
    }
}

#[test]
fn deferred_manual_sync_preserves_progress_offline() {
    let Some((one, _two, game)) = two_devices() else { return };
    set_setting(&one, &format!("deferred:{game}"), "true");
    set_setting(&one, "server", "http://127.0.0.1:1");
    one.write("a", "offline");
    assert_ne!(one.json(&["sync", &game]).0, 0);
    let store = savehub_core::store::Store::open(&one.path("data").join("client.db")).unwrap();
    assert_eq!(store.backups(&game).unwrap().len(), 1);
    assert_eq!(store.setting(&format!("deferred:{game}")).unwrap().as_deref(), Some("true"));
}

#[test]
fn deferred_history_empty_needs_a_separate_confirmation_and_can_finish() {
    let Some((one, game, before)) = changed_history() else { return };
    let game = game.as_str();
    set_setting(&one, &format!("deferred:{game}"), "true");
    fs::remove_file(one.path("save/a")).unwrap();
    fs::remove_file(one.path("save/old")).unwrap();
    let (code, out) = one.json(&["sync", game]);
    assert_eq!(code, ACTION, "{out}");
    let seen = out["results"][0]["preview"]["token"].as_str().unwrap();
    let (code, out) = one.json(&["sync", game, "--choose", "local", "--history-token", seen]);
    assert_eq!(code, ACTION, "{out}");
    let token = out["results"][0]["status"]["token"].as_str().unwrap();
    assert!(token.starts_with("history-"));
    assert_eq!(one.latest(game), before);
    let (code, out) = one.json(&["sync", game, "--confirm-empty-token", token]);
    assert_eq!(code, 0, "{out}");
    assert_ne!(one.latest(game), before);
}

#[test]
fn resume_token_does_not_authorize_a_swap_or_override_a_nas_rollback() {
    let Some((one, two, game)) = two_devices() else { return };
    let game = game.as_str();
    assert_eq!(two.json(&["pull", game, "--yes", "--game-closed"]).0, 0);
    set_setting(&one, &format!("deferred:{game}"), "true");
    two.write("a", "remote");
    assert_eq!(two.json(&["sync", game]).0, 0);
    let compare = || {
        let (code, out) = one.json(&["sync", game]);
        assert_eq!(code, ACTION, "{out}");
        out["results"][0]["preview"]["token"].as_str().unwrap().to_owned()
    };
    let token = compare();
    let (code, out) = one.json(&["sync", game, "--resume-token", &token, "--yes"]);
    assert_eq!((code, &out["results"][0]["status"]["state"]), (ACTION, &"staged".into()), "{out}");
    assert_eq!(one.read("a").as_deref(), Some("1"));
    set_setting(&one, &format!("deferred:{game}"), "true");
    let token = compare();
    let marker = serde_json::json!({
        "generation": "11111111-1111-4111-8111-111111111111", "revision": 9, "latest": two.latest(game)
    });
    set_setting(&one, &format!("history:{game}"), &marker.to_string());
    let (code, out) = one.json(&["sync", game, "--resume-token", &token, "--yes"]);
    assert_eq!((code, &out["results"][0]["status"]["state"]), (ACTION, &"historyChanged".into()), "{out}");
    let store = savehub_core::store::Store::open(&one.path("data").join("client.db")).unwrap();
    assert_eq!(store.setting(&format!("deferred:{game}")).unwrap().as_deref(), Some("true"));
    assert_eq!(one.read("a").as_deref(), Some("1"));
}

#[test]
fn deferred_recovery_can_keep_changes_without_resuming_sync() {
    let Some((one, _two, game)) = two_devices() else { return };
    let game = game.as_str();
    let before = one.latest(game);
    set_setting(&one, &format!("deferred:{game}"), "true");
    crash_during_swap(&one, game);
    one.write("a", "new progress");
    let (code, out) = one.json(&["sync", game, "--yes", "--game-closed"]);
    assert_eq!((code, &out["results"][0]["status"]["state"]), (ACTION, &"interrupted".into()), "{out}");
    let (code, out) = one.json(&["sync", game, "--interrupted", "keep", "--yes", "--game-closed"]);
    assert_eq!(code, 0, "{out}");
    let store = savehub_core::store::Store::open(&one.path("data").join("client.db")).unwrap();
    assert!(store.game(game).unwrap().journal.is_none());
    assert_eq!(store.setting(&format!("deferred:{game}")).unwrap().as_deref(), Some("true"));
    assert_eq!(one.read("a").as_deref(), Some("new progress"));
    assert_eq!(one.latest(game), before);
}

#[test]
fn deferred_recovery_can_restore_without_resuming_sync() {
    let Some((one, _two, game)) = two_devices() else { return };
    let game = game.as_str();
    let before = one.latest(game);
    set_setting(&one, &format!("deferred:{game}"), "true");
    crash_during_swap(&one, game);
    one.write("a", "after crash");
    let _ = one.json(&["sync", game, "--yes", "--game-closed"]);
    let (code, out) = one.json(&["sync", game, "--interrupted", "restore", "--yes", "--game-closed"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(one.read("a").as_deref(), Some("1"));
    assert_eq!(one.latest(game), before);
    let store = savehub_core::store::Store::open(&one.path("data").join("client.db")).unwrap();
    assert!(store.game(game).unwrap().journal.is_none());
    assert_eq!(store.setting(&format!("deferred:{game}")).unwrap().as_deref(), Some("true"));
    assert!(!store.backups(game).unwrap().is_empty());
}

#[test]
fn deferred_unarchive_does_not_resume_sync() {
    let Some((one, two, game)) = two_devices() else { return };
    let game = game.as_str();
    let before = one.latest(game);
    assert_eq!(one.json(&["game", "options", game, "--auto-sync", "true"]).0, 0);
    set_setting(&one, &format!("deferred:{game}"), "true");
    assert_eq!(two.json(&["game", "archive", game, "--yes"]).0, 0);
    one.write("a", "unpublished");
    let (code, out) = one.json(&["game", "unarchive", game, "--yes"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(one.latest(game), before);
    assert_eq!(one.json(&["sync", game]).0, ACTION);
}

#[test]
fn rescue_first_seen_during_pull_must_stop_before_the_requested_swap() {
    let Some((one, two, game)) = two_devices() else { return };
    let game = game.as_str();
    let server = std::env::var("SAVEHUB_TEST_URL").unwrap();
    let before = one.latest(game);
    assert_eq!(one.json(&["play", "start", game, "--yes"]).0, 0);
    one.write("a", "offline");
    set_setting(&one, "server", "http://127.0.0.1:1");
    assert_eq!(one.json(&["play", "end", game, "--game-closed"]).1["ended"], true);
    assert_eq!(two.json(&["game", "delete", game, "--yes"]).0, 0);
    assert_eq!(two.json(&["game", "restore", game]).0, 0);
    set_setting(&one, "server", &server);
    let (code, out) = one.json(&["pull", game, "--use-remote", "--yes", "--game-closed"]);
    assert_eq!(one.read("a").as_deref(), Some("offline"), "{out}");
    assert_eq!(code, ACTION, "{out}");
    assert!(out["results"][0]["preview"]["token"].is_string(), "{out}");
    assert_eq!(one.json(&["status", game]).1["games"][0]["deferred"], true);
    assert_eq!(one.latest(game), before);
}
