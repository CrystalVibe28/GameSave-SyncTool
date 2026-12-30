//! 本機 SQLite。`base` 與 `journal` 是資料安全的依據，必須在同一個 transaction 內更新。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backup_location;
use crate::backup_restore::Journal;
use crate::manifest::{FileEntry, Files};
use crate::scanner::{Cached, HashCache, Kind};
use crate::{Error, Result};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS games (
  id TEXT PRIMARY KEY,
  auto_sync INTEGER NOT NULL DEFAULT 1,
  backup_keep INTEGER NOT NULL DEFAULT 5,
  base_id TEXT,
  held TEXT,
  conflict_id TEXT,
  pending TEXT,
  journal TEXT,
  config_version INTEGER,
  publishing TEXT,
  awaiting_start INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS game_paths (
  target_id TEXT PRIMARY KEY,
  game_id TEXT NOT NULL,
  path TEXT NOT NULL,
  target TEXT NOT NULL,
  base TEXT
);
CREATE TABLE IF NOT EXISTS hash_cache (
  target_id TEXT NOT NULL,
  path TEXT NOT NULL,
  size INTEGER NOT NULL,
  modified_ns INTEGER NOT NULL,
  hash TEXT NOT NULL,
  PRIMARY KEY (target_id, path)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS backups (
  id TEXT PRIMARY KEY,
  game_id TEXT NOT NULL,
  created_at TEXT NOT NULL,
  reason TEXT NOT NULL,
  pinned INTEGER NOT NULL DEFAULT 0,
  targets TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS backup_leftovers (dir TEXT PRIMARY KEY, backup_id TEXT NOT NULL);
";

/// 替換與回復存檔都會設定修改時間，大小與時間剛好相同時，舊快取會把內容誤認成替換前的樣子，
/// 接著被當成本機變更上傳而蓋掉新內容。
const FORGET_HASHES: &str =
    "DELETE FROM hash_cache WHERE target_id IN (SELECT target_id FROM game_paths WHERE game_id = ?)";

/// 一款遊戲在本裝置的同步狀態。
pub struct GameRow {
    pub auto_sync: bool,
    pub backup_keep: u32,
    /// 本機內容所依據的版本，只在成功套用、上傳或解決衝突後推進。
    pub base_id: Option<String>,
    /// 只還原到本機的內容；檔案再次改變前不上傳。
    pub held: Option<Files>,
    pub conflict_id: Option<String>,
    /// 已送出但結果不明的上傳。
    pub pending: Option<Pending>,
    pub journal: Option<Journal>,
    /// 最近一次確認所有 base 都與最新版相同時的設定版本。與目前不同時，
    /// 遠端少掉的檔案可能只是曾被排除，不能直接當成刪除。
    pub config_version: Option<i64>,
    /// 還不知道結果的發布：來源版本，以及使用者當時看到的最新版。
    pub publishing: Option<(String, String)>,
    /// 套用過清單規則，使用者還沒明確開始首次同步。只有 `Engine::start_first_sync` 可以清除。
    pub awaiting_start: bool,
}

/// 結果不明的上傳。送出前先保存，之後原樣重送，server 才會回傳原本的結果而不是再做一次。
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Pending {
    /// `request` 是含 `operationId` 的完整請求；`files` 只有本機內容，不含帶入的遠端檔案。
    Create { request: Value, files: Files },
    /// Blob 都已上傳。格式與較早的資料庫相同。
    Complete { snapshot_id: String, files: Files },
}

/// 目標在本裝置的路徑。`target` 是最後一次取得的目標設定，供離線掃描使用。
#[derive(Clone)]
pub struct PathRow {
    pub target_id: String,
    pub path: PathBuf,
    pub target: String,
    pub base: Option<Vec<FileEntry>>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    pub id: String,
    pub created_at: Timestamp,
    pub reason: String,
    pub pinned: bool,
    #[serde(skip_serializing)]
    pub targets: Vec<BackupTarget>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct BackupTarget {
    pub key: String,
    pub kind: Kind,
    pub dir: PathBuf,
    pub entries: Vec<FileEntry>,
}

pub struct Store(Mutex<Connection>);

fn from_json<T: serde::de::DeserializeOwned>(text: Option<String>) -> Result<Option<T>> {
    Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
}

fn text(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| Error::Invalid(format!("路徑不是有效的 Unicode：{}", path.display())))
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        // journal 必須在替換存檔前真正寫入磁碟
        db.pragma_update(None, "synchronous", "FULL")?;
        db.execute_batch(SCHEMA)?;
        // 較早建立的資料庫沒有這個欄位
        if db.prepare("SELECT config_version FROM games").is_err() {
            db.execute_batch("ALTER TABLE games ADD COLUMN config_version INTEGER")?;
        }
        if db.prepare("SELECT publishing FROM games").is_err() {
            db.execute_batch("ALTER TABLE games ADD COLUMN publishing TEXT")?;
        }
        if db.prepare("SELECT awaiting_start FROM games").is_err() {
            db.execute_batch("ALTER TABLE games ADD COLUMN awaiting_start INTEGER NOT NULL DEFAULT 0")?;
        }
        Ok(Store(Mutex::new(db)))
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        let db = self.db();
        Ok(db
            .query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.db()
            .execute("INSERT OR REPLACE INTO settings VALUES (?, ?)", [key, value])?;
        Ok(())
    }

    /// 續期和自動同步可同時檢查通知。只讓第一個讀到待提醒狀態的執行緒送出。
    pub(crate) fn take_backup_reminder(&self, id: &str) -> Result<bool> {
        let key = format!("progress-backup:{id}");
        if self.setting(&key)?.as_deref() != Some("pending") {
            return Ok(false);
        }
        Ok(self.db().execute(
            "UPDATE settings SET value = 'shown' WHERE key = ? AND value = 'pending'",
            [key],
        )? == 1)
    }

    pub fn game(&self, id: &str) -> Result<GameRow> {
        let db = self.db();
        db.execute("INSERT OR IGNORE INTO games (id) VALUES (?)", [id])?;
        let sql = "SELECT auto_sync, backup_keep, base_id, held, conflict_id, pending, journal,
            config_version, publishing, awaiting_start FROM games WHERE id = ?";
        type Row = (
            bool,
            u32,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
            bool,
        );
        let row: Row = db.query_row(sql, [id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
            ))
        })?;
        Ok(GameRow {
            auto_sync: row.0,
            backup_keep: row.1,
            base_id: row.2,
            held: from_json(row.3)?,
            conflict_id: row.4,
            pending: from_json(row.5)?,
            journal: from_json(row.6)?,
            config_version: row.7,
            publishing: from_json(row.8)?,
            awaiting_start: row.9,
        })
    }

    pub fn set_awaiting_start(&self, id: &str, awaiting: bool) -> Result<()> {
        self.game(id)?;
        self.db().execute(
            "UPDATE games SET awaiting_start = ? WHERE id = ?",
            params![awaiting, id],
        )?;
        Ok(())
    }

    /// 清除所有綁定與同步狀態；備份記錄保留。
    pub fn forget_games(&self) -> Result<()> {
        Ok(self
            .db()
            .execute_batch("BEGIN; DELETE FROM game_paths; DELETE FROM hash_cache; DELETE FROM games; COMMIT")?)
    }

    pub fn set_options(&self, id: &str, auto_sync: bool, backup_keep: u32) -> Result<()> {
        self.game(id)?;
        self.db().execute(
            "UPDATE games SET auto_sync = ?, backup_keep = ? WHERE id = ?",
            params![auto_sync, backup_keep, id],
        )?;
        Ok(())
    }

    fn set_game(&self, id: &str, column: &str, value: Option<String>) -> Result<()> {
        self.db().execute(
            &format!("UPDATE games SET {column} = ? WHERE id = ?"),
            params![value, id],
        )?;
        Ok(())
    }

    pub fn set_base_id(&self, id: &str, base: &str) -> Result<()> {
        self.set_game(id, "base_id", Some(base.into()))
    }

    pub(crate) fn forget_config_version(&self, id: &str) -> Result<()> {
        self.db().execute("UPDATE games SET config_version = NULL WHERE id = ?", [id])?;
        Ok(())
    }

    pub fn set_config_version(&self, id: &str, version: i64) -> Result<()> {
        self.db()
            .execute("UPDATE games SET config_version = ? WHERE id = ?", params![version, id])?;
        Ok(())
    }

    pub fn set_held(&self, id: &str, held: Option<&Files>) -> Result<()> {
        self.set_game(id, "held", held.map(serde_json::to_string).transpose()?)
    }

    pub fn set_conflict(&self, id: &str, conflict: Option<&str>) -> Result<()> {
        self.set_game(id, "conflict_id", conflict.map(Into::into))
    }

    pub fn set_pending(&self, id: &str, pending: Option<&Pending>) -> Result<()> {
        self.set_game(id, "pending", pending.map(serde_json::to_string).transpose()?)
    }

    pub fn set_publishing(&self, id: &str, publishing: Option<(&str, &str)>) -> Result<()> {
        let value = publishing.map(|p| serde_json::to_string(&p)).transpose()?;
        self.set_game(id, "publishing", value)
    }

    pub(crate) fn has_journal(&self) -> Result<bool> {
        Ok(self.db().query_row("SELECT EXISTS(SELECT 1 FROM games WHERE journal IS NOT NULL)", [], |row| row.get(0))?)
    }

    /// 回復完成後更新 journal；只有需要使用者處理時才留下。
    pub fn set_journal(&self, id: &str, journal: Option<&Journal>) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE games SET journal = ? WHERE id = ?",
            params![journal.map(serde_json::to_string).transpose()?, id],
        )?;
        tx.execute(FORGET_HASHES, [id])?;
        Ok(tx.commit()?)
    }

    /// 遊戲庫只顯示份數，不需載入每一份備份的完整檔案清單。
    pub fn library_counts(&self, game_id: &str) -> Result<(u32, u32)> {
        Ok(self.db().query_row(
            "SELECT (SELECT count(*) FROM game_paths WHERE game_id = ?1),
                    (SELECT count(*) FROM backups WHERE game_id = ?1)",
            [game_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    pub fn paths(&self, game_id: &str) -> Result<Vec<PathRow>> {
        let db = self.db();
        let mut query =
            db.prepare("SELECT target_id, path, target, base FROM game_paths WHERE game_id = ? ORDER BY target_id")?;
        let rows = query.query_map([game_id], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, String>(1)?,
                r.get(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (target_id, path, target, base) = row?;
            Ok(PathRow {
                target_id,
                path: path.into(),
                target,
                base: from_json(base)?,
            })
        })
        .collect()
    }

    /// 所有遊戲的 (遊戲 ID, 路徑)。
    pub fn all_paths(&self) -> Result<Vec<(String, PathRow)>> {
        let ids: Vec<String> = {
            let db = self.db();
            let mut query = db.prepare("SELECT DISTINCT game_id FROM game_paths")?;
            query.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.paths(&id)?.into_iter().map(|row| (id.clone(), row)));
        }
        Ok(out)
    }

    /// 設定路徑。base 一律清除，因為新位置的內容還沒與遠端比對過。
    pub fn set_path(&self, game_id: &str, target_id: &str, path: &str, target: &str) -> Result<()> {
        self.game(game_id)?;
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO game_paths (target_id, game_id, path, target) VALUES (?, ?, ?, ?)",
            [target_id, game_id, path, target],
        )?;
        tx.execute("DELETE FROM hash_cache WHERE target_id = ?", [target_id])?;
        Ok(tx.commit()?)
    }

    /// 記錄最新的目標設定，以及依此設定過濾後的 base。
    pub fn set_target(&self, target_id: &str, target: &str, base: Option<&[FileEntry]>) -> Result<()> {
        self.db().execute(
            "UPDATE game_paths SET target = ?1, base = ?2 WHERE target_id = ?3 AND (target <> ?1 OR base IS NOT ?2)",
            params![target, base.map(serde_json::to_string).transpose()?, target_id],
        )?;
        Ok(())
    }

    pub fn remove_path(&self, target_id: &str) -> Result<()> {
        let db = self.db();
        db.execute("DELETE FROM game_paths WHERE target_id = ?", [target_id])?;
        db.execute("DELETE FROM hash_cache WHERE target_id = ?", [target_id])?;
        Ok(())
    }

    /// 開始替換存檔前記錄備份與 journal。
    pub fn begin_apply(&self, game_id: &str, backup: Option<&Backup>, journal: &Journal) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        if let Some(b) = backup {
            tx.execute(
                "INSERT INTO backups (id, game_id, created_at, reason, targets) VALUES (?, ?, ?, ?, ?)",
                params![
                    b.id,
                    game_id,
                    b.created_at.to_string(),
                    b.reason,
                    serde_json::to_string(&b.targets)?
                ],
            )?;
        }
        tx.execute(
            "UPDATE games SET journal = ? WHERE id = ?",
            params![serde_json::to_string(journal)?, game_id],
        )?;
        tx.execute(FORGET_HASHES, [game_id])?;
        Ok(tx.commit()?)
    }

    /// 一次更新 base 並清除 journal、pending 與 held（除非指定新的 held）。
    pub fn finish(
        &self,
        game_id: &str,
        bases: &[(String, Vec<FileEntry>)],
        base_id: Option<&str>,
        held: Option<&Files>,
    ) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        for (target_id, base) in bases {
            tx.execute(
                "UPDATE game_paths SET base = ? WHERE target_id = ?",
                params![serde_json::to_string(base)?, target_id],
            )?;
        }
        tx.execute(
            "UPDATE games SET journal = NULL, pending = NULL, held = ?, base_id = coalesce(?, base_id) WHERE id = ?",
            params![held.map(serde_json::to_string).transpose()?, base_id, game_id],
        )?;
        Ok(tx.commit()?)
    }

    /// 還原到本機完成：清除 journal 並記錄 `held`。封存期間可能有未確認的上傳，必須保留到解封後。
    pub fn finish_restore(&self, game_id: &str, held: Option<&Files>) -> Result<()> {
        self.db().execute(
            "UPDATE games SET journal = NULL, held = ? WHERE id = ?",
            params![held.map(serde_json::to_string).transpose()?, game_id],
        )?;
        Ok(())
    }

    pub fn cache(&self, target_id: &str) -> Result<HashCache> {
        let db = self.db();
        let mut query = db.prepare("SELECT path, size, modified_ns, hash FROM hash_cache WHERE target_id = ?")?;
        let rows = query.query_map([target_id], |r| {
            Ok((
                r.get(0)?,
                Cached {
                    size: r.get::<_, i64>(1)? as u64,
                    modified_ns: r.get(2)?,
                    hash: r.get(3)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_cache(&self, target_id: &str, cache: &HashCache) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute("DELETE FROM hash_cache WHERE target_id = ?", [target_id])?;
        {
            let mut insert = tx.prepare("INSERT INTO hash_cache VALUES (?, ?, ?, ?, ?)")?;
            for (path, c) in cache {
                insert.execute(params![target_id, path, c.size as i64, c.modified_ns, c.hash])?;
            }
        }
        Ok(tx.commit()?)
    }

    /// 下次掃描重新計算這款遊戲所有檔案的 hash。
    pub fn clear_cache(&self, game_id: &str) -> Result<()> {
        self.db().execute(FORGET_HASHES, [game_id])?;
        Ok(())
    }

    /// 輪詢只核對發出請求前已存在、回應時仍相同的遊玩或離線結束紀錄。
    pub(crate) fn poll_play_records(&self) -> Result<std::collections::HashMap<String, (String, String)>> {
        let db = self.db();
        let mut query = db.prepare(
            "SELECT g.id, s.key, s.value FROM games g JOIN settings s
             ON s.key IN ('play:' || g.id, 'play-rescue:' || g.id)
             WHERE s.value NOT IN ('null', '')",
        )?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 只列出本機已有核對基準、且未進入選版保護的遊戲。不在網路請求期間持有資料庫鎖。
    pub(crate) fn poll_history(&self) -> Result<std::collections::HashMap<String, String>> {
        let db = self.db();
        let mut query = db.prepare(
            "SELECT g.id, h.value FROM games g
             JOIN settings h ON h.key = 'history:' || g.id
             LEFT JOIN settings r ON r.key = 'review-history:' || g.id
             WHERE r.value IS NOT 'true'",
        )?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 跨世代不重送。將舊請求、舊基準與當時的 NAS 標記一起留下，明確選版時才移出待辦。
    pub(crate) fn preserve_requests(&self, id: &str, detach: bool) -> Result<()> {
        self.preserve_requests_if(id, detach, |_| Ok(true))
    }

    pub(crate) fn preserve_requests_if(
        &self,
        id: &str,
        detach: bool,
        applicable: impl FnOnce(Option<&str>) -> Result<bool>,
    ) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let marker: Option<String> = tx.query_row("SELECT value FROM settings WHERE key = ?",
            [format!("history:{id}")], |r| r.get(0)).optional()?;
        if !applicable(marker.as_deref())? {
            return Ok(());
        }
        let (base, pending, publishing): (Option<String>, Option<String>, Option<String>) =
            tx.query_row("SELECT base_id, pending, publishing FROM games WHERE id = ?", [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        if !detach {
            tx.execute("INSERT OR REPLACE INTO settings VALUES (?, 'true')", [format!("review-history:{id}")])?;
        }
        if pending.is_some() || publishing.is_some() {
            let value = serde_json::json!({"base":base, "pending":pending, "publishing":publishing, "history":marker}).to_string();
            let key = format!("archived-request:{id}:{}", crate::hashing::hash_bytes(value.as_bytes()));
            tx.execute("INSERT OR IGNORE INTO settings (key,value) VALUES (?,?)", params![key,value])?;
            if detach {
                tx.execute("UPDATE games SET pending=NULL, publishing=NULL WHERE id=?", [id])?;
            }
        }
        Ok(tx.commit()?)
    }

    pub(crate) fn save_play_backup(&self, game_id: &str, backup: &Backup) -> Result<()> {
        self.db().execute(
            "INSERT INTO backups (id, game_id, created_at, reason, targets) VALUES (?, ?, ?, ?, ?)",
            params![backup.id, game_id, backup.created_at.to_string(), backup.reason,
                serde_json::to_string(&backup.targets)?],
        )?;
        Ok(())
    }

    pub fn backups(&self, game_id: &str) -> Result<Vec<Backup>> {
        let db = self.db();
        let mut query = db.prepare(
            "SELECT id, created_at, reason, pinned, targets FROM backups WHERE game_id = ? ORDER BY rowid DESC",
        )?;
        let rows = query.query_map([game_id], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, String>(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        rows.map(|row| {
            let (id, created_at, reason, pinned, targets) = row?;
            let created_at = created_at
                .parse()
                .map_err(|e| Error::Invalid(format!("備份時間錯誤：{e}")))?;
            Ok(Backup {
                id,
                created_at,
                reason,
                pinned,
                targets: serde_json::from_str(&targets)?,
            })
        })
        .collect()
    }

    /// 有備份記錄的遊戲，包含已不在本機設定中的。
    pub fn backup_games(&self) -> Result<Vec<String>> {
        let db = self.db();
        let mut query = db.prepare("SELECT DISTINCT game_id FROM backups ORDER BY game_id")?;
        Ok(query.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    /// 備份改用已驗證的新副本，並記下仍保留的舊副本 `old`。
    pub(crate) fn move_backup(&self, id: &str, targets: &[BackupTarget], dir: &Path, old: &[PathBuf]) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE backups SET targets = ? WHERE id = ?",
            params![serde_json::to_string(targets)?, id],
        )?;
        tx.execute("DELETE FROM backup_leftovers WHERE dir = ?", [text(dir)?])?;
        for dir in old {
            tx.execute("INSERT OR REPLACE INTO backup_leftovers VALUES (?, ?)", [text(dir)?, id])?;
        }
        Ok(tx.commit()?)
    }

    /// 加回從清單重建的備份。順序排在所有現有備份之前，才不會讓較新的備份先被淘汰。
    pub(crate) fn recover_backup(&self, game_id: &str, backup: &Backup, dir: &Path) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO backups (rowid, id, game_id, created_at, reason, pinned, targets)
             VALUES ((SELECT coalesce(min(rowid), 1) - 1 FROM backups), ?, ?, ?, ?, ?, ?)",
            params![
                backup.id,
                game_id,
                backup.created_at.to_string(),
                backup.reason,
                backup.pinned,
                serde_json::to_string(&backup.targets)?
            ],
        )?;
        tx.execute("DELETE FROM backup_leftovers WHERE dir = ?", [text(dir)?])?;
        Ok(tx.commit()?)
    }

    /// 搬移後仍保留的舊副本：目錄與備份 ID。
    pub fn backup_leftovers(&self) -> Result<Vec<(PathBuf, String)>> {
        let db = self.db();
        let mut query = db.prepare("SELECT dir, backup_id FROM backup_leftovers ORDER BY dir")?;
        let rows = query.query_map([], |r| Ok((r.get::<_, String>(0)?.into(), r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn forget_leftover(&self, dir: &Path) -> Result<()> {
        self.db()
            .execute("DELETE FROM backup_leftovers WHERE dir = ?", [text(dir)?])?;
        Ok(())
    }

    /// 清單同時記錄釘選狀態，重建索引後才不會失去保護。
    pub fn pin_backup(&self, id: &str, pinned: bool) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let targets: String = tx
            .query_row(
                "UPDATE backups SET pinned = ? WHERE id = ? RETURNING targets",
                params![pinned, id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::Invalid("找不到本機備份，請重新整理清單".into()))?;
        backup_location::set_pinned(&serde_json::from_str::<Vec<BackupTarget>>(&targets)?, pinned)?;
        Ok(tx.commit()?)
    }

    /// 計算輪替清單後可能已釘選、搬移或開始復原。和釘選共用寫入交易，刪檔失敗時保留索引。
    pub(crate) fn discard_unprotected(&self, backup: &Backup) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let removed = tx.execute(
            "DELETE FROM backups WHERE id = ? AND pinned = 0 AND targets = ?
             AND NOT EXISTS (SELECT 1 FROM games WHERE id = backups.game_id AND journal IS NOT NULL)",
            params![backup.id, serde_json::to_string(&backup.targets)?],
        )?;
        if removed == 1 {
            backup_location::discard(backup)?;
        }
        Ok(tx.commit()?)
    }

    pub fn delete_backup(&self, id: &str) -> Result<()> {
        self.db().execute("DELETE FROM backups WHERE id = ?", [id])?;
        Ok(())
    }
}
