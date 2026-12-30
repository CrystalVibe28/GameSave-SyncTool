//! 套用檔案清單到本機。順序固定為：暫存 -> 備份 -> 記錄 journal -> 替換；
//! 替換途中失敗或當機時，以 journal 與備份回復原狀。

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::disk_space::{ensure, ensure_all};
use crate::hashing::{copy_hash, hash_file, modified, set_modified};
use crate::manifest::{FileEntry, diff, fold, same};
use crate::scanner::{HashCache, Target, scan};
#[cfg(test)]
use crate::scanner::Kind;
use crate::store::Backup;
use crate::{Error, Result};

/// 把一個目標從 `local` 變成 `remote`；兩者都已套用過濾規則。
pub struct Change {
    pub target: Target,
    pub local: Vec<FileEntry>,
    pub remote: Vec<FileEntry>,
}

// 單檔在換檔途中可能不存在，固定的是其父目錄。保留使用者綁定的路徑供重新查證。
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Destination {
    dir: PathBuf,
    real: PathBuf,
}

impl Destination {
    fn capture(target: &Target) -> Result<Self> {
        let dir = target.app_dir().parent().unwrap().to_owned();
        let real = fs::canonicalize(&dir).map_err(Error::io(&dir))?;
        Ok(Self { dir, real })
    }

    fn check(&self) -> Result<()> {
        if fs::canonicalize(&self.dir).map_err(Error::io(&self.dir))? != self.real || !self.real.is_dir() {
            return Err(Error::Invalid("存檔位置已變更，請先接回原本的目錄".into()));
        }
        Ok(())
    }
}

pub struct Staged {
    target: Target,
    destination: Destination,
    before: Vec<FileEntry>,
    after: Vec<FileEntry>,
    delete: Vec<FileEntry>,
    /// 要寫入的檔案、被取代的本機檔案，以及已驗證的暫存檔。
    write: Vec<(FileEntry, Option<FileEntry>, PathBuf)>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Journal {
    /// 尚待回復的目標；回復後清空。
    pub targets: Vec<JournalTarget>,
    #[serde(default)]
    pub backup_id: String,
    /// 回復後內容仍與替換前不同時，記下替換前的備份 ID 並暫停同步，直到使用者選擇要用哪一份。
    pub paused: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct JournalTarget {
    pub root: PathBuf,
    #[serde(default)]
    destination: Option<Destination>,
    /// 替換前的完整內容，用來確認回復後沒有混入其他變更。
    #[serde(default)]
    pub before: Vec<FileEntry>,
    backup: PathBuf,
    files: Vec<Touched>,
    /// 已開始處理的項目數。舊紀錄沒有進度，仍依新舊雜湊判斷。
    #[serde(default)]
    started: Option<usize>,
}

impl Journal {
    /// 在 begin_apply 前呼叫，確保第一次改檔前中斷也不會復原尚未碰過的項目。
    pub fn track_progress(&mut self) {
        for target in &mut self.targets {
            target.started = Some(0);
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Touched {
    path: PathBuf,
    /// 備份內的相對路徑與原內容；原本不存在時為 None。
    old: Option<FileEntry>,
    new: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    staged: Option<PathBuf>,
}

/// 備份內的檔案位置，套用與還原備份時共用。
pub fn backup_file(dir: &Path, rel: &str) -> PathBuf {
    // `.` 是檔案目標唯一的清單路徑，在備份內需要實際檔名
    if rel == "." {
        dir.join("file")
    } else {
        rel.split('/').fold(dir.into(), |p: PathBuf, s| p.join(s))
    }
}

pub fn backup_dir(target: &Target, backup_id: &str) -> PathBuf {
    // 加上前綴，因為 `con` 這類 key 在 Windows 不能當目錄名稱
    target
        .app_dir()
        .join("backups")
        .join(backup_id)
        .join(format!("target-{}", target.key))
}

fn staging_dir(target: &Target) -> PathBuf {
    target.app_dir().join("staging").join(format!("target-{}", target.key))
}

/// 目的地或其上層（目標根目錄以下）若是 symlink，寫入會跑到目標以外。
pub(crate) fn refuse_symlinks(root: &Path, destination: &Path) -> Result<()> {
    for path in destination.ancestors().take_while(|p| p.starts_with(root)) {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => continue,
            Err(e) => return Err(Error::io(path)(e)),
        };
        #[cfg(windows)]
        let linked = std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0; // FILE_ATTRIBUTE_REPARSE_POINT
        #[cfg(not(windows))]
        let linked = meta.is_symlink();
        if linked {
            return Err(Error::Invalid(format!("{} 是連結，無法安全寫入", path.display())));
        }
    }
    Ok(())
}

/// 寫滿 `size` 還需要的空間；`path` 已有的內容會被續傳或取代。
fn missing_bytes(path: &Path, size: u64) -> u64 {
    size.saturating_sub(fs::symlink_metadata(path).map_or(0, |m| m.len()))
}

fn total_size(entries: &[FileEntry]) -> u64 {
    entries.iter().fold(0, |sum, e| sum.saturating_add(e.size))
}

/// 下載前一併估算暫存與之後的備份。替換只在同一磁碟改名，復原時會先移除新檔，都不需要額外空間。
fn ensure_apply_space(changes: &[Change], backup_root: Option<&Path>) -> Result<()> {
    if changes.iter().all(|c| same(&c.local, &c.remote)) {
        return Ok(());
    }
    ensure_all(changes.iter().flat_map(|change| {
        let dir = staging_dir(&change.target);
        let d = diff(&change.local, &change.remote);
        let mut seen = HashSet::new();
        // 暫存檔名須與 `stage` 一致，重試時才不會重複計算已下載的內容
        let staging = d.added.iter().chain(&d.changed).enumerate().fold(0u64, |sum, (i, e)| {
            let path = if seen.insert(&e.hash) {
                dir.join(&e.hash)
            } else {
                dir.join(format!("{}-{i}", e.hash))
            };
            sum.saturating_add(missing_bytes(&path, e.size))
        });
        let app = change.target.app_dir();
        let backup = backup_root.map_or_else(|| app.clone(), Into::into);
        [(app, staging), (backup, total_size(&change.local))]
    }))
}

// 續傳快取在遊戲磁碟，不能假設同名路徑由本程式獨占。
fn check_staging_file(path: &Path) -> Result<()> {
    let file = read_guard(path)?;
    let meta = file.metadata().map_err(Error::io(path))?;
    #[cfg(unix)]
    let unique = std::os::unix::fs::MetadataExt::nlink(&meta) == 1;
    #[cfg(windows)]
    let unique = {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: file 在呼叫期間保持開啟，API 成功才讀取資訊。
        unsafe {
            GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) != 0
                && info.assume_init().nNumberOfLinks == 1
        }
    };
    #[cfg(not(any(unix, windows)))]
    let unique = false;
    if !meta.is_file() || !unique {
        return Err(Error::Invalid("暫存檔可能與其他檔案共用內容，已停止寫入".into()));
    }
    Ok(())
}

fn stage_file(
    work: &Path, cache: &Path, entry: &FileEntry, fetch: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    refuse_symlinks(cache.parent().unwrap(), cache)?;
    let temp = tempfile::NamedTempFile::new_in(work).map_err(Error::io(work))?.into_temp_path();
    if cache.try_exists().map_err(Error::io(cache))? {
        check_staging_file(cache)?;
        fs::rename(cache, &temp).map_err(Error::io(cache))?;
        check_staging_file(&temp)?;
    }
    // 所有寫入使用本次操作的隨機檔名。中斷時保留可續傳的進度。
    let result = fetch(&temp);
    if temp.try_exists().map_err(Error::io(&temp))? {
        if result.is_ok() {
            check_staging_file(&temp)?;
            if hash_file(&temp)? != entry.hash || fs::metadata(&temp).map_err(Error::io(&temp))?.len() != entry.size {
                return Err(Error::Invalid(format!("「{}」的內容與清單不符，已中止", entry.path)));
            }
            let file = File::options().write(true).open(&temp).map_err(Error::io(&temp))?;
            set_modified(&file, entry.modified_at).and_then(|()| file.sync_all()).map_err(Error::io(&temp))?;
        }
        temp.persist_noclobber(cache).map_err(|e| Error::io(cache)(e.error))?;
    } else if result.is_ok() {
        return Err(Error::LocalChanged);
    }
    result
}

/// 把所有要寫入的檔案準備到同一磁碟的暫存區，不改動存檔。
/// `fetch` 可保留未完成的檔案供下次續傳；完成後一律重新驗證 hash。
pub fn stage(
    changes: &[Change],
    fetch: &mut dyn FnMut(&Target, &FileEntry, &Path) -> Result<()>,
) -> Result<Vec<Staged>> {
    stage_into(changes, None, fetch)
}

/// 與 `stage` 相同；備份放在 `backup_root` 時，所需空間改算在那個磁碟。
pub fn stage_into(
    changes: &[Change],
    backup_root: Option<&Path>,
    fetch: &mut dyn FnMut(&Target, &FileEntry, &Path) -> Result<()>,
) -> Result<Vec<Staged>> {
    for change in changes {
        change.target.check(&change.remote)?;
    }
    ensure_apply_space(changes, backup_root)?;
    let mut out = Vec::new();
    for change in changes {
        let destination = Destination::capture(&change.target)?;
        let d = diff(&change.local, &change.remote);
        let mut old: HashMap<_, _> = change.local.iter().map(|e| (fold(&e.path), e.clone())).collect();
        let dir = staging_dir(&change.target);
        let mut workspace = None;
        let mut staged: HashMap<String, PathBuf> = HashMap::new();
        let mut write = Vec::new();
        for entry in d.added.into_iter().chain(d.changed) {
            refuse_symlinks(&change.target.path, &change.target.resolve(&entry.path))?;
            refuse_symlinks(&change.target.app_dir(), &dir)?;
            fs::create_dir_all(&dir).map_err(Error::io(&dir))?;
            let work = match &workspace {
                Some(existing) => existing,
                None => workspace.insert(tempfile::tempdir_in(&dir).map_err(Error::io(&dir))?),
            };
            let path = match staged.get(&entry.hash) {
                None => {
                    let path = dir.join(&entry.hash);
                    stage_file(work.path(), &path, &entry, |to| fetch(&change.target, &entry, to))?;
                    staged.insert(entry.hash.clone(), path.clone());
                    path
                }
                Some(first) => {
                    let path = dir.join(format!("{}-{}", entry.hash, write.len()));
                    stage_file(work.path(), &path, &entry, |to| copy_verified(first, to, &entry))?;
                    path
                }
            };
            write.push((entry.clone(), old.remove(&fold(&entry.path)), path));
        }
        destination.check()?;
        out.push(Staged {
            destination,
            target: change.target.clone(),
            before: change.local.clone(),
            after: change.remote.clone(),
            delete: d.removed,
            write,
        });
    }
    Ok(out)
}

/// 複製並確認內容就是 `entry`，同時保留修改時間。
pub fn copy_verified(from: &Path, to: &Path, entry: &FileEntry) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(Error::io(parent))?;
    }
    ensure(to, missing_bytes(to, entry.size))?;
    let mut writer = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(to)
        .map_err(Error::io(to))?;
    copy_to(from, &mut writer, to, entry)
}

/// 目的地可能是先前搬移留下的檔案或硬連結，驗證完成之前不能開啟它寫入。
pub(crate) fn migrate_file(from: &Path, to: &Path, entry: &FileEntry) -> Result<()> {
    let parent = to.parent().expect("備份檔一定在備份目錄內");
    fs::create_dir_all(parent).map_err(Error::io(parent))?;
    ensure(to, entry.size)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(Error::io(parent))?;
    copy_to(from, temp.as_file_mut(), to, entry)?;
    temp.persist(to).map_err(|e| Error::io(to)(e.error))?;
    Ok(())
}

fn copy_to(from: &Path, writer: &mut File, to: &Path, entry: &FileEntry) -> Result<()> {
    // 多讀一個位元組就能發現檔案變大，避免遊戲持續追加而寫滿磁碟
    let mut reader = File::open(from)
        .map_err(Error::io(from))?
        .take(entry.size.saturating_add(1));
    let hash = copy_hash(&mut reader, writer).map_err(Error::io(to))?;
    if hash != entry.hash || writer.stream_position().map_err(Error::io(to))? != entry.size {
        return Err(Error::LocalChanged);
    }
    set_modified(writer, entry.modified_at)
        .and_then(|()| writer.sync_all())
        .and_then(|()| writer.rewind())
        .map_err(Error::io(to))?;
    if copy_hash(writer, &mut io::sink()).map_err(Error::io(to))? == entry.hash {
        Ok(())
    } else {
        Err(Error::Invalid("複製後讀回驗證失敗，已中止".into()))
    }
}

/// 備份所有目標目前的完整內容。
pub fn backup(changes: &[Change], backup_id: &str) -> Result<()> {
    // 下載可能很久，開始複製前重新確認整份備份放得下
    ensure_all(changes.iter().map(|c| (c.target.app_dir(), total_size(&c.local))))?;
    for change in changes {
        let dir = backup_dir(&change.target, backup_id);
        for entry in &change.local {
            copy_verified(
                &change.target.resolve(&entry.path),
                &backup_file(&dir, &entry.path),
                entry,
            )?;
        }
    }
    Ok(())
}

pub fn journal(staged: &[Staged], backup_id: &str) -> Journal {
    let targets = staged.iter().map(|s| {
        let mut files = Vec::new();
        for entry in s.removals() {
            files.push(Touched {
                path: s.target.resolve(&entry.path),
                old: Some(entry.clone()),
                new: None,
                staged: None,
            });
        }
        for (entry, old, source) in &s.write {
            let path = s.target.resolve(&entry.path);
            let old = old.as_ref().filter(|o| o.path == entry.path).cloned();
            files.push(Touched {
                path,
                old,
                new: Some(entry.hash.clone()),
                staged: Some(source.clone()),
            });
        }
        JournalTarget {
            root: s.target.path.clone(),
            destination: Some(s.destination.clone()),
            before: s.before.clone(),
            backup: backup_dir(&s.target, backup_id),
            files,
            started: None,
        }
    });
    Journal {
        targets: targets.collect(),
        backup_id: backup_id.into(),
        paused: None,
    }
}

/// 與 `journal` 相同，但復原時使用 `backup` 實際存放的位置。`backup` 必須以相同的變動建立。
pub fn journal_into(staged: &[Staged], backup: &Backup) -> Journal {
    let mut journal = journal(staged, &backup.id);
    for (target, saved) in journal.targets.iter_mut().zip(&backup.targets) {
        target.backup = saved.dir.clone();
    }
    journal
}

impl Staged {
    // journal 和換檔採用相同順序，先刪除舊檔和只差大小寫的舊路徑。
    fn removals(&self) -> impl Iterator<Item = &FileEntry> {
        self.delete.iter().chain(
            self.write
                .iter()
                .filter_map(|(e, old, _)| old.as_ref().filter(|o| o.path != e.path)),
        )
    }
}

/// Windows 在讀取、核對到改名或移除期間禁止其他程序寫入，仍允許本次改名。
/// 這不能防止別的程序換掉整個路徑，也不能用來推定遊戲已停止。
fn read_guard(path: &Path) -> Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0x1 | 0x4); // FILE_SHARE_READ | FILE_SHARE_DELETE
    }
    options.open(path).map_err(Error::io(path))
}

fn verified(path: &Path, entry: &FileEntry, check_time: bool) -> Result<File> {
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return Err(Error::LocalChanged);
    }
    let mut file = read_guard(path)?;
    let meta = file.metadata().map_err(Error::io(path))?;
    if meta.len() != entry.size
        || (check_time && modified(&meta) != entry.modified_at)
        || copy_hash(&mut file, &mut io::sink()).map_err(Error::io(path))? != entry.hash
    {
        return Err(Error::LocalChanged);
    }
    Ok(file)
}

/// 舊呼叫端未追蹤進度時仍可使用，失敗時須以 journal 執行 recover。
pub fn swap(staged: &[Staged]) -> Result<()> {
    swap_inner(staged, |_, _| Ok(()))
}

/// 將下一個即將改動的項目記入 journal，記錄失敗時不改檔。
pub fn swap_recorded(
    staged: &[Staged],
    journal: &mut Journal,
    mut persist: impl FnMut(&Journal) -> Result<()>,
) -> Result<()> {
    if journal.targets.len() != staged.len() || journal.targets.iter().any(|t| t.started != Some(0)) {
        return Err(Error::Invalid("替換紀錄未初始化".into()));
    }
    swap_inner(staged, |index, started| {
        journal.targets[index].started = Some(started);
        persist(journal)
    })
}

fn swap_inner(staged: &[Staged], mut record: impl FnMut(usize, usize) -> Result<()>) -> Result<()> {
    for s in staged {
        s.destination.check()?;
    }
    for (index, s) in staged.iter().enumerate() {
        let mut started = 0;
        let mut change = |action: &mut dyn FnMut() -> Result<()>| -> Result<()> {
            record(index, started + 1)?;
            if let Err(e) = s.destination.check().and_then(|()| action()) {
                // 尚未改到這個檔案，不可將遊戲剛寫入的相同內容誤認為本次寫入。
                record(index, started)?;
                return Err(e);
            }
            started += 1;
            Ok(())
        };
        for entry in s.removals() {
            let path = s.target.resolve(&entry.path);
            change(&mut || {
                refuse_symlinks(&s.target.path, &path)?;
                let _guard = verified(&path, entry, true)?;
                fs::remove_file(&path).map_err(Error::io(&path))
            })?;
            remove_empty_parents(&s.target.path, &path);
        }
        for (entry, old, from) in &s.write {
            let path = s.target.resolve(&entry.path);
            refuse_symlinks(&s.target.app_dir(), from)?;
            check_staging_file(from)?;
            let _source = verified(from, entry, false)?;
            refuse_symlinks(&s.target.path, &path)?;
            let old = old.as_ref().filter(|o| o.path == entry.path);
            if old.is_none() && path.try_exists().map_err(Error::io(&path))? {
                return Err(Error::LocalChanged);
            }
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(Error::io(parent))?;
            }
            change(&mut || {
                refuse_symlinks(&s.target.path, &path)?;
                if let Some(old) = old {
                    let _guard = verified(&path, old, true)?;
                    fs::rename(from, &path).map_err(Error::io(&path))
                } else {
                    // 即使最後一次檢查後才出現新檔，也不能覆寫。
                    tempfile::TempPath::try_from_path(from)
                        .map_err(Error::io(from))?
                        .persist_noclobber(&path)
                        .map_err(|e| {
                            // 未搬走的暫存檔是復原判斷依據，不能讓 TempPath 在失敗時自動刪除。
                            let _ = e.path.keep();
                            Error::io(&path)(e.error)
                        })
                }
            })?;
        }
    }
    for s in staged {
        s.destination.check()?;
        if !same(&scan(&s.target, &mut HashCache::new())?, &s.after) {
            return Err(Error::LocalChanged);
        }
        // 僅移除空目錄，保留別的操作尚待續傳的檔案。
        let _ = fs::remove_dir(staging_dir(&s.target));
    }
    Ok(())
}

fn remove_empty_parents(root: &Path, path: &Path) {
    for dir in path
        .ancestors()
        .skip(1)
        .take_while(|d| *d != root && d.starts_with(root))
    {
        if fs::remove_dir(dir).is_err() {
            break;
        }
    }
}

/// 回復到替換前的內容，可重複執行。當機後又被遊戲改過的檔案保持不動，備份仍在；
/// 呼叫端必須比對 `before`，內容不同就不能自動上傳。
pub fn recover(journal: &Journal) -> Result<()> {
    // 任一目標已改指其他位置時，整批保留，避免先改掉其他目標才發現問題。
    for target in &journal.targets {
        if let Some(destination) = &target.destination {
            destination.check()?;
        }
    }
    for target in &journal.targets {
        let started = target.started.unwrap_or(target.files.len());
        let mut files = target
            .files
            .get(..started)
            .ok_or_else(|| Error::Invalid("替換紀錄進度不正確".into()))?;
        // 若剛記下進度就當機，暫存檔仍在，目的地即使恰好與新版相同也不是本次寫入。
        if let Some(source) = files.last().and_then(|file| file.staged.as_ref())
            && source.try_exists().map_err(Error::io(source))?
        {
            files = &files[..started - 1];
        }
        for file in files {
            if let Some(destination) = &target.destination {
                destination.check()?;
            }
            refuse_symlinks(&target.root, &file.path)?;
            let Some(new) = &file.new else { continue };
            if file.old.as_ref().is_some_and(|o| o.hash == *new) || !file.path.is_file() {
                continue;
            }
            let mut guard = read_guard(&file.path)?;
            if copy_hash(&mut guard, &mut io::sink()).map_err(Error::io(&file.path))? == *new {
                if let Some(old) = &file.old {
                    verified(&backup_file(&target.backup, &old.path), old, false)?;
                }
                fs::remove_file(&file.path).map_err(Error::io(&file.path))?;
                remove_empty_parents(&target.root, &file.path);
            }
        }
        for file in files {
            let Some(old) = &file.old else { continue };
            if !file.path.exists() {
                if let Some(destination) = &target.destination {
                    destination.check()?;
                }
                // 用目的磁碟的獨立隨機暫存檔，不在備份內建立任何工作檔。
                let root = if old.path == "." {
                    target
                        .root
                        .parent()
                        .ok_or_else(|| Error::Invalid("無法確認存檔上層目錄".into()))?
                } else {
                    &target.root
                };
                let work = root.join(crate::APP_DIR).join("recovery");
                refuse_symlinks(root, &work)?;
                fs::create_dir_all(&work).map_err(Error::io(&work))?;
                ensure(&work, old.size)?;
                let operation = tempfile::tempdir_in(&work).map_err(Error::io(&work))?;
                let mut temp = tempfile::NamedTempFile::new_in(operation.path()).map_err(Error::io(&work))?;
                copy_to(&backup_file(&target.backup, &old.path), temp.as_file_mut(), &work, old)?;
                refuse_symlinks(&target.root, &file.path)?;
                if let Some(parent) = file.path.parent() {
                    fs::create_dir_all(parent).map_err(Error::io(parent))?;
                }
                temp.persist_noclobber(&file.path)
                    .map_err(|e| Error::io(&file.path)(e.error))?;
                verified(&file.path, old, false)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk_space::{TEST_AVAILABLE, is_full};
    use crate::manifest::same;
    use crate::scanner::{HashCache, scan, test_target};

    struct Case {
        _dir: tempfile::TempDir,
        source: PathBuf,
        change: Change,
    }

    fn write(root: &Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    fn case(local: &[(&str, &str)], remote: &[(&str, &str)]) -> Case {
        let dir = tempfile::tempdir().unwrap();
        let (save, source) = (dir.path().join("save"), dir.path().join("remote"));
        fs::create_dir_all(&save).unwrap();
        fs::create_dir_all(&source).unwrap();
        write(&save, local);
        write(&source, remote);
        let files = |root: &Path| {
            scan(
                &test_target(Kind::Directory, root, &["keep.txt"]),
                &mut HashCache::new(),
            )
            .unwrap()
        };
        let change = Change {
            local: files(&save),
            remote: files(&source),
            target: test_target(Kind::Directory, &save, &["keep.txt"]),
        };
        Case {
            _dir: dir,
            source,
            change,
        }
    }

    fn staged(c: &Case) -> Vec<Staged> {
        stage(std::slice::from_ref(&c.change), &mut |_, e, to| {
            copy_verified(&c.source.join(&e.path), to, e)
        })
        .unwrap()
    }

    fn now(c: &Case) -> Vec<FileEntry> {
        scan(&c.change.target, &mut HashCache::new()).unwrap()
    }

    const LOCAL: &[(&str, &str)] = &[
        ("same", "0"),
        ("edit", "old"),
        ("gone/deep", "x"),
        ("keep.txt", "local"),
        ("swap/file", "1"),
        ("back", "2"),
    ];
    const REMOTE: &[(&str, &str)] = &[
        ("same", "0"),
        ("edit", "new"),
        ("new/one", "dup"),
        ("new/two", "dup"),
        ("swap", "now a file"),
        ("back/a/b", "now a dir"),
    ];

    #[test]
    fn applies_and_keeps_backup() {
        let c = case(LOCAL, REMOTE);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        swap(&s).unwrap();
        assert!(same(&now(&c), &c.change.remote));
        let root = &c.change.target.path;
        assert_eq!(fs::read_to_string(root.join("keep.txt")).unwrap(), "local");
        assert!(!root.join("gone").exists());
        let saved = backup_dir(&c.change.target, "b1");
        assert_eq!(fs::read_to_string(saved.join("edit")).unwrap(), "old");
        assert_eq!(fs::read_to_string(saved.join("gone/deep")).unwrap(), "x");
    }

    #[cfg(unix)]
    #[test]
    fn recovery_checks_all_destination_directories_before_removing_any_file() {
        use std::os::unix::fs::symlink;

        let first = case(&[("slot", "old")], &[("slot", "new")]);
        let mut second = case(&[("slot", "old")], &[("slot", "new")]);
        let alias = first._dir.path().join("alias");
        symlink(second._dir.path(), &alias).unwrap();
        second.change.target.path = alias.join("save");
        let mut changes = staged(&first);
        changes.extend(staged(&second));
        let backup = first._dir.path().join("independent");
        for (index, c) in [&first, &second].iter().enumerate() {
            write(&backup.join(index.to_string()), &[("slot", "old")]);
            assert_eq!(now(c), c.change.local);
        }
        let mut log = journal(&changes, "b1");
        for (index, target) in log.targets.iter_mut().enumerate() {
            target.backup = backup.join(index.to_string());
        }
        let log = serde_json::to_string(&log).unwrap();
        swap(&changes).unwrap();
        let other = case(&[("slot", "new")], &[]);
        fs::remove_file(&alias).unwrap();
        symlink(other._dir.path(), &alias).unwrap();
        assert!(recover(&serde_json::from_str(&log).unwrap()).is_err());
        assert!(same(&now(&first), &first.change.remote));
        assert!(same(&now(&other), &other.change.local));
        fs::remove_file(&alias).unwrap();
        symlink(second._dir.path(), &alias).unwrap();
        recover(&serde_json::from_str(&log).unwrap()).unwrap();
        assert!(same(&now(&first), &first.change.local));
        assert!(same(&now(&second), &second.change.local));
    }

    #[test]
    fn failed_swap_recovers_everything() {
        // 被排除的檔案留在 swap/ 裡，讓目錄無法換成檔案，在最後一步失敗
        let mut c = case(LOCAL, REMOTE);
        write(&c.change.target.path, &[("swap/keep.txt", "excluded")]);
        c.change.target = test_target(Kind::Directory, &c.change.target.path, &["**/keep.txt"]);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        let j = serde_json::to_string(&journal(&s, "b1")).unwrap();
        assert!(swap(&s).is_err());
        assert!(!same(&now(&c), &c.change.local), "應在途中失敗");
        for _ in 0..2 {
            recover(&serde_json::from_str(&j).unwrap()).unwrap();
            assert!(same(&now(&c), &c.change.local));
        }
    }

    #[test]
    fn recovers_legacy_journal_without_progress_after_crash_at_the_end() {
        let c = case(LOCAL, REMOTE);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        swap(&s).unwrap();
        let mut old = serde_json::to_value(journal(&s, "b1")).unwrap();
        old["targets"][0].as_object_mut().unwrap().remove("started");
        for file in old["targets"][0]["files"].as_array_mut().unwrap() {
            file.as_object_mut().unwrap().remove("staged");
        }
        recover(&serde_json::from_value(old).unwrap()).unwrap();
        assert!(same(&now(&c), &c.change.local));
    }

    #[test]
    fn recover_leaves_files_changed_after_crash() {
        let c = case(LOCAL, REMOTE);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        let j = journal(&s, "b1");
        swap(&s).unwrap();
        write(&c.change.target.path, &[("edit", "played again")]);
        recover(&j).unwrap();
        assert_eq!(
            fs::read_to_string(c.change.target.path.join("edit")).unwrap(),
            "played again"
        );
        assert_eq!(fs::read_to_string(c.change.target.path.join("gone/deep")).unwrap(), "x");
    }

    #[test]
    fn refuses_when_file_changed_after_scan() {
        let c = case(LOCAL, REMOTE);
        let s = staged(&c);
        write(&c.change.target.path, &[("edit", "newer save")]);
        assert!(matches!(
            backup(std::slice::from_ref(&c.change), "b1"),
            Err(Error::LocalChanged)
        ));
        assert!(matches!(swap(&s), Err(Error::LocalChanged)));
        assert_eq!(
            fs::read_to_string(c.change.target.path.join("edit")).unwrap(),
            "newer save"
        );
    }

    #[test]
    fn refuses_replacing_same_size_and_time_game_write_after_backup() {
        assert_last_write_preserved(&[("save", "2222")]);
    }

    #[test]
    fn refuses_deleting_same_size_and_time_game_write_after_backup() {
        assert_last_write_preserved(&[]);
    }

    fn assert_last_write_preserved(remote: &[(&str, &str)]) {
        let c = case(&[("save", "1111")], remote);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        let path = c.change.target.path.join("save");
        fs::write(&path, "3333").unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        set_modified(&file, c.change.local[0].modified_at).unwrap();
        drop(file);
        assert!(matches!(swap(&s), Err(Error::LocalChanged)));
        recover(&journal(&s, "b1")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"3333");
        assert_eq!(
            fs::read(backup_dir(&c.change.target, "b1").join("save")).unwrap(),
            b"1111"
        );
    }

    #[test]
    fn does_not_remove_new_empty_directory_or_unrelated_staging_files() {
        let c = case(&[], &[("slot", "1")]);
        let s = staged(&c);
        let slot = c.change.target.path.join("slot");
        fs::create_dir(&slot).unwrap();
        let other = staging_dir(&c.change.target).join("unrelated");
        fs::write(&other, "other").unwrap();
        assert!(swap(&s).is_err());
        assert!(slot.is_dir());
        fs::remove_dir(slot).unwrap();
        swap(&s).unwrap();
        assert_eq!(fs::read(other).unwrap(), b"other");
    }

    #[test]
    fn rollback_never_deletes_a_file_created_by_the_game_before_its_turn() {
        let c = case(&[], &[("a", "1111"), ("b", "2222")]);
        let s = staged(&c);
        let mut j = journal(&s, "b1");
        j.track_progress();
        let path = c.change.target.path.join("b");
        let mut saved = String::new();
        let result = swap_recorded(&s, &mut j, |next| {
            saved = serde_json::to_string(next).unwrap();
            if next.targets[0].started == Some(2) {
                assert_eq!(fs::read(c.change.target.path.join("a")).unwrap(), b"1111");
                fs::write(&path, "2222").unwrap();
            }
            Ok(())
        });
        assert!(result.is_err());
        for _ in 0..2 {
            recover(&serde_json::from_str(&saved).unwrap()).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"2222");
            assert!(!c.change.target.path.join("a").exists());
        }
    }

    #[test]
    fn swap_rechecks_the_whole_target_before_success() {
        let c = case(&[("a", "1"), ("b", "2")], &[("a", "3"), ("b", "2")]);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        write(&c.change.target.path, &[("b", "4")]);
        assert!(matches!(swap(&s), Err(Error::LocalChanged)));
        recover(&journal(&s, "b1")).unwrap();
        assert_eq!(fs::read(c.change.target.path.join("a")).unwrap(), b"1");
        assert_eq!(fs::read(c.change.target.path.join("b")).unwrap(), b"4");
    }

    #[test]
    fn crash_after_checkpoint_before_rename_preserves_independent_game_write() {
        let c = case(&[("slot", "1111")], &[("slot", "2222")]);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        let mut j = journal(&s, "b1");
        j.track_progress();
        let mut checkpoint = String::new();
        assert!(
            swap_recorded(&s, &mut j, |next| {
                checkpoint = serde_json::to_string(next).unwrap();
                Err(Error::Invalid("模擬寫完紀錄就中斷".into()))
            })
            .is_err()
        );
        write(&c.change.target.path, &[("slot", "2222")]);
        recover(&serde_json::from_str(&checkpoint).unwrap()).unwrap();
        assert_eq!(fs::read(c.change.target.path.join("slot")).unwrap(), b"2222");
    }

    #[test]
    fn failed_checkpoint_does_not_change_files_or_recover_unstarted_writes() {
        let c = case(&[("a", "1")], &[("a", "2"), ("b", "3")]);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        let mut j = journal(&s, "b1");
        j.track_progress();
        let initial = serde_json::to_string(&j).unwrap();
        assert!(swap_recorded(&s, &mut j, |_| Err(Error::Invalid("寫入紀錄失敗".into()))).is_err());
        assert!(same(&now(&c), &c.change.local));
        write(&c.change.target.path, &[("a", "2"), ("b", "3")]);
        recover(&serde_json::from_str(&initial).unwrap()).unwrap();
        assert!(same(&now(&c), &c.change.remote));
    }

    #[test]
    fn recovery_never_removes_the_only_remaining_copy_when_backup_is_corrupt() {
        let c = case(&[("a", "1")], &[("a", "2")]);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        let j = journal(&s, "b1");
        swap(&s).unwrap();
        write(&backup_dir(&c.change.target, "b1"), &[("a", "3")]);
        assert!(recover(&j).is_err());
        assert!(same(&now(&c), &c.change.remote));
    }

    #[test]
    fn corrupt_staged_copy_does_not_replace_local_save() {
        let c = case(&[("save", "1111")], &[("save", "2222")]);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        fs::write(&s[0].write[0].2, "4444").unwrap();
        assert!(swap(&s).is_err());
        assert!(same(&now(&c), &c.change.local));
    }

    #[test]
    fn staging_never_truncates_an_unowned_hardlink_to_a_save() {
        let c = case(&[("slot", "1111")], &[("slot", "2222")]);
        let dir = staging_dir(&c.change.target);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(&c.change.remote[0].hash);
        fs::hard_link(c.change.target.path.join("slot"), &path).unwrap();
        let _ = stage(std::slice::from_ref(&c.change), &mut |_, e, to| {
            copy_verified(&c.source.join(&e.path), to, e)
        });
        assert!(same(&now(&c), &c.change.local));
        assert_eq!(fs::read(path).unwrap(), b"1111");
    }

    #[test]
    fn recovery_preserves_game_file_named_dot_recover_in_backup() {
        let c = case(
            &[(".recover", "mine"), ("slot", "1")],
            &[(".recover", "mine"), ("slot", "2")],
        );
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        let j = journal(&s, "b1");
        swap(&s).unwrap();
        for _ in 0..2 {
            recover(&j).unwrap();
            assert!(same(&now(&c), &c.change.local));
            assert_eq!(
                fs::read(backup_dir(&c.change.target, "b1").join(".recover")).unwrap(),
                b"mine"
            );
        }
    }

    #[test]
    fn stage_reserves_staging_and_backup_of_all_targets_before_fetching() {
        // 每個目標需要暫存 4、備份 3，兩個目標在同一磁碟共 14
        let [a, b] = [(); 2].map(|()| case(&[("x", "old")], &[("x", "new!")]));
        let source = a.source.clone();
        let changes = [a.change, b.change];
        let mut fetched = 0;
        let mut run = || {
            stage(&changes, &mut |_, e, to| {
                fetched += 1;
                copy_verified(&source.join(&e.path), to, e)
            })
            .map(|_| ())
        };
        TEST_AVAILABLE.set(Some(13));
        assert!(is_full(run()));
        assert!(!changes[0].target.app_dir().exists(), "預檢不足時不應建立暫存");
        TEST_AVAILABLE.set(Some(14));
        run().unwrap();
        // 重試時已在暫存區的內容不再計入，只剩備份的 6
        TEST_AVAILABLE.set(Some(6));
        run().unwrap();
        assert_eq!(fetched, 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stage_counts_backup_on_its_own_disk() {
        // 暫存 4、備份 3；procfs 是另一個磁碟
        let c = case(&[("x", "old")], &[("x", "new!")]);
        let changes = std::slice::from_ref(&c.change);
        let mut fetch = |_: &Target, e: &FileEntry, to: &Path| copy_verified(&c.source.join(&e.path), to, e);
        TEST_AVAILABLE.set(Some(4));
        assert!(is_full(stage(changes, &mut fetch).map(|_| ())));
        stage_into(changes, Some(Path::new("/proc")), &mut fetch).unwrap();
    }

    #[test]
    fn stage_counts_duplicate_copies_but_not_unchanged_targets() {
        let c = case(&[], &[("a", "dup"), ("b", "dup")]);
        let changes = std::slice::from_ref(&c.change);
        let mut fetch = |_: &Target, e: &FileEntry, to: &Path| copy_verified(&c.source.join(&e.path), to, e);
        TEST_AVAILABLE.set(Some(5));
        assert!(is_full(stage(changes, &mut fetch).map(|_| ())));
        TEST_AVAILABLE.set(Some(6));
        stage(changes, &mut fetch).unwrap();
        TEST_AVAILABLE.set(Some(0));
        stage(changes, &mut fetch).unwrap();
        let same = case(&[("a", "1")], &[("a", "1")]);
        stage(std::slice::from_ref(&same.change), &mut |_, _, _| panic!("不應下載")).unwrap();
    }

    #[test]
    fn backup_checks_the_whole_backup_before_copying() {
        let c = case(&[("a", "123"), ("b", "456")], &[]);
        let changes = std::slice::from_ref(&c.change);
        TEST_AVAILABLE.set(Some(5));
        assert!(is_full(backup(changes, "b1")));
        assert!(!c.change.target.app_dir().exists());
        TEST_AVAILABLE.set(Some(6));
        backup(changes, "b1").unwrap();
    }

    #[test]
    fn copy_keeps_destination_when_full_and_never_exceeds_the_checked_size() {
        let c = case(&[], &[("a", "12345")]);
        let (from, to) = (c.source.join("a"), c.source.join("copy"));
        let entry = &c.change.remote[0];
        fs::write(&to, "xy").unwrap();
        TEST_AVAILABLE.set(Some(2));
        assert!(is_full(copy_verified(&from, &to, entry)));
        assert_eq!(fs::read(&to).unwrap(), b"xy");
        // 目的地原有的內容會被取代，只需要再多 3
        TEST_AVAILABLE.set(Some(3));
        copy_verified(&from, &to, entry).unwrap();
        // 遊戲在掃描後持續追加時，不可跟著寫滿磁碟
        fs::write(&from, vec![b'1'; 1 << 20]).unwrap();
        assert!(matches!(copy_verified(&from, &to, entry), Err(Error::LocalChanged)));
        assert_eq!(fs::metadata(&to).unwrap().len(), 6);
    }

    #[test]
    fn recover_reports_full_disk_and_can_be_retried() {
        let c = case(&[("a", "old")], &[("a", "new")]);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        let j = journal(&s, "b1");
        swap(&s).unwrap();
        TEST_AVAILABLE.set(Some(2));
        assert!(is_full(recover(&j)));
        TEST_AVAILABLE.set(Some(3));
        recover(&j).unwrap();
        assert!(same(&now(&c), &c.change.local));
    }

    #[test]
    fn corrupt_download_changes_nothing() {
        let c = case(LOCAL, REMOTE);
        let result = stage(std::slice::from_ref(&c.change), &mut |_, _, to| {
            fs::write(to, "bad").map_err(Error::io(to))
        });
        assert!(result.is_err());
        assert!(same(&now(&c), &c.change.local));
    }

    #[cfg(windows)]
    #[test]
    fn file_locked_by_game_rolls_back() {
        use std::os::windows::fs::OpenOptionsExt;
        let c = case(LOCAL, REMOTE);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        // 只允許共用讀取：遊戲開著存檔時無法取代
        let path = c.change.target.path.join("edit");
        let game = File::options().read(true).share_mode(1).open(path).unwrap();
        assert!(swap(&s).is_err());
        assert!(!same(&now(&c), &c.change.local), "應在途中失敗");
        recover(&journal(&s, "b1")).unwrap();
        assert!(same(&now(&c), &c.change.local));
        drop(game);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_write_through_symlink() {
        let c = case(&[], &[("link/file", "1")]);
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), c.change.target.path.join("link")).unwrap();
        assert!(stage(std::slice::from_ref(&c.change), &mut |_, _, _| panic!("不應下載")).is_err());
    }
}
