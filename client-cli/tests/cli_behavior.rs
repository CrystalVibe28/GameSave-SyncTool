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
use savehub_cli::watch::fingerprint_target;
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
        Some("game"),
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

    let before = fingerprint_target(&save, Kind::Directory).unwrap();
    fs::write(save.join(".savehub/backups/new"), "456").unwrap();
    assert_eq!(before, fingerprint_target(&save, Kind::Directory).unwrap());

    fs::write(save.join("save01.dat"), "abcdef").unwrap();
    assert_ne!(before, fingerprint_target(&save, Kind::Directory).unwrap());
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
        },
        command: Command::Diagnostics {
            output: Some(nested.to_str().unwrap().into()),
            confirm: true,
        },
    })
    .is_err());
    assert!(!real.join("nested").join("diag.json").exists());
}
