#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auto_sync;
mod secrets;

use std::error::Error as StdError;
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use savehub_core::api::{Api, Game, Retention, SyncTarget};
use savehub_core::engine::{ConflictView, Engine, Preview, Source, Status};
use savehub_core::scanner::Kind;
use savehub_core::store::{Backup, Store};
use serde::Serialize;
use serde_json::Value;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_dialog::DialogExt;

use auto_sync::{Message, Remote};

struct App {
    engine: Arc<Engine>,
    remote: Arc<Mutex<Remote>>,
    wake: Sender<Message>,
}

type Reply<T> = Result<T, String>;

/// 同步與網路操作會等待很久，不可佔用 UI 或 async 執行緒。
async fn blocking<T: Send + 'static>(
    app: &State<'_, App>,
    action: impl FnOnce(&Engine) -> savehub_core::Result<T> + Send + 'static,
) -> Reply<T> {
    let engine = app.engine.clone();
    let result = tauri::async_runtime::spawn_blocking(move || action(&engine)).await;
    let _ = app.wake.send(Message::Refresh);
    result.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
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
    status: Option<Status>,
    auto_sync: bool,
    backup_keep: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppView {
    logged_in: bool,
    server: String,
    username: String,
    device_name: String,
    offline: Option<String>,
    games: Vec<GameView>,
}

#[tauri::command]
fn state(app: State<'_, App>) -> Reply<AppView> {
    let store = &app.engine.store;
    let setting = |key: &str| store.setting(key).ok().flatten().unwrap_or_default();
    let remote = app.remote.lock().unwrap_or_else(|e| e.into_inner());
    let mut games = Vec::new();
    for game in &remote.games {
        let row = store.game(&game.id).map_err(|e| e.to_string())?;
        games.push(GameView {
            status: app.engine.status(&game.id),
            game: game.clone(),
            auto_sync: row.auto_sync,
            backup_keep: row.backup_keep,
        });
    }
    let mut device_name = setting("device_name");
    if device_name.is_empty() {
        device_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "我的電腦".into());
    }
    Ok(AppView {
        logged_in: app.engine.api.logged_in(),
        server: setting("server"),
        username: setting("username"),
        device_name,
        offline: remote.error.clone(),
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
    blocking(&app, move |e| e.login(&server, &username, &password, &device_name)).await
}

#[tauri::command]
async fn logout(app: State<'_, App>) -> Reply<()> {
    blocking(&app, |e| e.api.logout()).await?;
    *app.remote.lock().unwrap_or_else(|e| e.into_inner()) = Remote::default();
    app.engine.clear_statuses();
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
async fn sync(app: State<'_, App>, game_id: String, confirm_empty: bool) -> Reply<Status> {
    blocking(&app, move |e| {
        if confirm_empty {
            e.sync_confirm_empty(&game_id)
        } else {
            e.sync(&game_id)
        }
    })
    .await
}

#[tauri::command]
async fn upload_held(app: State<'_, App>, game_id: String) -> Reply<Status> {
    blocking(&app, move |e| e.upload_held(&game_id)).await
}

#[tauri::command]
async fn set_options(app: State<'_, App>, game_id: String, auto_sync: bool, backup_keep: u32) -> Reply<()> {
    blocking(&app, move |e| {
        e.store.set_options(&game_id, auto_sync, backup_keep.clamp(1, 100))
    })
    .await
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
async fn history(app: State<'_, App>, game_id: String, page: u32) -> Reply<Value> {
    let engine = app.engine.clone();
    read(move || engine.api.snapshots(&game_id, page)).await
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
async fn restore(app: State<'_, App>, game_id: String, source: Source, token: String) -> Reply<Status> {
    blocking(&app, move |e| e.restore(&game_id, &source, &token)).await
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
    blocking(&app, move |e| {
        e.choose(&game_id, &keys, use_remote, &snapshot_id, &token)
    })
    .await
}

#[tauri::command]
async fn publish(app: State<'_, App>, game_id: String, snapshot_id: String, expected_latest: String) -> Reply<Status> {
    blocking(&app, move |e| e.publish(&game_id, &snapshot_id, &expected_latest)).await
}

/// 遊戲所有未解決的衝突，包含其他裝置的。
#[tauri::command]
async fn conflicts(app: State<'_, App>, game_id: String) -> Reply<Vec<ConflictView>> {
    let engine = app.engine.clone();
    read(move || {
        engine
            .api
            .open_conflicts(&game_id)?
            .iter()
            .map(|c| engine.conflict(&c.id))
            .collect()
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
    blocking(&app, move |e| {
        e.resolve(&game_id, &conflict_id, keep_local, &expected_latest)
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
    let remote = Arc::new(Mutex::new(Remote::default()));
    let (wake, messages) = channel();
    app.manage(App {
        engine: engine.clone(),
        remote: remote.clone(),
        wake: wake.clone(),
    });
    std::thread::Builder::new()
        .name("auto-sync".into())
        .spawn(move || auto_sync::run(engine, remote, notify_ui, wake, messages))?;

    let open = MenuItem::with_id(app, "open", "開啟 SaveHub", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "結束並停止同步", true, None::<&str>)?;
    let mut tray = TrayIconBuilder::new()
        .tooltip("SaveHub")
        .menu(&Menu::with_items(app, &[&open, &quit])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|handle, event| match event.id.as_ref() {
            "open" => show(handle),
            _ => handle.exit(0),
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
    Ok(())
}

fn main() {
    tauri::Builder::default()
        // 必須最先註冊。兩個程序同時換發 token 會讓其中一個被登出
        .plugin(tauri_plugin_single_instance::init(|handle, _, _| show(handle)))
        .plugin(tauri_plugin_dialog::init())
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
            targets,
            pick_path,
            add_target,
            bind_target,
            unbind_target,
            update_target,
            delete_target,
            sync,
            upload_held,
            set_options,
            retention,
            set_retention,
            history,
            backups,
            pin,
            preview,
            restore,
            choose,
            publish,
            conflicts,
            resolve
        ])
        .run(tauri::generate_context!())
        .expect("無法啟動 SaveHub");
}
