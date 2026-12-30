#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auto_sync;
mod backups;
mod catalog_ui;
mod diagnostics;
mod play_export;
mod secrets;
mod updater;

use std::error::Error as StdError;
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use savehub_core::Error;
use savehub_core::api::{Api, Game, Retention, SyncTarget};
use savehub_core::engine::{ConflictView, Engine, FileSource, FirstSync, Preview, Source, Status};
use savehub_core::manifest::Files;
use savehub_core::scanner::Kind;
use savehub_core::store::{Backup, Store};
use serde::Serialize;
use serde_json::Value;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;

use auto_sync::{
    ManualSync, Message, Remote, classify, is_quota_exceeded_error, should_enqueue_due_on_options_change,
};

/// 開機自動啟動時帶入的參數，只留在通知區而不開視窗。
const HIDDEN: &str = "--hidden";

pub(crate) struct App {
    pub(crate) engine: Arc<Engine>,
    pub(crate) remote: Arc<Mutex<Remote>>,
    pub(crate) wake: Sender<Message>,
    pub(crate) catalog: catalog_ui::CatalogState,
}

type Reply<T> = Result<T, String>;

/// 同步與網路操作會等待很久，不可佔用 UI 或 async 執行緒。
async fn run_blocking<T: Send + 'static>(
    app: &State<'_, App>,
    action: impl FnOnce(&Engine) -> savehub_core::Result<T> + Send + 'static,
) -> savehub_core::Result<T> {
    let engine = app.engine.clone();
    match tauri::async_runtime::spawn_blocking(move || action(&engine)).await {
        Ok(result) => result,
        Err(e) => Err(Error::Invalid(e.to_string())),
    }
}

async fn blocking<T: Send + 'static>(
    app: &State<'_, App>,
    action: impl FnOnce(&Engine) -> savehub_core::Result<T> + Send + 'static,
) -> Reply<T> {
    let result = run_blocking(app, action).await;
    let _ = app.wake.send(Message::Refresh);
    result.map_err(|e| e.to_string())
}

/// 執行會同步這款遊戲的手動操作，並把最終結果通知排程，避免剛遇到配額上限又自動重試。
async fn sync_blocking(
    app: &State<'_, App>,
    game_id: String,
    action: impl FnOnce(&Engine) -> savehub_core::Result<Status> + Send + 'static,
) -> Reply<Status> {
    let started_at = Instant::now();
    let result = run_blocking(app, action).await;
    if result.is_ok() || result.as_ref().is_err_and(is_quota_exceeded_error) {
        let _ = app.wake.send(Message::Synced(ManualSync {
            game_id,
            started_at,
            outcome: classify(&result),
            unarchived: false,
        }));
    } else {
        let _ = app.wake.send(Message::Refresh);
    }
    result.map_err(|e| e.to_string())
}

/// 變更同步設定後立即返回，首次同步由排程在背景進行。
async fn configure(
    app: &State<'_, App>,
    game_id: String,
    action: impl FnOnce(&Engine, &str) -> savehub_core::Result<()> + Send + 'static,
) -> Reply<()> {
    let id = game_id.clone();
    let result = blocking(app, move |e| action(e, &id)).await;
    let _ = app.wake.send(Message::Due(game_id));
    result
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GameView {
    #[serde(flatten)]
    game: Game,
    remote_missing: bool,
    status: Option<Status>,
    transfer_id: Option<String>,
    auto_sync: bool,
    backup_keep: u32,
    /// 目前是只還原到本機的內容；封存或離線時狀態不會顯示 `held`，因此另外提供。
    held: bool,
    fixed: bool,
    deferred: bool,
    progress_backup_failed: bool,
    last_played: Option<String>,
    last_compared: Option<String>,
    first_offline: Option<String>,
    bound_targets: u32,
    backup_count: u32,
    base_id: Option<String>,
    revision: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppView {
    background_kib: u32,
    logged_in: bool,
    server: String,
    username: String,
    device_id: String,
    device_name: String,
    offline: Option<String>,
    watcher_error: Option<String>,
    games: Vec<GameView>,
}

#[tauri::command]
fn state(app: State<'_, App>) -> Reply<AppView> {
    let store = &app.engine.store;
    let setting = |key: &str| store.setting(key).ok().flatten().unwrap_or_default();
    let remote = app.remote.lock().unwrap_or_else(|e| e.into_inner());
    let mut games = Vec::new();
    for game in remote.games.iter().chain(&remote.missing) {
        let remote_missing = remote.is_missing(&game.id);
        if remote_missing && app.engine.playing(&game.id).map_err(|e| e.to_string())?.is_none() {
            continue;
        }
        let row = store.game(&game.id).map_err(|e| e.to_string())?;
        let (bound_targets, backup_count) = store.library_counts(&game.id).map_err(|e| e.to_string())?;
        games.push(GameView {
            remote_missing,
            last_played: store.setting(&format!("last-played:{}", game.id)).map_err(|e| e.to_string())?,
            last_compared: store.setting(&format!("last-compared:{}", game.id)).map_err(|e| e.to_string())?,
            first_offline: store.setting(&format!("first-offline:{}", game.id)).map_err(|e| e.to_string())?,
            base_id: row.base_id,
            bound_targets,
            backup_count,
            transfer_id: app.engine.transfer_id(&game.id),
            status: if remote_missing { Some(Status::Playing { local_only: true }) } else { app.engine.status(&game.id) },
            game: game.clone(),
            auto_sync: row.auto_sync,
            backup_keep: row.backup_keep,
            held: row.held.is_some(),
            fixed: app.engine.fixed(&game.id).map_err(|e| e.to_string())?,
            deferred: app.engine.deferred(&game.id).map_err(|e| e.to_string())?,
            progress_backup_failed: app.engine.progress_backup_failed(&game.id).map_err(|e| e.to_string())?,
            revision: remote.revisions.get(&game.id).copied().unwrap_or_default(),
        });
    }
    let mut device_name = setting("device_name");
    if device_name.is_empty() {
        device_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "我的電腦".into());
    }
    Ok(AppView {
        background_kib: setting("background_kib").parse().unwrap_or(0),
        logged_in: app.engine.api.logged_in(),
        server: setting("server"),
        username: setting("username"),
        device_id: setting("device_id"),
        device_name,
        offline: remote.error.clone(),
        watcher_error: remote.watcher_error.clone(),
        games,
    })
}

#[tauri::command]
async fn login(
    app: State<'_, App>,
    server: String,
    username: String,
    password: String,
    device_name: String,
) -> Reply<()> {
    blocking(&app, move |e| e.login(&server, &username, &password, &device_name)).await?;
    app.catalog.clear_pending();
    let _ = app.wake.send(Message::LoggedIn);
    Ok(())
}

#[tauri::command]
async fn logout(app: State<'_, App>) -> Reply<()> {
    blocking(&app, |e| e.api.logout()).await?;
    *app.remote.lock().unwrap_or_else(|e| e.into_inner()) = Remote::default();
    app.engine.clear_statuses();
    app.catalog.clear_pending();
    Ok(())
}

#[tauri::command]
async fn create_game(app: State<'_, App>, name: String) -> Reply<Game> {
    let game = blocking(&app, move |e| e.api.create_game(&name)).await?;
    // 不等下一次輪詢就能顯示
    app.remote
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .games
        .push(game.clone());
    Ok(game)
}

#[tauri::command]
async fn update_game(app: State<'_, App>, game_id: String, name: String) -> Reply<Game> {
    let id = game_id.clone();
    // 只改名稱；用 blocking 重新整理畫面，不排入同步。
    let game = blocking(&app, move |e| e.api.update_game(&id, &name)).await?;
    let mut remote = app.remote.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = remote.games.iter_mut().find(|g| g.id == game.id) {
        existing.name = game.name.clone();
    }
    Ok(game)
}

#[tauri::command]
async fn delete_game(app: State<'_, App>, game_id: String) -> Reply<()> {
    let id = game_id.clone();
    blocking(&app, move |e| {
        if e.playing(&id)?.is_some() {
            return Err(Error::Invalid("請先結束遊玩，再刪除遊戲".into()));
        }
        e.api.delete_game(&id)
    }).await?;
    app.remote
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .games
        .retain(|g| g.id != game_id);
    Ok(())
}

#[tauri::command]
async fn deleted_games(app: State<'_, App>) -> Reply<Vec<Game>> {
    let engine = app.engine.clone();
    read(move || engine.api.deleted_games()).await
}

#[tauri::command]
async fn restore_game(app: State<'_, App>, game_id: String) -> Reply<()> {
    configure(&app, game_id, |e, id| {
        if e.playing(id)?.is_some() {
            return Err(savehub_core::Error::Invalid("請先結束本機遊玩".into()));
        }
        e.api.restore_game(id)
    }).await
}

#[tauri::command]
async fn change_password(app: State<'_, App>, current: String, new: String) -> Reply<()> {
    blocking(&app, move |e| e.api.change_password(&current, &new)).await
}

#[tauri::command]
async fn devices(app: State<'_, App>) -> Reply<Value> {
    let engine = app.engine.clone();
    read(move || engine.api.devices()).await
}

#[tauri::command]
async fn revoke_device(app: State<'_, App>, device_id: String) -> Reply<()> {
    blocking(&app, move |e| e.api.revoke_device(&device_id)).await
}

#[tauri::command]
async fn storage(app: State<'_, App>) -> Reply<Value> {
    let engine = app.engine.clone();
    read(move || engine.api.storage()).await
}

#[tauri::command]
fn set_background_limit(app: State<'_, App>, kib: u32) -> Reply<()> {
    app.engine.store.set_setting("background_kib", &kib.to_string()).map_err(|e| e.to_string())
}

#[tauri::command]
async fn autostart(handle: AppHandle) -> Reply<bool> {
    handle.autolaunch().is_enabled().map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_autostart(handle: AppHandle, enabled: bool) -> Reply<()> {
    let manager = handle.autolaunch();
    let result = if enabled { manager.enable() } else { manager.disable() };
    result.map_err(|e| e.to_string())
}

/// 使用者取消選擇位置時回傳 false。
#[tauri::command]
async fn export_diagnostics(handle: AppHandle, app: State<'_, App>) -> Reply<bool> {
    let (engine, remote) = (app.engine.clone(), app.remote.clone());
    let export = move || -> Reply<bool> {
        let dialog = handle.dialog().file().add_filter("JSON", &["json"]);
        let Some(path) = dialog.set_file_name("savehub-diagnostics.json").blocking_save_file() else {
            return Ok(false);
        };
        let path = path.into_path().map_err(|e| e.to_string())?;
        let version = handle.package_info().version.to_string();
        let report = diagnostics::report(&engine, &remote, &version).map_err(|e| e.to_string())?;
        std::fs::write(&path, format!("{report:#}")).map_err(|e| format!("無法寫入診斷檔：{e}"))?;
        Ok(true)
    };
    tauri::async_runtime::spawn_blocking(export)
        .await
        .map_err(|e| e.to_string())?
}

#[derive(Serialize)]
struct TargetView {
    #[serde(flatten)]
    target: SyncTarget,
    /// 本裝置綁定的路徑。
    path: Option<PathBuf>,
}

#[tauri::command]
async fn targets(app: State<'_, App>, game_id: String) -> Reply<Vec<TargetView>> {
    let engine = app.engine.clone();
    let load = move || {
        let rows = engine.store.paths(&game_id)?;
        let targets = engine.api.targets(&game_id)?;
        let view = |target: SyncTarget| TargetView {
            path: rows.iter().find(|r| r.target_id == target.id).map(|r| r.path.clone()),
            target,
        };
        Ok(targets.into_iter().map(view).collect())
    };
    read(load).await
}

/// 只讀取資料的命令，不觸發重新輪詢。
async fn read<T: Send + 'static>(action: impl FnOnce() -> savehub_core::Result<T> + Send + 'static) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(action)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_path(handle: AppHandle, kind: Kind) -> Reply<Option<String>> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let dialog = handle.dialog().file();
        match kind {
            Kind::Directory => dialog.blocking_pick_folder(),
            Kind::File => dialog.blocking_pick_file(),
        }
    });
    let Some(path) = picked.await.map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let path = path.into_path().map_err(|e| e.to_string())?;
    path.into_os_string()
        .into_string()
        .map(Some)
        .map_err(|_| "路徑不是有效的 Unicode".into())
}

#[tauri::command]
async fn add_target(app: State<'_, App>, game_id: String, key: String, kind: Kind, path: String) -> Reply<()> {
    configure(&app, game_id, move |e, id| e.add_target(id, &key, kind, &path)).await
}

#[tauri::command]
async fn bind_target(app: State<'_, App>, game_id: String, target: SyncTarget, path: String) -> Reply<()> {
    configure(&app, game_id, move |e, id| e.bind(id, &target, &path)).await
}

#[tauri::command]
async fn unbind_target(app: State<'_, App>, game_id: String, target_id: String) -> Reply<()> {
    configure(&app, game_id, move |e, id| e.unbind(id, &target_id)).await
}

#[tauri::command]
async fn update_target(
    app: State<'_, App>,
    game_id: String,
    target_id: String,
    include: Vec<String>,
    exclude: Vec<String>,
) -> Reply<()> {
    configure(&app, game_id, move |e, id| {
        e.update_target(id, &target_id, &include, &exclude)
    })
    .await
}

#[tauri::command]
async fn delete_target(app: State<'_, App>, game_id: String, target_id: String) -> Reply<()> {
    configure(&app, game_id, move |e, id| e.delete_target(id, &target_id)).await
}

#[tauri::command]
async fn preview_history(app: State<'_, App>, game_id: String) -> Reply<savehub_core::engine::HistoryPreview> {
    blocking(&app, move |e| e.preview_history(&game_id)).await
}

#[tauri::command]
async fn choose_history(app: State<'_, App>, game_id: String, token: String, use_remote: bool) -> Reply<Status> {
    sync_blocking(&app, game_id.clone(), move |e| e.choose_history(&game_id, &token, use_remote)).await
}

#[tauri::command]
async fn set_deferred(app: State<'_, App>, game_id: String, deferred: bool) -> Reply<()> {
    if !deferred {
        return Err("請先重新比對兩端，再確認恢復同步".into());
    }
    blocking(&app, move |e| e.set_deferred(&game_id, true)).await
}

#[tauri::command]
async fn review_resume(
    app: State<'_, App>,
    game_id: String,
    token: Option<String>,
) -> Reply<Option<savehub_core::engine::HistoryPreview>> {
    blocking(&app, move |e| e.review_resume(&game_id, token.as_deref())).await
}

#[tauri::command]
async fn set_fixed(app: State<'_, App>, game_id: String, fixed: bool) -> Reply<()> {
    blocking(&app, move |e| e.set_fixed(&game_id, fixed)).await
}

#[tauri::command]
async fn preview_play(app: State<'_, App>, game_id: String) -> Reply<savehub_core::engine::PlayPreview> {
    blocking(&app, move |e| e.preview_play(&game_id)).await
}

#[tauri::command]
async fn start_play(app: State<'_, App>, game_id: String, token: String, take_over: bool) -> Reply<()> {
    blocking(&app, move |e| e.start_play(&game_id, &token, take_over).map(|_| ())).await
}

#[tauri::command]
async fn end_play(app: State<'_, App>, game_id: String) -> Reply<Status> {
    if app.remote.lock().unwrap_or_else(|e| e.into_inner()).is_missing(&game_id) {
        return Err("遠端已找不到遊戲，請重新確認結束本機保護".into());
    }
    sync_blocking(&app, game_id.clone(), move |e| e.end_play(&game_id)).await
}

fn require_missing(app: &App, game_id: &str) -> Reply<()> {
    if !app.remote.lock().unwrap_or_else(|e| e.into_inner()).is_missing(game_id) {
        return Err("遊戲清單已變更，請重新確認".into());
    }
    Ok(())
}

#[tauri::command]
async fn backup_play_local(app: State<'_, App>, game_id: String) -> Reply<()> {
    require_missing(&app, &game_id)?;
    run_blocking(&app, move |e| e.backup_play_local(&game_id)).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn end_play_local(app: State<'_, App>, game_id: String) -> Reply<()> {
    require_missing(&app, &game_id)?;
    run_blocking(&app, move |e| e.end_play_local(&game_id)).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn export_play_backup(
    handle: AppHandle, app: State<'_, App>, game_id: String, backup_id: String,
) -> Reply<bool> {
    let Some(path) = pick_path(handle, Kind::Directory).await? else { return Ok(false) };
    require_missing(&app, &game_id)?;
    run_blocking(&app, move |e| play_export::export_play(e, &game_id, &backup_id, path.as_ref()))
        .await.map(|_| true).map_err(|e| e.to_string())
}

#[tauri::command]
async fn sync(app: State<'_, App>, game_id: String, confirm_empty: Option<String>) -> Reply<Status> {
    let id = game_id.clone();
    sync_blocking(&app, game_id, move |e| match confirm_empty {
        Some(seen) => e.sync_confirm_empty(&id, &seen),
        None => e.sync(&id),
    })
    .await
}

#[tauri::command]
async fn repair(app: State<'_, App>, game_id: String) -> Reply<Status> {
    let id = game_id.clone();
    sync_blocking(&app, game_id, move |e| e.sync_repair(&id)).await
}

#[tauri::command]
async fn recover_confirmed(app: State<'_, App>, game_id: String) -> Reply<Status> {
    sync_blocking(&app, game_id.clone(), move |e| e.recover_confirmed(&game_id)).await
}

#[tauri::command]
async fn keep_interrupted(app: State<'_, App>, game_id: String, token: String) -> Reply<Status> {
    let id = game_id.clone();
    sync_blocking(&app, game_id, move |e| e.keep_interrupted(&id, &token)).await
}

#[tauri::command]
fn cancel_transfer(app: State<'_, App>, game_id: String, transfer_id: String) -> bool {
    app.engine.cancel_transfer(&game_id, &transfer_id)
}

#[tauri::command]
async fn preview_held(app: State<'_, App>, game_id: String) -> Reply<savehub_core::engine::HistoryPreview> {
    blocking(&app, move |e| e.preview_held(&game_id)).await
}

#[tauri::command]
async fn upload_held(app: State<'_, App>, game_id: String, token: String) -> Reply<Status> {
    sync_blocking(&app, game_id.clone(), move |e| e.confirm_held_upload(&game_id, &token)).await
}

#[tauri::command]
async fn set_options(app: State<'_, App>, game_id: String, auto_sync: bool, backup_keep: u32) -> Reply<()> {
    let id = game_id.clone();
    let was_auto = blocking(&app, move |e| {
        let prev = e.store.game(&id)?.auto_sync;
        e.store.set_options(&id, auto_sync, backup_keep.clamp(1, 100))?;
        Ok(prev)
    })
    .await?;
    if should_enqueue_due_on_options_change(was_auto, auto_sync) {
        // 重新開啟自動同步時立即排入同步，不等下一次輪詢或退避結束
        let _ = app.wake.send(Message::Due(game_id));
    }
    Ok(())
}

#[tauri::command]
async fn retention(app: State<'_, App>, game_id: String) -> Reply<Retention> {
    let engine = app.engine.clone();
    read(move || engine.api.retention(&game_id)).await
}

#[tauri::command]
async fn set_retention(app: State<'_, App>, game_id: String, value: Retention) -> Reply<Retention> {
    blocking(&app, move |e| e.api.set_retention(&game_id, &value)).await
}

#[tauri::command]
async fn history(app: State<'_, App>, game_id: String, page: u32, status: Option<String>) -> Reply<Value> {
    let engine = app.engine.clone();
    read(move || {
        engine
            .api
            .snapshots_with_status(&game_id, status.as_deref().unwrap_or("completed"), page)
    })
    .await
}

#[tauri::command]
async fn compare_backups(app: State<'_, App>, game_id: String) -> Reply<std::collections::BTreeMap<String, Option<bool>>> {
    let engine = app.engine.clone();
    read(move || engine.compare_backups(&game_id)).await
}

#[tauri::command]
async fn backups(app: State<'_, App>, game_id: String) -> Reply<Vec<Backup>> {
    app.engine.store.backups(&game_id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn pin(app: State<'_, App>, source: Source, pinned: bool) -> Reply<()> {
    blocking(&app, move |e| match source {
        Source::Snapshot { id } => e.api.pin(&id, pinned),
        Source::Backup { id } => e.store.pin_backup(&id, pinned),
    })
    .await
}

#[tauri::command]
async fn preview(app: State<'_, App>, game_id: String, source: Source) -> Reply<Preview> {
    let engine = app.engine.clone();
    read(move || engine.preview(&game_id, &source)).await
}

#[tauri::command]
async fn preview_current(app: State<'_, App>, game_id: String) -> Reply<Preview> {
    let engine = app.engine.clone();
    read(move || engine.preview_current(&game_id)).await
}

#[tauri::command]
async fn restore(app: State<'_, App>, game_id: String, source: Source, token: String) -> Reply<Status> {
    let id = game_id.clone();
    sync_blocking(&app, game_id, move |e| e.restore(&id, &source, &token)).await
}

/// 只列出開始首次同步會發生的事，不代表同意開始。
#[tauri::command]
async fn first_sync(app: State<'_, App>, game_id: String) -> Reply<FirstSync> {
    let engine = app.engine.clone();
    read(move || engine.first_sync(&game_id)).await
}

/// 使用者看過 `first_sync` 後明確按下開始。`token` 過期時拒絕。
#[tauri::command]
async fn start_first_sync(app: State<'_, App>, game_id: String, token: String) -> Reply<Status> {
    let id = game_id.clone();
    sync_blocking(&app, game_id, move |e| e.start_first_sync(&id, &token)).await
}

#[tauri::command]
async fn choose(
    app: State<'_, App>,
    game_id: String,
    keys: Vec<String>,
    use_remote: bool,
    snapshot_id: String,
    token: String,
) -> Reply<Status> {
    let id = game_id.clone();
    sync_blocking(&app, game_id, move |e| {
        e.choose(&id, &keys, use_remote, &snapshot_id, &token)
    })
    .await
}

#[tauri::command]
async fn publish(app: State<'_, App>, game_id: String, snapshot_id: String, expected_latest: String) -> Reply<Status> {
    let id = game_id.clone();
    sync_blocking(&app, game_id, move |e| {
        e.publish(&id, &snapshot_id, &expected_latest).map_err(|why| {
            // 斷線、伺服器錯誤或封存中重試時可能已經發布，不可讓使用者以為確定失敗
            if e.publish_unsettled(&id, &snapshot_id) {
                Error::Invalid(format!(
                    "發布結果尚未確認，不會自動重試。請等連線恢復並確認版本歷史，再決定是否重新發布（{why}）"
                ))
            } else {
                why
            }
        })
    })
    .await
}

/// 較舊的 server 沒有版本管理端點，未知路徑回 `not_found`；資源不存在則是 `snapshot_not_found` 等。
fn supported<T>(result: savehub_core::Result<T>) -> savehub_core::Result<T> {
    result.map_err(|e| {
        if e.code() == "not_found" {
            Error::Invalid("伺服器版本較舊，不支援這項功能。請先更新伺服器".into())
        } else {
            e
        }
    })
}

#[tauri::command]
async fn set_archived(app: State<'_, App>, game_id: String, archived: bool) -> Reply<Option<Status>> {
    let started_at = Instant::now();
    let id = game_id.clone();
    let result = run_blocking(&app, move |e| supported(e.set_archived(&id, archived))).await;
    let manual = match &result {
        Ok(Some(status)) => Some((classify(&Ok(status.clone())), !archived)),
        Err(err) if is_quota_exceeded_error(err) => {
            Some((classify(&Err(Error::Invalid(err.to_string()))), false))
        }
        _ => None,
    };
    if let Some((outcome, unarchived)) = manual {
        let _ = app.wake.send(Message::Synced(ManualSync {
            game_id,
            started_at,
            outcome,
            unarchived,
        }));
    } else {
        let _ = app.wake.send(Message::Refresh);
    }
    result.map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_note(app: State<'_, App>, snapshot_id: String, note: String) -> Reply<()> {
    blocking(&app, move |e| {
        supported(e.api.update_snapshot_note(&snapshot_id, &note)).map(|_| ())
    })
    .await
}

/// 匯出並驗證整個版本，回傳其中涵蓋的目標；使用者取消選擇位置時為 None。只讀取 server，不影響同步。
#[tauri::command]
async fn export_snapshot(
    handle: AppHandle,
    app: State<'_, App>,
    snapshot_id: String,
    file_name: String,
) -> Reply<Option<Vec<String>>> {
    let engine = app.engine.clone();
    let export = move || -> Reply<Option<Vec<String>>> {
        let dialog = handle.dialog().file().add_filter("ZIP", &["zip"]);
        let Some(path) = dialog.set_file_name(file_name).blocking_save_file() else {
            return Ok(None);
        };
        let path = path.into_path().map_err(|e| e.to_string())?;
        let manifest = supported(engine.export_snapshot(&snapshot_id, &path)).map_err(|e| e.to_string())?;
        Ok(Some(manifest.target_keys))
    };
    tauri::async_runtime::spawn_blocking(export)
        .await
        .map_err(|e| e.to_string())?
}

/// 版本中的檔案，依目標分組，供選擇要單獨還原的檔案。
#[tauri::command]
async fn snapshot_files(app: State<'_, App>, snapshot_id: String) -> Reply<Files> {
    let engine = app.engine.clone();
    read(move || Ok(engine.api.snapshot(&snapshot_id)?.files())).await
}

#[tauri::command]
async fn preview_file(app: State<'_, App>, game_id: String, source: FileSource) -> Reply<Preview> {
    let engine = app.engine.clone();
    read(move || engine.preview_file(&game_id, &source)).await
}

#[tauri::command]
async fn restore_file(app: State<'_, App>, game_id: String, source: FileSource, token: String) -> Reply<Status> {
    let id = game_id.clone();
    sync_blocking(&app, game_id, move |e| e.restore_file(&id, &source, &token)).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictsView {
    /// 本裝置應優先處理的 conflictId。
    local_conflict_id: Option<String>,
    conflicts: Vec<ConflictView>,
}

/// 遊戲所有未解決的衝突，包含其他裝置的；另外指出本裝置的衝突 ID 供優先顯示。
#[tauri::command]
async fn conflicts(app: State<'_, App>, game_id: String) -> Reply<ConflictsView> {
    let engine = app.engine.clone();
    read(move || {
        let open = engine.api.open_conflicts(&game_id)?;
        let local_conflict_id = {
            let stored = engine.store.game(&game_id)?.conflict_id;
            let in_status = match engine.status(&game_id) {
                Some(Status::Conflict { conflict_id }) => Some(conflict_id),
                _ => None,
            };
            let device_id = engine.store.setting("device_id")?.unwrap_or_default();
            in_status
                .into_iter()
                .chain(stored)
                .find(|id| open.iter().any(|c| &c.id == id))
                .or_else(|| open.iter().find(|c| c.device_id == device_id).map(|c| c.id.clone()))
        };
        let conflicts = open
            .iter()
            .map(|c| engine.conflict(&c.id))
            .collect::<savehub_core::Result<Vec<_>>>()?;
        Ok(ConflictsView {
            local_conflict_id,
            conflicts,
        })
    })
    .await
}

#[tauri::command]
async fn resolve(
    app: State<'_, App>,
    game_id: String,
    conflict_id: String,
    keep_local: bool,
    expected_latest: String,
) -> Reply<Status> {
    let id = game_id.clone();
    sync_blocking(&app, game_id, move |e| {
        e.resolve(&id, &conflict_id, keep_local, &expected_latest)
    })
    .await
}

fn show(handle: &AppHandle) {
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn show_attention(handle: &AppHandle, id: &str, name: Option<&str>, reason: &str) {
    // 使用者正在看視窗時，畫面已經會提示
    let window = handle.get_webview_window("main");
    if window.is_some_and(|w| w.is_focused().unwrap_or(false)) {
        return;
    }
    let text = match reason {
        "backup" => "本機備份未完成，請檢查存檔與備份位置及剩餘空間。",
        "recovery" => "換檔中斷，請先關閉遊戲並檢查復原。",
        "history" => "無法確認伺服器版本歷史，請比對兩邊的進度。",
        "conflict" => "兩台裝置都有新的存檔，請選擇要繼續使用的版本。",
        "choice" => "存檔有差異，請比對並選擇要保留的版本。",
        "staged" => "新版只下載到暫存區，請關閉遊戲後確認套用。",
        "missing" => "伺服器缺少存檔內容，請檢查是否能補傳。",
        "overdue" => "已超過 24 小時未成功比對，請確認網路與登入狀態。",
        _ => "同步失敗，請開啟 SaveHub 查看原因。",
    };
    let _ = handle
        .notification()
        .builder()
        .extra("gameId", id.to_owned())
        .title(name.map_or_else(|| "本機備份需要處理".to_owned(), |name| format!("「{name}」需要處理")))
        .body(text)
        .show();
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn StdError>> {
    let dir = app.path().app_local_data_dir()?;
    std::fs::create_dir_all(&dir)?;
    let store = Store::open(&dir.join("client.db"))?;
    let api = Api::new(store.setting("server")?.unwrap_or_default(), Box::new(secrets::Secrets));
    let handle = app.handle().clone();
    let notify_ui = move || {
        let _ = handle.emit("changed", ());
    };
    let engine = Arc::new(Engine::new(store, api, Box::new(notify_ui.clone())));
    backups::init(app.handle(), engine.clone())?;
    let remote = Arc::new(Mutex::new(Remote::initial(&engine)));
    let (wake, messages) = channel();
    app.manage(App {
        engine: engine.clone(),
        remote: remote.clone(),
        wake: wake.clone(),
        catalog: catalog_ui::CatalogState::new(dir.join("catalog-cache")),
    });
    updater::init(app);
    let handle = app.handle().clone();
    app.notification().on_action(move |action| {
        show(&handle);
        if let Some(id) = action.notification().and_then(|n| n.extra().get("gameId")).and_then(Value::as_str) {
            let _ = handle.emit("open-game", id);
        }
    })?;
    // 租約與自動同步開關獨立，啟動時先為尚未結束的階段續期。
    let playing = Arc::downgrade(&engine);
    let handle = app.handle().clone();
    let library = remote.clone();
    std::thread::Builder::new().name("play-session".into()).spawn(move || {
        while let Some(engine) = playing.upgrade() {
            let next = Instant::now() + std::time::Duration::from_secs(300);
            if let Ok(paths) = engine.store.all_paths() {
                let ids: std::collections::HashSet<_> = paths.into_iter().map(|(id, _)| id).collect();
                for id in ids {
                    let missing = library.lock().unwrap_or_else(|e| e.into_inner()).is_missing(&id);
                    let result = if missing {
                        if !engine.playing(&id).is_ok_and(|s| s.is_some()) {
                            continue;
                        }
                        engine.backup_play_local(&id)
                    } else {
                        engine.renew_play(&id)
                    };
                    if let Err(e) = result {
                        eprintln!("遊玩備份未完成，仍保護本機存檔：{e}");
                    }
                    auto_sync::notify_reminders(&engine, &id, None, |reason| {
                        // 啟動時可能還沒取得清單，通知仍可依遊戲 ID 導引。
                        let library = library.lock().unwrap_or_else(|e| e.into_inner());
                        let name = library.games.iter().chain(&library.missing)
                            .find(|game| game.id == id).map(|game| game.name.clone());
                        drop(library);
                        show_attention(&handle, &id, name.as_deref(), reason);
                    });
                }
            }
            drop(engine);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    })?;
    let handle = app.handle().clone();
    let notify_attention = move |game: &Game, reason: &str| {
        show_attention(&handle, &game.id, Some(&game.name), reason);
    };
    std::thread::Builder::new()
        .name("auto-sync".into())
        .spawn(move || auto_sync::run(engine, remote, notify_ui, notify_attention, wake, messages))?;

    let open = MenuItem::with_id(app, "open", "開啟 SaveHub", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "結束並停止同步", true, None::<&str>)?;
    let mut tray = TrayIconBuilder::new()
        .tooltip("SaveHub")
        .menu(&Menu::with_items(app, &[&open, &quit])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|handle, event| match event.id.as_ref() {
            "open" => show(handle),
            "quit" => {
                let handle = handle.clone();
                let engine = handle.state::<App>().engine.clone();
                std::thread::spawn(move || {
                    let paused = engine.wait_for_shutdown();
                    // exit 會將事件排入主執行緒。直到程序結束都不可再開放新操作。
                    handle.exit(0);
                    std::mem::forget(paused);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                ..
            } = event
            {
                show(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    if !std::env::args().any(|arg| arg == HIDDEN) {
        show(app.handle());
    }
    Ok(())
}

fn main() {
    tauri::Builder::default()
        // 必須最先註冊。兩個程序同時換發 token 會讓其中一個被登出
        .plugin(tauri_plugin_single_instance::init(|handle, _, _| show(handle)))
        .plugin(tauri_plugin_autostart::Builder::new().arg(HIDDEN).build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .setup(setup)
        .on_window_event(|window, event| {
            // 關閉視窗後仍要自動同步，由通知區圖示結束
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            state,
            login,
            logout,
            create_game,
            update_game,
            delete_game,
            deleted_games,
            restore_game,
            change_password,
            devices,
            revoke_device,
            storage,
            autostart,
            set_autostart,
            set_background_limit,
            export_diagnostics,
            targets,
            pick_path,
            add_target,
            bind_target,
            unbind_target,
            update_target,
            delete_target,
            sync,
            preview_history,
            choose_history,
            set_fixed,
            set_deferred,
            review_resume,
            preview_play,
            start_play,
            end_play,
            backup_play_local,
            end_play_local,
            export_play_backup,
            repair,
            recover_confirmed,
            keep_interrupted,
            cancel_transfer,
            preview_held,
            upload_held,
            set_options,
            retention,
            set_retention,
            history,
            backups,
            compare_backups,
            pin,
            preview,
            preview_current,
            restore,
            first_sync,
            start_first_sync,
            choose,
            publish,
            set_archived,
            set_note,
            export_snapshot,
            snapshot_files,
            preview_file,
            restore_file,
            conflicts,
            resolve,
            backups::backup_location,
            backups::set_backup_location,
            backups::collect_backups,
            backups::clear_old_backups,
            catalog_ui::catalog_sync,
            catalog_ui::catalog_search,
            catalog_ui::catalog_detect,
            catalog_ui::catalog_preview_anchor,
            catalog_ui::catalog_inspect_draft,
            catalog_ui::catalog_confirm_draft,
            catalog_ui::catalog_discard_plan,
            catalog_ui::catalog_apply_plan,
            catalog_ui::catalog_preview_submission,
            catalog_ui::catalog_submit_game,
            catalog_ui::catalog_my_submissions,
            updater::updater_status,
            updater::updater_set_prefs,
            updater::updater_check,
            updater::updater_download,
            updater::updater_install
        ])
        .run(tauri::generate_context!())
        .expect("無法啟動 SaveHub");
}
