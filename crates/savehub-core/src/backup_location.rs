//! 本機備份的存放位置。設定位置後，備份放在 `<位置>/<備份 ID>/`，附上可獨立驗證與重建索引的清單；
//! 未設定時沿用各存檔位置的 `.savehub/backups`。這裡的寫入都不改動遊戲存檔。
//!
//! 會搬動或刪除備份的操作必須在 `Engine::pause` 期間執行，才不會與同步同時進行。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::Api;
use crate::backup_restore::{Change, backup_dir, backup_file, copy_verified, migrate_file, refuse_symlinks};
use crate::disk_space::ensure_all;
use crate::hashing::hash_file;
use crate::manifest::{FileEntry, Files, check_paths, fold, same};
use crate::scanner::Kind;
use crate::store::{Backup, BackupTarget, Store};
use crate::{Error, Result};

const SETTING: &str = "backup_root";
/// 辨識備份位置；磁碟未連接或換成另一顆磁碟時，同一路徑不會有相同的內容。
const MARKER: &str = "savehub-backups.json";
const MANIFEST: &str = "manifest.json";
const FOLDER: &str = "SaveHub-Backups";

#[derive(Serialize, Deserialize)]
struct Root {
    path: PathBuf,
    #[serde(flatten)]
    state: RootState,
}

// 沿用既有的 { path, id } 設定。首次建立失敗也要記住預定位置，避免退回遊戲內備份。
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum RootState {
    Unavailable { error: String },
    Selected { id: String },
}

#[derive(Serialize, Deserialize)]
struct Marker {
    id: String,
}

/// 備份旁的獨立清單。最後才寫入，沒有清單的資料夾就是沒有完成的備份。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: u32,
    id: String,
    game_id: String,
    created_at: Timestamp,
    reason: String,
    pinned: bool,
    /// 備份當時內容與這個伺服器版本相同；自動刪除前仍會重新比對。
    snapshot_id: Option<String>,
    targets: Vec<ManifestTarget>,
}

#[derive(Serialize, Deserialize)]
struct ManifestTarget {
    key: String,
    kind: Kind,
    entries: Vec<FileEntry>,
}

fn invalid<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Invalid(message.into()))
}

// ── 位置 ──────────────────────────────────────

/// 使用者選擇的資料夾內實際存放備份的位置。選到既有的備份位置時直接沿用。
pub fn folder_for(picked: &Path) -> PathBuf {
    if marker(picked).is_some() {
        picked.into()
    } else {
        picked.join(FOLDER)
    }
}

/// 改用 `path` 存放之後的備份；上層資料夾必須已存在。既有備份以 `relocate` 逐份搬移。
pub fn set_root(store: &Store, path: &Path) -> Result<()> {
    if !path.is_absolute() || path.parent().is_none() || path.to_str().is_none() {
        return invalid("請選擇磁碟中的資料夾存放備份");
    }
    refuse_overlap(store, path)?;
    let destination = located(path);
    let inside = |dir: &Path| destination.starts_with(located(dir));
    for game in store.backup_games()? {
        if store.backups(&game)?.iter().any(|b| folders(&b.targets).into_iter().any(inside)) {
            return invalid("備份位置不可放在現有還原點內");
        }
    }
    if store.backup_leftovers()?.iter().any(|(dir, _)| inside(dir)) {
        return invalid("備份位置不可放在搬移後留下的舊副本內");
    }
    if !path.is_dir() {
        fs::create_dir(path).map_err(Error::io(path))?;
    }
    let id = match marker(path) {
        Some(id) => {
            // 沿用既有位置時也要確認可以寫入
            tempfile::NamedTempFile::new_in(path).map_err(Error::io(path))?;
            id
        }
        None => {
            let id = Uuid::new_v4().to_string();
            write_json(&path.join(MARKER), &Marker { id: id.clone() })?;
            id
        }
    };
    let root = Root { path: path.into(), state: RootState::Selected { id } };
    store.set_setting(SETTING, &serde_json::to_string(&root)?)
}

/// 桌面版在啟動自動同步前設定預設備份目錄。
pub fn init_default(store: &Store, default: &Path) -> Result<()> {
    // 已有位置時必須由 ready 核對原來的磁碟標記，不能在啟動時重新認領。
    if current(store)?.is_none() && let Err(error) = set_root(store, default) {
        let root = Root {
            path: default.into(),
            state: RootState::Unavailable { error: error.to_string() },
        };
        store.set_setting(SETTING, &serde_json::to_string(&root)?)?;
    }
    Ok(())
}

fn current(store: &Store) -> Result<Option<Root>> {
    let value = store.setting(SETTING)?;
    Ok(value.map(|v| serde_json::from_str(&v)).transpose()?)
}

/// 設定的備份位置，不檢查目前能否使用。
pub fn root(store: &Store) -> Result<Option<PathBuf>> {
    Ok(current(store)?.map(|r| r.path))
}

/// 目前可用的備份位置，未設定時為 None。離線、換了磁碟或與同步目標重疊時失敗，不會改放到其他地方。
pub fn ready(store: &Store) -> Result<Option<PathBuf>> {
    let Some(root) = current(store)? else {
        return Ok(None);
    };
    let id = match root.state {
        RootState::Selected { id } => id,
        RootState::Unavailable { error } => {
            return invalid(format!("無法設定預設備份位置，已停止需要備份的操作。請在設定中更換位置。{error}"));
        }
    };
    if marker(&root.path).as_deref() != Some(&id) {
        return invalid(format!(
            "無法使用備份位置 {}，磁碟可能沒有連接。需要備份的操作已停止，請接上磁碟或在設定中更換位置",
            root.path.display()
        ));
    }
    refuse_overlap(store, &root.path)?;
    Ok(Some(root.path))
}

/// `path` 是否與備份位置重疊；加入同步目標前必須檢查。
pub fn overlaps(store: &Store, path: &Path) -> Result<bool> {
    let path = located(path);
    if root(store)?.is_some_and(|root| nested(&located(&root), &path)) {
        return Ok(true);
    }
    // 換磁碟後，尚未搬移的還原點和保留待清理的舊副本都不能成為同步目標。
    let legacy = Path::new(crate::APP_DIR).join("backups");
    let protected = |dir: &Path| {
        let dir = located(dir);
        // 從遊戲目錄掃描時會排除 .savehub；直接選取 .savehub 或其中的備份則沒有這層保護。
        if let Ok(relative) = dir.strip_prefix(&path)
            && relative.parent().is_some_and(|parent| parent.ends_with(&legacy))
        {
            return false;
        }
        nested(&dir, &path)
    };
    for game in store.backup_games()? {
        if store.backups(&game)?.iter().any(|b| folders(&b.targets).into_iter().any(protected)) {
            return Ok(true);
        }
    }
    Ok(store.backup_leftovers()?.iter().any(|(dir, _)| protected(dir)))
}

fn refuse_overlap(store: &Store, root: &Path) -> Result<()> {
    let root = located(root);
    for (_, row) in store.all_paths()? {
        if nested(&root, &located(&row.path)) {
            return invalid(format!("備份位置不可與同步的存檔位置 {} 重疊", row.path.display()));
        }
    }
    Ok(())
}

fn nested(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// 解開連結並忽略大小寫後的位置；尚未存在的部分照原樣接在最近的既有上層之後。
fn located(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.into());
    let real = path.ancestors().find_map(|dir| {
        let rest = path.strip_prefix(dir).ok()?;
        Some(fs::canonicalize(dir).ok()?.join(rest))
    });
    PathBuf::from(fold(&real.unwrap_or(path).to_string_lossy()))
}

fn marker(root: &Path) -> Option<String> {
    let text = fs::read(root.join(MARKER)).ok()?;
    Some(serde_json::from_slice::<Marker>(&text).ok()?.id)
}

/// 寫完並存到磁碟後才換上，不會留下寫到一半的內容。
fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new(""));
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(Error::io(dir))?;
    file.write_all(serde_json::to_string_pretty(value)?.as_bytes())
        .and_then(|()| file.as_file().sync_all())
        .map_err(Error::io(path))?;
    file.persist(path).map_err(|e| Error::io(path)(e.error))?;
    Ok(())
}

// ── 建立與驗證 ────────────────────────────────

/// 套用 `changes` 前確認備份位置可用。沒有內容需要備份時不受磁碟離線影響，回傳 None。
pub fn required(store: &Store, changes: &[Change]) -> Result<Option<PathBuf>> {
    if changes.iter().all(|c| c.local.is_empty()) || changes.iter().all(|c| same(&c.local, &c.remote)) {
        return Ok(None);
    }
    ready(store)
}

/// 備份所有目標目前的完整內容並寫入清單，尚未加入索引。失敗時不留下檔案。
pub fn create(store: &Store, game_id: &str, reason: &str, changes: &[Change]) -> Result<Backup> {
    let has_files = changes.iter().any(|c| !c.local.is_empty());
    let root = if has_files { ready(store)? } else { None };
    let id = Uuid::new_v4().to_string();
    let targets = changes.iter().map(|c| BackupTarget {
        key: c.target.key.clone(),
        kind: c.target.kind,
        dir: match &root {
            Some(root) => target_dir(root, &id, &c.target.key),
            None => backup_dir(&c.target, &id),
        },
        entries: c.local.clone(),
    });
    let backup = Backup {
        targets: targets.collect(),
        id,
        created_at: Timestamp::now(),
        reason: reason.into(),
        pinned: false,
    };
    if !has_files {
        return Ok(backup);
    }
    let copy = || {
        ensure_all(backup.targets.iter().map(|t| (t.dir.clone(), size(t))))?;
        for (change, saved) in changes.iter().zip(&backup.targets) {
            for entry in &saved.entries {
                let to = backup_file(&saved.dir, &entry.path);
                copy_verified(&change.target.resolve(&entry.path), &to, entry)?;
            }
        }
        write_manifests(game_id, &backup, synced_snapshot(store, game_id, changes)?)
    };
    if let Err(e) = copy() {
        let _ = discard(&backup);
        return Err(e);
    }
    Ok(backup)
}

fn target_dir(root: &Path, id: &str, key: &str) -> PathBuf {
    // 加上前綴，因為 `con` 這類 key 在 Windows 不能當目錄名稱
    root.join(id).join(format!("target-{key}"))
}

fn size(target: &BackupTarget) -> u64 {
    target.entries.iter().fold(0, |sum, e| sum.saturating_add(e.size))
}

/// 所有目標都沒有離開同步基準時，內容也在這個伺服器版本中。
fn synced_snapshot(store: &Store, game_id: &str, changes: &[Change]) -> Result<Option<String>> {
    let rows = store.paths(game_id)?;
    let synced = changes.iter().all(|c| {
        let base = rows
            .iter()
            .find(|r| r.target_id == c.target.id)
            .and_then(|r| r.base.as_ref());
        base.is_some_and(|base| same(&c.target.covered(base), &c.local))
    });
    Ok(store.game(game_id)?.base_id.filter(|_| synced))
}

/// 存放這份備份的 `<備份 ID>` 目錄。未設定備份位置時每個存檔位置各有一個。
fn folders(targets: &[BackupTarget]) -> BTreeSet<&Path> {
    targets.iter().filter_map(|t| t.dir.parent()).collect()
}

fn write_manifests(game_id: &str, backup: &Backup, snapshot_id: Option<String>) -> Result<()> {
    let targets = backup.targets.iter().map(|t| ManifestTarget {
        key: t.key.clone(),
        kind: t.kind,
        entries: t.entries.clone(),
    });
    let manifest = Manifest {
        version: 1,
        id: backup.id.clone(),
        game_id: game_id.into(),
        created_at: backup.created_at,
        reason: backup.reason.clone(),
        pinned: backup.pinned,
        snapshot_id,
        targets: targets.collect(),
    };
    for dir in folders(&backup.targets) {
        // 未設定備份位置時，沒有檔案的目標不會有目錄
        fs::create_dir_all(dir).map_err(Error::io(dir))?;
        write_json(&dir.join(MANIFEST), &manifest)?;
    }
    Ok(())
}

fn read_manifest(dir: &Path) -> Result<Manifest> {
    let path = dir.join(MANIFEST);
    Ok(serde_json::from_slice(&fs::read(&path).map_err(Error::io(&path))?)?)
}

fn snapshot_of(backup: &Backup) -> Option<String> {
    let dir = *folders(&backup.targets).first()?;
    read_manifest(dir).ok()?.snapshot_id
}

/// 重新讀取每個檔案，確認備份仍可完整還原。
pub fn verify(backup: &Backup) -> Result<()> {
    for target in &backup.targets {
        for entry in &target.entries {
            let path = backup_file(&target.dir, &entry.path);
            if let Some(folder) = target.dir.parent() {
                refuse_symlinks(folder, &path)?;
            }
            let meta = fs::symlink_metadata(&path).map_err(Error::io(&path))?;
            if !meta.is_file() || meta.len() != entry.size || hash_file(&path)? != entry.hash {
                return invalid(format!("備份檔案 {} 已損毀", path.display()));
            }
        }
    }
    Ok(())
}

/// 更新清單中的釘選狀態。較早的備份沒有清單，只記在資料庫。
pub(crate) fn set_pinned(targets: &[BackupTarget], pinned: bool) -> Result<()> {
    for dir in folders(targets) {
        fs::metadata(dir).map_err(Error::io(dir))?;
        let path = dir.join(MANIFEST);
        if path.exists() {
            let manifest = Manifest {
                pinned,
                ..read_manifest(dir)?
            };
            write_json(&path, &manifest)?;
        }
    }
    Ok(())
}

// ── 淘汰 ──────────────────────────────────────

/// 超過保留份數且可以自動刪除的備份。釘選、替換尚未復原，或無法證明內容另有可復原副本的都不列入。
pub fn expired(store: &Store, api: &Api, game_id: &str) -> Result<Vec<Backup>> {
    let mut out = Vec::new();
    visit_expired(store, Some(api), game_id, |backup| out.push(backup))?;
    Ok(out)
}

// 核對後立刻處理這一份，避免排隊等待其他備份的網路驗證時，唯一的完整副本已經離線。
pub(crate) fn prune(store: &Store, api: Option<&Api>, game_id: &str) -> Result<()> {
    visit_expired(store, api, game_id, |backup| {
        let _ = delete(store, &backup);
    })
}

// 遊玩、固定或稍後決定期間不提供 API，只用已驗證的本機副本。
fn visit_expired(store: &Store, api: Option<&Api>, game_id: &str, visit: impl FnMut(Backup)) -> Result<()> {
    let mut verified = HashSet::new();
    expired_with(store, game_id, &mut |id| {
        let api = api?;
        let snapshot = api.snapshot(id).ok()?;
        let kept = snapshot.game_id == game_id
            && snapshot.summary.status == "completed"
            && snapshot.summary.purge_at.is_none();
        if !kept || snapshot.summary.id != id {
            return None;
        }
        let files = snapshot.files();
        for entry in files.values().flatten() {
            let key = (entry.hash.clone(), entry.size);
            if !verified.contains(&key) {
                if !api.verifies_blob(entry) {
                    return None;
                }
                verified.insert(key);
            }
        }
        Some(files)
    }, visit)
}

fn expired_with(
    store: &Store,
    game_id: &str,
    on_server: &mut dyn FnMut(&str) -> Option<Files>,
    mut visit: impl FnMut(Backup),
) -> Result<()> {
    let game = store.game(game_id)?;
    if game.journal.is_some() || ready(store).is_err() {
        return Ok(());
    }
    let mut recent = 0;
    let mut kept: Vec<Backup> = Vec::new();
    for backup in store.backups(game_id)? {
        recent += u32::from(!backup.pinned);
        let proven = !backup.pinned
            && recent > game.backup_keep
            && (snapshot_of(&backup)
                .and_then(|id| on_server(&id))
                .is_some_and(|files| same_contents(&files, &backup))
                || kept.iter().any(|k| same_contents(&files(k), &backup) && matches_index(game_id, k)))
            && matches_index(game_id, &backup)
            && folders(&backup.targets).iter().all(|dir| check_removal(dir, &backup, false).is_ok());
        if proven {
            visit(backup);
        } else {
            kept.push(backup);
        }
    }
    Ok(())
}

fn files(backup: &Backup) -> Files {
    let targets = backup.targets.iter();
    targets.map(|t| (t.key.clone(), t.entries.clone())).collect()
}

/// 只供使用者核對，損毀或清單與索引不符時不能判定。不可據此清理備份。
pub(crate) fn compare_latest(game_id: &str, backup: &Backup, latest: &Files) -> Option<bool> {
    matches_index(game_id, backup).then(|| same_contents(latest, backup))
}

// 比對索引與可獨立重建的實體副本。舊備份缺清單或分散在不同磁碟時保留，等待遷移。
fn matches_index(game_id: &str, backup: &Backup) -> bool {
    let dirs = folders(&backup.targets);
    dirs.len() == 1 && dirs.first().is_some_and(|dir| {
        load(dir).is_ok_and(|(owner, saved)| {
            owner == game_id && saved.id == backup.id && saved.targets == backup.targets && saved.pinned == backup.pinned
        })
    })
}

// 舊版刻意缺少的檔案也是進度的一部分。還原點必須包含相同的目標（含空目標）及精確路徑。
fn same_contents(files: &Files, backup: &Backup) -> bool {
    fn entries(list: &[FileEntry]) -> BTreeSet<(&str, u64, &str)> {
        list.iter().map(|e| (e.path.as_str(), e.size, e.hash.as_str())).collect()
    }
    files.len() == backup.targets.len()
        && backup.targets.iter().all(|target| {
            files.get(&target.key).is_some_and(|saved| {
                saved.len() == target.entries.len() && entries(saved) == entries(&target.entries)
            })
        })
}

// 清單驗證只涵蓋已知檔案。整個目錄即將移除時，另外拒絕未收錄的檔案和連結。
// 遷移前的舊版可能沒有清單，或只有部分目標在這個目錄，逐一核對實際留下的內容。
fn check_removal(dir: &Path, backup: &Backup, check_hash: bool) -> Result<()> {
    refuse_symlinks(dir, dir)?;
    let mut known = HashMap::new();
    for target in &backup.targets {
        let root = dir.join(format!("target-{}", target.key));
        for entry in &target.entries {
            known.insert(backup_file(&root, &entry.path), entry);
        }
    }
    let mut pending = vec![dir.to_owned()];
    while let Some(folder) = pending.pop() {
        for item in fs::read_dir(&folder).map_err(Error::io(&folder))? {
            let path = item.map_err(Error::io(&folder))?.path();
            refuse_symlinks(dir, &path)?;
            let meta = fs::symlink_metadata(&path).map_err(Error::io(&path))?;
            if meta.is_dir() {
                pending.push(path);
            } else if meta.is_file() && path == dir.join(MANIFEST) {
                if read_manifest(dir)?.id != backup.id {
                    return invalid("舊副本的清單與備份編號不符，已保留原檔");
                }
            } else if !meta.is_file() || !known.get(&path).is_some_and(|entry| {
                meta.len() == entry.size && (!check_hash || hash_file(&path).is_ok_and(|hash| hash == entry.hash))
            }) {
                return invalid(format!("{} 的內容無法核對，已保留備份", path.display()));
            }
        }
    }
    Ok(())
}

/// 刪除備份檔案與記錄。磁碟離線時失敗並保留記錄，否則檔案會留在磁碟上而無從得知。
pub fn delete(store: &Store, backup: &Backup) -> Result<()> {
    store.discard_unprotected(backup)
}

/// 只刪除備份檔案，用於還沒加入索引的備份。
pub fn discard(backup: &Backup) -> Result<()> {
    for dir in folders(&backup.targets) {
        // 沒有任何檔案的存檔位置不一定有這個目錄
        if backup
            .targets
            .iter()
            .any(|t| t.dir.parent() == Some(dir) && !t.entries.is_empty())
            || dir.exists()
        {
            remove_folder(dir, &backup.id)?;
        }
    }
    Ok(())
}

/// 只刪除以備份 ID 命名的目錄。目錄已不在時視為完成，但上層也不在就可能是磁碟離線。
fn remove_folder(dir: &Path, id: &str) -> Result<()> {
    if id.is_empty() || !dir.ends_with(id) {
        return invalid(format!("{} 不是這份備份的資料夾", dir.display()));
    }
    let parent = dir.parent().unwrap_or(dir);
    fs::metadata(parent).map_err(Error::io(parent))?;
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::io(dir)(e)),
        _ => Ok(()),
    }
}

// ── 搬移與重建索引 ────────────────────────────

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// 還不在目前備份位置的備份：遊戲 ID 與備份 ID。
pub fn outside(store: &Store) -> Result<Vec<(String, String)>> {
    let Some(root) = root(store)? else { return Ok(vec![]) };
    let mut out = Vec::new();
    for game_id in store.backup_games()? {
        for backup in store.backups(&game_id)? {
            if folders(&backup.targets)
                .into_iter()
                .any(|dir| !dir.parent().is_some_and(|parent| same_dir(parent, &root)))
            {
                out.push((game_id.clone(), backup.id));
            }
        }
    }
    Ok(out)
}

/// 把一份備份複製到目前的位置，驗證後才改用新副本。舊檔案保留，由 `clear_leftover` 清除。可重複執行。
pub fn relocate(store: &Store, game_id: &str, backup_id: &str) -> Result<()> {
    let Some(root) = ready(store)? else {
        return invalid("還沒有設定備份位置");
    };
    if store.game(game_id)?.journal.is_some() {
        return invalid("這款遊戲有中斷的存檔更新還沒處理，處理後才能搬移備份");
    }
    let find = || -> Result<Option<Backup>> { Ok(store.backups(game_id)?.into_iter().find(|b| b.id == backup_id)) };
    let Some(old) = find()? else { return Ok(()) };
    let folder = root.join(&old.id);
    let left: Vec<PathBuf> = folders(&old.targets).into_iter().map(Into::into).collect();
    refuse_symlinks(&folder, &folder)?;
    if left.iter().all(|dir| same_dir(dir, &folder)) {
        return Ok(());
    }
    let mut moved = old.clone();
    for target in &mut moved.targets {
        target.dir = target_dir(&root, &old.id, &target.key);
    }
    let manifest = folder.join(MANIFEST);
    if manifest.try_exists().map_err(Error::io(&manifest))? {
        // 回到曾使用的位置。即使現用磁碟已經損毀，舊副本也可能仍然完整。
        refuse_symlinks(&folder, &manifest)?;
        let (owner, existing) = load(&folder)?;
        if owner != game_id || !same_contents(&files(&existing), &old)
            || !old.targets.iter().all(|t| existing.targets.iter().any(|e| e.key == t.key && e.kind == t.kind))
        {
            return invalid("目的地已有不同的備份，已保留兩邊內容");
        }
    } else {
        ensure_all(moved.targets.iter().map(|t| (t.dir.clone(), size(t))))?;
        for (from, to) in old.targets.iter().zip(&moved.targets) {
            for entry in &from.entries {
                let source = backup_file(&from.dir, &entry.path);
                let dest = backup_file(&to.dir, &entry.path);
                refuse_symlinks(&folder, &dest)?;
                migrate_file(&source, &dest, entry).map_err(|e| match e {
                    Error::LocalChanged => Error::Invalid(format!("備份檔案 {} 已損毀，保留在原位置", source.display())),
                    e => e,
                })?;
            }
        }
    }
    // 複製期間使用者可能改變了釘選
    let Some(now) = find()? else { return Ok(()) };
    moved.pinned = now.pinned;
    write_manifests(game_id, &moved, snapshot_of(&old))?;
    load(&folder)?;
    store.move_backup(&old.id, &moved.targets, &folder, &left)
}

/// 使用者明確確認後，刪除搬移時保留的舊副本。備份目前使用的副本驗證失敗時拒絕。
pub fn clear_leftover(store: &Store, dir: &Path) -> Result<()> {
    if store.has_journal()? {
        return invalid("請先完成中斷的存檔復原，再清除舊備份");
    }
    let left = store.backup_leftovers()?.into_iter().find(|(d, _)| d == dir);
    let Some((_, id)) = left else {
        return invalid(format!("{} 不是搬移後留下的舊備份", dir.display()));
    };
    refuse_symlinks(dir, dir)?;
    let old = located(dir);
    if root(store)?.is_some_and(|path| located(&path).starts_with(&old))
        || store.all_paths()?.iter().any(|(_, row)| located(&row.path).starts_with(&old))
    {
        return invalid("舊副本內仍有使用中的備份位置或存檔位置");
    }
    let mut verified = false;
    for game_id in store.backup_games()? {
        for backup in store.backups(&game_id)? {
            if folders(&backup.targets).into_iter().any(|p| nested(&located(p), &old)) {
                return invalid(format!("{} 與目前使用的備份重疊", dir.display()));
            }
            if backup.id == id {
                if !matches_index(&game_id, &backup) {
                    return invalid("搬移後的備份清單或內容無法核對，已保留舊副本");
                }
                check_removal(dir, &backup, true)?;
                verified = true;
            }
        }
    }
    if !verified {
        // 輪替當時驗證過的副本可能已經損毀或遺失。重新讀取舊清單，核對仍在使用的完整副本。
        let (game, original) = load(dir)?;
        if original.id != id || !store.backups(&game)?.iter().any(|b| {
            same_contents(&files(b), &original) && matches_index(&game, b)
        }) {
            return invalid("無法確認仍有其他完整的本機副本，已保留舊備份");
        }
        check_removal(dir, &original, true)?;
    }
    remove_folder(dir, &id)?;
    store.forget_leftover(dir)
}

/// 找回索引中沒有、但清單與內容都驗證通過的備份。回傳無法使用的資料夾與原因，不刪除它們。
pub fn reindex(store: &Store) -> Result<Vec<String>> {
    let Some(root) = ready(store)? else { return Ok(vec![]) };
    let mut known = HashSet::new();
    for game_id in store.backup_games()? {
        known.extend(store.backups(&game_id)?.into_iter().map(|b| b.id));
    }
    let (mut found, mut problems) = (Vec::new(), Vec::new());
    for item in fs::read_dir(&root).map_err(Error::io(&root))? {
        let item = item.map_err(Error::io(&root))?;
        let name = item.file_name().to_string_lossy().into_owned();
        let is_dir = item.file_type().is_ok_and(|t| t.is_dir());
        // 其他名稱不是 SaveHub 建立的
        if !is_dir || known.contains(&name) || Uuid::parse_str(&name).is_err() {
            continue;
        }
        match load(&item.path()) {
            Ok(entry) => found.push(entry),
            Err(e) => problems.push(format!("{name}：{e}")),
        }
    }
    found.sort_by_key(|(_, b)| std::cmp::Reverse(b.created_at));
    for (game_id, backup) in found {
        store.recover_backup(&game_id, &backup, &root.join(&backup.id))?;
    }
    Ok(problems)
}

/// 從清單讀回一份備份並驗證全部內容。清單可能被改過，路徑一律重新檢查。
fn load(dir: &Path) -> Result<(String, Backup)> {
    let manifest = read_manifest(dir)?;
    if manifest.version != 1 {
        return invalid("備份清單的版本不支援");
    }
    if manifest.id.is_empty() || dir.file_name().and_then(|n| n.to_str()) != Some(&manifest.id) {
        return invalid("備份清單與資料夾不符");
    }
    let mut keys = HashSet::new();
    for target in &manifest.targets {
        let key = target.key.as_bytes();
        let valid = key
            .first()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && key.len() <= 64
            && key
                .iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'));
        if !valid || !keys.insert(&target.key) {
            return invalid("備份清單的目標名稱不正確");
        }
        match target.kind {
            Kind::Directory => check_paths(&target.entries)?,
            Kind::File if target.entries.len() <= 1 && target.entries.iter().all(|e| e.path == ".") => {}
            Kind::File => return invalid("備份清單的檔案不正確"),
        }
    }
    let targets = manifest.targets.into_iter().map(|t| BackupTarget {
        dir: dir.join(format!("target-{}", t.key)),
        key: t.key,
        kind: t.kind,
        entries: t.entries,
    });
    let backup = Backup {
        targets: targets.collect(),
        id: manifest.id,
        created_at: manifest.created_at,
        reason: manifest.reason,
        pinned: manifest.pinned,
    };
    verify(&backup)?;
    Ok((manifest.game_id, backup))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup_restore::{Journal, journal_into, recover, stage, swap};
    use crate::scanner::{HashCache, scan, test_target};

    struct Case {
        dir: tempfile::TempDir,
        store: Store,
        change: Change,
    }

    /// `save/slot` 為 `1`，遠端為空；這款遊戲只保留最近 1 份備份。
    fn expired_local(store: &Store, game_id: &str) -> Result<Vec<Backup>> {
        let mut out = Vec::new();
        visit_expired(store, None, game_id, |backup| out.push(backup))?;
        Ok(out)
    }

    fn case() -> Case {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        fs::create_dir(&save).unwrap();
        fs::write(save.join("slot"), "1").unwrap();
        let store = Store::open(&dir.path().join("client.db")).unwrap();
        store.set_path("g", "id", save.to_str().unwrap(), "{}").unwrap();
        store.set_options("g", true, 1).unwrap();
        let target = test_target(Kind::Directory, &save, &[]);
        let local = scan(&target, &mut HashCache::new()).unwrap();
        let change = Change {
            target,
            local,
            remote: vec![],
        };
        Case { dir, store, change }
    }

    #[test]
    fn comparison_rejects_wrong_backup_index_even_under_the_right_parent() {
        let c = case();
        c.use_root("backups");
        let mut backup = c.backup();
        let expected = files(&backup);
        assert_eq!(compare_latest("g", &backup, &expected), Some(true));
        backup.targets[0].dir.set_file_name("target-old");
        assert_eq!(compare_latest("g", &backup, &expected), None);
    }

    impl Case {
        fn path(&self, rel: &str) -> PathBuf {
            self.dir.path().join(rel)
        }

        fn use_root(&self, rel: &str) -> PathBuf {
            set_root(&self.store, &self.path(rel)).unwrap();
            self.path(rel)
        }

        fn write(&mut self, text: &str) {
            fs::write(self.path("save/slot"), text).unwrap();
            self.change.local = scan(&self.change.target, &mut HashCache::new()).unwrap();
        }

        fn backup(&self) -> Backup {
            let backup = create(&self.store, "g", "restore", std::slice::from_ref(&self.change)).unwrap();
            let journal = Journal {
                targets: vec![],
                backup_id: backup.id.clone(),
                paused: None,
            };
            self.store.begin_apply("g", Some(&backup), &journal).unwrap();
            self.store.set_journal("g", None).unwrap();
            backup
        }

        fn saved(&self, id: &str) -> Backup {
            self.store
                .backups("g")
                .unwrap()
                .into_iter()
                .find(|b| b.id == id)
                .unwrap()
        }

        fn ids(&self) -> Vec<String> {
            self.store.backups("g").unwrap().into_iter().map(|b| b.id).collect()
        }

        fn expired(&self, server: &dyn Fn(&str) -> Option<Files>) -> Vec<String> {
            let mut found = Vec::new();
            expired_with(&self.store, "g", &mut |id| server(id), |b| found.push(b.id)).unwrap();
            found
        }

        fn go_offline(&self, rel: &str) {
            fs::rename(self.path(rel), self.path("unplugged")).unwrap();
        }
    }

    fn text(backup: &Backup) -> String {
        fs::read_to_string(backup.targets[0].dir.join("slot")).unwrap()
    }

    #[test]
    fn stays_in_the_save_folder_until_a_location_is_set() {
        let c = case();
        assert_eq!(ready(&c.store).unwrap(), None);
        let backup = c.backup();
        assert!(backup.targets[0].dir.starts_with(c.path("save/.savehub/backups")));
        assert_eq!(text(&backup), "1");
    }

    #[test]
    fn writes_to_the_location_and_can_undo_an_interrupted_swap() {
        let c = case();
        let root = c.use_root("backups");
        let backup = c.backup();
        assert_eq!(backup.targets[0].dir, root.join(&backup.id).join("target-save"));
        assert!(!c.path("save/.savehub").exists());
        let changes = std::slice::from_ref(&c.change);
        let staged = stage(changes, &mut |_, _, _| panic!("不應下載")).unwrap();
        let journal = journal_into(&staged, &backup);
        swap(&staged).unwrap();
        assert!(!c.path("save/slot").exists());
        recover(&journal).unwrap();
        assert_eq!(fs::read(c.path("save/slot")).unwrap(), b"1");
    }

    #[test]
    fn refuses_a_location_overlapping_any_target() {
        let c = case();
        for bad in ["save", "save/inner", "SAVE/inner", ""] {
            assert!(set_root(&c.store, &c.path(bad)).is_err(), "{bad}");
        }
        assert!(!c.path("save/inner").exists());
        assert!(set_root(&c.store, Path::new("relative")).is_err());
        assert_eq!(root(&c.store).unwrap(), None);
        let root = c.use_root("backups");
        assert!(overlaps(&c.store, &root.join("inner")).unwrap());
        assert!(overlaps(&c.store, c.dir.path()).unwrap());
        assert!(!overlaps(&c.store, &c.path("save")).unwrap());
        // 設定位置之後才加入的目標也要擋下
        c.store.set_path("g", "id2", root.to_str().unwrap(), "{}").unwrap();
        assert!(ready(&c.store).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_location_linked_into_a_target() {
        let c = case();
        std::os::unix::fs::symlink(c.path("save"), c.path("link")).unwrap();
        assert!(set_root(&c.store, &c.path("link/inner")).is_err());
    }

    #[test]
    fn old_backup_locations_stay_protected_until_the_original_is_removed() {
        let c = case();
        fs::create_dir(c.path("disk")).unwrap();
        let old = c.use_root("disk/SaveHub-Backups");
        let backup = c.backup();
        let original = &backup.targets[0].dir;
        c.use_root("new");
        let protected = || {
            for path in [c.path("disk"), old.clone(), old.join(&backup.id), original.clone(), original.join("slot")] {
                assert!(overlaps(&c.store, &path).unwrap(), "{}", path.display());
            }
            assert!(!overlaps(&c.store, &c.path("disk/unrelated")).unwrap());
        };
        c.go_offline("disk");
        assert!(relocate(&c.store, "g", &backup.id).is_err());
        protected();
        fs::rename(c.path("unplugged"), c.path("disk")).unwrap();
        protected();
        relocate(&c.store, "g", &backup.id).unwrap();
        protected();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(original, c.path("alias")).unwrap();
            assert!(overlaps(&c.store, &c.path("alias/slot")).unwrap());
        }
        clear_leftover(&c.store, &old.join(&backup.id)).unwrap();
        assert!(!overlaps(&c.store, &c.path("disk")).unwrap());
    }

    #[test]
    fn legacy_backups_allow_the_game_root_but_not_the_backup_as_a_target() {
        let c = case();
        let backup = c.backup();
        c.use_root("new");
        for moved in [false, true] {
            if moved {
                relocate(&c.store, "g", &backup.id).unwrap();
            }
            assert!(!overlaps(&c.store, &c.path("save")).unwrap());
            assert!(overlaps(&c.store, &c.path("save/.savehub")).unwrap());
            assert!(overlaps(&c.store, &backup.targets[0].dir).unwrap());
        }
    }

    #[test]
    fn desktop_default_failure_never_falls_back_to_the_game_folder() {
        let c = case();
        let default = c.path("backups");
        fs::write(&default, "blocked").unwrap();
        init_default(&c.store, &default).unwrap();
        assert!(ready(&c.store).is_err());
        assert_eq!(root(&c.store).unwrap(), Some(default.clone()));
        let changes = std::slice::from_ref(&c.change);
        assert!(required(&c.store, changes).is_err());
        assert!(create(&c.store, "g", "restore", changes).is_err());
        assert!(!c.path("save/.savehub").exists());
        assert_eq!(fs::read_to_string(&default).unwrap(), "blocked");
        let custom = c.use_root("custom");
        init_default(&c.store, &default).unwrap();
        assert_eq!(ready(&c.store).unwrap(), Some(custom));
    }

    #[test]
    fn desktop_default_requires_its_original_marker_on_restart() {
        let c = case();
        let default = c.path("backups");
        init_default(&c.store, &default).unwrap();
        let path = default.join(MARKER);
        let original = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        init_default(&c.store, &default).unwrap();
        assert!(ready(&c.store).is_err());
        assert!(!path.exists());
        write_json(&path, &Marker { id: Uuid::new_v4().to_string() }).unwrap();
        init_default(&c.store, &default).unwrap();
        assert!(ready(&c.store).is_err());
        fs::write(&path, original).unwrap();
        assert_eq!(ready(&c.store).unwrap(), Some(default));
    }

    #[test]
    fn offline_location_blocks_only_what_needs_a_backup() {
        let mut c = case();
        c.use_root("disk");
        c.go_offline("disk");
        let changes = std::slice::from_ref(&c.change);
        assert!(required(&c.store, changes).is_err());
        assert!(create(&c.store, "g", "restore", changes).is_err());
        // 掛載點還在但不是同一顆磁碟
        fs::create_dir(c.path("disk")).unwrap();
        assert!(required(&c.store, changes).is_err());
        assert_eq!(fs::read_dir(c.path("disk")).unwrap().count(), 0);
        c.change.local.clear();
        assert_eq!(required(&c.store, std::slice::from_ref(&c.change)).unwrap(), None);
    }

    #[test]
    fn failed_backup_leaves_nothing_behind() {
        let c = case();
        let root = c.use_root("backups");
        fs::write(c.path("save/slot"), "changed").unwrap();
        assert!(create(&c.store, "g", "restore", std::slice::from_ref(&c.change)).is_err());
        assert_eq!(fs::read_dir(root).unwrap().count(), 1, "只剩識別檔");
    }

    #[test]
    fn adding_a_slot_does_not_duplicate_the_older_restore_point() {
        let mut c = case();
        c.use_root("backups");
        let base = c.change.local.clone();
        c.store.finish("g", &[("id".into(), base)], Some("s1"), None).unwrap();
        let old = c.backup();
        fs::write(c.path("save/extra"), "new slot").unwrap();
        c.change.local = scan(&c.change.target, &mut HashCache::new()).unwrap();
        let newer = c.backup();
        assert!(c.expired(&|_| None).is_empty(), "後來多出一個檔案，不能清掉原本只有一個檔案的版本");
        assert!(c.expired(&|_| Some(files(&newer))).is_empty());
        assert_eq!(c.expired(&|_| Some(files(&old))), [old.id.clone()]);
    }

    #[test]
    fn an_empty_target_is_a_distinct_restore_point() {
        let mut c = case();
        c.use_root("backups");
        fs::remove_file(c.path("save/slot")).unwrap();
        c.change.local.clear();
        c.backup();
        c.write("first slot");
        c.backup();
        assert!(c.expired(&|_| None).is_empty(), "空目標和非空目標不能互相取代");
    }

    #[test]
    fn rotation_rechecks_protection_after_selecting_candidates() {
        for pin in [true, false] {
            let c = case();
            c.use_root("backups");
            let old = c.backup();
            c.backup();
            let stale = expired_local(&c.store, "g").unwrap().pop().unwrap();
            assert_eq!(stale.id, old.id);
            if pin {
                c.store.pin_backup(&old.id, true).unwrap();
            } else {
                let journal = Journal {
                    targets: vec![],
                    backup_id: old.id.clone(),
                    paused: Some(old.id.clone()),
                };
                c.store.set_journal("g", Some(&journal)).unwrap();
            }
            delete(&c.store, &stale).unwrap();
            assert!(c.ids().contains(&old.id));
            assert_eq!(c.saved(&old.id).pinned, pin);
            verify(&old).unwrap();
        }
    }

    #[test]
    fn rotation_does_not_report_a_late_pin_as_success() {
        let c = case();
        c.use_root("backups");
        let old = c.backup();
        c.backup();
        let stale = expired_local(&c.store, "g").unwrap().pop().unwrap();
        delete(&c.store, &stale).unwrap();
        assert!(!c.ids().contains(&old.id));
        assert!(c.store.pin_backup(&old.id, true).is_err());
    }

    #[test]
    fn rotation_rechecks_the_candidate_after_waiting_for_the_nas() {
        let mut c = case();
        c.use_root("backups");
        let base = c.change.local.clone();
        c.store.finish("g", &[("id".into(), base)], Some("s1"), None).unwrap();
        let old = c.backup();
        c.write("new");
        c.backup();
        let expired = c.expired(&|_| {
            fs::write(old.targets[0].dir.join("slot"), "2").unwrap();
            Some(files(&old))
        });
        assert_eq!(text(&old), "2");
        assert!(expired.is_empty());
    }

    #[test]
    fn rotation_leaves_files_not_listed_in_the_backup_alone() {
        let c = case();
        c.use_root("backups");
        let old = c.backup();
        c.backup();
        let extra = old.targets[0].dir.join("another-slot");
        fs::write(&extra, "new save").unwrap();
        prune(&c.store, None, "g").unwrap();
        assert!(c.ids().contains(&old.id));
        assert_eq!(fs::read_to_string(extra).unwrap(), "new save");
    }

    #[test]
    fn clearing_a_migrated_copy_never_deletes_unverified_progress() {
        for change in ["changed", "extra", "lost-manifest"] {
            let c = case();
            let first = c.use_root("first");
            let original = c.backup();
            let dir = first.join(&original.id);
            let next = c.use_root("second");
            relocate(&c.store, "g", &original.id).unwrap();
            match change {
                "changed" => fs::write(original.targets[0].dir.join("slot"), "2").unwrap(),
                "extra" => fs::write(dir.join("unique"), "new save").unwrap(),
                _ => fs::remove_file(next.join(&original.id).join(MANIFEST)).unwrap(),
            }
            assert!(clear_leftover(&c.store, &dir).is_err(), "{change}");
            assert!(dir.exists());
            assert_eq!(c.store.backup_leftovers().unwrap(), [(dir, original.id)]);
        }
    }

    #[test]
    fn rotation_preserves_changed_contents_even_if_the_index_matches() {
        let c = case();
        c.use_root("backups");
        let old = c.backup();
        c.backup();
        fs::write(old.targets[0].dir.join("slot"), "2").unwrap();
        assert!(expired_local(&c.store, "g").unwrap().is_empty());
    }

    #[test]
    fn rotation_requires_an_independently_recoverable_copy() {
        let c = case();
        c.use_root("backups");
        c.backup();
        let copy = c.backup();
        let manifest = copy.targets[0].dir.parent().unwrap().join(MANIFEST);
        fs::remove_file(manifest).unwrap();
        assert!(expired_local(&c.store, "g").unwrap().is_empty());
    }

    #[test]
    fn never_expires_what_has_no_other_proven_copy() {
        let mut c = case();
        c.use_root("backups");
        let base = c.change.local.clone();
        c.store
            .finish("g", &[("id".into(), base.clone())], Some("s1"), None)
            .unwrap();
        let synced = c.backup();
        c.write("unsynced");
        let unique = c.backup();
        c.write("latest");
        c.backup();
        let server = |id: &str| (id == "s1").then(|| Files::from([("save".into(), base.clone())]));
        assert_eq!(c.expired(&|_| None), Vec::<String>::new());
        assert_eq!(c.expired(&server), [synced.id.clone()]);
        // 伺服器版本的內容不同就不算
        assert!(c.expired(&|_| Some(Files::from([("save".into(), vec![])]))).is_empty());
        c.store.pin_backup(&synced.id, true).unwrap();
        assert!(c.expired(&server).is_empty());
        c.store.pin_backup(&synced.id, false).unwrap();
        // 復原還沒完成
        let journal = Journal {
            targets: vec![],
            backup_id: "x".into(),
            paused: Some("x".into()),
        };
        c.store.set_journal("g", Some(&journal)).unwrap();
        assert!(c.expired(&server).is_empty());
        c.store.set_journal("g", None).unwrap();
        // 保留下來的另一份備份內容相同，且驗證通過
        c.write("unsynced");
        let copy = c.backup();
        assert_eq!(c.expired(&|_| None), [unique.id.clone()]);
        fs::write(copy.targets[0].dir.join("slot"), "damaged!").unwrap();
        assert!(c.expired(&|_| None).is_empty());
        c.go_offline("backups");
        assert!(c.expired(&server).is_empty());
    }

    #[test]
    fn deleting_keeps_the_record_while_the_disk_is_offline() {
        let c = case();
        c.use_root("backups");
        let backup = c.backup();
        c.go_offline("backups");
        assert!(delete(&c.store, &backup).is_err());
        assert_eq!(c.ids(), [backup.id.clone()]);
        fs::rename(c.path("unplugged"), c.path("backups")).unwrap();
        delete(&c.store, &backup).unwrap();
        assert!(c.ids().is_empty());
        assert!(!c.path("backups").join(&backup.id).exists());
    }

    #[test]
    fn relocates_verified_copies_and_clears_old_ones_only_on_request() {
        let c = case();
        let old = c.backup();
        c.store.pin_backup(&old.id, true).unwrap();
        // 較早的版本沒有寫清單
        let old_dir = old.targets[0].dir.parent().unwrap().to_path_buf();
        fs::remove_file(old_dir.join(MANIFEST)).unwrap();
        let root = c.use_root("backups");
        assert_eq!(outside(&c.store).unwrap(), [("g".to_string(), old.id.clone())]);
        // 上次搬到一半留下的內容
        fs::create_dir_all(root.join(&old.id).join("target-save")).unwrap();
        fs::write(root.join(&old.id).join("target-save/slot"), "partial").unwrap();
        relocate(&c.store, "g", &old.id).unwrap();
        assert!(outside(&c.store).unwrap().is_empty());
        let moved = c.saved(&old.id);
        assert!(moved.pinned && moved.targets[0].dir.starts_with(&root));
        assert_eq!((text(&moved), text(&old)), ("1".into(), "1".into()));
        assert_eq!(c.store.backup_leftovers().unwrap(), [(old_dir.clone(), old.id.clone())]);
        // 新副本損毀時舊副本是唯一的一份
        fs::write(moved.targets[0].dir.join("slot"), "2").unwrap();
        assert!(clear_leftover(&c.store, &old_dir).is_err());
        assert!(old_dir.exists());
        fs::write(moved.targets[0].dir.join("slot"), "1").unwrap();
        clear_leftover(&c.store, &old_dir).unwrap();
        assert!(!old_dir.exists());
        assert!(c.store.backup_leftovers().unwrap().is_empty());
        assert_eq!(text(&moved), "1");
    }

    #[test]
    fn clearing_old_copies_cannot_swallow_the_new_root() {
        let c = case();
        let first = c.use_root("first");
        let original = c.backup();
        let dir = first.join(&original.id);
        let inside = folder_for(&dir);
        assert!(set_root(&c.store, &inside).is_err());
        assert!(!inside.exists());
        c.use_root("second");
        relocate(&c.store, "g", &original.id).unwrap();
        assert!(set_root(&c.store, &inside).is_err(), "舊位置仍可能被整個清除");
        assert_eq!(text(&original), "1");
    }

    #[test]
    fn clearing_old_copies_checks_nested_active_paths_even_for_an_existing_setting() {
        let c = case();
        let first = c.use_root("first");
        let original = c.backup();
        let dir = first.join(&original.id);
        let root = dir.join(FOLDER);
        // 模擬先前版本已將新位置設到舊副本內，無論後來有沒有改設定都不能遞迴清掉。
        let next = c.use_root("second");
        relocate(&c.store, "g", &original.id).unwrap();
        fs::rename(&next, &root).unwrap();
        let mut moved = c.saved(&original.id);
        moved.targets[0].dir = target_dir(&root, &original.id, "save");
        c.store.move_backup(&original.id, &moved.targets, &root.join(&original.id), &[]).unwrap();
        assert!(clear_leftover(&c.store, &dir).is_err());
        assert_eq!(text(&moved), "1");
    }

    #[test]
    fn clearing_old_copies_requires_a_current_verified_copy_after_pruning() {
        let c = case();
        let first = c.use_root("first");
        let original = c.backup();
        let dir = first.join(&original.id);
        c.use_root("second");
        relocate(&c.store, "g", &original.id).unwrap();
        let newer = c.backup();
        let expired = expired_local(&c.store, "g").unwrap();
        assert_eq!(expired.len(), 1);
        delete(&c.store, &expired[0]).unwrap();
        fs::write(newer.targets[0].dir.join("slot"), "bad").unwrap();
        assert!(clear_leftover(&c.store, &dir).is_err());
        assert_eq!(text(&original), "1");
        fs::write(newer.targets[0].dir.join("slot"), "1").unwrap();
        clear_leftover(&c.store, &dir).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn clearing_old_backups_waits_for_all_recoveries() {
        let c = case();
        let old = c.backup();
        let dir = old.targets[0].dir.parent().unwrap();
        c.use_root("backups");
        relocate(&c.store, "g", &old.id).unwrap();
        let journal = Journal { targets: vec![], backup_id: "in-progress".into(), paused: None };
        c.store.game("other").unwrap();
        c.store.set_journal("other", Some(&journal)).unwrap();
        assert!(clear_leftover(&c.store, dir).is_err());
        assert!(dir.exists());
        c.store.set_journal("other", None).unwrap();
        clear_leftover(&c.store, dir).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn relocation_recovers_the_intact_copy_without_overwriting_it_from_a_damaged_source() {
        let c = case();
        let first = c.use_root("first");
        let original = c.backup();
        c.use_root("second");
        relocate(&c.store, "g", &original.id).unwrap();
        let damaged = c.saved(&original.id);
        fs::write(damaged.targets[0].dir.join("slot"), "damaged").unwrap();
        c.use_root("first");
        let result = relocate(&c.store, "g", &original.id);
        assert_eq!(text(&original), "1", "不可先用損毀來源覆蓋唯一完好的舊副本");
        result.unwrap();
        assert_eq!(text(&c.saved(&original.id)), "1");
        assert!(clear_leftover(&c.store, &first.join(&original.id)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn relocation_through_an_alias_never_truncates_the_active_backup() {
        let c = case();
        let root = c.use_root("real");
        let original = c.backup();
        std::os::unix::fs::symlink(&root, c.path("alias")).unwrap();
        c.use_root("alias");
        let result = relocate(&c.store, "g", &original.id);
        assert_eq!(text(&original), "1");
        result.unwrap();
        assert!(c.store.backup_leftovers().unwrap().is_empty());
        assert!(outside(&c.store).unwrap().is_empty());
    }

    #[test]
    fn relocation_does_not_write_through_a_hard_link_in_a_partial_destination() {
        let c = case();
        c.use_root("first");
        let original = c.backup();
        let next = c.use_root("next");
        let dest = next.join(&original.id).join("target-save");
        fs::create_dir_all(&dest).unwrap();
        let unrelated = c.path("independent");
        fs::write(&unrelated, "unrelated").unwrap();
        fs::hard_link(&unrelated, dest.join("slot")).unwrap();
        relocate(&c.store, "g", &original.id).unwrap();
        assert_eq!(fs::read_to_string(unrelated).unwrap(), "unrelated");
        assert_eq!(text(&c.saved(&original.id)), "1");
    }

    #[cfg(unix)]
    #[test]
    fn relocation_rejects_a_linked_destination_subdirectory() {
        let c = case();
        c.use_root("first");
        let original = c.backup();
        let next = c.use_root("next").join(&original.id);
        fs::create_dir(&next).unwrap();
        let other = c.path("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("slot"), "other").unwrap();
        std::os::unix::fs::symlink(&other, next.join("target-save")).unwrap();
        let result = relocate(&c.store, "g", &original.id);
        assert_eq!(fs::read_to_string(other.join("slot")).unwrap(), "other");
        assert!(result.is_err());
        assert_eq!(text(&original), "1");
    }

    #[test]
    fn relocation_failure_keeps_the_old_path() {
        let c = case();
        let old = c.backup();
        let root = c.use_root("backups");
        let journal = Journal {
            targets: vec![],
            backup_id: old.id.clone(),
            paused: Some(old.id.clone()),
        };
        c.store.set_journal("g", Some(&journal)).unwrap();
        assert!(relocate(&c.store, "g", &old.id).is_err(), "待復原的備份不可搬移");
        c.store.set_journal("g", None).unwrap();
        fs::write(old.targets[0].dir.join("slot"), "2").unwrap();
        assert!(relocate(&c.store, "g", &old.id).is_err());
        assert_eq!(c.saved(&old.id).targets[0].dir, old.targets[0].dir);
        assert!(!root.join(&old.id).join(MANIFEST).exists());
        assert!(c.store.backup_leftovers().unwrap().is_empty());
    }

    #[test]
    fn returning_to_an_earlier_location_never_clears_the_copy_in_use() {
        let c = case();
        let first = c.use_root("a");
        let backup = c.backup();
        c.use_root("b");
        relocate(&c.store, "g", &backup.id).unwrap();
        c.use_root("a");
        relocate(&c.store, "g", &backup.id).unwrap();
        let old = c.path("b").join(&backup.id);
        assert_eq!(c.store.backup_leftovers().unwrap(), [(old.clone(), backup.id.clone())]);
        assert!(clear_leftover(&c.store, &first.join(&backup.id)).is_err());
        clear_leftover(&c.store, &old).unwrap();
        assert_eq!(text(&c.saved(&backup.id)), "1");
    }

    #[test]
    fn rebuilds_the_index_from_verified_manifests() {
        let mut c = case();
        let root = c.use_root("backups");
        let first = c.backup();
        c.store.pin_backup(&first.id, true).unwrap();
        c.write("2");
        let second = c.backup();
        c.write("3");
        let damaged = c.backup();
        fs::write(damaged.targets[0].dir.join("slot"), "x").unwrap();
        fs::create_dir(root.join("使用者的資料夾")).unwrap();
        // 清單中的 ID 與資料夾不同
        let fake = root.join(Uuid::new_v4().to_string());
        fs::create_dir(&fake).unwrap();
        fs::copy(root.join(&first.id).join(MANIFEST), fake.join(MANIFEST)).unwrap();

        c.store = Store::open(&c.path("new.db")).unwrap();
        c.use_root("backups");
        assert_eq!(reindex(&c.store).unwrap().len(), 2);
        assert_eq!(c.ids(), [second.id.clone(), first.id.clone()]);
        assert!(c.saved(&first.id).pinned);
        assert_eq!(text(&c.saved(&second.id)), "2");
        assert_eq!(c.saved(&second.id).created_at, second.created_at);
        // 找回的一律比現有的舊，不會擠掉新備份
        c.store.delete_backup(&second.id).unwrap();
        reindex(&c.store).unwrap();
        assert_eq!(c.ids(), [first.id, second.id]);
    }

    #[test]
    fn rejects_manifests_pointing_outside_the_backup() {
        let c = case();
        let root = c.use_root("backups");
        let backup = c.backup();
        let path = root.join(&backup.id).join(MANIFEST);
        let good = fs::read_to_string(&path).unwrap();
        c.store.delete_backup(&backup.id).unwrap();
        for (from, to) in [
            ("\"slot\"", "\"../slot\""),
            ("\"save\"", "\"../save\""),
            ("\"version\": 1", "\"version\": 2"),
        ] {
            assert!(good.contains(from), "{good}");
            fs::write(&path, good.replace(from, to)).unwrap();
            assert_eq!(reindex(&c.store).unwrap().len(), 1, "{to}");
            assert!(c.ids().is_empty());
        }
    }

    #[test]
    fn adopts_an_existing_location_chosen_directly_or_by_its_parent() {
        let c = case();
        assert_eq!(folder_for(&c.path("")), c.path(FOLDER));
        let root = c.use_root(FOLDER);
        assert_eq!(folder_for(&root), root);
        let marker = fs::read(root.join(MARKER)).unwrap();
        c.use_root(FOLDER);
        assert_eq!(fs::read(root.join(MARKER)).unwrap(), marker);
    }
}
