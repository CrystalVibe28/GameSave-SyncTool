//! 診斷用的 SQLite 唯讀檢視。不建立資料庫、不遷移、不寫入，並讀取 WAL 中已提交的內容。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;

use crate::scanner::Kind;
use crate::{Error, Result};

/// 本機資料庫的唯讀檢查結果。
#[derive(Clone, Debug)]
pub enum ReadOnlyInspect {
    /// 資料庫檔不存在。
    Missing,
    /// 檔案存在但無法以唯讀方式取得一致內容。
    Unreadable,
    Ready(ReadOnlySnapshot),
}

/// 去識別診斷所需的本機狀態。遊戲 ID 只供呼叫端排序，不可寫進診斷輸出。
#[derive(Clone, Debug)]
pub struct ReadOnlySnapshot {
    /// `settings.token_store`；沒有該列時為 `None`。
    pub token_store: Option<String>,
    pub games: Vec<ReadOnlyGame>,
    pub locations: Vec<BoundLocation>,
}

#[derive(Clone, Debug)]
pub struct ReadOnlyGame {
    pub id: String,
    pub readable: bool,
    pub auto_sync: Option<bool>,
    pub backup_keep: Option<u32>,
    pub config_version: Option<i64>,
    pub has_base: bool,
    pub restored_locally: bool,
    pub awaiting_start: bool,
    pub pending_upload: bool,
    pub pending_publish: bool,
    pub interrupted_replace: bool,
    pub interrupted_paused: bool,
    pub has_conflict: bool,
    pub bound_targets: usize,
    pub backups: usize,
}

#[derive(Clone, Debug)]
pub struct BoundLocation {
    pub path: PathBuf,
    /// 無法從舊資料判斷類型時為 `None`，呼叫端應以較嚴的目錄規則保護。
    pub kind: Option<Kind>,
}

#[derive(Deserialize)]
struct TargetKind {
    kind: Kind,
}

#[derive(Deserialize)]
struct BackupTargets {
    dir: PathBuf,
}

/// 以唯讀方式檢查既有資料庫。路徑不存在回 [`ReadOnlyInspect::Missing`]。
/// 拒絕符號連結。不建立 WAL/SHM，也不忽略有內容的 WAL。
///
/// SQLite 文件（wal.html §5、uri.html `immutable`）：WAL 模式庫即使副檔已刪，
/// 一般 `READ_ONLY` 仍可能新建 `-wal`/`-shm`。無 WAL 或 WAL 為空時改走
/// `immutable=1`；有內容的 WAL 必須搭配既有 SHM 讀取，缺 SHM 則拒絕。
pub fn inspect_readonly(db_path: &Path) -> Result<ReadOnlyInspect> {
    let db_meta = match fs::symlink_metadata(db_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ReadOnlyInspect::Missing),
        Err(e) => return Err(Error::io(db_path)(e)),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Ok(ReadOnlyInspect::Unreadable);
        }
        Ok(meta) => meta,
    };
    let before = match sidecar_state(db_path) {
        Ok(state) => state,
        Err(_) => return Ok(ReadOnlyInspect::Unreadable),
    };
    if before.wal_has_content() {
        return read_with_wal(db_path, &before);
    }
    let first = match read_snapshot(db_path, true) {
        Ok(snapshot) => snapshot,
        Err(_) => return Ok(ReadOnlyInspect::Unreadable),
    };
    let after = match sidecar_state(db_path) {
        Ok(state) => state,
        Err(_) => return Ok(ReadOnlyInspect::Unreadable),
    };
    if sidecar_created(&before, &after) {
        return Ok(ReadOnlyInspect::Unreadable);
    }
    if after.wal_has_content() || db_changed(&db_meta, db_path) {
        if after.wal_has_content() {
            return read_with_wal(db_path, &after);
        }
        // 重讀前重取 metadata；仍無法確認一致就拒絕，不改用較寬鬆的開啟方式。
        let retry_meta = match fs::symlink_metadata(db_path) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Ok(ReadOnlyInspect::Unreadable);
            }
            Ok(meta) => meta,
            Err(_) => return Ok(ReadOnlyInspect::Unreadable),
        };
        let second = match read_snapshot(db_path, true) {
            Ok(snapshot) => snapshot,
            Err(_) => return Ok(ReadOnlyInspect::Unreadable),
        };
        let again = match sidecar_state(db_path) {
            Ok(state) => state,
            Err(_) => return Ok(ReadOnlyInspect::Unreadable),
        };
        if sidecar_created(&before, &again) || again.wal_has_content() || db_changed(&retry_meta, db_path) {
            return Ok(ReadOnlyInspect::Unreadable);
        }
        return Ok(ReadOnlyInspect::Ready(second));
    }
    Ok(ReadOnlyInspect::Ready(first))
}

fn read_with_wal(db_path: &Path, state: &SidecarState) -> Result<ReadOnlyInspect> {
    if !state.shm_readable {
        // 有內容的 WAL 卻沒有 SHM 時，SQLite 會嘗試建立 SHM；預覽必須拒絕。
        return Ok(ReadOnlyInspect::Unreadable);
    }
    match read_snapshot(db_path, false) {
        Ok(snapshot) => {
            let after = sidecar_state(db_path).unwrap_or(SidecarState {
                wal_len: None,
                shm_readable: false,
            });
            if !after.wal_has_content() && state.wal_has_content() {
                // 讀取期間 WAL 被清掉或重建，無法保證同一份內容。
                return Ok(ReadOnlyInspect::Unreadable);
            }
            Ok(ReadOnlyInspect::Ready(snapshot))
        }
        Err(_) => Ok(ReadOnlyInspect::Unreadable),
    }
}

fn read_snapshot(db_path: &Path, immutable: bool) -> Result<ReadOnlySnapshot> {
    let uri = sqlite_file_uri(db_path, immutable)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(&uri, flags)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "query_only", true)?;
    db.execute_batch("BEGIN DEFERRED")?;
    let snapshot = load_snapshot(&db);
    let _ = db.execute_batch("COMMIT");
    snapshot
}

fn sqlite_file_uri(path: &Path, immutable: bool) -> Result<String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| Error::io(path)(e))?
            .join(path)
    };
    let text = abs
        .to_str()
        .ok_or_else(|| Error::Invalid("資料庫路徑不是 UTF-8，無法組成 SQLite URI".into()))?;
    let normalized = sqlite_uri_path(text);
    // Windows 絕對磁碟機路徑採 SQLite 文件的 file:///C:/...；Unix 維持 file:/...
    let mut uri = if windows_drive_uri_path(&normalized) {
        String::from("file://")
    } else {
        String::from("file:")
    };
    for byte in normalized.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                uri.push(*byte as char);
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri.push_str("?mode=ro");
    if immutable {
        uri.push_str("&immutable=1");
    }
    Ok(uri)
}

/// SQLite URI：Windows 把 `\` 轉成 `/`，磁碟代號路徑補成 `/C:/...`。
fn sqlite_uri_path(path: &str) -> String {
    #[cfg(windows)]
    {
        let mut text = path.replace('\\', "/");
        let bytes = text.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() && !text.starts_with('/') {
            text.insert(0, '/');
        }
        text
    }
    #[cfg(not(windows))]
    {
        path.to_string()
    }
}

fn windows_drive_uri_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    cfg!(windows) && bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':'
}

#[derive(Clone, Copy)]
struct SidecarState {
    wal_len: Option<u64>,
    shm_readable: bool,
}

impl SidecarState {
    fn wal_has_content(self) -> bool {
        self.wal_len.is_some_and(|len| len > 0)
    }
}

fn sidecar_state(db_path: &Path) -> Result<SidecarState> {
    Ok(SidecarState {
        wal_len: sidecar_len(&sidecar(db_path, "-wal"))?,
        shm_readable: sidecar_len(&sidecar(db_path, "-shm"))?.is_some(),
    })
}

fn sidecar_len(path: &Path) -> Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(path)(e)),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            Err(Error::Invalid(format!("拒絕非常規 sidecar：{}", path.display())))
        }
        Ok(meta) => Ok(Some(meta.len())),
    }
}

fn sidecar_created(before: &SidecarState, after: &SidecarState) -> bool {
    (before.wal_len.is_none() && after.wal_len.is_some())
        || (!before.shm_readable && after.shm_readable)
}

fn db_changed(before: &fs::Metadata, db_path: &Path) -> bool {
    match fs::symlink_metadata(db_path) {
        Ok(after) => after.len() != before.len() || after.modified().ok() != before.modified().ok(),
        Err(_) => true,
    }
}

fn sidecar(db_path: &Path, suffix: &str) -> PathBuf {
    let mut raw = db_path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

fn load_snapshot(db: &Connection) -> Result<ReadOnlySnapshot> {
    let token_store = if table_exists(db, "settings")? {
        db.query_row(
            "SELECT value FROM settings WHERE key = 'token_store'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    } else {
        None
    };

    let mut ids = BTreeSet::new();
    if table_exists(db, "games")? {
        collect_ids(db, "SELECT id FROM games", &mut ids)?;
    }
    if table_exists(db, "game_paths")? {
        collect_ids(db, "SELECT DISTINCT game_id FROM game_paths", &mut ids)?;
    }
    if table_exists(db, "backups")? {
        collect_ids(db, "SELECT DISTINCT game_id FROM backups", &mut ids)?;
    }

    let game_cols = table_columns(db, "games")?;
    let mut path_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut locations = Vec::new();
    if table_exists(db, "game_paths")? {
        let mut query = db.prepare("SELECT game_id, path, target FROM game_paths")?;
        let rows = query.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (game_id, path, target) = row?;
            *path_counts.entry(game_id).or_default() += 1;
            let kind = serde_json::from_str::<TargetKind>(&target).ok().map(|t| t.kind);
            locations.push(BoundLocation {
                path: path.into(),
                kind,
            });
        }
    }

    let mut backup_counts: BTreeMap<String, usize> = BTreeMap::new();
    if table_exists(db, "backups")? {
        let cols = table_columns(db, "backups")?;
        let mut query = db.prepare("SELECT game_id, targets FROM backups")?;
        let rows = query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (game_id, targets) = row?;
            *backup_counts.entry(game_id).or_default() += 1;
            if cols.contains("targets")
                && let Ok(items) = serde_json::from_str::<Vec<BackupTargets>>(&targets)
            {
                for item in items {
                    // 備份的 dir 一律是目錄，即使當初目標是單檔。
                    locations.push(BoundLocation {
                        path: item.dir,
                        kind: Some(Kind::Directory),
                    });
                }
            }
        }
    }

    let mut games = Vec::new();
    for id in ids {
        games.push(read_game(
            db,
            &id,
            &game_cols,
            path_counts.get(&id).copied().unwrap_or(0),
            backup_counts.get(&id).copied().unwrap_or(0),
        ));
    }
    Ok(ReadOnlySnapshot {
        token_store,
        games,
        locations,
    })
}

fn read_game(
    db: &Connection,
    id: &str,
    cols: &BTreeSet<String>,
    bound_targets: usize,
    backups: usize,
) -> ReadOnlyGame {
    let mut game = ReadOnlyGame {
        id: id.to_string(),
        readable: false,
        auto_sync: None,
        backup_keep: None,
        config_version: None,
        has_base: false,
        restored_locally: false,
        awaiting_start: false,
        pending_upload: false,
        pending_publish: false,
        interrupted_replace: false,
        interrupted_paused: false,
        has_conflict: false,
        bound_targets,
        backups,
    };
    if cols.is_empty() {
        game.readable = bound_targets > 0 || backups > 0;
        return game;
    }
    let sql = format!(
        "SELECT {} FROM games WHERE id = ?",
        [
            col_or_null(cols, "auto_sync"),
            col_or_null(cols, "backup_keep"),
            col_or_null(cols, "base_id"),
            col_or_null(cols, "held"),
            col_or_null(cols, "conflict_id"),
            col_or_null(cols, "pending"),
            col_or_null(cols, "journal"),
            col_or_null(cols, "config_version"),
            col_or_null(cols, "publishing"),
            col_or_null(cols, "awaiting_start"),
        ]
        .join(", ")
    );
    let row = db.query_row(&sql, [id], |r| {
        Ok((
            r.get::<_, Option<i64>>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, Option<String>>(8)?,
            r.get::<_, Option<i64>>(9)?,
        ))
    });
    let row = match row {
        Ok(row) => row,
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            // 換帳號時 forget_games 會刪 games 但保留 backups。
            game.readable = true;
            return game;
        }
        Err(_) => return game,
    };
    game.readable = true;
    game.auto_sync = row.0.map(|v| v != 0);
    game.backup_keep = row.1.map(|v| v as u32);
    game.has_base = row.2.is_some();
    game.restored_locally = row.3.is_some();
    game.has_conflict = row.4.is_some();
    game.pending_upload = row.5.is_some();
    if let Some(journal) = row.6.as_deref() {
        match journal_flags(journal) {
            Some((replace, paused)) => {
                game.interrupted_replace = replace;
                game.interrupted_paused = paused;
            }
            None => game.readable = false,
        }
    }
    game.config_version = row.7;
    game.pending_publish = row.8.is_some();
    game.awaiting_start = row.9.unwrap_or(0) != 0;
    game
}

fn journal_flags(text: &str) -> Option<(bool, bool)> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let replace = value
        .get("targets")
        .and_then(|t| t.as_array())
        .is_some_and(|t| !t.is_empty());
    let paused = value.get("paused").is_some_and(|p| !p.is_null());
    Some((replace, paused))
}

fn col_or_null(cols: &BTreeSet<String>, name: &str) -> String {
    if cols.contains(name) {
        name.to_string()
    } else {
        "NULL".into()
    }
}

fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    let found: Option<i64> = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?",
            [name],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn table_columns(db: &Connection, table: &str) -> Result<BTreeSet<String>> {
    if !table_exists(db, table)? {
        return Ok(BTreeSet::new());
    }
    let mut query = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = query.query_map([], |r| r.get::<_, String>(1))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn collect_ids(db: &Connection, sql: &str, ids: &mut BTreeSet<String>) -> Result<()> {
    let mut query = db.prepare(sql)?;
    let rows = query.query_map([], |r| r.get::<_, String>(0))?;
    for id in rows {
        ids.insert(id?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn missing_database_is_reported_without_creating_files() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("client.db");
        assert!(matches!(inspect_readonly(&db).unwrap(), ReadOnlyInspect::Missing));
        assert!(!db.exists());
        assert!(!temp.path().join("client.db-wal").exists());
    }

    #[test]
    fn readonly_inspect_unions_games_paths_and_backups_without_insert() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("client.db");
        let store = Store::open(&db_path).unwrap();
        store
            .set_path(
                "bound-game",
                "t1",
                "/saves/bound",
                r#"{"id":"t1","key":"save","kind":"directory","includePatterns":[],"excludePatterns":[],"bindings":[]}"#,
            )
            .unwrap();
        store.game("state-only").unwrap();
        store.set_awaiting_start("state-only", true).unwrap();
        drop(store);

        let before = fs::read(&db_path).unwrap();
        let ReadOnlyInspect::Ready(snapshot) = inspect_readonly(&db_path).unwrap() else {
            panic!("應能唯讀開啟");
        };
        let ids: Vec<_> = snapshot.games.iter().map(|g| g.id.as_str()).collect();
        assert!(ids.contains(&"bound-game"));
        assert!(ids.contains(&"state-only"));
        let state = snapshot.games.iter().find(|g| g.id == "state-only").unwrap();
        assert_eq!(state.bound_targets, 0);
        assert!(state.awaiting_start);
        assert_eq!(fs::read(&db_path).unwrap(), before);
        assert!(!sidecar(&db_path, "-wal").exists());
        assert!(!sidecar(&db_path, "-shm").exists());
    }

    #[test]
    fn old_schema_is_read_without_alter_table() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("client.db");
        {
            let db = Connection::open(&db_path).unwrap();
            db.execute_batch(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE games (
                   id TEXT PRIMARY KEY,
                   auto_sync INTEGER NOT NULL DEFAULT 1,
                   backup_keep INTEGER NOT NULL DEFAULT 5,
                   base_id TEXT,
                   held TEXT,
                   conflict_id TEXT,
                   pending TEXT,
                   journal TEXT
                 );
                 CREATE TABLE game_paths (
                   target_id TEXT PRIMARY KEY,
                   game_id TEXT NOT NULL,
                   path TEXT NOT NULL,
                   target TEXT NOT NULL,
                   base TEXT
                 );
                 INSERT INTO games (id, base_id) VALUES ('old-game', 'snap');
                 INSERT INTO settings VALUES ('token_store', 'file');",
            )
            .unwrap();
        }
        let cols_before = column_names(&db_path);
        let ReadOnlyInspect::Ready(snapshot) = inspect_readonly(&db_path).unwrap() else {
            panic!("舊庫應可唯讀");
        };
        assert_eq!(snapshot.token_store.as_deref(), Some("file"));
        assert_eq!(snapshot.games.len(), 1);
        assert!(snapshot.games[0].has_base);
        assert!(!snapshot.games[0].awaiting_start);
        assert_eq!(column_names(&db_path), cols_before);
        assert!(!cols_before.iter().any(|c| c == "awaiting_start"));
    }

    fn column_names(db_path: &Path) -> Vec<String> {
        let uri = sqlite_file_uri(db_path, true).unwrap();
        let db = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .unwrap();
        let mut query = db.prepare("PRAGMA table_info(games)").unwrap();
        query
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .map(|c| c.unwrap())
            .collect()
    }

    #[test]
    fn closed_wal_database_does_not_create_sidecars() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("client.db");
        {
            let store = Store::open(&db_path).unwrap();
            store.game("g1").unwrap();
        }
        assert!(!sidecar(&db_path, "-wal").exists());
        assert!(!sidecar(&db_path, "-shm").exists());
        let ReadOnlyInspect::Ready(_) = inspect_readonly(&db_path).unwrap() else {
            panic!("關閉後的 WAL 庫應可唯讀");
        };
        assert!(!sidecar(&db_path, "-wal").exists(), "預覽不可新建 WAL");
        assert!(!sidecar(&db_path, "-shm").exists(), "預覽不可新建 SHM");
    }

    #[cfg(unix)]
    #[test]
    fn readonly_directory_can_still_inspect_without_sidecars() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("data");
        fs::create_dir(&dir).unwrap();
        let db_path = dir.join("client.db");
        {
            let store = Store::open(&db_path).unwrap();
            store.game("g1").unwrap();
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let result = inspect_readonly(&db_path).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(result, ReadOnlyInspect::Ready(_)));
        assert!(!sidecar(&db_path, "-wal").exists());
        assert!(!sidecar(&db_path, "-shm").exists());
    }

    #[test]
    fn live_wal_content_is_not_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("client.db");
        let store = Store::open(&db_path).unwrap();
        store
            .set_path(
                "live-game",
                "t1",
                "/saves/live",
                r#"{"id":"t1","key":"save","kind":"directory","includePatterns":[],"excludePatterns":[],"bindings":[]}"#,
            )
            .unwrap();
        assert!(sidecar(&db_path, "-wal").exists());
        assert!(fs::metadata(sidecar(&db_path, "-wal")).unwrap().len() > 0);
        let ReadOnlyInspect::Ready(snapshot) = inspect_readonly(&db_path).unwrap() else {
            panic!("使用中的 WAL 應讀到已提交內容");
        };
        assert!(snapshot.games.iter().any(|g| g.id == "live-game" && g.bound_targets == 1));
        drop(store);
    }

    #[test]
    fn wal_without_shm_is_refused_and_shm_is_not_created() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("client.db");
        {
            let store = Store::open(&db_path).unwrap();
            store.game("g1").unwrap();
        }
        fs::write(sidecar(&db_path, "-wal"), b"not-empty-wal").unwrap();
        assert!(!sidecar(&db_path, "-shm").exists());
        assert!(matches!(
            inspect_readonly(&db_path).unwrap(),
            ReadOnlyInspect::Unreadable
        ));
        assert!(!sidecar(&db_path, "-shm").exists());
    }

    #[test]
    fn backup_only_games_stay_readable_after_forget_games() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("client.db");
        let store = Store::open(&db_path).unwrap();
        store.game("backup-only").unwrap();
        store
            .begin_apply(
                "backup-only",
                Some(&crate::store::Backup {
                    id: "b1".into(),
                    created_at: "2026-01-01T00:00:00Z".parse().unwrap(),
                    reason: "restore".into(),
                    pinned: false,
                    targets: vec![crate::store::BackupTarget {
                        key: "save".into(),
                        kind: Kind::File,
                        dir: "/saves/backup-dir".into(),
                        entries: vec![],
                    }],
                }),
                &crate::backup_restore::Journal {
                    targets: vec![],
                    backup_id: "b1".into(),
                    paused: None,
                },
            )
            .unwrap();
        store.forget_games().unwrap();
        drop(store);

        let ReadOnlyInspect::Ready(snapshot) = inspect_readonly(&db_path).unwrap() else {
            panic!("只剩備份的遊戲應可讀");
        };
        let game = snapshot.games.iter().find(|g| g.id == "backup-only").unwrap();
        assert!(game.readable);
        assert_eq!(game.backups, 1);
        assert_eq!(game.bound_targets, 0);
        assert!(snapshot.locations.iter().any(|loc| {
            loc.path == Path::new("/saves/backup-dir") && loc.kind == Some(Kind::Directory)
        }));
    }

    #[cfg(unix)]
    #[test]
    fn uri_encoding_opens_paths_with_reserved_characters() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("data?x y");
        fs::create_dir(&dir).unwrap();
        let db_path = dir.join("client.db");
        {
            let store = Store::open(&db_path).unwrap();
            store.game("g1").unwrap();
        }
        let ReadOnlyInspect::Ready(snapshot) = inspect_readonly(&db_path).unwrap() else {
            panic!("含保留字元的路徑應能以 URI 開啟");
        };
        assert_eq!(snapshot.games.len(), 1);
        assert!(!sidecar(&db_path, "-wal").exists());
        assert!(!sidecar(&db_path, "-shm").exists());
    }

    #[cfg(unix)]
    #[test]
    fn sqlite_uri_percent_encodes_query_and_space() {
        let uri = sqlite_file_uri(Path::new("/tmp/data?x y/client.db"), true).unwrap();
        assert_eq!(uri, "file:/tmp/data%3Fx%20y/client.db?mode=ro&immutable=1");
    }

    #[cfg(windows)]
    #[test]
    fn sqlite_uri_windows_drive_uses_file_slash_form() {
        assert_eq!(sqlite_uri_path(r"C:\data dir\client.db"), "/C:/data dir/client.db");
        let uri = sqlite_file_uri(Path::new(r"C:\data dir\client.db"), false).unwrap();
        assert_eq!(uri, "file:///C:/data%20dir/client.db?mode=ro");
        assert!(!uri.contains('\\'));
    }
}
