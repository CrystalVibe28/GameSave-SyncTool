//! SaveHub Linux CLI 命令執行與與 `savehub-core` 整合層。

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::path::{Path, PathBuf};

use savehub_core::Error as CoreError;
use savehub_core::api::{Api, Conflict, Game, Retention, Snapshot, Summary, SyncTarget, normalize_server};
use savehub_core::engine::{ConflictView, Engine, FileSource, Preview, Source, Status};
use savehub_core::manifest::{Diff, Files};
use savehub_core::scanner::Kind;
use savehub_core::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cli::{
    BackupCommand, ChooseSide, CliError, Command, ConflictChoice, ConflictCommand, DeviceCommand, GameCommand,
    GlobalOptions, InterruptedAction, Invocation, PlayCommand, RestoreSource, TargetCommand, exit_code, help_text,
};
use crate::credentials::{
    LinuxTokenStore, TokenBackend, TokenStorePreference, read_password_interactive, read_password_stdin,
    remove_token_file, resolve_login_backend,
};
use crate::diagnostics;
use crate::paths::{DataPaths, InstanceLock, default_device_name, harden_private_file, resolve_user_path};
use crate::ui;

/// CLI 執行上下文：負責 Linux 資料目錄、單實例鎖、安全憑證與 `savehub_core::Engine`。
pub struct AppContext {
    pub paths: DataPaths,
    _lock: InstanceLock,
    pub engine: Arc<Engine>,
    pub token_backend: TokenBackend,
    pub global: GlobalOptions,
}

impl AppContext {
    pub fn open(global: GlobalOptions, override_backend: Option<TokenBackend>) -> Result<Self, CliError> {
        let paths = DataPaths::resolve(global.data_dir.as_deref()).map_err(CliError::general)?;
        paths.ensure_ready().map_err(CliError::general)?;
        let lock = InstanceLock::acquire(&paths.lock_path).map_err(CliError::general)?;
        let store = Store::open(&paths.db_path)?;
        harden_private_file(&paths.db_path).map_err(CliError::general)?;

        let saved_backend = store.setting("token_store")?;
        let token_backend = override_backend.unwrap_or_else(|| TokenBackend::from_setting(saved_backend.as_deref()));
        let token_store = LinuxTokenStore::new(&paths.root, paths.token_file_path.clone(), token_backend);
        if override_backend.is_none() {
            token_store.verify_storage().map_err(CliError::auth)?;
        }

        let server = store.setting("server")?.unwrap_or_default();
        let api = Api::new(server, Box::new(token_store));
        let engine = Arc::new(Engine::new(store, api, Box::new(|| {})));
        Ok(Self {
            paths,
            _lock: lock,
            engine,
            token_backend,
            global,
        })
    }

    pub fn current_device_id(&self) -> String {
        self.engine
            .store
            .setting("device_id")
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub fn require_logged_in(&self) -> Result<(), CliError> {
        if !self.engine.api.logged_in() {
            return Err(CliError::auth(
                "尚未登入，請先執行 `savehub login --server <https://...> --username <帳號>`",
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PaginationMeta {
    total: u64,
    page: u32,
    per_page: u32,
    total_pages: u32,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotListPage {
    snapshots: Vec<Summary>,
    meta: PaginationMeta,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceInfo {
    id: String,
    name: String,
    platform: String,
    last_seen_at: String,
    created_at: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceList {
    devices: Vec<DeviceInfo>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StorageInfo {
    status: String,
    used_bytes: u64,
    free_bytes: u64,
    total_bytes: u64,
    /// 配額上限；null 表示無限制。
    #[serde(default)]
    quota_bytes: Option<u64>,
    /// 計入配額的用量；舊版 server 不提供時為 null。
    #[serde(default)]
    quota_used_bytes: Option<u64>,
}

impl StorageInfo {
    fn quota_text(&self) -> String {
        let Some(used) = self.quota_used_bytes else {
            return "伺服器未提供（版本較舊）".into();
        };
        let Some(limit) = self.quota_bytes else {
            return format!("無限制（計入配額 {}）", ui::format_bytes(used));
        };
        let text = format!(
            "已用 {} / {}，剩餘 {}",
            ui::format_bytes(used),
            ui::format_bytes(limit),
            ui::format_bytes(limit.saturating_sub(used))
        );
        if used >= limit {
            ui::warn_badge(&format!("{text} — 已達上限，新存檔無法上傳"))
        } else {
            text
        }
    }
}

enum SyncIntent {
    Sync {
        choose: Option<ChooseSide>,
        recover_remote: bool,
        confirm_empty_token: Option<String>,
        interrupted: Option<InterruptedAction>,
        start_token: Option<String>,
        history_token: Option<String>,
        resume_token: Option<String>,
    },
    Upload {
        from_held: bool,
        choose_local: bool,
        confirm_empty_token: Option<String>,
        keep_interrupted: bool,
    },
    Pull {
        use_remote: bool,
        choose_remote: bool,
        restore_interrupted: bool,
    },
}

/// 依 `Invocation` 分派執行對應命令。
pub fn execute(inv: Invocation) -> Result<(), CliError> {
    match inv.command {
        Command::Help(topic) => {
            println!("{}", help_text(topic.as_deref()));
            Ok(())
        }
        Command::Version => {
            if inv.global.json {
                ui::print_json(&json!({
                    "name": "savehub",
                    "version": env!("CARGO_PKG_VERSION"),
                }))
            } else {
                println!("savehub {}", env!("CARGO_PKG_VERSION"));
                Ok(())
            }
        }
        Command::Login {
            server,
            username,
            device_name,
            password_stdin,
            token_store,
        } => cmd_login(inv.global, server, username, device_name, password_stdin, token_store),
        Command::Logout => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_logout(&ctx)
        }
        Command::Status { game } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_status(&ctx, game.as_deref())
        }
        Command::Password => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_password(&ctx)
        }
        Command::Device(sub) => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_device(&ctx, sub)
        }
        Command::Storage => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_storage(&ctx)
        }
        Command::Options { background_kib } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_options(&ctx, background_kib)
        }
        Command::Game(sub) => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_game(&ctx, sub)
        }
        Command::Target(sub) => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_target(&ctx, sub)
        }
        Command::Sync {
            game,
            all,
            choose,
            recover_remote,
            confirm_empty_token,
            interrupted,
            start_token,
            history_token,
            resume_token,
        } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_sync_many(
                &ctx,
                game.as_deref(),
                all,
                &SyncIntent::Sync {
                    choose,
                    recover_remote,
                    confirm_empty_token,
                    interrupted,
                    start_token,
                    history_token,
                    resume_token,
                },
            )
        }
        Command::Play(sub) => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_play(&ctx, sub)
        }
        Command::Catalog(sub) => {
            let ctx = AppContext::open(inv.global, None)?;
            crate::catalog::cmd_catalog(&ctx, sub)
        }
        Command::Upload {
            game,
            all,
            from_held,
            choose_local,
            confirm_empty_token,
            keep_interrupted,
        } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_sync_many(
                &ctx,
                game.as_deref(),
                all,
                &SyncIntent::Upload {
                    from_held,
                    choose_local,
                    confirm_empty_token,
                    keep_interrupted,
                },
            )
        }
        Command::Pull {
            game,
            all,
            use_remote,
            choose_remote,
            restore_interrupted,
        } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_sync_many(
                &ctx,
                game.as_deref(),
                all,
                &SyncIntent::Pull {
                    use_remote,
                    choose_remote,
                    restore_interrupted,
                },
            )
        }
        Command::History {
            game,
            page,
            all_pages,
            status,
        } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_history(&ctx, &game, page, all_pages, &status)
        }
        Command::Backup(sub) => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_backup(&ctx, sub)
        }
        Command::Restore {
            game,
            source,
            dry_run,
            publish,
        } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_restore(&ctx, &game, source, dry_run, publish)
        }
        Command::Publish {
            game,
            snapshot_id,
            expected_latest,
        } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_publish(&ctx, &game, &snapshot_id, expected_latest.as_deref())
        }
        Command::Pin { snapshot_id, pinned } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_pin(&ctx, &snapshot_id, pinned)
        }
        Command::Note { snapshot_id, note } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_note(&ctx, &snapshot_id, &note)
        }
        Command::Export {
            game,
            snapshot_id,
            output,
        } => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_export(&ctx, &game, snapshot_id, &output)
        }
        Command::Conflict(sub) => {
            let ctx = AppContext::open(inv.global, None)?;
            cmd_conflict(&ctx, sub)
        }
        Command::Diagnostics { output, confirm } => {
            cmd_diagnostics(&inv.global, output.as_deref(), confirm)
        }
        Command::Update { check } => crate::update::run(&inv.global, check),
        Command::Watch {
            games,
            interval_secs,
            debounce_secs,
            poll_secs,
            once,
            include_disabled,
        } => {
            let ctx = AppContext::open(inv.global, None)?;
            let config = crate::watch::WatchConfig::from_cli(
                games,
                interval_secs,
                debounce_secs,
                poll_secs,
                once,
                include_disabled,
            );
            crate::watch::run(&ctx, config)
        }
        // 不開啟 AppContext：daemon 執行中時單實例鎖由它持有
        #[cfg(target_os = "linux")]
        Command::Daemon(sub) => crate::daemon::control(&inv.global, sub),
        #[cfg(not(target_os = "linux"))]
        Command::Daemon(_) => Err(CliError::general("savehubd 僅支援 Linux")),
    }
}

// ── 帳號與裝置 ────────────────────────────────

fn cmd_login(
    global: GlobalOptions,
    server: Option<String>,
    username: Option<String>,
    device_name: Option<String>,
    password_stdin: bool,
    token_store: Option<TokenStorePreference>,
) -> Result<(), CliError> {
    let pref = TokenStorePreference::from_flag_or_env(token_store).map_err(CliError::usage)?;
    let backend = resolve_login_backend(pref).map_err(CliError::general)?;

    let server = match server {
        Some(s) => s,
        None => ui::prompt_text("伺服器網址（https://...）", None)?,
    };
    let server = normalize_server(&server)?;

    let username = match username {
        Some(u) => u.trim().to_string(),
        None => ui::prompt_text("使用者名稱", None)?,
    };
    if username.is_empty() {
        return Err(CliError::usage("使用者名稱不可為空"));
    }

    let default_dev = default_device_name();
    let device_name = match device_name {
        Some(d) => d.trim().to_string(),
        None if password_stdin || !ui::is_stdin_tty() => default_dev,
        None => ui::prompt_text("裝置名稱", Some(&default_dev))?,
    };
    if device_name.is_empty() || device_name.chars().count() > 64 {
        return Err(CliError::usage("裝置名稱長度必須為 1 至 64 個字元"));
    }

    let password = if password_stdin {
        read_password_stdin().map_err(CliError::usage)?
    } else {
        read_password_interactive("密碼: ").map_err(CliError::usage)?
    };
    if password.is_empty() {
        return Err(CliError::usage("密碼不可為空"));
    }

    if backend == TokenBackend::File && !global.json {
        eprintln!(
            "注意：已依明確指定使用檔案後端（0600 權限）保存 refresh token；密碼不會被保存。"
        );
    }

    let ctx = AppContext::open(global, Some(backend))?;
    ctx.engine
        .login(&server, &username, password.as_str(), &device_name)?;
    ctx.engine.store.set_setting("token_store", backend.as_str())?;
    if backend == TokenBackend::SecretService {
        let _ = remove_token_file(&ctx.paths.token_file_path);
    }
    drop(password);

    let device_id = ctx.current_device_id();
    if ctx.global.json {
        ui::print_json(&json!({
            "loggedIn": true,
            "server": server,
            "username": username,
            "deviceId": device_id,
            "deviceName": device_name,
            "tokenStore": backend.as_str(),
            "dataDir": ctx.paths.root,
        }))
    } else {
        println!("{}", ui::ok_badge("登入成功"));
        println!("  伺服器：{server}");
        println!("  帳號：{username}");
        println!("  裝置：{device_name} ({device_id})");
        println!("  憑證後端：{}", backend.as_str());
        println!("  資料目錄：{}", ctx.paths.root.display());
        Ok(())
    }
}

fn cmd_logout(ctx: &AppContext) -> Result<(), CliError> {
    if !ui::confirm("確認登出此裝置？（本機存檔與備份會保留）", ctx.global.yes)? {
        if ctx.global.json {
            return ui::print_json(&json!({ "loggedOut": false, "cancelled": true }));
        }
        println!("已取消登出。");
        return Ok(());
    }
    ctx.engine.api.logout()?;
    // 若曾切換過後端，額外清理可能殘留的檔案 token
    let _ = remove_token_file(&ctx.paths.token_file_path);
    if ctx.global.json {
        ui::print_json(&json!({ "loggedOut": true }))
    } else {
        println!("已登出目前裝置並清除本機憑證。");
        Ok(())
    }
}

fn cmd_status(ctx: &AppContext, game_query: Option<&str>) -> Result<(), CliError> {
    let setting = |k: &str| ctx.engine.store.setting(k).ok().flatten().unwrap_or_default();
    let logged_in = ctx.engine.api.logged_in();
    let server = setting("server");
    let username = setting("username");
    let device_id = setting("device_id");
    let device_name = setting("device_name");
    let local_paths = ctx.engine.store.all_paths()?;
    let mut local_by_game: BTreeMap<String, usize> = BTreeMap::new();
    for (gid, _) in &local_paths {
        *local_by_game.entry(gid.clone()).or_default() += 1;
    }

    let (remote_games, remote_error) = if logged_in {
        match ctx.engine.api.games() {
            Ok(games) => (Some(games), None),
            Err(e) => (None, Some(e.to_string())),
        }
    } else {
        (None, None)
    };

    let filtered_games = match (game_query, remote_games.as_ref()) {
        (Some(q), Some(games)) => Some(vec![resolve_game_from_list(games, q)?]),
        (Some(_), None) => {
            return Err(CliError::offline(
                "離線或尚未登入，無法查詢指定遊戲的伺服器狀態；省略遊戲參數可檢視本機狀態",
            ));
        }
        (None, Some(games)) => Some(games.clone()),
        (None, None) => None,
    };

    if ctx.global.json {
        let mut game_rows = Vec::new();
        if let Some(games) = filtered_games {
            for g in games {
                let row = ctx.engine.store.game(&g.id)?;
                let interrupted_backup = row.journal.as_ref().and_then(|j| j.paused.clone());
                let pending_recover = row.journal.as_ref().is_some_and(|j| !j.targets.is_empty());
                game_rows.push(json!({
                    "id": g.id,
                    "name": g.name,
                    "configVersion": g.config_version,
                    "latest": g.latest,
                    "openConflictCount": g.open_conflict_count,
                    "hasMissingBlobs": g.has_missing_blobs,
                    "archivedAt": g.archived_at,
                    "boundTargets": local_by_game.get(&g.id).copied().unwrap_or(0),
                    "autoSync": row.auto_sync,
                    "backupKeep": row.backup_keep,
                    "baseSnapshotId": row.base_id,
                    "held": row.held.is_some(),
                    "fixed": ctx.engine.fixed(&g.id)?,
                    "deferred": ctx.engine.deferred(&g.id)?,
                    "playing": ctx.engine.playing(&g.id)?,
                    "conflictId": row.conflict_id,
                    "pendingUpload": row.pending.is_some(),
                    "interruptedBackupId": interrupted_backup,
                    "interruptedPendingRecover": pending_recover,
                    "awaitingStart": matches!(ctx.engine.status(&g.id), Some(Status::AwaitingStart)),
                }));
            }
        }
        return ui::print_json(&json!({
            "loggedIn": logged_in,
            "server": server,
            "username": username,
            "deviceId": device_id,
            "deviceName": device_name,
            "tokenStore": ctx.token_backend.as_str(),
            "dataDir": ctx.paths.root,
            "daemonSocket": ctx.paths.daemon_socket_path().ok(),
            "remoteError": remote_error,
            "localBoundGames": local_by_game.len(),
            "games": game_rows,
        }));
    }

    println!("登入狀態：{}", if logged_in { "已登入" } else { "未登入" });
    if !server.is_empty() {
        println!("伺服器：{server}");
    }
    if !username.is_empty() {
        println!("帳號：{username}");
    }
    if !device_name.is_empty() || !device_id.is_empty() {
        println!("裝置：{device_name} ({device_id})");
    }
    println!("憑證後端：{}", ctx.token_backend.as_str());
    println!("資料目錄：{}", ctx.paths.root.display());

    if let Some(err) = remote_error {
        println!("伺服器連線：{}", ui::warn_badge(&err));
        println!("本機已綁定遊戲數：{}", local_by_game.len());
        return Ok(());
    }

    if let Some(games) = filtered_games {
        println!();
        if games.is_empty() {
            println!("尚無遊戲。使用 `savehub game add <名稱>` 建立第一款遊戲。");
        } else {
            println!("遊戲狀態（共 {} 款）：", games.len());
            for g in games {
                let row = ctx.engine.store.game(&g.id)?;
                let bound_count = local_by_game.get(&g.id).copied().unwrap_or(0);
                let mut flags = Vec::new();
                if g.is_archived() {
                    flags.push("已封存".into());
                }
                if g.open_conflict_count > 0 || row.conflict_id.is_some() {
                    flags.push(ui::warn_badge(&format!("衝突({})", g.open_conflict_count.max(1))));
                }
                if g.has_missing_blobs {
                    flags.push(ui::warn_badge("遠端缺檔待補"));
                }
                if ctx.engine.playing(&g.id)?.is_some() {
                    flags.push("遊玩保護中".into());
                }
                if ctx.engine.deferred(&g.id)? {
                    flags.push(format!("稍後決定，請先執行 savehub sync {} 比對", g.id));
                }
                if ctx.engine.fixed(&g.id)? {
                    flags.push("已固定本機版本".into());
                } else if row.held.is_some() {
                    flags.push("本機還原保留(Held)".into());
                }
                if row.pending.is_some() {
                    flags.push("待完成上傳".into());
                }
                if row.journal.as_ref().is_some_and(|j| j.paused.is_some()) {
                    flags.push(ui::warn_badge("中斷復原待選擇(Interrupted)"));
                } else if row.journal.as_ref().is_some_and(|j| !j.targets.is_empty()) {
                    flags.push("待回復中斷替換".into());
                }
                if matches!(ctx.engine.status(&g.id), Some(Status::AwaitingStart)) {
                    flags.push(ui::warn_badge("等待首次同步"));
                }
                if bound_count == 0 {
                    flags.push("未綁定本機路徑".into());
                }
                let latest_desc = match &g.latest {
                    Some(s) => format!(
                        "{}（{}，{}）",
                        ui::format_time(s.latest_file_modified_at.as_ref()),
                        s.device_name,
                        &s.id[..s.id.len().min(8)]
                    ),
                    None => "尚無版本".into(),
                };
                let flag_text = if flags.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", flags.join(", "))
                };
                println!(
                    "  - {} ({}) | 綁定目標: {} | 最新: {}{}",
                    g.name, g.id, bound_count, latest_desc, flag_text
                );
            }
        }
    }
    Ok(())
}

fn cmd_password(ctx: &AppContext) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let current = read_password_interactive("目前密碼: ").map_err(CliError::usage)?;
    if current.is_empty() {
        return Err(CliError::usage("目前密碼不可為空"));
    }
    let next = read_password_interactive("新密碼（至少 8 字元）: ").map_err(CliError::usage)?;
    if next.as_str().len() < 8 || next.as_str().len() > 128 {
        return Err(CliError::usage("新密碼長度必須為 8 至 128 字元"));
    }
    let repeat = read_password_interactive("再輸入一次新密碼: ").map_err(CliError::usage)?;
    if next.as_str() != repeat.as_str() {
        return Err(CliError::usage("兩次輸入的新密碼不相符"));
    }
    ctx.engine.api.change_password(current.as_str(), next.as_str())?;
    drop(current);
    drop(next);
    drop(repeat);

    if ctx.global.json {
        ui::print_json(&json!({ "passwordChanged": true }))
    } else {
        println!("{}", ui::ok_badge("密碼已修改。其他裝置已登出，目前裝置維持登入。"));
        Ok(())
    }
}

fn cmd_device(ctx: &AppContext, sub: DeviceCommand) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    match sub {
        DeviceCommand::List => {
            let value = ctx.engine.api.devices()?;
            let list: DeviceList = serde_json::from_value(value).map_err(CoreError::from)?;
            let mine = ctx.current_device_id();
            if ctx.global.json {
                return ui::print_json(&list);
            }
            if list.devices.is_empty() {
                println!("目前沒有已登入裝置。");
                return Ok(());
            }
            for d in list.devices {
                let tag = if d.id == mine {
                    format!(" {}", ui::highlight("[目前裝置]"))
                } else {
                    String::new()
                };
                println!(
                    "  {} | {} | {} | 最後連線：{}{} ",
                    d.id, d.name, d.platform, d.last_seen_at, tag
                );
            }
            Ok(())
        }
        DeviceCommand::Revoke { device_id } => {
            let mine = ctx.current_device_id();
            let prompt = if device_id == mine {
                "警告：這正是目前裝置！確認撤銷並立即登出？".to_string()
            } else {
                format!("確認撤銷裝置 {device_id}？（該裝置會立即登出，本機存檔不受影響）")
            };
            if !ui::confirm(&prompt, ctx.global.yes)? {
                if ctx.global.json {
                    return ui::print_json(&json!({ "deviceId": device_id, "cancelled": true }));
                }
                println!("已取消撤銷裝置。");
                return Ok(());
            }
            ctx.engine.api.revoke_device(&device_id)?;
            if ctx.global.json {
                ui::print_json(&json!({ "revoked": device_id }))
            } else {
                println!("已撤銷裝置 {device_id}。");
                Ok(())
            }
        }
    }
}

fn cmd_storage(ctx: &AppContext) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let value = ctx.engine.api.storage()?;
    let info: StorageInfo = serde_json::from_value(value).map_err(CoreError::from)?;
    if ctx.global.json {
        return ui::print_json(&info);
    }
    let status_label = match info.status.as_str() {
        "ok" => ui::ok_badge("正常 (ok)"),
        "low_space" => ui::warn_badge("空間不足 (low_space) — 無法上傳新存檔"),
        "unavailable" => ui::warn_badge("儲存區無法使用 (unavailable) — 請檢查 NAS"),
        other => other.to_string(),
    };
    println!("伺服器儲存狀態：{status_label}");
    println!("  你的存檔占用：{}", ui::format_bytes(info.used_bytes));
    println!("  你的配額：{}", info.quota_text());
    if info.status != "unavailable" {
        println!("  NAS 剩餘空間：{}", ui::format_bytes(info.free_bytes));
        println!("  NAS 總空間：{}", ui::format_bytes(info.total_bytes));
    }
    Ok(())
}

fn cmd_options(ctx: &AppContext, background_kib: Option<u32>) -> Result<(), CliError> {
    let store = &ctx.engine.store;
    if let Some(limit) = background_kib {
        store.set_setting("background_kib", &limit.to_string())?;
    }
    let limit: u32 = match store.setting("background_kib")?.as_deref() {
        None | Some("") => 0,
        Some(saved) => saved.parse().map_err(|_| {
            CliError::general("已儲存的背景限速無效，請以 `savehub options --background-kib <KiB/s>` 重新設定")
        })?,
    };
    if ctx.global.json {
        return ui::print_json(&json!({ "backgroundKib": limit }));
    }
    println!("這台裝置的設定：");
    if limit == 0 {
        println!("  background_kib：不限速");
    } else {
        println!("  background_kib：背景同步上傳與下載合計最多 {limit} KiB/s");
    }
    Ok(())
}

// ── 遊戲管理 ──────────────────────────────────

fn cmd_game(ctx: &AppContext, sub: GameCommand) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    match sub {
        GameCommand::Add { name } => {
            if name.chars().count() > 128 {
                return Err(CliError::usage("遊戲名稱不可超過 128 個字元"));
            }
            let game = ctx.engine.api.create_game(&name)?;
            if ctx.global.json {
                ui::print_json(&game)
            } else {
                println!("已建立遊戲：{} ({})", game.name, game.id);
                println!("下一步：savehub target add {} --key save --kind directory --path <本機路徑>", game.id);
                Ok(())
            }
        }
        GameCommand::List { deleted } => {
            let games = if deleted {
                ctx.engine.api.deleted_games()?
            } else {
                ctx.engine.api.games()?
            };
            if ctx.global.json {
                return ui::print_json(&games);
            }
            if games.is_empty() {
                if deleted {
                    println!("沒有寬限期內可救回的已刪除遊戲。");
                } else {
                    println!("尚無任何遊戲。使用 `savehub game add <名稱>` 建立。");
                }
                return Ok(());
            }
            for g in games {
                if deleted {
                    println!(
                        "  {} | {} | 刪除時間：{}",
                        g.id,
                        g.name,
                        ui::format_time(g.deleted_at.as_ref())
                    );
                } else {
                    let row = ctx.engine.store.game(&g.id)?;
                    let latest = g
                        .latest
                        .as_ref()
                        .map(|s| {
                            format!(
                                "{} ({})",
                                ui::format_time(s.latest_file_modified_at.as_ref()),
                                s.device_name
                            )
                        })
                        .unwrap_or_else(|| "尚無版本".into());
                    let conflict = if g.open_conflict_count > 0 {
                        format!(" {}", ui::warn_badge(&format!("[{} 個衝突]", g.open_conflict_count)))
                    } else {
                        String::new()
                    };
                    println!(
                        "  {} | {} | 自動同步: {} | 備份保留: {} | 最新: {}{}{}",
                        g.id,
                        g.name,
                        if row.auto_sync { "開" } else { "關" },
                        row.backup_keep,
                        latest,
                        conflict,
                        if g.is_archived() { " [已封存]" } else { "" }
                    );
                }
            }
            Ok(())
        }
        GameCommand::Rename { game, name } => {
            let resolved = resolve_game(ctx, &game)?;
            if resolved.is_archived() {
                return Err(archived_error(&resolved));
            }
            let updated = ctx.engine.api.update_game(&resolved.id, &name)?;
            if ctx.global.json {
                ui::print_json(&updated)
            } else {
                println!(
                    "已將遊戲「{}」重新命名為「{}」（{}）。本機綁定與同步狀態未改變。",
                    ui::single_line(&resolved.name),
                    ui::single_line(&updated.name),
                    updated.id
                );
                Ok(())
            }
        }
        GameCommand::Archive { game } => {
            let resolved = resolve_game(ctx, &game)?;
            let prompt = format!(
                "確認封存遊戲「{}」({})？（所有裝置停止同步並變成唯讀，進行中的上傳會作廢；本機存檔與歷史保留，可隨時解封）",
                resolved.name, resolved.id
            );
            if !ui::confirm(&prompt, ctx.global.yes)? {
                if ctx.global.json {
                    return ui::print_json(&json!({
                        "gameId": resolved.id,
                        "name": resolved.name,
                        "cancelled": true,
                    }));
                }
                println!("已取消封存。");
                return Ok(());
            }
            let (game, status) = set_archived(ctx, &resolved, true)?;
            if ctx.global.json {
                return print_archive_result(&game, status.as_ref(), None);
            }
            println!(
                "已封存遊戲「{}」。要恢復同步請執行 `savehub game unarchive {}`。",
                game.name, game.id
            );
            if matches!(status, Some(Status::Archived { pending: true })) {
                println!("這台裝置有還沒同步的存檔，會留在原處，解封後才會同步。");
            }
            Ok(())
        }
        GameCommand::Unarchive { game } => {
            let resolved = resolve_game(ctx, &game)?;
            let (game, status) = set_archived(ctx, &resolved, false)?;
            let outcome = match status {
                None => {
                    if !ctx.global.json {
                        println!(
                            "已解除封存遊戲「{}」。它已關閉自動同步，請執行 `savehub sync {}` 重新比對並同步。",
                            game.name, game.id
                        );
                    }
                    None
                }
                Some(status) => {
                    if !ctx.global.json {
                        println!("已解除封存遊戲「{}」。", game.name);
                    }
                    Some(match status {
                        Status::ConfirmEmpty { keys, token } => {
                            handle_confirm_empty(ctx, &game, keys, token, false, false)?
                        }
                        Status::Held if ctx.engine.deferred(&game.id)? => {
                            finish_followup_status(ctx, &game, Status::Held, "已解除封存，仍保留兩端進度，請重新比對")?
                        }
                        status => finish_followup_status(ctx, &game, status, "解除封存後已重新比對")?,
                    })
                }
            };
            let (status, err) = outcome.map_or((None, None), |o| (Some(o.status), o.err));
            if ctx.global.json {
                print_archive_result(&game, status.as_ref(), err.as_ref())?;
                return err.map_or(Ok(()), |e| Err(e.with_json_emitted()));
            }
            err.map_or(Ok(()), Err)
        }
        GameCommand::Fix { game, fixed } => {
            let resolved = resolve_local_game(ctx, &game)?;
            let changed = ctx.engine.fixed(&resolved.id)? != fixed;
            ctx.engine.set_fixed(&resolved.id, fixed)?;
            let compared = if changed && !fixed { Some(compare_latest(ctx, &resolved)) } else { None };
            if ctx.global.json {
                let (preview, error) = match compared {
                    Some(Ok(preview)) => (preview, None),
                    Some(Err(e)) => (None, Some(e.message)),
                    None => (None, None),
                };
                return ui::print_json(&json!({
                    "gameId": resolved.id,
                    "name": resolved.name,
                    "fixed": fixed,
                    "changed": changed,
                    "preview": preview,
                    "previewError": error,
                }));
            }
            if fixed {
                println!(
                    "已固定遊戲「{}」的本機版本，暫停自動上下傳。解除請執行 `savehub game unfix {}`。",
                    resolved.name, resolved.id
                );
                return Ok(());
            }
            println!("遊戲「{}」沒有固定本機版本。這台電腦與伺服器的存檔都沒有變更。", resolved.name);
            match compared {
                Some(Ok(Some(preview))) => print_both_sides(&preview.targets, None),
                Some(Ok(None)) => println!("  伺服器目前沒有版本可比較。"),
                Some(Err(e)) => println!("  暫時無法與伺服器比較：{}", e.message),
                None => return Ok(()),
            }
            println!(
                "確認後選擇：\n - 上傳本機：savehub upload {} --from-held\n - 改用伺服器版本：savehub pull {} --use-remote",
                resolved.id, resolved.id
            );
            Ok(())
        }
        GameCommand::Delete { game } => {
            let resolved = resolve_game(ctx, &game)?;
            if ctx.engine.playing(&resolved.id)?.is_some() {
                return Err(playing_error(&resolved));
            }
            let prompt = format!(
                "確認刪除遊戲「{}」({})？（軟刪除，寬限期內可用 game restore 救回；各裝置本機存檔保留）",
                resolved.name, resolved.id
            );
            if !ui::confirm(&prompt, ctx.global.yes)? {
                if ctx.global.json {
                    return ui::print_json(&json!({
                        "gameId": resolved.id,
                        "name": resolved.name,
                        "cancelled": true,
                    }));
                }
                println!("已取消刪除。");
                return Ok(());
            }
            ctx.engine.api.delete_game(&resolved.id)?;
            if ctx.global.json {
                ui::print_json(&json!({ "deleted": resolved.id, "name": resolved.name }))
            } else {
                println!("已軟刪除遊戲「{}」({})。", resolved.name, resolved.id);
                Ok(())
            }
        }
        GameCommand::Restore { game_id } => {
            ctx.engine.api.restore_game(&game_id)?;
            if ctx.global.json {
                ui::print_json(&json!({ "restored": game_id }))
            } else {
                println!("已救回遊戲 {game_id}。");
                Ok(())
            }
        }
        GameCommand::Options {
            game,
            auto_sync,
            backup_keep,
        } => {
            let resolved = resolve_game(ctx, &game)?;
            let row = ctx.engine.store.game(&resolved.id)?;
            let new_auto = auto_sync.unwrap_or(row.auto_sync);
            let new_keep = backup_keep.unwrap_or(row.backup_keep).clamp(1, 100);
            if auto_sync.is_some() || backup_keep.is_some() {
                ctx.engine.store.set_options(&resolved.id, new_auto, new_keep)?;
            }
            if ctx.global.json {
                ui::print_json(&json!({
                    "gameId": resolved.id,
                    "name": resolved.name,
                    "autoSync": new_auto,
                    "backupKeep": new_keep,
                }))
            } else {
                println!("遊戲「{}」本機設定：", resolved.name);
                println!("  auto_sync：{}", if new_auto { "開啟" } else { "關閉" });
                println!("  backup_keep：保留最近 {new_keep} 份（已釘選除外）");
                Ok(())
            }
        }
        GameCommand::Retention {
            game,
            max_snapshots,
            keep_daily_days,
        } => {
            let resolved = resolve_game(ctx, &game)?;
            let current = ctx.engine.api.retention(&resolved.id)?;
            let updated = if max_snapshots.is_some() || keep_daily_days.is_some() {
                let next = Retention {
                    max_snapshots: max_snapshots.unwrap_or(current.max_snapshots),
                    keep_daily_days: keep_daily_days.unwrap_or(current.keep_daily_days),
                };
                ctx.engine.api.set_retention(&resolved.id, &next)?
            } else {
                current
            };
            if ctx.global.json {
                ui::print_json(&updated)
            } else {
                println!("遊戲「{}」伺服器保留策略：", resolved.name);
                println!("  maxSnapshots：{}", updated.max_snapshots);
                println!("  keepDailyDays：{} 天", updated.keep_daily_days);
                Ok(())
            }
        }
    }
}

// ── 同步目標管理 ──────────────────────────────

fn cmd_target(ctx: &AppContext, sub: TargetCommand) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    match sub {
        TargetCommand::Add { game, key, kind, path } => {
            let resolved = resolve_game(ctx, &game)?;
            let abs = resolve_user_path(&path).map_err(CliError::usage)?;
            let abs_str = abs
                .to_str()
                .ok_or_else(|| CliError::usage("本機路徑不是有效的 UTF-8 字串"))?;
            ctx.engine.add_target(&resolved.id, &key, kind, abs_str)?;
            if ctx.global.json {
                ui::print_json(&json!({
                    "gameId": resolved.id,
                    "key": key,
                    "kind": kind,
                    "path": abs_str,
                }))
            } else {
                println!(
                    "已新增並綁定同步目標「{key}」({:?}) -> {}",
                    kind,
                    abs.display()
                );
                println!("提示：執行 `savehub sync {}` 或 `savehub upload {}` 進行首次同步。", resolved.id, resolved.id);
                Ok(())
            }
        }
        TargetCommand::List { game } => {
            let resolved = resolve_game(ctx, &game)?;
            let targets = ctx.engine.api.targets(&resolved.id)?;
            let rows = ctx.engine.store.paths(&resolved.id)?;
            let mine = ctx.current_device_id();
            if ctx.global.json {
                let items: Vec<_> = targets
                    .iter()
                    .map(|t| {
                        let local_path = rows.iter().find(|r| r.target_id == t.id).map(|r| r.path.clone());
                        let linked = t
                            .bindings
                            .iter()
                            .find(|b| b.device_id == mine)
                            .map(|b| b.linked);
                        json!({
                            "id": t.id,
                            "key": t.key,
                            "kind": t.kind,
                            "localPath": local_path,
                            "linked": linked,
                            "includePatterns": t.include_patterns,
                            "excludePatterns": t.exclude_patterns,
                            "bindings": t.bindings,
                        })
                    })
                    .collect();
                return ui::print_json(&items);
            }
            if targets.is_empty() {
                println!("遊戲「{}」尚無同步目標。", resolved.name);
                return Ok(());
            }
            println!("遊戲「{}」的同步目標：", resolved.name);
            for t in targets {
                let local_path = rows
                    .iter()
                    .find(|r| r.target_id == t.id)
                    .map(|r| r.path.display().to_string())
                    .unwrap_or_else(|| "本裝置尚未綁定".into());
                let linked_label = match t.bindings.iter().find(|b| b.device_id == mine) {
                    Some(b) if b.linked => "已連結",
                    Some(_) => "待首次連結",
                    None => "未綁定",
                };
                let kind_label = match t.kind {
                    Kind::Directory => "directory",
                    Kind::File => "file",
                };
                println!("  - {} ({kind_label}) [{}] | ID: {}", t.key, linked_label, t.id);
                println!("    本機路徑：{local_path}");
                if !t.include_patterns.is_empty() {
                    println!("    include：{}", t.include_patterns.join(", "));
                }
                if !t.exclude_patterns.is_empty() {
                    println!("    exclude：{}", t.exclude_patterns.join(", "));
                }
            }
            Ok(())
        }
        TargetCommand::Bind { game, target, path } => {
            let resolved = resolve_game(ctx, &game)?;
            let targets = ctx.engine.api.targets(&resolved.id)?;
            let target = resolve_target_from_list(&targets, &target)?;
            let abs = resolve_user_path(&path).map_err(CliError::usage)?;
            let abs_str = abs
                .to_str()
                .ok_or_else(|| CliError::usage("本機路徑不是有效的 UTF-8 字串"))?;
            ctx.engine.bind(&resolved.id, &target, abs_str)?;
            if ctx.global.json {
                ui::print_json(&json!({
                    "gameId": resolved.id,
                    "targetId": target.id,
                    "key": target.key,
                    "path": abs_str,
                }))
            } else {
                println!("已將目標「{}」綁定至 {}。", target.key, abs.display());
                println!("提示：執行 `savehub sync {}` 完成首次比對與連結。", resolved.id);
                Ok(())
            }
        }
        TargetCommand::Unbind { game, target } => {
            let resolved = resolve_game(ctx, &game)?;
            let targets = ctx.engine.api.targets(&resolved.id)?;
            let target = resolve_target_from_list(&targets, &target)?;
            let prompt = format!(
                "確認解除本裝置對目標「{}」的綁定？（本機檔案與其他裝置不受影響）",
                target.key
            );
            if !ui::confirm(&prompt, ctx.global.yes)? {
                if ctx.global.json {
                    return ui::print_json(&json!({
                        "targetId": target.id,
                        "key": target.key,
                        "cancelled": true,
                    }));
                }
                println!("已取消解除綁定。");
                return Ok(());
            }
            ctx.engine.unbind(&resolved.id, &target.id)?;
            if ctx.global.json {
                ui::print_json(&json!({ "unbound": target.id, "key": target.key }))
            } else {
                println!("已解除本裝置對目標「{}」的綁定。", target.key);
                Ok(())
            }
        }
        TargetCommand::Rules {
            game,
            target,
            include,
            exclude,
        } => {
            let resolved = resolve_game(ctx, &game)?;
            let targets = ctx.engine.api.targets(&resolved.id)?;
            let target = resolve_target_from_list(&targets, &target)?;
            let next_include = include.unwrap_or_else(|| target.include_patterns.clone());
            let next_exclude = exclude.unwrap_or_else(|| target.exclude_patterns.clone());
            if target.include_patterns != next_include || target.exclude_patterns != next_exclude {
                ctx.engine
                    .update_target(&resolved.id, &target.id, &next_include, &next_exclude)?;
            }
            if ctx.global.json {
                ui::print_json(&json!({
                    "targetId": target.id,
                    "key": target.key,
                    "includePatterns": next_include,
                    "excludePatterns": next_exclude,
                }))
            } else {
                println!("目標「{}」過濾規則（所有裝置共用，排除規則不刪除既有本機檔案）：", target.key);
                println!("  include：{}", if next_include.is_empty() { "（全部）".into() } else { next_include.join(", ") });
                println!("  exclude：{}", if next_exclude.is_empty() { "（無）".into() } else { next_exclude.join(", ") });
                Ok(())
            }
        }
        TargetCommand::Remove { game, target } => {
            let resolved = resolve_game(ctx, &game)?;
            let targets = ctx.engine.api.targets(&resolved.id)?;
            let target = resolve_target_from_list(&targets, &target)?;
            let prompt = format!(
                "確認從所有裝置移除同步目標「{}」？（既有歷史版本與各裝置本機檔案皆會保留）",
                target.key
            );
            if !ui::confirm(&prompt, ctx.global.yes)? {
                if ctx.global.json {
                    return ui::print_json(&json!({
                        "targetId": target.id,
                        "key": target.key,
                        "cancelled": true,
                    }));
                }
                println!("已取消移除目標。");
                return Ok(());
            }
            ctx.engine.delete_target(&resolved.id, &target.id)?;
            if ctx.global.json {
                ui::print_json(&json!({ "deletedTarget": target.id, "key": target.key }))
            } else {
                println!("已從遊戲「{}」移除同步目標「{}」。", resolved.name, target.key);
                Ok(())
            }
        }
    }
}

/// 封存或解封，並重新讀取遊戲。沒有確認 `archivedAt` 已改變就不可回報成功。
/// 回傳的狀態是核心接著同步的結果；關閉自動同步的遊戲解封時不同步，為 None。
fn set_archived(ctx: &AppContext, game: &Game, archived: bool) -> Result<(Game, Option<Status>), CliError> {
    let action = if archived { "封存遊戲" } else { "解除封存" };
    let status = ctx
        .engine
        .set_archived(&game.id, archived)
        .map_err(|e| unsupported_or(e, action))?;
    let fresh = ctx.engine.api.game(&game.id).map_err(|e| {
        let mut err = CliError::from(e);
        err.message = format!("已送出{action}，但無法確認結果：{}", err.message);
        err
    })?;
    if fresh.is_archived() != archived {
        return Err(CliError::action_required(format!(
            "遊戲「{}」的封存狀態剛被其他裝置改變，請確認後再執行一次",
            game.name
        )));
    }
    Ok((fresh, status))
}

/// 維持原本的遊戲欄位，另外附上接著同步的結果。
fn print_archive_result(game: &Game, status: Option<&Status>, err: Option<&CliError>) -> Result<(), CliError> {
    let mut payload = serde_json::to_value(game).map_err(CoreError::from)?;
    payload["status"] = json!(status);
    if let Some(err) = err {
        payload["error"] = json!(err.message);
        payload["exitCode"] = json!(err.code);
    }
    ui::print_json(&payload)
}

// ── 同步、上傳與拉取 ──────────────────────────

struct SyncOutcome {
    status: Status,
    note: Option<String>,
    err: Option<CliError>,
    first_sync: Option<savehub_core::engine::FirstSync>,
    /// 等待選擇或套用時，改用伺服器版本後本機會有的變動；選本機時方向相反。
    preview: Option<Preview>,
}

impl SyncOutcome {
    fn ok(status: Status, note: Option<String>) -> Self {
        Self {
            status,
            note,
            err: None,
            first_sync: None,
            preview: None,
        }
    }

    fn with_err(status: Status, err: CliError) -> Self {
        Self {
            status,
            note: None,
            err: Some(err),
            first_sync: None,
            preview: None,
        }
    }
}

/// 只在查詢或結束遊玩時補查本機紀錄。清單中消失的遊戲不參與一般名稱或前綴解析。
fn play_games(ctx: &AppContext) -> Result<(Vec<Game>, bool), CliError> {
    match ctx.engine.api.games().map_err(CliError::from) {
        Ok(games) => {
            ctx.engine.store.set_setting("games", &serde_json::to_string(&games).map_err(CoreError::from)?)?;
            Ok((games, true))
        }
        Err(e) if e.code == exit_code::OFFLINE => Ok((bound_games(ctx)?, false)),
        Err(e) => Err(e),
    }
}

fn play_status(ctx: &AppContext) -> Result<(), CliError> {
    let (games, online) = play_games(ctx)?;
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for (id, _) in ctx.engine.store.all_paths()? {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(session) = ctx.engine.playing(&id)? else { continue };
        let name = games.iter().find(|g| g.id == id).map(|g| g.name.as_str());
        let missing = online.then_some(name.is_none());
        if !ctx.global.json {
            let state = match missing {
                Some(true) => "遠端已找不到遊戲，請以完整 ID 在本機結束",
                Some(false) => "遊玩保護中",
                None => "離線，無法確認遠端狀態",
            };
            println!("{id}  {}  {state}", ui::single_line(name.unwrap_or("遊玩中的遊戲")));
        }
        rows.push(json!({ "gameId": id, "name": name, "playing": session, "remoteMissing": missing }));
    }
    if ctx.global.json {
        return ui::print_json(&json!({ "games": rows }));
    }
    if rows.is_empty() {
        println!("這台裝置目前沒有遊玩中的遊戲。");
    }
    Ok(())
}

/// 開始或結束遊玩保護。離線時以快取的遊戲清單解析名稱。
fn cmd_play(ctx: &AppContext, sub: PlayCommand) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let cancelled = |game: &Game| {
        if ctx.global.json {
            return ui::print_json(&json!({ "gameId": game.id, "name": game.name, "cancelled": true }));
        }
        println!("已取消，沒有改變遊玩狀態。");
        Ok(())
    };
    match sub {
        PlayCommand::Status => play_status(ctx),
        PlayCommand::Start { game, take_over } => {
            let game = resolve_local_game(ctx, &game)?;
            let plan = ctx.engine.preview_play(&game.id).map_err(|e| game_error(&game, e))?;
            if let Some(other) = &plan.occupant
                && !take_over
            {
                let text = format!(
                    "「{}」正在遊玩這款遊戲（占用至 {}）。接管只解除占用，兩台裝置的進度可能分岔。",
                    ui::single_line(&other.device_name),
                    other.expires_at
                );
                if !ui::is_stdin_tty() {
                    return Err(CliError::action_required(format!(
                        "{text}\n確認要接管時，請加上 --take-over 重試（--yes 不能代替）。"
                    )));
                }
                if !ui::confirm(&format!("{text}\n確認接管？"), false)? {
                    return cancelled(&game);
                }
            }
            let compared = if plan.offline {
                "目前離線，尚未確認其他裝置的進度。"
            } else if plan.differs {
                "本機和伺服器的進度不同。若要使用伺服器版本，請先取消並執行 `savehub sync`。"
            } else {
                "本機進度與伺服器相同。"
            };
            let prompt = format!(
                "{compared}\n確認以這台電腦的進度開始遊玩「{}」？（到 `savehub play end` 為止，暫停上傳、下載與替換存檔）",
                game.name
            );
            if !ui::confirm(&prompt, ctx.global.yes)? {
                return cancelled(&game);
            }
            let session = ctx
                .engine
                .start_play(&game.id, &plan.token, plan.occupant.is_some())
                .map_err(|e| game_error(&game, e))?;
            let local_only = session.revision.is_none();
            if ctx.global.json {
                return ui::print_json(&json!({
                    "gameId": game.id,
                    "name": game.name,
                    "playing": session,
                    "localOnly": local_only,
                    "preview": plan,
                }));
            }
            println!("[{}] {}。{compared}", game.name, ui::ok_badge("遊玩保護中"));
            if local_only {
                println!("目前只有本機保護，伺服器尚未確認占用，其他裝置可能同時遊玩。");
            }
            println!(
                "watch 或 savehubd 執行時會每 5 分鐘備份並續期。關閉遊戲後請執行 `savehub play end {}`。",
                game.id
            );
            Ok(())
        }
        PlayCommand::End { game } => {
            let (games, _) = play_games(ctx)?;
            let id = game.trim();
            let local = !games.iter().any(|g| g.id == id)
                && ctx.engine.store.all_paths()?.iter().any(|(key, _)| key == id)
                && ctx.engine.playing(id)?.is_some();
            let found = if local {
                None
            } else {
                Some(resolve_game_from_list(&games, id).map_err(|mut e| {
                    e.message.push_str(" 若遠端已找不到遊戲，請用 savehub play status 查詢完整 ID。");
                    e
                })?)
            };
            if !ctx.global.game_closed {
                if !ui::is_stdin_tty() {
                    return Err(CliError::action_required(
                        "結束遊玩前請先完全關閉遊戲，再加上 --game-closed 重試（--yes 不能代替）。",
                    ));
                }
                let prompt = if local {
                    "我已完全關閉遊戲，確認備份後只在本機結束遊玩？救回後仍會暫停同步。"
                } else {
                    "我已完全關閉遊戲，確認結束遊玩？（先備份本機，再與伺服器比對並同步）"
                };
                if !ui::confirm(prompt, false)? {
                    if let Some(game) = found.as_ref() {
                        return cancelled(game);
                    }
                    if ctx.global.json {
                        return ui::print_json(&json!({ "gameId": id, "cancelled": true }));
                    }
                    println!("已取消，沒有改變遊玩狀態。");
                    return Ok(());
                }
            }
            let Some(game) = found else {
                ctx.engine.end_play_local(id)?;
                if ctx.global.json {
                    return ui::print_json(&json!({
                        "gameId": id, "ended": true, "localOnly": true,
                        "status": Status::Held, "error": null, "exitCode": 0,
                    }));
                }
                println!("[{id}] 已在本機結束遊玩。救回後仍暫停同步，請重新比對。");
                return Ok(());
            };
            let status = ctx.engine.end_play(&game.id)?;
            let outcome = finish_followup_status(ctx, &game, status, "已結束遊玩")?;
            if ctx.global.json {
                ui::print_json(&json!({
                    "gameId": game.id,
                    "name": game.name,
                    "ended": true,
                    "status": outcome.status,
                    "error": outcome.err.as_ref().map(|e| &e.message),
                    "exitCode": outcome.err.as_ref().map_or(0, |e| e.code),
                }))?;
                return outcome.err.map_or(Ok(()), |e| Err(e.with_json_emitted()));
            }
            outcome.err.map_or(Ok(()), Err)
        }
    }
}

fn playing_error(game: &Game) -> CliError {
    CliError::action_required(format!(
        "遊戲「{}」正在遊玩保護中，這項操作沒有執行。請先完全關閉遊戲，再執行 `savehub play end {}`。",
        game.name, game.id
    ))
}

fn recovery_error(game: &Game) -> CliError {
    CliError::action_required(format!(
        "遊戲「{}」上次換檔中斷，尚未復原，已暫停同步。\n\
         請完全關閉遊戲，再執行 `savehub sync {} --game-closed --yes` 復原（--yes 不能單獨代替）。",
        game.name, game.id
    ))
}

fn history_error(game: &Game) -> CliError {
    CliError::action_required(format!(
        "無法確認遊戲「{}」的 NAS 版本歷史（NAS 可能還原過備份），已停止自動寫入並保留本機。\n\
         請執行 `savehub sync {}` 比對兩邊並重新選版。",
        game.name, game.id
    ))
}

/// 本機改成伺服器最新版時的變動；伺服器沒有版本時為 None。
fn compare_latest(ctx: &AppContext, game: &Game) -> Result<Option<Preview>, CliError> {
    let Some(latest) = ctx.engine.api.game(&game.id)?.latest else {
        return Ok(None);
    };
    Ok(Some(ctx.engine.preview(&game.id, &Source::Snapshot { id: latest.id })?))
}

fn print_both_sides(targets: &BTreeMap<String, Diff>, keys: Option<&[String]>) {
    println!("  若改用伺服器版本，這台電腦會先備份，並有以下變動：");
    ui::print_diff_keys(targets, keys, false);
    println!("  若保留這台電腦的存檔並上傳，伺服器最新版會有以下變動（其他裝置之後也會跟進）：");
    ui::print_diff_keys(targets, keys, true);
}

/// 換檔中斷後的復原同樣會改寫存檔，確認遊戲已關閉後才執行。復原後若仍混有其他變更，另行列出差異再選擇。
fn handle_recovery(ctx: &AppContext, game: &Game) -> Result<SyncOutcome, CliError> {
    let prompt = format!("確認復原遊戲「{}」上次中斷的換檔？（中斷後的新寫入會保留）", game.name);
    match confirm_swap(ctx, &prompt) {
        Ok(true) => {}
        Ok(false) => return Ok(SyncOutcome::with_err(Status::RecoveryRequired, recovery_error(game))),
        Err(e) => return Ok(SyncOutcome::with_err(Status::RecoveryRequired, e)),
    }
    let next = ctx.engine.recover_confirmed(&game.id)?;
    finish_followup_status(ctx, game, next, "已復原上次中斷的換檔")
}

/// NAS 回退、換發世代或版本關係不明時，列出兩邊差異後才選版。
/// `seen` 是使用者先前看到的比對；只有 `--choose` 而沒有它時，不代表已比對過這次的變動。
fn handle_history(
    ctx: &AppContext,
    game: &Game,
    choose: Option<ChooseSide>,
    seen: Option<&str>,
) -> Result<SyncOutcome, CliError> {
    let history = ctx.engine.preview_history(&game.id).map_err(|e| game_error(game, e))?;
    if !ctx.global.json {
        println!(
            "[{}] {}",
            game.name,
            ui::warn_badge("無法確認 NAS 版本歷史（NAS 可能還原過備份），已停止自動寫入")
        );
        println!("  伺服器目前最新版：{}", history.latest_id.as_deref().unwrap_or("無"));
        print_both_sides(&history.targets, None);
    }
    let has_remote = history.latest_id.is_some();
    let preview = Preview {
        token: history.token,
        targets: history.targets,
    };
    let stop = |message: String, preview| {
        let mut outcome = SyncOutcome::with_err(Status::HistoryChanged, CliError::action_required(message));
        outcome.preview = Some(preview);
        Ok(outcome)
    };
    let retry = |side: &str| format!("savehub sync {} --choose {side} --history-token {}", game.id, preview.token);
    let side = match (choose, seen) {
        (Some(side), Some(seen)) if seen == preview.token => Some(side),
        (_, Some(_)) => {
            return stop("比對之後本機或伺服器又有變動，沒有寫入任何一邊，請重新確認差異".into(), preview);
        }
        _ if ctx.global.json => None,
        _ => {
            let mut options = vec![("local", "保留這台電腦的存檔並重新上傳")];
            if has_remote {
                options.push(("remote", "使用伺服器的存檔（須先關閉遊戲，會先備份這台電腦的存檔）"));
            }
            match ui::prompt_choice("比對後請選擇（取消則暫時不同步）：", &options)?.as_deref() {
                Some("local") => Some(ChooseSide::Local),
                Some("remote") => Some(ChooseSide::Remote),
                _ => None,
            }
        }
    };
    let Some(side) = side else {
        let mut message = format!(
            "遊戲「{}」需要重新選版，選擇前兩邊都不會變更。比對後請執行：\n - 保留本機並重新上傳：{}",
            game.name,
            retry("local")
        );
        if has_remote {
            message += &format!("\n - 使用伺服器版本：完全關閉遊戲後，{} --game-closed", retry("remote"));
        }
        return stop(message, preview);
    };
    let use_remote = side == ChooseSide::Remote;
    if use_remote && !confirm_swap(ctx, "確認先備份本機存檔，並改用伺服器版本？")? {
        return stop("已取消，這台電腦與伺服器的存檔都沒有變更".into(), preview);
    }
    let next = ctx.engine.choose_history(&game.id, &preview.token, use_remote)?;
    if let Status::ConfirmEmpty { keys, token } = next {
        return handle_confirm_empty(ctx, game, keys, token, false, false);
    }
    let note = if use_remote {
        "已備份本機並改用伺服器版本"
    } else {
        "已保留本機並重新上傳"
    };
    finish_followup_status(ctx, game, next, note)
}

fn cmd_sync_many(
    ctx: &AppContext,
    game_query: Option<&str>,
    all: bool,
    intent: &SyncIntent,
) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let games = if let Some(query) = game_query {
        vec![resolve_local_game(ctx, query)?]
    } else {
        let all_remote = ctx.engine.api.games()?;
        if all {
            all_remote
        } else {
            // 未指定遊戲時，僅同步本機已綁定路徑的遊戲，避免對未綁定遊戲洗版
            let bound_ids: HashSet<String> = ctx
                .engine
                .store
                .all_paths()?
                .into_iter()
                .map(|(gid, _)| gid)
                .collect();
            let bound_games: Vec<Game> = all_remote
                .into_iter()
                .filter(|g| bound_ids.contains(&g.id))
                .collect();
            if bound_games.is_empty() {
                if ctx.global.json {
                    return ui::print_json(&json!({ "results": [], "error": null, "exitCode": 0 }));
                }
                println!("目前沒有已綁定本機路徑的遊戲。請先使用 `savehub target add` 或 `savehub target bind`。");
                return Ok(());
            }
            bound_games
        }
    };

    let multi = games.len() > 1;
    let mut failed_count = 0usize;
    let mut json_results = Vec::new();
    let mut worst_err: Option<CliError> = None;

    for game in games {
        let batch = game_query.is_none();
        let mut result = if batch && game.is_archived() {
            None
        } else {
            Some(sync_single_game(ctx, &game, intent, !batch))
        };
        // 取得清單後才被封存時，核心會停在封存狀態
        if matches!(ctx.engine.status(&game.id), Some(Status::Archived { .. })) {
            result = match result {
                Some(Ok(outcome)) if !batch => Some(Ok(SyncOutcome {
                    err: Some(archived_error(&game)),
                    ..outcome
                })),
                Some(Err(_)) if !batch => Some(Err(archived_error(&game))),
                _ => None,
            };
        }
        // 封存是使用者的決定，整批同步時略過而不算失敗；明確指定時才回報
        let Some(result) = result else {
            if ctx.global.json {
                json_results.push(json!({
                    "gameId": game.id,
                    "name": game.name,
                    "archived": true,
                    "note": "已封存，略過同步",
                    "exitCode": 0,
                }));
            } else {
                println!("[{}] 已封存，略過同步。", game.name);
            }
            continue;
        };
        match result {
            Ok(outcome) => {
                if ctx.global.json {
                    let mut entry = json!({
                        "gameId": game.id,
                        "name": game.name,
                        "status": outcome.status,
                        "note": outcome.note,
                        "error": outcome.err.as_ref().map(|e| &e.message),
                        "exitCode": outcome.err.as_ref().map(|e| e.code).unwrap_or(0),
                    });
                    if let Some(first_sync) = outcome.first_sync {
                        entry["firstSync"] = json!(first_sync);
                    }
                    if let Some(preview) = outcome.preview {
                        entry["preview"] = json!(preview);
                    }
                    json_results.push(entry);
                } else if multi && let Some(ref err) = outcome.err {
                    eprintln!("[{}] {}", game.name, err.message);
                }
                if let Some(err) = outcome.err {
                    failed_count += 1;
                    if worst_err.as_ref().is_none_or(|cur| err.code > cur.code) {
                        worst_err = Some(err);
                    }
                }
            }
            Err(err) => {
                failed_count += 1;
                if ctx.global.json {
                    json_results.push(json!({
                        "gameId": game.id,
                        "name": game.name,
                        "error": err.message,
                        "exitCode": err.code,
                    }));
                } else if multi {
                    eprintln!("[{}] {}", game.name, err.message);
                }
                if worst_err.as_ref().is_none_or(|cur| err.code > cur.code) {
                    worst_err = Some(err);
                }
            }
        }
    }

    if ctx.global.json {
        ui::print_json(&json!({
            "results": json_results,
            "error": worst_err.as_ref().map(|e| &e.message),
            "exitCode": worst_err.as_ref().map_or(0, |e| e.code),
        }))?;
    }
    if let Some(err) = worst_err {
        if ctx.global.json {
            return Err(err.with_json_emitted());
        }
        if multi {
            return Err(CliError {
                code: err.code,
                message: format!("共 {failed_count} 款遊戲需要處理或同步失敗"),
                json_emitted: false,
            });
        }
        return Err(err);
    }
    Ok(())
}

fn sync_single_game(
    ctx: &AppContext,
    game: &Game,
    intent: &SyncIntent,
    allow_start_prompt: bool,
) -> Result<SyncOutcome, CliError> {
    if game.is_archived() {
        return Err(archived_error(game));
    }
    if let SyncIntent::Sync {
        choose,
        history_token: Some(seen),
        ..
    } = intent
    {
        return handle_history(ctx, game, *choose, Some(seen));
    }
    let explicit_empty_token = match intent {
        SyncIntent::Sync { confirm_empty_token, .. } | SyncIntent::Upload { confirm_empty_token, .. } => {
            confirm_empty_token.as_deref()
        }
        SyncIntent::Pull { .. } => None,
    };
    let resume = match intent {
        SyncIntent::Sync { resume_token, .. } => resume_token.as_deref(),
        _ => None,
    };
    // NAS 選版本身的二次清空確認由 confirm_history 重新驗證，不能導回一般恢復預覽。
    let confirming_history = explicit_empty_token.is_some_and(|token| token.starts_with("history-"));
    if resume.is_some() || (!confirming_history
        && ctx.engine.deferred(&game.id)?
        && ctx.engine.playing(&game.id)?.is_none()
        && !ctx.engine.fixed(&game.id)?
        && ctx.engine.store.game(&game.id)?.journal.is_none())
    {
        if let Some(outcome) = review_deferred(ctx, game, resume)? {
            return Ok(outcome);
        }
    }
    let start_token = match intent {
        SyncIntent::Sync { start_token, .. } => start_token.as_deref(),
        _ => None,
    };
    let (initial, was_confirm_empty) = if let Some(seen) = start_token {
        let row = ctx.engine.store.game(&game.id)?;
        if !row.awaiting_start || ctx.engine.store.paths(&game.id)?.is_empty() {
            return Err(CliError::usage(
                "--start-token 只用於套用清單規則後、等待首次同步的遊戲",
            ));
        }
        let status = ctx
            .engine
            .start_first_sync(&game.id, seen)
            .map_err(|err| map_start_first_sync_err(game, err))?;
        (status, false)
    } else if let Some(seen) = explicit_empty_token {
        (ctx.engine.sync_confirm_empty(&game.id, seen)?, true)
    } else if matches!(intent, SyncIntent::Upload { from_held: true, .. })
        && !ctx.engine.fixed(&game.id)?
        && ctx.engine.store.game(&game.id)?.held.is_some()
    {
        if ctx.engine.store.game(&game.id)?.awaiting_start {
            return Err(CliError::action_required(format!(
                "遊戲「{}」正在等待開始首次同步，不會上傳還原版本。請先執行 `savehub sync {}` 檢視預覽，再以 `--start-token <TOKEN>` 明確開始。",
                game.name, game.id
            )));
        }
        (ctx.engine.upload_held(&game.id)?, false)
    } else {
        (ctx.engine.sync_repair(&game.id)?, false)
    };

    handle_sync_status(ctx, game, initial, intent, was_confirm_empty, allow_start_prompt)
}

/// 只有使用者確認過當下的兩端內容時才回傳 None，讓呼叫端繼續同步。
fn review_deferred(
    ctx: &AppContext,
    game: &Game,
    resume: Option<&str>,
) -> Result<Option<SyncOutcome>, CliError> {
    match ctx.engine.review_resume(&game.id, resume) {
        Ok(None) => Ok(None),
        Ok(Some(plan)) => {
            if !ctx.global.json {
                println!("[{}] 稍後決定，仍暫停同步。伺服器最新版為 {}", game.name, plan.latest_id.as_deref().unwrap_or("無"));
                print_both_sides(&plan.targets, None);
            }
            let reason = if resume.is_some() { "確認碼已失效，請重新比對。" } else { "" };
            let mut outcome = SyncOutcome::with_err(Status::Held, CliError::action_required(format!(
                "{reason}已保留兩邊進度。確認差異後可恢復同步，沿用原基準判斷分岔。\nsavehub sync {} --resume-token {}",
                game.id, plan.token
            )));
            outcome.preview = Some(Preview { token: plan.token, targets: plan.targets });
            Ok(Some(outcome))
        }
        Err(CoreError::HistoryChanged) => handle_history(ctx, game, None, None).map(Some),
        Err(e) => Err(game_error(game, e)),
    }
}

fn handle_sync_status(
    ctx: &AppContext,
    game: &Game,
    status: Status,
    intent: &SyncIntent,
    was_confirm_empty_attempt: bool,
    allow_start_prompt: bool,
) -> Result<SyncOutcome, CliError> {
    match status {
        Status::Synced => {
            let refreshed = ctx.engine.api.game(&game.id).ok();
            let latest_id = refreshed
                .as_ref()
                .and_then(|g| g.latest.as_ref())
                .map(|s| s.id.as_str())
                .unwrap_or("無");
            if !ctx.global.json {
                println!(
                    "[{}] {}（最新版：{}）",
                    game.name,
                    ui::ok_badge("已同步"),
                    latest_id
                );
            }
            Ok(SyncOutcome::ok(Status::Synced, None))
        }
        Status::NoTargets => {
            if !ctx.global.json {
                println!(
                    "[{}] 尚未設定任何本機同步目標。使用 `savehub target add` 或 `savehub target bind`。",
                    game.name
                );
            }
            Ok(SyncOutcome::ok(Status::NoTargets, Some("尚未設定同步目標".into())))
        }
        Status::AwaitingStart => handle_awaiting_start(ctx, game, intent, allow_start_prompt),
        Status::Offline { pending } => Ok(SyncOutcome::with_err(
            Status::Offline { pending },
            CliError::offline(if pending {
                format!(
                    "遊戲「{}」目前離線，本機有未上傳變更；恢復連線後請再執行同步。",
                    game.name
                )
            } else {
                format!("遊戲「{}」目前離線，無法連線至伺服器。", game.name)
            }),
        )),
        Status::RecoveryRequired => handle_recovery(ctx, game),
        Status::HistoryChanged => handle_history(ctx, game, None, None),
        active @ Status::Playing { .. } => Ok(SyncOutcome::with_err(active, playing_error(game))),
        Status::Held if ctx.engine.fixed(&game.id)? => Ok(SyncOutcome::with_err(
            Status::Held,
            CliError::action_required(format!(
                "遊戲「{}」已固定本機版本，只備份本機進度，不上傳也不下載。解除固定並比較差異：savehub game unfix {}",
                game.name, game.id
            )),
        )),
        // 核心可能在這次同步才發現遊戲已救回。先前的 pull 選項不能授權替換。
        Status::Held if ctx.engine.deferred(&game.id)? => review_deferred(ctx, game, None)?
            .ok_or_else(|| CliError::action_required("同步狀態已變更，請重新比對")),
        Status::Held => {
            if matches!(intent, SyncIntent::Pull { use_remote: true, .. }) {
                let st = back_to_latest(ctx, game, None)?;
                return finish_followup_status(ctx, game, st, "已改回伺服器最新版");
            }
            Ok(SyncOutcome::with_err(
                Status::Held,
                CliError::action_required(format!(
                    "遊戲「{}」目前為本機還原保留狀態（Held），為保護還原進度已暫停自動同步。\n\
                     - 若要將這份存檔上傳為新版本：savehub upload {} --from-held\n\
                     - 若要放棄還原並改回伺服器最新版：savehub pull {} --use-remote",
                    game.name, game.id, game.id
                )),
            ))
        }
        Status::Interrupted { backup_id } => {
            let explicit_action = match intent {
                SyncIntent::Sync { interrupted, .. } => *interrupted,
                SyncIntent::Upload {
                    keep_interrupted: true, ..
                } => Some(InterruptedAction::KeepCurrent),
                SyncIntent::Pull {
                    restore_interrupted: true, ..
                } => Some(InterruptedAction::RestoreSafe),
                _ => None,
            };
            handle_interrupted(ctx, game, backup_id, explicit_action)
        }
        Status::Staged { .. } | Status::Choose { .. } => {
            let explicit_side = match intent {
                SyncIntent::Sync { choose, .. } => *choose,
                SyncIntent::Upload { choose_local: true, .. } => Some(ChooseSide::Local),
                // 拉取就是要套用已下載的新版；是否替換仍要另外確認
                SyncIntent::Pull { .. } if matches!(status, Status::Staged { .. }) => Some(ChooseSide::Remote),
                SyncIntent::Pull {
                    use_remote,
                    choose_remote,
                    ..
                } if *use_remote || *choose_remote => Some(ChooseSide::Remote),
                _ => None,
            };
            handle_choose(ctx, game, status, explicit_side)
        }
        Status::ConfirmEmpty { keys, token } => {
            let allow_recover = matches!(
                intent,
                SyncIntent::Sync { recover_remote: true, .. } | SyncIntent::Pull { use_remote: true, .. }
            );
            handle_confirm_empty(ctx, game, keys, token, allow_recover, was_confirm_empty_attempt)
        }
        Status::Conflict { conflict_id } => report_conflict_status(ctx, game, conflict_id),
        Status::MissingBlobs { message } => report_missing_blobs_status(ctx, game, message),
        Status::Error { message } => Ok(SyncOutcome::with_err(
            Status::Error {
                message: message.clone(),
            },
            sync_error_cli(&game.name, &message),
        )),
        status @ Status::Syncing { .. } => Ok(SyncOutcome::ok(status, None)),
        Status::Archived { pending } => Ok(SyncOutcome::with_err(
            Status::Archived { pending },
            archived_error(game),
        )),
    }
}

/// 套用清單規則後等待使用者明確開始。`watch`、`savehubd`、`upload`、`pull` 與整批 `sync` 都不會代替使用者開始。
fn handle_awaiting_start(
    ctx: &AppContext,
    game: &Game,
    intent: &SyncIntent,
    allow_start_prompt: bool,
) -> Result<SyncOutcome, CliError> {
    let preview = match ctx.engine.first_sync(&game.id) {
        Ok(preview) => preview,
        Err(CoreError::Network(msg)) => {
            return Err(CliError::offline(format!(
                "遊戲「{}」等待確認後才開始首次同步，目前離線無法產生預覽（{msg}）；恢復連線後請執行 `savehub sync {}`。",
                game.name, game.id
            )));
        }
        Err(err) => return Err(map_start_first_sync_err(game, err)),
    };
    if !ctx.global.json {
        print_first_sync(game, &preview);
    }
    let can_prompt = allow_start_prompt && matches!(intent, SyncIntent::Sync { start_token: None, .. });
    // 只有明確指定單款遊戲的 `savehub sync <遊戲>` 可在互動終端機詢問；`--yes` 絕不能代替這次獨立同意。
    if can_prompt && !ctx.global.json && ui::is_stdin_tty() {
        if ui::confirm("確認依上述預覽開始首次同步？", false)? {
            let status = ctx
                .engine
                .start_first_sync(&game.id, &preview.token)
                .map_err(|err| map_start_first_sync_err(game, err))?;
            return handle_sync_status(ctx, game, status, intent, false, false);
        }
        return Ok(SyncOutcome::with_err(
            Status::AwaitingStart,
            CliError::action_required(format!(
                "遊戲「{}」仍等待開始首次同步；未同意前不會上傳或下載。",
                game.name
            )),
        ));
    }
    let mut outcome = awaiting_start_outcome(game);
    outcome.note = Some(format!(
        "預覽 token：{}；內容未變時可另一次執行 savehub sync {} --start-token {}",
        preview.token, game.id, preview.token
    ));
    outcome.first_sync = Some(preview);
    Ok(outcome)
}

fn map_start_first_sync_err(game: &Game, err: CoreError) -> CliError {
    match &err {
        CoreError::Invalid(msg) if msg.contains("請重新確認後再開始") => CliError::action_required(format!(
            "{msg}。請重新執行 `savehub sync {}` 取得新的預覽 token。",
            game.id
        )),
        CoreError::Invalid(msg) if msg.contains("沒有等待開始首次同步") => CliError::usage(msg.clone()),
        CoreError::Invalid(msg) if msg.contains("中斷") || msg.contains("衝突") => {
            CliError::action_required(msg.clone())
        }
        _ => game_error(game, err),
    }
}

fn print_first_sync(game: &Game, preview: &savehub_core::engine::FirstSync) {
    println!(
        "[{}] 已套用清單規則，等待你確認後才開始首次同步。開始前不會上傳或下載。",
        game.name
    );
    if preview.held {
        println!("  目前為本機還原保留狀態（Held）：開始後只會解除等待並維持 Held，不會立即上傳或下載。");
    }
    for target in &preview.targets {
        println!(
            "  - {} | {} | {} 個檔案 / {} | 開始後：{}",
            target.key,
            target.path.display(),
            target.files,
            ui::format_bytes(target.bytes),
            first_sync_action_label(target.action)
        );
    }
    if !preview.unbound.is_empty() {
        println!(
            "  尚未在這台裝置設定位置、不會納入這次同步：{}",
            preview.unbound.join("、")
        );
    }
    println!("  預覽 token：{}", preview.token);
    println!(
        "  內容未變時可另一次執行：savehub sync {} --start-token {}",
        game.id, preview.token
    );
}

fn first_sync_action_label(action: savehub_core::engine::FirstSyncAction) -> &'static str {
    match action {
        savehub_core::engine::FirstSyncAction::None => "無需傳輸",
        savehub_core::engine::FirstSyncAction::Upload => "上傳本機",
        savehub_core::engine::FirstSyncAction::Download => "下載遠端到暫存區，確認關閉遊戲後才套用",
        savehub_core::engine::FirstSyncAction::Choose => "需選擇本機或遠端",
        savehub_core::engine::FirstSyncAction::ConfirmEmpty => "本機為空，需確認是否清空遠端",
        savehub_core::engine::FirstSyncAction::Conflict => "雙方皆有變更，將上傳本機建立衝突版本",
    }
}

fn awaiting_start_outcome(game: &Game) -> SyncOutcome {
    SyncOutcome::with_err(
        Status::AwaitingStart,
        CliError::action_required(format!(
            "遊戲「{}」已套用清單規則，等待你確認後才開始首次同步；在那之前不會上傳或下載。\n\
             請先執行 `savehub sync {}` 檢視預覽，再以 `--start-token <TOKEN>` 明確開始。",
            game.name, game.id
        )),
    )
}

fn report_missing_blobs_status(
    ctx: &AppContext,
    game: &Game,
    message: String,
) -> Result<SyncOutcome, CliError> {
    if !ctx.global.json {
        println!(
            "[{}] {}：{message}",
            game.name,
            ui::warn_badge("伺服器缺少部分存檔（遠端缺檔待補）")
        );
        println!(
            "提示：請於保有完整存檔且已綁定路徑的裝置執行 `savehub sync {}` 以自動補傳遺失的檔案。",
            game.id
        );
    }
    let err_msg = format!("遊戲「{}」伺服器缺少部分存檔：{message}", game.name);
    Ok(SyncOutcome::with_err(
        Status::MissingBlobs { message },
        CliError::action_required(err_msg),
    ))
}

fn report_conflict_status(
    ctx: &AppContext,
    game: &Game,
    conflict_id: String,
) -> Result<SyncOutcome, CliError> {
    let view = ctx.engine.conflict(&conflict_id)?;
    if !ctx.global.json {
        println!("[{}] {}", game.name, ui::warn_badge("偵測到跨裝置同步衝突"));
        println!("兩份存檔皆已保存在伺服器，選擇要保留的版本前將暫停同步。\n");
        ui::print_conflict(&view, &ctx.current_device_id());
        println!();
        println!("請執行以下任一命令解決衝突：");
        println!("  savehub conflict resolve {} {} --keep-local", game.id, conflict_id);
        println!("  savehub conflict resolve {} {} --keep-remote", game.id, conflict_id);
    }
    let msg = format!(
        "遊戲「{}」存在未解決衝突（{conflict_id}），請使用 `savehub conflict resolve` 處理",
        game.name
    );
    Ok(SyncOutcome::with_err(
        Status::Conflict { conflict_id },
        CliError::action_required(msg),
    ))
}

/// 處理替換存檔中斷且回復後仍混入其他變更的暫停狀態（`Status::Interrupted`）。
/// 沒有備份與伺服器最新版時，使用 `Engine::preview_current` 列出目前本機檔案供 `keep_interrupted` 確認。
fn handle_interrupted(
    ctx: &AppContext,
    game: &Game,
    backup_id: Option<String>,
    explicit_action: Option<InterruptedAction>,
) -> Result<SyncOutcome, CliError> {
    let refreshed = ctx.engine.api.game(&game.id).ok();
    let latest_id = refreshed
        .as_ref()
        .and_then(|g| g.latest.as_ref())
        .or(game.latest.as_ref())
        .map(|s| s.id.clone());

    let (source, when): (Option<Source>, &str) = match (backup_id.as_deref(), latest_id) {
        (Some(id), _) => (Some(Source::Backup { id: id.to_string() }), "中斷前備份"),
        (None, Some(id)) => (Some(Source::Snapshot { id }), "伺服器最新版"),
        (None, None) => (None, ""),
    };

    let preview = match &source {
        Some(src) => ctx.engine.preview(&game.id, src)?,
        None => ctx.engine.preview_current(&game.id)?,
    };
    if !ctx.global.json {
        println!(
            "[{}] {}",
            game.name,
            ui::warn_badge("上次更新存檔時中斷，檔案可能又有變動，已暫停同步")
        );
        if source.is_some() {
            println!("目前的存檔可能新舊混合；請先關閉遊戲並確認以下差異（與{when}相比，標示為改回去時的變動）：");
        } else {
            println!(
                "目前的存檔可能新舊混合，且沒有備份或伺服器版本可比較；請先關閉遊戲並確認這台電腦目前的檔案："
            );
        }
        ui::print_diff(&preview.targets);
    }

    let action = match explicit_action {
        Some(InterruptedAction::RestoreSafe) if source.is_none() => {
            return Ok(SyncOutcome::with_err(
                Status::Interrupted { backup_id },
                CliError::action_required(format!(
                    "遊戲「{}」目前沒有中斷前備份或伺服器最新版可供還原；\n\
                     請先於遊戲中確認目前本機檔案可正常讀取後，改用 `savehub sync {} --interrupted keep` 繼續同步。",
                    game.name, game.id
                )),
            ));
        }
        Some(act) => {
            if !ctx.global.json {
                // 改回安全版本會換檔，在下方統一確認
                if act == InterruptedAction::KeepCurrent
                    && !ui::confirm(
                        "確認使用目前的本機存檔繼續同步？（請先在遊戲中確認它可正常讀取）",
                        ctx.global.yes,
                    )?
                {
                    return Ok(SyncOutcome::with_err(
                        Status::Interrupted { backup_id },
                        CliError::action_required("使用者已取消中斷復原處理"),
                    ));
                }
            } else if !ctx.global.yes {
                return Ok(SyncOutcome::with_err(
                    Status::Interrupted { backup_id },
                    CliError::action_required("JSON 非互動模式處理中斷復原狀態時，請明確加上 --yes"),
                ));
            }
            act
        }
        None if !ctx.global.json => {
            let restore_label = format!("改回{when}的存檔（推薦，避免新舊混合）");
            let keep_label = "使用目前的本機存檔繼續同步（請先在遊戲中確認可正常讀取）";
            let options: Vec<(&str, &str)> = if source.is_some() {
                vec![("restore", &restore_label), ("keep", keep_label)]
            } else {
                vec![("keep", keep_label)]
            };
            let picked = ui::prompt_choice("請選擇中斷復原後要使用的存檔：", &options)?;
            match picked.as_deref() {
                Some("restore") if source.is_some() => InterruptedAction::RestoreSafe,
                Some("keep") => InterruptedAction::KeepCurrent,
                _ => {
                    let hint = if source.is_some() {
                        format!(
                            "遊戲「{}」因上次更新中斷已暫停同步，請檢視差異後執行：\n\
                             - 改回{when}：savehub sync {} --interrupted restore\n\
                             - 保留目前存檔：savehub sync {} --interrupted keep",
                            game.name, game.id, game.id
                        )
                    } else {
                        format!(
                            "遊戲「{}」因上次更新中斷已暫停同步（無備份與伺服器版本可還原），\n\
                             確認目前檔案可正常讀取後請執行：savehub sync {} --interrupted keep",
                            game.name, game.id
                        )
                    };
                    return Ok(SyncOutcome::with_err(
                        Status::Interrupted { backup_id },
                        CliError::action_required(hint),
                    ));
                }
            }
        }
        None => {
            let bid_display = backup_id.as_deref().unwrap_or("none").to_string();
            let flag_hint = if source.is_some() {
                "`--interrupted restore` 或 `--interrupted keep`"
            } else {
                "`--interrupted keep`"
            };
            return Ok(SyncOutcome::with_err(
                Status::Interrupted { backup_id },
                CliError::action_required(format!(
                    "遊戲「{}」處於中斷復原暫停狀態（backupId: {bid_display}），請明確指定 {flag_hint}",
                    game.name
                )),
            ));
        }
    };

    if action == InterruptedAction::RestoreSafe
        && !confirm_swap(ctx, &format!("確認改回{when}的存檔？（會先備份目前的本機檔案）"))?
    {
        return Ok(SyncOutcome::with_err(
            Status::Interrupted { backup_id },
            CliError::action_required("使用者已取消中斷復原處理"),
        ));
    }

    let (next, note) = match action {
        InterruptedAction::KeepCurrent => (
            ctx.engine.keep_interrupted(&game.id, &preview.token)?,
            "已確認沿用中斷後的目前存檔",
        ),
        InterruptedAction::RestoreSafe => match &source {
            Some(src) => (
                ctx.engine.restore(&game.id, src, &preview.token)?,
                "已改回中斷前備份／伺服器最新版",
            ),
            None => {
                return Ok(SyncOutcome::with_err(
                    Status::Interrupted { backup_id },
                    CliError::action_required("沒有可還原的備份或伺服器版本"),
                ));
            }
        },
    };
    finish_followup_status(ctx, game, next, note)
}

fn finish_followup_status(
    ctx: &AppContext,
    game: &Game,
    status: Status,
    note: &str,
) -> Result<SyncOutcome, CliError> {
    match status {
        Status::Synced => {
            if !ctx.global.json {
                println!("[{}] {}（{note}）", game.name, ui::ok_badge("已同步"));
            }
            Ok(SyncOutcome::ok(Status::Synced, Some(note.into())))
        }
        Status::RecoveryRequired => Ok(SyncOutcome::with_err(Status::RecoveryRequired, recovery_error(game))),
        Status::HistoryChanged => Ok(SyncOutcome::with_err(Status::HistoryChanged, history_error(game))),
        active @ Status::Playing { .. } => Ok(SyncOutcome::with_err(active, playing_error(game))),
        Status::Held => {
            if !ctx.global.json {
                println!("[{}] {note}（目前狀態：Held，暫停自動上下傳）", game.name);
            }
            Ok(SyncOutcome::ok(Status::Held, Some(note.into())))
        }
        // 操作本身已完成，只是接著的同步因封存而停止；封存期間還原到本機就是這個結果
        Status::Archived { pending } => {
            if !ctx.global.json {
                println!("[{}] {note}（遊戲已封存，暫停同步）", game.name);
            }
            Ok(SyncOutcome::ok(Status::Archived { pending }, Some(note.into())))
        }
        Status::Conflict { conflict_id } => report_conflict_status(ctx, game, conflict_id),
        Status::ConfirmEmpty { keys, token } => {
            handle_confirm_empty(ctx, game, keys, token, false, true)
        }
        Status::Interrupted { backup_id } => {
            let bid = backup_id.as_deref().unwrap_or("none").to_string();
            Ok(SyncOutcome::with_err(
                Status::Interrupted { backup_id },
                CliError::action_required(format!(
                    "遊戲「{}」仍處於中斷復原暫停狀態（backupId: {bid}），請執行 `savehub sync {}` 檢視差異與選擇",
                    game.name, game.id
                )),
            ))
        }
        Status::Offline { pending } => Ok(SyncOutcome::with_err(
            Status::Offline { pending },
            CliError::offline(if pending {
                format!("遊戲「{}」目前離線，本機有未上傳變更。", game.name)
            } else {
                format!("遊戲「{}」目前離線。", game.name)
            }),
        )),
        Status::NoTargets => {
            if !ctx.global.json {
                println!("[{}] {note}（尚未設定本機同步目標）", game.name);
            }
            Ok(SyncOutcome::ok(Status::NoTargets, Some(note.into())))
        }
        Status::AwaitingStart => Ok(awaiting_start_outcome(game)),
        status @ Status::Syncing { done, total, .. } => {
            if !ctx.global.json {
                println!("[{}] {note}（同步中 {done}/{total}）", game.name);
            }
            Ok(SyncOutcome::ok(status, Some(note.into())))
        }
        Status::Staged { keys } => {
            let message = format!(
                "{note}。伺服器有新版已下載到暫存區（目標：{}），尚未替換遊戲「{}」在這台電腦的存檔。\n\
                 請完全關閉遊戲，再執行 `savehub pull {}` 檢視變動並確認套用",
                keys.join("、"),
                game.name,
                game.id
            );
            Ok(SyncOutcome::with_err(Status::Staged { keys }, CliError::action_required(message)))
        }
        Status::Choose { keys } => {
            let joined = keys.join("、");
            if !ctx.global.json {
                println!(
                    "[{}] {note}，但目標「{joined}」仍需選擇要以本機或遠端版本為準。請執行 `savehub sync {}`。",
                    game.name, game.id
                );
            }
            Ok(SyncOutcome::with_err(
                Status::Choose { keys },
                CliError::action_required(format!(
                    "遊戲「{}」的目標「{joined}」需要選擇版本，請執行 `savehub sync {} --choose local|remote`",
                    game.name, game.id
                )),
            ))
        }
        Status::MissingBlobs { message } => report_missing_blobs_status(ctx, game, message),
        Status::Error { message } => Ok(SyncOutcome::with_err(
            Status::Error {
                message: message.clone(),
            },
            sync_error_cli(&game.name, &message),
        )),
    }
}

fn sync_error_cli(game_name: &str, message: &str) -> CliError {
    if message == "請重新登入" {
        CliError::auth("登入狀態已失效，請重新執行 `savehub login`")
    } else {
        CliError::general(format!("遊戲「{game_name}」同步失敗：{message}"))
    }
}

/// 所有會替換本機存檔的操作都要先經過這裡。`--yes` 只代表同意內容，不能代表遊戲已關閉。
fn confirm_swap(ctx: &AppContext, prompt: &str) -> Result<bool, CliError> {
    if ctx.global.game_closed {
        return ui::confirm(prompt, ctx.global.yes);
    }
    if !ui::is_stdin_tty() {
        return Err(CliError::action_required(format!(
            "{prompt}\n這會替換這台電腦的存檔。請先完全關閉遊戲，再加上 --game-closed 重試（--yes 不能代替）。"
        )));
    }
    ui::confirm(&format!("我已完全關閉遊戲，{prompt}"), false)
}

/// 處理 `Choose`（無法判斷以哪份為準）與 `Staged`（新版已下載但尚未套用）：列出兩個方向的變動後由使用者決定。
fn handle_choose(
    ctx: &AppContext,
    game: &Game,
    status: Status,
    explicit_side: Option<ChooseSide>,
) -> Result<SyncOutcome, CliError> {
    let (keys, staged) = match &status {
        Status::Staged { keys } => (keys.clone(), true),
        Status::Choose { keys } => (keys.clone(), false),
        _ => return finish_followup_status(ctx, game, status, "狀態已改變"),
    };
    let refreshed = ctx.engine.api.game(&game.id)?;
    let latest = refreshed
        .latest
        .as_ref()
        .ok_or_else(|| CliError::general("伺服器缺少最新 snapshot，請重試同步"))?;
    let source = Source::Snapshot { id: latest.id.clone() };
    let preview = ctx.engine.preview(&game.id, &source)?;
    let joined = keys.join("」「");

    if !ctx.global.json {
        if staged {
            println!(
                "[{}] 伺服器有新版，已下載到暫存區並驗證，尚未替換這台電腦的「{joined}」",
                game.name
            );
        } else {
            println!(
                "[{}] 這台電腦與伺服器在「{joined}」的存檔不同，無法判斷該以哪份為準\n  （可能是首次連結、存檔位置或檔案規則變更，或缺少上次同步的基準）",
                game.name
            );
        }
        println!(
            "  伺服器最新版：{}（裝置：{}，最後存檔：{}）",
            latest.id,
            latest.device_name,
            ui::format_time(latest.latest_file_modified_at.as_ref())
        );
        print_both_sides(&preview.targets, Some(&keys));
    }

    let stop = |message: String, preview| {
        let mut outcome = SyncOutcome::with_err(status.clone(), CliError::action_required(message));
        outcome.preview = Some(preview);
        Ok(outcome)
    };
    let side = match explicit_side {
        Some(side) => side,
        None => {
            let picked = if ctx.global.json {
                None
            } else {
                ui::prompt_choice(
                    "請選擇要以哪一份存檔為準：",
                    &[
                        ("local", "使用這台電腦的存檔並上傳（伺服器舊版仍留在歷史中）"),
                        ("remote", "使用伺服器的存檔（須先關閉遊戲，會先備份這台電腦的存檔）"),
                    ],
                )?
            };
            match picked.as_deref() {
                Some("local") => ChooseSide::Local,
                Some("remote") => ChooseSide::Remote,
                _ => {
                    let what = if staged { "有新版等待套用" } else { "需要選擇版本" };
                    return stop(
                        format!(
                            "遊戲「{}」{what}（目標：{joined}），請執行：\n\
                             - 使用伺服器版本：完全關閉遊戲後，savehub sync {} --choose remote --game-closed\n\
                             - 使用本機並上傳：savehub sync {} --choose local",
                            game.name, game.id, game.id
                        ),
                        preview,
                    );
                }
            }
        }
    };

    let use_remote = side == ChooseSide::Remote;
    if use_remote {
        if ctx.global.json && !(ctx.global.yes && ctx.global.game_closed) {
            return stop(
                "JSON 非互動模式改用伺服器版本時，請先完全關閉遊戲，並明確加上 --game-closed 與 --yes".into(),
                preview,
            );
        }
        if !confirm_swap(ctx, "確認先備份本機存檔，並改用伺服器版本？")? {
            return stop("已取消，這台電腦與伺服器的存檔都沒有變更".into(), preview);
        }
    }
    let next = ctx
        .engine
        .choose(&game.id, &keys, use_remote, &latest.id, &preview.token)?;
    let note = if use_remote {
        "已備份本機並套用伺服器版本"
    } else {
        "已選擇這台電腦的存檔"
    };
    finish_followup_status(ctx, game, next, note)
}

/// 處理本機清空遠端仍有檔案的保護狀態，全程綁定核心核發的確認 `token`（絕不使用無條件布林確認）。
fn handle_confirm_empty(
    ctx: &AppContext,
    game: &Game,
    keys: Vec<String>,
    token: String,
    allow_recover_remote: bool,
    stale_attempt: bool,
) -> Result<SyncOutcome, CliError> {
    if !ctx.global.json {
        if stale_attempt {
            println!(
                "[{}] {}",
                game.name,
                ui::warn_badge("存檔或伺服器版本在確認期間有變動，原清空確認 token 已失效，請重新確認")
            );
        }
        println!(
            "[{}] {}",
            game.name,
            ui::warn_badge(&format!(
                "清空保護：目標「{}」在本機是空的，但伺服器上仍有存檔",
                keys.join("」「")
            ))
        );
        println!("  本次清空確認 token：{token}");
    }

    if allow_recover_remote {
        let status = back_to_latest(ctx, game, Some(&keys))?;
        return finish_followup_status(ctx, game, status, "已從伺服器取回存檔");
    }

    if !ctx.global.json && !stale_attempt && ui::is_stdin_tty() {
        let confirm_label = format!(
            "確認清空伺服器上的「{}」（其他裝置也會移除，舊版仍留在歷史中）",
            keys.join("」「")
        );
        let picked = ui::prompt_choice(
            "如果不是你刻意刪除存檔（例如磁碟未掛載或選錯資料夾），建議從伺服器取回：",
            &[
                ("recover", "從伺服器取回最新存檔（先備份目前狀態，推薦）"),
                ("empty", &confirm_label),
            ],
        )?;
        match picked.as_deref() {
            Some("recover") => {
                let status = back_to_latest(ctx, game, Some(&keys))?;
                return finish_followup_status(ctx, game, status, "已從伺服器取回存檔");
            }
            Some("empty") => {
                let next = ctx.engine.sync_confirm_empty(&game.id, &token)?;
                // 清空是同步的一部分，封存時並沒有執行
                if matches!(next, Status::Archived { .. }) {
                    return Ok(SyncOutcome::with_err(next, archived_error(game)));
                }
                return finish_followup_status(ctx, game, next, "已確認清空遠端目標");
            }
            _ => {}
        }
    }

    let joined = keys.join(", ");
    let msg = format!(
        "遊戲「{}」的目標「{joined}」在本機為空而遠端仍有存檔（確認 token：{token}）。\n\
         - 從伺服器安全取回：savehub pull {} --use-remote 或 savehub sync {} --recover-remote\n\
         - 若確認清空遠端：savehub sync {} --confirm-empty-token {token}",
        game.name, game.id, game.id, game.id
    );
    Ok(SyncOutcome::with_err(
        Status::ConfirmEmpty { keys, token },
        CliError::action_required(msg),
    ))
}

/// 放棄目前本機狀態（例如 Held 或誤清空），備份後改用伺服器最新版。
fn back_to_latest(ctx: &AppContext, game: &Game, only_keys: Option<&[String]>) -> Result<Status, CliError> {
    let refreshed = ctx.engine.api.game(&game.id)?;
    let latest = refreshed
        .latest
        .as_ref()
        .ok_or_else(|| CliError::general("伺服器尚無最新版可取回"))?;
    let source = Source::Snapshot { id: latest.id.clone() };
    let preview = ctx.engine.preview(&game.id, &source)?;
    let keys: Vec<String> = match only_keys {
        Some(k) => k.to_vec(),
        None => preview.targets.keys().cloned().collect(),
    };
    if keys.is_empty() {
        return Err(CliError::general("沒有可套用的已綁定目標"));
    }
    if !ctx.global.json {
        println!("準備改用伺服器最新版 {}（會先備份本機目前存檔）：", latest.id);
        ui::print_diff_keys(&preview.targets, Some(&keys), false);
    } else if !ctx.global.yes {
        return Err(CliError::action_required(
            "JSON 非互動模式改用伺服器最新版時，請明確加上 --yes",
        ));
    }
    if !confirm_swap(ctx, "確認改用伺服器最新版？")? {
        return Err(CliError::action_required("使用者已取消改回最新版"));
    }

    let status = ctx
        .engine
        .choose(&game.id, &keys, true, &latest.id, &preview.token)?;
    if !ctx.global.json {
        println!("[{}] 已套用伺服器最新版（狀態：{:?}）。", game.name, status);
    }
    Ok(status)
}

// ── 歷史、備份、還原與發布 ────────────────────

fn cmd_history(
    ctx: &AppContext,
    game_query: &str,
    start_page: u32,
    all_pages: bool,
    status: &str,
) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let game = resolve_game(ctx, game_query)?;
    let latest_id = game.latest.as_ref().map(|s| s.id.as_str());

    let mut page = start_page;
    let mut snapshots = Vec::new();
    let last_meta = loop {
        let value = ctx.engine.api.snapshots_with_status(&game.id, status, page)?;
        let parsed: SnapshotListPage = serde_json::from_value(value).map_err(CoreError::from)?;
        let total_pages = parsed.meta.total_pages;
        snapshots.extend(parsed.snapshots);
        if !all_pages || page >= total_pages {
            break parsed.meta;
        }
        page += 1;
    };

    if ctx.global.json {
        return ui::print_json(&json!({
            "gameId": game.id,
            "name": game.name,
            "status": status,
            "latestSnapshotId": latest_id,
            "snapshots": snapshots,
            "meta": last_meta,
        }));
    }

    if snapshots.is_empty() {
        match status {
            "conflicted" => println!("遊戲「{}」目前沒有尚未淘汰的衝突版本。", game.name),
            "trashed" => println!("遊戲「{}」目前沒有寬限期內可救回的版本。", game.name),
            _ => println!("遊戲「{}」尚無歷史版本。", game.name),
        }
        return Ok(());
    }
    match status {
        "conflicted" => println!("遊戲「{}」的衝突版本：", game.name),
        "trashed" => {
            println!("遊戲「{}」的寬限期版本（可用 `savehub pin <SNAPSHOT_ID>` 救回）：", game.name);
        }
        _ => println!("遊戲「{}」的版本歷史：", game.name),
    }
    for s in &snapshots {
        let mut tags = Vec::new();
        if latest_id == Some(s.id.as_str()) {
            tags.push(ui::highlight("[最新版]"));
        }
        if s.pinned {
            tags.push("[已釘選]".into());
        }
        if s.purge_at.is_some() {
            tags.push("[寬限期]".into());
        }
        if status == "conflicted" {
            tags.push("[衝突]".into());
        }
        let tag_str = if tags.is_empty() {
            String::new()
        } else {
            format!(" {}", tags.join(" "))
        };
        println!(
            "  {} | 存檔: {} | 上傳: {} | 裝置: {} | {} 檔 / {}{}",
            s.id,
            ui::format_time(s.latest_file_modified_at.as_ref()),
            ui::upload_time(s),
            s.device_name,
            s.file_count,
            ui::format_bytes(s.total_bytes),
            tag_str
        );
        if !s.note.is_empty() {
            println!("    備註：{}", ui::single_line(&s.note));
        }
    }
    if !all_pages && last_meta.page < last_meta.total_pages {
        println!(
            "（第 {}/{} 頁，共 {} 筆；使用 `--page {}` 或 `--all` 檢視更多）",
            last_meta.page,
            last_meta.total_pages,
            last_meta.total,
            last_meta.page + 1
        );
    }
    Ok(())
}

fn cmd_backup(ctx: &AppContext, sub: BackupCommand) -> Result<(), CliError> {
    match sub {
        BackupCommand::List { game } => {
            // 若能連線則解析遊戲名稱；離線時允許直接傳遊戲 UUID 查本機備份
            let (game_id, game_name) = match ctx.engine.api.games() {
                Ok(games) => {
                    let g = resolve_game_from_list(&games, &game)?;
                    (g.id, g.name)
                }
                Err(_) => (game.clone(), game.clone()),
            };
            let backups = ctx.engine.store.backups(&game_id)?;
            if ctx.global.json {
                return ui::print_json(&backups);
            }
            if backups.is_empty() {
                println!("遊戲「{game_name}」目前沒有本機備份。");
                return Ok(());
            }
            println!("遊戲「{game_name}」的本機備份（由新到舊）：");
            for b in backups {
                let reason = match b.reason.as_str() {
                    "download" => "下載新版前",
                    "restore" => "還原前",
                    "play" => "本機進度",
                    other => other,
                };
                let pin = if b.pinned { " [已釘選]" } else { "" };
                let targets: Vec<String> = b
                    .targets
                    .iter()
                    .map(|t| format!("{}({} 檔)", t.key, t.entries.len()))
                    .collect();
                println!(
                    "  {} | {} | {} | 目標: {}{}",
                    b.id,
                    b.created_at,
                    reason,
                    targets.join(", "),
                    pin
                );
            }
            Ok(())
        }
        BackupCommand::Pin { backup_id, pinned } => {
            ctx.engine.store.pin_backup(&backup_id, pinned)?;
            if ctx.global.json {
                ui::print_json(&json!({ "backupId": backup_id, "pinned": pinned }))
            } else {
                println!(
                    "已{}本機備份 {backup_id}。",
                    if pinned { "釘選" } else { "取消釘選" }
                );
                Ok(())
            }
        }
    }
}

fn cmd_restore(
    ctx: &AppContext,
    game_query: &str,
    source_arg: RestoreSource,
    dry_run: bool,
    publish: bool,
) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let game = resolve_game(ctx, game_query)?;
    // 發布一定會被拒絕，不可先換掉本機內容才失敗
    if publish && game.is_archived() {
        return Err(archived_error(&game));
    }
    let mut file = None;
    let (source, label, snapshot_id_for_publish) = match source_arg {
        RestoreSource::File { snapshot, target, path } => {
            let target_key = match target {
                Some(key) => key,
                None => find_file_target(&game_snapshot(ctx, &game, &snapshot)?.files(), &path)?,
            };
            let label = format!("伺服器 snapshot {snapshot} 的單一檔案「{path}」（目標 {target_key}）");
            file = Some(FileSource {
                snapshot_id: snapshot.clone(),
                target_key,
                path,
            });
            (Source::Snapshot { id: snapshot }, label, None)
        }
        RestoreSource::Snapshot(id) => {
            game_snapshot(ctx, &game, &id)?;
            (
                Source::Snapshot { id: id.clone() },
                format!("伺服器 snapshot {id}"),
                Some(id),
            )
        }
        RestoreSource::Backup(id) => (Source::Backup { id: id.clone() }, format!("本機備份 {id}"), None),
    };

    // 兩種預覽的 token 互不通用，必須與下方的還原方式成對
    let preview = match &file {
        Some(file) => ctx.engine.preview_file(&game.id, file)?,
        None => ctx.engine.preview(&game.id, &source)?,
    };
    // 整版還原只套用「已綁定且來源版本有涵蓋」的目標。預覽是空的代表什麼都不會換，
    // 若仍呼叫 restore，核心會把遊戲設成 Held，看起來卻像還原成功。
    let uncovered = if file.is_none() {
        let bound = bound_target_keys(ctx, &game.id)?;
        refuse_empty_restore_preview(&preview, &bound)?;
        uncovered_restore_targets(&preview, &bound)
    } else {
        Vec::new()
    };
    if dry_run {
        if ctx.global.json {
            return ui::print_json(&json!({
                "gameId": game.id,
                "dryRun": true,
                "preview": preview,
                "uncoveredTargetKeys": uncovered,
            }));
        }
        println!("預覽還原 {label} 到遊戲「{}」（--dry-run，不會寫入磁碟）：", game.name);
        ui::print_diff(&preview.targets);
        print_uncovered_restore_targets(&uncovered);
        return Ok(());
    }

    // 單檔已相同時核心只會接著執行一般同步，可能上傳其他變更，與使用者要求的還原無關
    if file.is_some()
        && preview
            .targets
            .values()
            .all(|d| d.added.is_empty() && d.changed.is_empty() && d.removed.is_empty())
    {
        if ctx.global.json {
            return ui::print_json(&json!({ "gameId": game.id, "restored": false, "unchanged": true }));
        }
        println!("本機檔案已與 {label} 相同，不需要還原。");
        return Ok(());
    }

    if !ctx.global.json {
        println!("即將還原 {label} 到遊戲「{}」：", game.name);
        println!("（預設僅影響本機，替換前會自動備份目前本機存檔）");
        ui::print_diff(&preview.targets);
        print_uncovered_restore_targets(&uncovered);
    }

    if !confirm_swap(ctx, "確認執行本機還原？")? {
        if ctx.global.json {
            return ui::print_json(&json!({ "gameId": game.id, "restored": false, "cancelled": true }));
        }
        println!("已取消還原。");
        return Ok(());
    }

    let status = match &file {
        Some(file) => ctx.engine.restore_file(&game.id, file, &preview.token)?,
        None => ctx.engine.restore(&game.id, &source, &preview.token)?,
    };
    // 核心沒有執行還原時會回傳錯誤；到這裡本機已換掉，離線或錯誤只代表接著的同步
    let restore_outcome = finish_followup_status(ctx, &game, status, "本機還原完成")?;
    if let Some(err) = restore_outcome.err {
        if ctx.global.json {
            ui::print_json(&json!({
                "gameId": game.id,
                "restored": true,
                "published": false,
                "status": restore_outcome.status,
                "error": err.message,
                "exitCode": err.code,
            }))?;
            return Err(err.with_json_emitted());
        }
        println!("本機還原已完成，但接著的同步沒有完成。");
        return Err(err);
    }

    let mut published = Some(false);
    let mut final_status = restore_outcome.status;
    if let Some(snap_id) = snapshot_id_for_publish.filter(|_| publish) {
        match publish_after_restore(ctx, &game, &snap_id) {
            Ok(None) => {
                if !ctx.global.json {
                    println!("已完成本機還原，但未發布至伺服器。");
                }
            }
            Ok(Some(status)) => {
                published = Some(true);
                final_status = status;
            }
            // 本機還原已經生效，後續失敗時也必須讓呼叫端知道發布是否已生效
            Err((status, published_result, err)) => {
                if !ctx.global.json {
                    println!(
                        "本機還原已完成，{}。",
                        match published_result {
                            Some(true) => "也已發布，但接著的同步沒有完成",
                            Some(false) => "但發布沒有成功",
                            None => "但發布結果不明",
                        }
                    );
                    return Err(err);
                }
                ui::print_json(&json!({
                    "gameId": game.id,
                    "restored": true,
                    "published": published_result,
                    "status": status,
                    "error": err.message,
                    "exitCode": err.code,
                }))?;
                return Err(err.with_json_emitted());
            }
        }
    }

    if ctx.global.json {
        ui::print_json(&json!({
            "gameId": game.id,
            "restored": true,
            "published": published,
            "status": final_status,
            "uncoveredTargetKeys": uncovered,
        }))
    } else {
        if published != Some(true) && matches!(final_status, Status::Archived { .. }) {
            println!("提示：遊戲已封存，這份存檔只會留在本機；要上傳請先解封。");
        } else if published != Some(true) && final_status == Status::Held {
            println!(
                "提示：這份存檔目前只在本機。繼續遊玩並存檔後會照常上傳；若要直接上傳為新版請執行 `savehub upload {} --from-held`。",
                game.id
            );
        }
        Ok(())
    }
}

/// 本裝置已綁定的同步目標 key。離線時仍可從本機資料庫讀出，不必先問伺服器。
fn bound_target_keys(ctx: &AppContext, game_id: &str) -> Result<Vec<String>, CliError> {
    let mut keys = Vec::new();
    for row in ctx.engine.store.paths(game_id)? {
        let target: SyncTarget = serde_json::from_str(&row.target).map_err(CoreError::from)?;
        keys.push(target.key);
    }
    keys.sort();
    keys.dedup();
    Ok(keys)
}

/// 預覽沒有任何可套用目標時必須拒絕，`--dry-run` 與 `--yes` 也不能當成成功。
fn refuse_empty_restore_preview(preview: &Preview, bound: &[String]) -> Result<(), CliError> {
    if !preview.targets.is_empty() {
        return Ok(());
    }
    let reason = if bound.is_empty() {
        "這台裝置尚未綁定任何同步目標，沒有可還原的檔案".to_string()
    } else {
        format!(
            "這個版本沒有涵蓋本機已綁定的同步目標「{}」，沒有可還原的檔案",
            bound.join("」「")
        )
    };
    Err(CliError::action_required(format!(
        "{reason}。不會寫入磁碟，也不會進入 Held"
    )))
}

fn uncovered_restore_targets(preview: &Preview, bound: &[String]) -> Vec<String> {
    bound
        .iter()
        .filter(|key| !preview.targets.contains_key(*key))
        .cloned()
        .collect()
}

fn print_uncovered_restore_targets(uncovered: &[String]) {
    if uncovered.is_empty() {
        return;
    }
    println!(
        "{}",
        ui::warn_badge(&format!(
            "注意：這個版本不含目前的同步目標「{}」，這些位置不會被還原",
            uncovered.join("」「")
        ))
    );
}

/// 取得版本並確認屬於這款遊戲，在預覽與確認提示之前就指出貼錯的 ID。
fn game_snapshot(ctx: &AppContext, game: &Game, id: &str) -> Result<Snapshot, CliError> {
    let snapshot = ctx.engine.api.snapshot(id)?;
    if snapshot.game_id != game.id {
        return Err(CliError::usage(format!("snapshot {id} 不屬於遊戲「{}」", game.name)));
    }
    Ok(snapshot)
}

/// 找出版本中唯一含有這個檔案的目標；有多個時由使用者指定，不可猜測。
fn find_file_target(files: &Files, path: &str) -> Result<String, CliError> {
    let keys: Vec<&str> = files
        .iter()
        .filter(|(_, entries)| entries.iter().any(|e| e.path == path))
        .map(|(key, _)| key.as_str())
        .collect();
    match keys[..] {
        [key] => Ok(key.to_string()),
        [] => Err(CliError::general(format!(
            "這個版本沒有檔案「{path}」；路徑相對於同步目標且區分大小寫"
        ))),
        _ => Err(CliError::usage(format!(
            "多個同步目標都有檔案「{path}」，請以 --target 指定：{}",
            keys.join("、")
        ))),
    }
}

/// 核心在操作沒有執行或失敗時回傳錯誤，回傳狀態就代表操作已完成。網路中斷無法確定伺服器是否已收下；明確拒絕才是未執行。
fn mutation_applied_err(err: &CoreError) -> Option<bool> {
    match err {
        CoreError::Network(_) => None,
        CoreError::Api { status, code, .. }
            if (400..500).contains(status)
                && ![401, 408, 429].contains(status)
                && (*status == 413 || !code.starts_with("http_")) =>
        {
            Some(false)
        }
        CoreError::LoggedOut | CoreError::Invalid(_) | CoreError::LocalChanged | CoreError::HistoryChanged => {
            Some(false)
        },
        _ => None,
    }
}

/// 發布失敗時是否已生效與錯誤訊息。先前送出而結果不明的發布，封存中重試被拒也不能當成沒有執行。
fn publish_failure(ctx: &AppContext, game: &Game, snapshot_id: &str, e: CoreError) -> (Option<bool>, CliError) {
    let mut err = game_error(game, e);
    if !ctx.engine.publish_unsettled(&game.id, snapshot_id) {
        return (Some(false), err);
    }
    err.message = format!(
        "發布結果尚未確認，不會自動重試；請以 `savehub history {}` 確認後再決定是否重新發布。\n{}",
        game.id, err.message
    );
    (None, err)
}

fn emit_mutation_failure(
    json_mode: bool,
    payload: serde_json::Value,
    err: CliError,
) -> Result<(), CliError> {
    if json_mode {
        ui::print_json(&payload)?;
        Err(err.with_json_emitted())
    } else {
        Err(err)
    }
}

/// 回傳 `Ok(None)` 表示使用者不發布；失敗時附上已知的同步狀態與發布是否生效。
fn publish_after_restore(
    ctx: &AppContext,
    game: &Game,
    snapshot_id: &str,
) -> Result<Option<Status>, (Option<Status>, Option<bool>, CliError)> {
    let latest = ctx
        .engine
        .api
        .game(&game.id)
        .map_err(|e| (None, Some(false), CliError::from(e)))?
        .latest
        .ok_or_else(|| (None, Some(false), CliError::general("伺服器尚無最新版，無法發布")))?;
    if !ui::confirm(
        "確認同時將此 snapshot 發布為新的伺服器最新版？（所有裝置都會跟進）",
        ctx.global.yes,
    )
    .map_err(|e| (None, Some(false), e))?
    {
        return Ok(None);
    }
    match ctx.engine.publish(&game.id, snapshot_id, &latest.id) {
        Err(e) => {
            let (published, err) = publish_failure(ctx, game, snapshot_id, e);
            Err((None, published, err))
        }
        Ok(status) => match finish_followup_status(ctx, game, status, "已發布為伺服器最新版") {
            Ok(SyncOutcome {
                status, err: Some(err), ..
            }) => Err((Some(status), Some(true), err)),
            Ok(outcome) => Ok(Some(outcome.status)),
            Err(err) => Err((None, Some(true), err)),
        },
    }
}

fn cmd_publish(
    ctx: &AppContext,
    game_query: &str,
    snapshot_id: &str,
    expected_latest: Option<&str>,
) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let game = resolve_game(ctx, game_query)?;
    game_snapshot(ctx, &game, snapshot_id)?;
    let expected = match expected_latest {
        Some(id) => id.to_string(),
        None => game
            .latest
            .as_ref()
            .ok_or_else(|| CliError::general("此遊戲尚無最新版，無法執行 publish"))?
            .id
            .clone(),
    };
    let prompt = format!(
        "確認將遊戲「{}」的 snapshot {snapshot_id} 發布為伺服器最新版？（目前最新版：{expected}，其他裝置將會跟進）",
        game.name
    );
    if !ui::confirm(&prompt, ctx.global.yes)? {
        if ctx.global.json {
            return ui::print_json(&json!({
                "gameId": game.id,
                "publishedSnapshotId": snapshot_id,
                "published": false,
                "cancelled": true,
            }));
        }
        println!("已取消發布。");
        return Ok(());
    }
    let status = match ctx.engine.publish(&game.id, snapshot_id, &expected) {
        Ok(status) => status,
        Err(e) => {
            let (published, err) = publish_failure(ctx, &game, snapshot_id, e);
            return emit_mutation_failure(
                ctx.global.json,
                json!({
                    "gameId": game.id,
                    "publishedSnapshotId": snapshot_id,
                    "published": published,
                    "error": err.message,
                    "exitCode": err.code,
                }),
                err,
            );
        }
    };
    let outcome = finish_followup_status(ctx, &game, status, "已發布為伺服器最新版")?;
    if let Some(err) = outcome.err {
        return emit_mutation_failure(
            ctx.global.json,
            json!({
                "gameId": game.id,
                "publishedSnapshotId": snapshot_id,
                "published": true,
                "status": outcome.status,
                "error": err.message,
                "exitCode": err.code,
            }),
            err,
        );
    }
    if ctx.global.json {
        ui::print_json(&json!({
            "gameId": game.id,
            "publishedSnapshotId": snapshot_id,
            "published": true,
            "status": outcome.status,
        }))
    } else {
        Ok(())
    }
}

fn cmd_pin(ctx: &AppContext, snapshot_id: &str, pinned: bool) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    ctx.engine.api.pin(snapshot_id, pinned)?;
    if ctx.global.json {
        ui::print_json(&json!({ "snapshotId": snapshot_id, "pinned": pinned }))
    } else {
        println!(
            "已{} snapshot {snapshot_id}。",
            if pinned { "釘選" } else { "取消釘選" }
        );
        Ok(())
    }
}

fn cmd_note(ctx: &AppContext, snapshot_id: &str, note: &str) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let saved = ctx
        .engine
        .api
        .update_snapshot_note(snapshot_id, note)
        .map_err(|e| unsupported_or(e, "版本備註"))?
        .summary;
    if ctx.global.json {
        return ui::print_json(&json!({ "snapshotId": saved.id, "note": saved.note }));
    }
    if saved.note.is_empty() {
        println!("已清除 snapshot {} 的備註。", saved.id);
    } else {
        println!("已更新 snapshot {} 的備註：{}", saved.id, ui::single_line(&saved.note));
    }
    Ok(())
}

/// 匯出檔會落在同步中的存檔位置，之後會被當成存檔上傳。
fn inside_target(output: &Path, targets: &[(String, PathBuf, Kind)]) -> bool {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let parent = real(output.parent().unwrap_or(output));
    targets.iter().any(|(_, path, kind)| match kind {
        Kind::Directory => parent.starts_with(real(path)),
        Kind::File => output == path,
    })
}

fn cmd_export(
    ctx: &AppContext,
    game_query: &str,
    snapshot_id: Option<String>,
    output: &str,
) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let output = resolve_user_path(output).map_err(CliError::usage)?;
    if inside_target(&output, &ctx.engine.watch_paths()?) {
        return Err(CliError::usage(
            "匯出檔不可放在同步中的存檔位置，否則會被當成存檔上傳；請改用其他資料夾",
        ));
    }
    let game = resolve_game(ctx, game_query)?;
    let id = match (snapshot_id, &game.latest) {
        (Some(id), _) => id,
        (None, Some(latest)) => latest.id.clone(),
        (None, None) => return Err(CliError::general("此遊戲尚無任何版本可匯出")),
    };
    let covered = game_snapshot(ctx, &game, &id)?.files();
    let missing: Vec<String> = ctx
        .engine
        .api
        .targets(&game.id)?
        .into_iter()
        .map(|t| t.key)
        .filter(|key| !covered.contains_key(key))
        .collect();

    if !ctx.global.json {
        println!("正在下載並驗證遊戲「{}」的版本 {id}…", game.name);
    }
    let manifest = ctx
        .engine
        .export_snapshot(&id, &output)
        .map_err(|e| unsupported_or(e, "匯出版本"))?;
    if ctx.global.json {
        return ui::print_json(&json!({
            "gameId": game.id,
            "snapshotId": id,
            "output": output,
            "fileCount": manifest.snapshot.file_count,
            "totalBytes": manifest.snapshot.total_bytes,
            "targetKeys": manifest.target_keys,
            "uncoveredTargetKeys": missing,
        }));
    }
    println!(
        "{}：{}（{} 檔 / {}）",
        ui::ok_badge("匯出完成並通過驗證"),
        output.display(),
        manifest.snapshot.file_count,
        ui::format_bytes(manifest.snapshot.total_bytes)
    );
    if !missing.is_empty() {
        println!(
            "{}",
            ui::warn_badge(&format!("注意：這個版本不含目前的同步目標「{}」", missing.join("」「")))
        );
    }
    Ok(())
}

fn cmd_diagnostics(global: &GlobalOptions, output: Option<&str>, confirm: bool) -> Result<(), CliError> {
    let prepared = diagnostics::prepare(global)?;
    let body = diagnostics::render(&prepared.report)?;
    if !confirm {
        if output.is_some() {
            let err = CliError::action_required(
                "已顯示診斷預覽，尚未寫檔。請確認內容後加上 --confirm 再執行。",
            );
            if global.json {
                ui::print_json(&json!({
                    "written": false,
                    "diagnostics": prepared.report,
                    "error": err.message,
                    "exitCode": err.code,
                }))?;
                return Err(err.with_json_emitted());
            }
            println!("以下是即將匯出的全部內容（不含帳號、伺服器網址、遊戲名稱、路徑、原始錯誤或金鑰）：");
            println!("{body}");
            println!("尚未寫入任何檔案。確認後請執行 `savehub diagnostics --output <檔案.json> --confirm`。");
            return Err(err);
        }
        if global.json {
            return ui::print_json(&json!({
                "written": false,
                "diagnostics": prepared.report,
            }));
        }
        println!("以下是即將匯出的全部內容（不含帳號、伺服器網址、遊戲名稱、路徑、原始錯誤或金鑰）：");
        println!("{body}");
        println!("尚未寫入任何檔案。確認後請執行 `savehub diagnostics --output <檔案.json> --confirm`。");
        return Ok(());
    }
    let output = output.ok_or_else(|| CliError::usage("寫入診斷檔必須指定 --output <檔案.json>"))?;
    prepared.write(output, &format!("{body}\n"))?;
    if global.json {
        ui::print_json(&json!({
            "written": true,
            "diagnostics": prepared.report,
        }))
    } else {
        println!("{}", ui::ok_badge("已儲存診斷檔。程式不會自動傳送，是否分享由你決定。"));
        Ok(())
    }
}

// ── 衝突檢視與解決 ────────────────────────────

fn cmd_conflict(ctx: &AppContext, sub: ConflictCommand) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let mine = ctx.current_device_id();
    match sub {
        ConflictCommand::List { game } => {
            let games = match game {
                Some(q) => vec![resolve_game(ctx, &q)?],
                None => ctx
                    .engine
                    .api
                    .games()?
                    .into_iter()
                    .filter(|g| g.open_conflict_count > 0)
                    .collect(),
            };
            let mut entries: Vec<(Game, Vec<ConflictView>)> = Vec::new();
            for g in games {
                let open = ctx.engine.api.open_conflicts(&g.id)?;
                let mut views = Vec::new();
                for c in open {
                    views.push(ctx.engine.conflict(&c.id)?);
                }
                if !views.is_empty() {
                    entries.push((g, views));
                }
            }
            if ctx.global.json {
                let payload: Vec<_> = entries
                    .iter()
                    .map(|(g, views)| {
                        json!({
                            "gameId": g.id,
                            "name": g.name,
                            "conflicts": views,
                        })
                    })
                    .collect();
                return ui::print_json(&payload);
            }
            if entries.is_empty() {
                println!("目前沒有未解決的同步衝突。");
                return Ok(());
            }
            for (g, views) in entries {
                println!("遊戲「{}」({})：", g.name, g.id);
                for v in views {
                    let dev_mark = if v.local.device_id == mine { "（目前裝置）" } else { "" };
                    println!(
                        "  - 衝突 ID：{} | 衝突裝置：{}{} | 存檔：{} vs {} {}",
                        v.id,
                        v.local.device_name,
                        dev_mark,
                        ui::format_time(v.local.latest_file_modified_at.as_ref()),
                        ui::format_time(v.latest.latest_file_modified_at.as_ref()),
                        ui::highlight("[伺服器最新版]")
                    );
                }
            }
            Ok(())
        }
        ConflictCommand::Show { game, conflict_id } => {
            let resolved = resolve_game(ctx, &game)?;
            let conflict = resolve_open_conflict(ctx, &resolved, conflict_id.as_deref())?;
            let view = ctx.engine.conflict(&conflict.id)?;
            if ctx.global.json {
                return ui::print_json(&view);
            }
            println!("遊戲「{}」({}) 衝突詳情：", resolved.name, resolved.id);
            ui::print_conflict(&view, &mine);
            Ok(())
        }
        ConflictCommand::Resolve {
            game,
            conflict_id,
            choice,
            expected_latest,
        } => {
            let resolved = resolve_game(ctx, &game)?;
            let conflict = resolve_open_conflict(ctx, &resolved, conflict_id.as_deref())?;
            let view = ctx.engine.conflict(&conflict.id)?;

            if !ctx.global.json {
                println!("遊戲「{}」({}) 衝突詳情：", resolved.name, resolved.id);
                ui::print_conflict(&view, &mine);
                println!();
            }

            let mut already_confirmed = false;
            let chosen = match choice {
                Some(c) => c,
                None if !ctx.global.json => {
                    let local_label = format!("保留 {} 的衝突版本（設為新的伺服器最新版）", view.local.device_name);
                    let remote_label = format!(
                        "使用伺服器最新版（{}，{}）",
                        view.latest.device_name,
                        ui::format_time(view.latest.latest_file_modified_at.as_ref())
                    );
                    let picked = ui::prompt_choice(
                        "請選擇要繼續使用的版本（系統絕不依時間自動覆蓋）：",
                        &[("local", &local_label), ("remote", &remote_label)],
                    )?;
                    already_confirmed = true;
                    match picked.as_deref() {
                        Some("local") => ConflictChoice::KeepLocal,
                        Some("remote") => ConflictChoice::KeepRemote,
                        _ => {
                            println!("已取消解決衝突。");
                            return Ok(());
                        }
                    }
                }
                None => {
                    return Err(CliError::action_required(
                        "非互動模式解決衝突必須明確指定 --keep-local 或 --keep-remote（不可依時間自動選擇）",
                    ));
                }
            };

            let keep_local = chosen == ConflictChoice::KeepLocal;
            // 改用伺服器版本會換掉本機存檔，即使剛才已互動選擇，仍要確認遊戲已關閉
            if !already_confirmed || !keep_local {
                let confirmed = if keep_local {
                    let prompt =
                        format!("確認保留 {} 的衝突版本並設為新的伺服器最新版？", view.local.device_name);
                    ui::confirm(&prompt, ctx.global.yes)?
                } else {
                    let prompt = format!("確認保留伺服器最新版（{}）並套用至本機？", view.latest.device_name);
                    confirm_swap(ctx, &prompt)?
                };
                if !confirmed {
                    if ctx.global.json {
                        return ui::print_json(&json!({
                            "gameId": resolved.id,
                            "conflictId": conflict.id,
                            "resolved": false,
                            "cancelled": true,
                        }));
                    }
                    println!("已取消解決衝突。");
                    return Ok(());
                }
            }

            let expected = expected_latest.unwrap_or_else(|| view.latest.id.clone());
            let resolution_str = if keep_local { "keep_local" } else { "keep_remote" };
            let status = match ctx
                .engine
                .resolve(&resolved.id, &conflict.id, keep_local, &expected)
            {
                Ok(status) => status,
                Err(e) => {
                    let resolved_result = mutation_applied_err(&e);
                    let err = game_error(&resolved, e);
                    return emit_mutation_failure(
                        ctx.global.json,
                        json!({
                            "gameId": resolved.id,
                            "conflictId": conflict.id,
                            "resolution": resolution_str,
                            "expectedLatestSnapshotId": expected,
                            "resolved": resolved_result,
                            "error": err.message,
                            "exitCode": err.code,
                        }),
                        err,
                    );
                }
            };
            let outcome = if !keep_local && matches!(status, Status::Staged { .. }) {
                // 衝突已解決；套用失敗或取消時仍要回報這個結果
                handle_choose(ctx, &resolved, status.clone(), Some(ChooseSide::Remote))
                    .unwrap_or_else(|err| SyncOutcome::with_err(status, err))
            } else {
                finish_followup_status(ctx, &resolved, status, "衝突已解決")?
            };
            if let Some(err) = outcome.err {
                return emit_mutation_failure(
                    ctx.global.json,
                    json!({
                        "gameId": resolved.id,
                        "conflictId": conflict.id,
                        "resolution": resolution_str,
                        "expectedLatestSnapshotId": expected,
                        "resolved": true,
                        "status": outcome.status,
                        "error": err.message,
                        "exitCode": err.code,
                    }),
                    err,
                );
            }
            if ctx.global.json {
                ui::print_json(&json!({
                    "gameId": resolved.id,
                    "conflictId": conflict.id,
                    "resolution": resolution_str,
                    "expectedLatestSnapshotId": expected,
                    "resolved": true,
                    "status": outcome.status,
                }))
            } else {
                Ok(())
            }
        }
    }
}

// ── 遊戲、目標與衝突查找輔助 ──────────────────

/// 舊版 server 沒有版本管理端點，會以路徑不存在的 `not_found` 回應；查無資料則是其他錯誤碼。
fn unsupported_or(err: CoreError, feature: &str) -> CliError {
    if err.code() == "not_found" {
        CliError::general(format!("伺服器版本較舊，不支援{feature}；請先更新伺服器"))
    } else {
        err.into()
    }
}

pub(crate) fn archived_error(game: &Game) -> CliError {
    CliError::action_required(format!(
        "遊戲「{}」已封存，不會上傳或下載。\n\
         - 恢復同步：savehub game unarchive {}\n\
         - 只還原到本機：savehub restore {} --snapshot <ID>",
        game.name, game.id, game.id
    ))
}

/// 已知是哪款遊戲時，封存的錯誤直接給出可執行的指令。
fn game_error(game: &Game, e: CoreError) -> CliError {
    if e.code() == "game_archived" {
        archived_error(game)
    } else {
        e.into()
    }
}

pub fn resolve_game(ctx: &AppContext, query: &str) -> Result<Game, CliError> {
    let games = ctx.engine.api.games()?;
    ctx.engine
        .store
        .set_setting("games", &serde_json::to_string(&games).map_err(CoreError::from)?)?;
    resolve_game_from_list(&games, query)
}

/// 離線也能執行的操作：連不上伺服器時改由已綁定路徑的快取清單解析。
fn resolve_local_game(ctx: &AppContext, query: &str) -> Result<Game, CliError> {
    match resolve_game(ctx, query) {
        Err(e) if e.code == exit_code::OFFLINE => {
            resolve_game_from_list(&bound_games(ctx)?, query).map_err(|_| e)
        }
        result => result,
    }
}

/// 最近一次取得的遊戲清單中，已在這台裝置綁定路徑的遊戲。
pub(crate) fn bound_games(ctx: &AppContext) -> Result<Vec<Game>, CliError> {
    let store = &ctx.engine.store;
    let mut games: Vec<Game> = match store.setting("games")? {
        Some(text) => serde_json::from_str(&text).map_err(CoreError::from)?,
        None => Vec::new(),
    };
    let bound: HashSet<String> = store.all_paths()?.into_iter().map(|(id, _)| id).collect();
    games.retain(|g| bound.contains(&g.id));
    Ok(games)
}

pub fn resolve_game_from_list(games: &[Game], query: &str) -> Result<Game, CliError> {
    let q = query.trim();
    if let Some(exact) = games.iter().find(|g| g.id == q) {
        return Ok(exact.clone());
    }
    let exact_name: Vec<&Game> = games.iter().filter(|g| g.name == q).collect();
    if exact_name.len() == 1 {
        return Ok(exact_name[0].clone());
    }
    if exact_name.len() > 1 {
        return Err(ambiguous_games_error(q, &exact_name));
    }
    let ci_name: Vec<&Game> = games
        .iter()
        .filter(|g| g.name.eq_ignore_ascii_case(q))
        .collect();
    if ci_name.len() == 1 {
        return Ok(ci_name[0].clone());
    }
    if ci_name.len() > 1 {
        return Err(ambiguous_games_error(q, &ci_name));
    }
    if q.len() >= 4 {
        let prefix: Vec<&Game> = games.iter().filter(|g| g.id.starts_with(q)).collect();
        if prefix.len() == 1 {
            return Ok(prefix[0].clone());
        }
        if prefix.len() > 1 {
            return Err(ambiguous_games_error(q, &prefix));
        }
    }
    Err(CliError::general(format!(
        "找不到遊戲「{q}」。請執行 `savehub game list` 確認遊戲 ID 或名稱。"
    )))
}

fn ambiguous_games_error(query: &str, matches: &[&Game]) -> CliError {
    let list: Vec<String> = matches.iter().map(|g| format!("{} ({})", g.name, g.id)).collect();
    CliError::usage(format!(
        "「{query}」符合多款遊戲，請改用完整 UUID 指定：{}",
        list.join("、")
    ))
}

pub fn resolve_target_from_list(targets: &[SyncTarget], query: &str) -> Result<SyncTarget, CliError> {
    let q = query.trim();
    if let Some(exact) = targets.iter().find(|t| t.id == q || t.key == q) {
        return Ok(exact.clone());
    }
    if q.len() >= 4 {
        let prefix: Vec<&SyncTarget> = targets.iter().filter(|t| t.id.starts_with(q)).collect();
        if prefix.len() == 1 {
            return Ok(prefix[0].clone());
        }
        if prefix.len() > 1 {
            let ids: Vec<&str> = prefix.iter().map(|t| t.id.as_str()).collect();
            return Err(CliError::usage(format!(
                "「{q}」符合多個同步目標，請改用完整 ID 或 key：{}",
                ids.join("、")
            )));
        }
    }
    let available: Vec<&str> = targets.iter().map(|t| t.key.as_str()).collect();
    Err(CliError::general(format!(
        "找不到同步目標「{q}」（目前可用：{}）",
        if available.is_empty() {
            "無".into()
        } else {
            available.join("、")
        }
    )))
}

fn resolve_open_conflict(
    ctx: &AppContext,
    game: &Game,
    conflict_id: Option<&str>,
) -> Result<Conflict, CliError> {
    let open = ctx.engine.api.open_conflicts(&game.id)?;
    if open.is_empty() {
        return Err(CliError::general(format!(
            "遊戲「{}」目前沒有未解決的衝突",
            game.name
        )));
    }
    if let Some(q) = conflict_id {
        if let Some(exact) = open.iter().find(|c| c.id == q) {
            return Ok(exact.clone());
        }
        if q.len() >= 4 {
            let prefix: Vec<&Conflict> = open.iter().filter(|c| c.id.starts_with(q)).collect();
            if prefix.len() == 1 {
                return Ok(prefix[0].clone());
            }
        }
        return Err(CliError::general(format!("找不到未解決的衝突「{q}」")));
    }
    if open.len() == 1 {
        return Ok(open[0].clone());
    }
    let mine = ctx.current_device_id();
    if let Some(own) = open.iter().find(|c| c.device_id == mine) {
        return Ok(own.clone());
    }
    let ids: Vec<&str> = open.iter().map(|c| c.id.as_str()).collect();
    Err(CliError::usage(format!(
        "此遊戲有多筆未解決衝突，請指定衝突 ID：{}",
        ids.join("、")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_game(id: &str, name: &str) -> Game {
        Game {
            id: id.into(),
            name: name.into(),
            config_version: 1,
            latest: None,
            open_conflict_count: 0,
            has_missing_blobs: false,
            deleted_at: None,
            archived_at: None,
        }
    }

    fn fake_target(id: &str, key: &str) -> SyncTarget {
        SyncTarget {
            id: id.into(),
            key: key.into(),
            kind: Kind::Directory,
            include_patterns: vec![],
            exclude_patterns: vec![],
            bindings: vec![],
        }
    }

    #[test]
    fn single_file_target_is_inferred_only_when_unambiguous() {
        let entry = |path: &str| -> savehub_core::manifest::FileEntry {
            serde_json::from_value(json!({
                "path": path, "hash": "0".repeat(64), "size": 1, "modifiedAt": "2026-01-01T00:00:00Z"
            }))
            .unwrap()
        };
        let files = Files::from([
            ("save".to_string(), vec![entry("a"), entry("sub/b")]),
            ("extra".to_string(), vec![entry("a")]),
            ("config".to_string(), vec![entry(".")]),
        ]);
        assert_eq!(find_file_target(&files, "sub/b").unwrap(), "save");
        assert_eq!(find_file_target(&files, ".").unwrap(), "config");
        let ambiguous = find_file_target(&files, "a").unwrap_err();
        assert!(ambiguous.message.contains("extra、save"));
        assert!(find_file_target(&files, "SUB/B").is_err());
    }

    #[test]
    fn export_refuses_synced_save_locations() {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        std::fs::create_dir_all(save.join("sub")).unwrap();
        let cfg = dir.path().join("game.cfg");
        let targets = [
            ("g1".to_string(), save.clone(), Kind::Directory),
            ("g1".to_string(), cfg.clone(), Kind::File),
        ];
        assert!(inside_target(&save.join("a.zip"), &targets));
        assert!(inside_target(&save.join("sub/a.zip"), &targets));
        assert!(inside_target(&cfg, &targets));
        assert!(!inside_target(&dir.path().join("a.zip"), &targets));
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&save, &link).unwrap();
            assert!(inside_target(&link.join("a.zip"), &targets), "不可藉由符號連結繞過");
        }
    }

    #[test]
    fn only_missing_endpoints_are_reported_as_unsupported() {
        let api = |code: &str| CoreError::Api {
            status: 404,
            code: code.into(),
            message: "x".into(),
            conflict_id: None,
        };
        assert!(unsupported_or(api("not_found"), "備註").message.contains("不支援備註"));
        assert!(!unsupported_or(api("snapshot_not_found"), "備註").message.contains("不支援"));
    }

    #[test]
    fn storage_distinguishes_unlimited_full_and_unsupported_quota() {
        let text = |extra: serde_json::Value| {
            let mut value = json!({ "status": "ok", "usedBytes": 1, "freeBytes": 2, "totalBytes": 3 });
            value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            serde_json::from_value::<StorageInfo>(value).unwrap().quota_text()
        };
        assert!(text(json!({})).contains("未提供"));
        assert!(text(json!({ "quotaBytes": null, "quotaUsedBytes": 5 })).contains("無限制"));
        assert!(!text(json!({ "quotaBytes": 10, "quotaUsedBytes": 5 })).contains("已達上限"));
        assert!(text(json!({ "quotaBytes": 10, "quotaUsedBytes": 12 })).contains("已達上限"));
    }

    /// 尚未登入，任何連線都會失敗。
    fn offline_context(dir: &Path) -> AppContext {
        let global = GlobalOptions {
            data_dir: Some(dir.join("data")),
            json: true,
            yes: true,
            ..Default::default()
        };
        AppContext::open(global, Some(TokenBackend::File)).unwrap()
    }

    #[test]
    fn background_limit_is_saved_without_login_and_kept_when_only_viewed() {
        let dir = tempfile::tempdir().unwrap();
        offline_context(dir.path()).engine.store.set_setting("token_store", "file").unwrap();
        let data = dir.path().join("data");
        let run = |args: &[&str]| {
            let args = ["--json", "--data-dir", data.to_str().unwrap(), "options"].into_iter().chain(args.iter().copied());
            execute(crate::cli::parse_args(args).unwrap()).unwrap();
            offline_context(dir.path()).engine.store.setting("background_kib").unwrap()
        };
        assert_eq!(run(&[]), None, "只檢視時不寫入設定");
        assert_eq!(run(&["--background-kib", "512"]).as_deref(), Some("512"));
        assert_eq!(run(&[]).as_deref(), Some("512"));
        assert_eq!(run(&["--background-kib", "0"]).as_deref(), Some("0"));
    }

    #[test]
    fn invalid_background_limit_is_not_shown_as_unlimited() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = offline_context(dir.path());
        ctx.engine.store.set_setting("background_kib", "invalid").unwrap();
        assert!(cmd_options(&ctx, None).unwrap_err().message.contains("--background-kib"));
        cmd_options(&ctx, Some(0)).unwrap();
        cmd_options(&ctx, None).unwrap();
    }

    #[test]
    fn yes_never_confirms_that_the_game_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = offline_context(dir.path());
        // 在終端機執行測試時會停下來詢問，只驗證非互動環境
        if !ui::is_stdin_tty() {
            let err = confirm_swap(&ctx, "確認還原？").unwrap_err();
            assert_eq!(err.code, crate::cli::exit_code::ACTION_REQUIRED);
            assert!(err.message.contains("--game-closed"));
        }
        ctx.global.game_closed = true;
        assert!(confirm_swap(&ctx, "確認還原？").unwrap());
    }

    #[test]
    fn staged_after_an_operation_waits_for_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = offline_context(dir.path());
        let staged = Status::Staged { keys: vec!["save".into()] };
        let outcome = finish_followup_status(&ctx, &fake_game("g1", "Hades"), staged.clone(), "已解封").unwrap();
        let err = outcome.err.unwrap();
        assert_eq!((outcome.status, err.code), (staged, crate::cli::exit_code::ACTION_REQUIRED));
        assert!(err.message.contains("savehub pull g1"));
    }

    #[test]
    fn archived_status_blocks_sync_but_completes_a_restore() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = offline_context(dir.path());
        let game = fake_game("g1", "Hades");
        let archived = || Status::Archived { pending: true };
        let intent = SyncIntent::Sync {
            choose: None,
            recover_remote: false,
            confirm_empty_token: None,
            interrupted: None,
            start_token: None,
            history_token: None,
            resume_token: None,
        };
        let outcome = handle_sync_status(&ctx, &game, archived(), &intent, false, true).unwrap();
        let err = outcome.err.unwrap();
        assert_eq!((outcome.status, err.code), (archived(), crate::cli::exit_code::ACTION_REQUIRED));
        assert!(err.message.contains("Hades") && err.message.contains("game unarchive g1"));

        let outcome = finish_followup_status(&ctx, &game, archived(), "本機還原完成").unwrap();
        assert!(outcome.err.is_none());
        assert_eq!(outcome.status, archived());
    }

    #[test]
    fn failed_archiving_is_never_reported_as_success() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = offline_context(dir.path());
        let game = fake_game("g1", "Hades");
        for archived in [true, false] {
            assert!(set_archived(&ctx, &game, archived).is_err());
        }
    }

    #[test]
    fn unanswered_publish_stays_unknown_when_refused_while_archived() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = offline_context(dir.path());
        let game = fake_game("g1", "Hades");
        let refused = || CoreError::Api {
            status: 409,
            code: "game_archived".into(),
            message: "x".into(),
            conflict_id: None,
        };
        let (published, err) = publish_failure(&ctx, &game, "s1", refused());
        assert_eq!(published, Some(false));
        assert!(err.message.contains("game unarchive g1"));
        ctx.engine.store.set_publishing("g1", Some(("s1", "latest"))).unwrap();
        let (published, err) = publish_failure(&ctx, &game, "s1", refused());
        assert_eq!(published, None);
        assert!(err.message.contains("尚未確認"));
    }

    #[test]
    fn logged_out_sync_errors_use_auth_exit_code() {
        assert_eq!(sync_error_cli("g", "請重新登入").code, crate::cli::exit_code::AUTH);
        assert_eq!(sync_error_cli("g", "boom").code, crate::cli::exit_code::GENERAL);
    }

    #[test]
    fn failed_resolve_distinguishes_unknown_and_rejected() {
        assert_eq!(mutation_applied_err(&CoreError::Network("timeout".into())), None);
        assert_eq!(
            mutation_applied_err(&CoreError::Api {
                status: 409,
                code: "latest_changed".into(),
                message: "changed".into(),
                conflict_id: None,
            }),
            Some(false)
        );
        assert_eq!(mutation_applied_err(&CoreError::LoggedOut), Some(false));
        assert_eq!(
            mutation_applied_err(&CoreError::Api {
                status: 503,
                code: "http_503".into(),
                message: "unavailable".into(),
                conflict_id: None,
            }),
            None
        );
    }

    #[test]
    fn empty_restore_preview_is_rejected_and_partial_versions_list_uncovered_targets() {
        let empty = Preview {
            token: "t".into(),
            targets: BTreeMap::new(),
        };
        let unbound = refuse_empty_restore_preview(&empty, &[]).unwrap_err();
        assert_eq!(unbound.code, crate::cli::exit_code::ACTION_REQUIRED);
        assert!(unbound.message.contains("尚未綁定"));
        let missing = refuse_empty_restore_preview(&empty, &["save".into()]).unwrap_err();
        assert!(missing.message.contains("save"));
        assert!(missing.message.contains("Held"));

        let mut targets = BTreeMap::new();
        targets.insert("save".into(), savehub_core::manifest::Diff::default());
        let partial = Preview {
            token: "t".into(),
            targets,
        };
        let bound = vec!["config".into(), "save".into()];
        refuse_empty_restore_preview(&partial, &bound).unwrap();
        assert_eq!(uncovered_restore_targets(&partial, &bound), vec!["config".to_string()]);
        assert!(uncovered_restore_targets(&partial, &["save".into()]).is_empty());
    }

    #[test]
    fn resolves_game_by_id_name_or_unique_prefix() {
        let games = vec![
            fake_game("1111aaaa-0000-0000-0000-000000000001", "Elden Ring"),
            fake_game("1111bbbb-0000-0000-0000-000000000002", "Hades"),
            fake_game("2222cccc-0000-0000-0000-000000000003", "Duplicate"),
            fake_game("3333dddd-0000-0000-0000-000000000004", "Duplicate"),
        ];
        assert_eq!(resolve_game_from_list(&games, "elden ring").unwrap().name, "Elden Ring");
        assert_eq!(resolve_game_from_list(&games, "1111bbbb").unwrap().name, "Hades");
        assert!(resolve_game_from_list(&games, "1111").is_err(), "模糊前綴應失敗");
        assert!(resolve_game_from_list(&games, "Duplicate").is_err(), "同名遊戲應要求 UUID");
        assert_eq!(
            resolve_game_from_list(&games, "2222cccc-0000-0000-0000-000000000003")
                .unwrap()
                .id,
            "2222cccc-0000-0000-0000-000000000003"
        );
    }

    #[test]
    fn resolves_target_by_key_or_id() {
        let targets = vec![
            fake_target("aaaa1111-0000-0000-0000-000000000001", "save"),
            fake_target("bbbb2222-0000-0000-0000-000000000002", "config"),
        ];
        assert_eq!(resolve_target_from_list(&targets, "save").unwrap().key, "save");
        assert_eq!(resolve_target_from_list(&targets, "bbbb2222").unwrap().key, "config");
        assert!(resolve_target_from_list(&targets, "missing").is_err());
    }
}
