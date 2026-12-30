//! 匯出供回報問題的診斷內容，不含 token、存檔內容、遊戲名稱、伺服器位址與完整本機路徑。

use std::sync::Mutex;

use savehub_core::{Result, backup_location};
use savehub_core::engine::{Engine, Status};
use serde_json::{Value, json};

use crate::auto_sync::Remote;

/// 錯誤訊息會帶有路徑與網址，換成代稱。
fn redact(text: &str, private: &[(String, &str)]) -> String {
    let known = private.iter().filter(|(secret, _)| !secret.is_empty());
    known.fold(text.into(), |text: String, (secret, label)| text.replace(secret, label))
}

pub fn report(engine: &Engine, remote: &Mutex<Remote>, version: &str) -> Result<Value> {
    let store = &engine.store;
    let mut private = Vec::new();
    for (_, row) in store.all_paths()? {
        private.push((row.path.to_string_lossy().into_owned(), "<存檔位置>"));
    }
    if let Some(root) = backup_location::root(store)? {
        private.push((root.to_string_lossy().into_owned(), "<備份位置>"));
    }
    // 較長的路徑先換，否則上層目錄會先被換掉而留下其餘部分
    private.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
    let home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    private.push((home.unwrap_or_default(), "<使用者目錄>"));
    // 連線錯誤可能只帶主機名稱
    let server = store.setting("server")?.unwrap_or_default();
    let authority = server
        .split("://")
        .last()
        .unwrap_or_default()
        .split('/')
        .next()
        .unwrap_or_default();
    let host = authority.rsplit_once(':').map_or(authority, |(host, _)| host);
    private.push((host.into(), "<伺服器>"));

    let (games, error, watcher_error) = {
        let remote = remote.lock().unwrap_or_else(|e| e.into_inner());
        (
            remote.games.clone(),
            remote.error.clone(),
            remote.watcher_error.clone(),
        )
    };
    let mut rows = Vec::new();
    for game in games {
        let row = store.game(&game.id)?;
        let status = match engine.status(&game.id) {
            Some(Status::Error { message }) => Some(Status::Error {
                message: redact(&message, &private),
            }),
            Some(Status::MissingBlobs { message }) => Some(Status::MissingBlobs {
                message: redact(&message, &private),
            }),
            other => other,
        };
        rows.push(json!({
            "id": game.id,
            "configVersion": game.config_version,
            "latestSnapshotId": game.latest.map(|s| s.id),
            "openConflictCount": game.open_conflict_count,
            "hasMissingBlobs": game.has_missing_blobs,
            "archived": game.archived_at.is_some(),
            "status": status,
            "autoSync": row.auto_sync,
            "baseSnapshotId": row.base_id,
            "conflictId": row.conflict_id,
            "restoredLocally": row.held.is_some(),
            "awaitingStart": row.awaiting_start,
            "pendingUpload": row.pending.is_some(),
            "interruptedReplace": row.journal.is_some(),
            "boundTargets": store.paths(&game.id)?.len(),
            "backups": store.backups(&game.id)?.len(),
        }));
    }
    Ok(json!({
        "version": version,
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "loggedIn": engine.api.logged_in(),
        "connectionError": error.map(|e| redact(&e, &private)),
        "watcherError": watcher_error.map(|e| redact(&e, &private)),
        "games": rows,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_lose_private_parts() {
        let private = [
            (r"C:\Users\amy\Saves".to_string(), "<存檔位置>"),
            (r"C:\Users\amy".to_string(), "<使用者目錄>"),
            (String::new(), "<伺服器>"),
        ];
        let text = r"無法存取 C:\Users\amy\Saves\a.sav 與 C:\Users\amy\x";
        assert_eq!(redact(text, &private), r"無法存取 <存檔位置>\a.sav 與 <使用者目錄>\x");
    }
}
