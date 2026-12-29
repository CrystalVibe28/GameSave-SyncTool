//! 本機備份位置的設定、搬移與清理。複製與刪除逐份進行，每份都等同步結束才開始。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use savehub_core::engine::Engine;
use savehub_core::{Error, Result, backup_location};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::{App, Reply, blocking, read};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationView {
    /// 未能設定時為 None，備份仍放在各存檔位置的 `.savehub`。
    path: Option<PathBuf>,
    is_default: bool,
    /// 目前無法使用的原因，例如外接磁碟沒有連接。
    error: Option<String>,
    /// 還沒搬到這個位置的備份份數。
    outside: usize,
    /// 搬移後保留的舊副本數。
    leftovers: usize,
}

fn default_path(handle: &AppHandle) -> Result<PathBuf> {
    let dir = handle.path().app_local_data_dir();
    Ok(dir.map_err(|e| Error::Invalid(e.to_string()))?.join("backups"))
}

/// 等目前的同步結束後獨占執行，期間不會開始新的同步。
fn exclusive<T>(engine: &Engine, action: impl FnOnce() -> Result<T>) -> Result<T> {
    for _ in 0..300 {
        if let Some(_paused) = engine.pause() {
            return action();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(Error::Invalid("仍有同步正在進行，請稍後再試".into()))
}

/// 找回索引遺失的備份，再把其他位置的備份複製過來。單份失敗時保留在原位置並繼續下一份，回傳失敗原因。
fn collect(engine: &Engine) -> Result<Vec<String>> {
    let store = &engine.store;
    let mut failed = exclusive(engine, || backup_location::reindex(store))?;
    for (game_id, id) in backup_location::outside(store)? {
        if let Err(e) = exclusive(engine, || backup_location::relocate(store, &game_id, &id)) {
            failed.push(e.to_string());
        }
    }
    Ok(failed)
}

/// 必須在自動同步開始前呼叫。選過其他位置時不改動；無法使用預設位置時由設定頁顯示原因。
pub fn init(handle: &AppHandle, engine: Arc<Engine>) -> Result<()> {
    let default = default_path(handle)?;
    let current = backup_location::root(&engine.store)?;
    if current.is_none_or(|path| path == default) {
        let _ = backup_location::set_root(&engine.store, &default);
    }
    let handle = handle.clone();
    let work = move || {
        let _ = collect(&engine);
        let _ = handle.emit("changed", ());
    };
    let thread = std::thread::Builder::new().name("backups".into());
    thread.spawn(work).map_err(Error::io(&default))?;
    Ok(())
}

#[tauri::command]
pub async fn backup_location(handle: AppHandle, app: State<'_, App>) -> Reply<LocationView> {
    let engine = app.engine.clone();
    read(move || {
        let store = &engine.store;
        let path = backup_location::root(store)?;
        Ok(LocationView {
            is_default: path == Some(default_path(&handle)?),
            path,
            error: backup_location::ready(store).err().map(|e| e.to_string()),
            outside: backup_location::outside(store)?.len(),
            leftovers: store.backup_leftovers()?.len(),
        })
    })
    .await
}

/// 改用 `path` 內的備份資料夾並搬移既有備份；沒有指定時改回預設位置。
#[tauri::command]
pub async fn set_backup_location(handle: AppHandle, app: State<'_, App>, path: Option<PathBuf>) -> Reply<Vec<String>> {
    blocking(&app, move |e| {
        let path = match path {
            Some(picked) => backup_location::folder_for(&picked),
            None => default_path(&handle)?,
        };
        exclusive(e, || backup_location::set_root(&e.store, &path))?;
        collect(e)
    })
    .await
}

#[tauri::command]
pub async fn collect_backups(app: State<'_, App>) -> Reply<Vec<String>> {
    blocking(&app, collect).await
}

/// 使用者明確確認後才呼叫。
#[tauri::command]
pub async fn clear_old_backups(app: State<'_, App>) -> Reply<Vec<String>> {
    blocking(&app, |e| {
        let mut failed = Vec::new();
        for (dir, _) in e.store.backup_leftovers()? {
            if let Err(why) = exclusive(e, || backup_location::clear_leftover(&e.store, &dir)) {
                failed.push(why.to_string());
            }
        }
        Ok(failed)
    })
    .await
}
