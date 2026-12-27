//! 套用檔案清單到本機。順序固定為：暫存 -> 備份 -> 記錄 journal -> 替換；
//! 替換途中失敗或當機時，以 journal 與備份回復原狀。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::hashing::{copy_hash, hash_file, modified, set_modified};
use crate::manifest::{FileEntry, diff, fold};
use crate::scanner::{Kind, Target};
use crate::{Error, Result};

/// 把一個目標從 `local` 變成 `remote`；兩者都已套用過濾規則。
pub struct Change {
    pub target: Target,
    pub local: Vec<FileEntry>,
    pub remote: Vec<FileEntry>,
}

pub struct Staged {
    target: Target,
    before: Vec<FileEntry>,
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
    /// 替換前的完整內容，用來確認回復後沒有混入其他變更。
    #[serde(default)]
    pub before: Vec<FileEntry>,
    backup: PathBuf,
    files: Vec<Touched>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Touched {
    path: PathBuf,
    /// 備份內的相對路徑與原內容；原本不存在時為 None。
    old: Option<FileEntry>,
    new: Option<String>,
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
fn refuse_symlinks(target: &Target, rel: &str) -> Result<()> {
    let mut path = target.path.clone();
    let parts: Vec<_> = if target.kind == Kind::File {
        vec![]
    } else {
        rel.split('/').collect()
    };
    for part in parts {
        path.push(part);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
            return Err(Error::Invalid(format!("{} 是連結，無法安全寫入", path.display())));
        }
    }
    Ok(())
}

/// 把所有要寫入的檔案準備到同一磁碟的暫存區，不改動存檔。
/// `fetch` 可保留未完成的檔案供下次續傳；完成後一律重新驗證 hash。
pub fn stage(
    changes: &[Change],
    fetch: &mut dyn FnMut(&Target, &FileEntry, &Path) -> Result<()>,
) -> Result<Vec<Staged>> {
    let mut out = Vec::new();
    for change in changes {
        change.target.check(&change.remote)?;
        let d = diff(&change.local, &change.remote);
        let mut old: HashMap<_, _> = change.local.iter().map(|e| (fold(&e.path), e.clone())).collect();
        let dir = staging_dir(&change.target);
        let mut staged: HashMap<String, PathBuf> = HashMap::new();
        let mut write = Vec::new();
        for entry in d.added.into_iter().chain(d.changed) {
            refuse_symlinks(&change.target, &entry.path)?;
            fs::create_dir_all(&dir).map_err(Error::io(&dir))?;
            let path = match staged.get(&entry.hash) {
                None => {
                    let path = dir.join(&entry.hash);
                    fetch(&change.target, &entry, &path)?;
                    if hash_file(&path)? != entry.hash {
                        fs::remove_file(&path).map_err(Error::io(&path))?;
                        return Err(Error::Invalid(format!("「{}」的內容與 hash 不符，已中止", entry.path)));
                    }
                    staged.insert(entry.hash.clone(), path.clone());
                    path
                }
                Some(first) => {
                    let path = dir.join(format!("{}-{}", entry.hash, write.len()));
                    copy_verified(first, &path, &entry)?;
                    path
                }
            };
            let file = File::options().write(true).open(&path).map_err(Error::io(&path))?;
            set_modified(&file, entry.modified_at)
                .and_then(|()| file.sync_all())
                .map_err(Error::io(&path))?;
            write.push((entry.clone(), old.remove(&fold(&entry.path)), path));
        }
        out.push(Staged {
            target: change.target.clone(),
            before: change.local.clone(),
            delete: d.removed,
            write,
        });
    }
    Ok(out)
}

/// 複製並確認內容就是 `entry`，同時保留修改時間。
pub fn copy_verified(from: &Path, to: &Path, entry: &FileEntry) -> Result<()> {
    let mut reader = File::open(from).map_err(Error::io(from))?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(Error::io(parent))?;
    }
    let mut writer = File::create(to).map_err(Error::io(to))?;
    let hash = copy_hash(&mut reader, &mut writer).map_err(Error::io(to))?;
    set_modified(&writer, entry.modified_at)
        .and_then(|()| writer.sync_all())
        .map_err(Error::io(to))?;
    if hash == entry.hash {
        Ok(())
    } else {
        Err(Error::LocalChanged)
    }
}

/// 備份所有目標目前的完整內容。
pub fn backup(changes: &[Change], backup_id: &str) -> Result<()> {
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
        for entry in &s.delete {
            files.push(Touched {
                path: s.target.resolve(&entry.path),
                old: Some(entry.clone()),
                new: None,
            });
        }
        for (entry, old, _) in &s.write {
            let path = s.target.resolve(&entry.path);
            let old = match old {
                // 只差大小寫：舊檔名另外記錄
                Some(o) if o.path != entry.path => {
                    files.push(Touched {
                        path: s.target.resolve(&o.path),
                        old: Some(o.clone()),
                        new: None,
                    });
                    None
                }
                old => old.clone(),
            };
            files.push(Touched {
                path,
                old,
                new: Some(entry.hash.clone()),
            });
        }
        JournalTarget {
            root: s.target.path.clone(),
            before: s.before.clone(),
            backup: backup_dir(&s.target, backup_id),
            files,
        }
    });
    Journal {
        targets: targets.collect(),
        backup_id: backup_id.into(),
        paused: None,
    }
}

/// 確認檔案自掃描後沒有變動，縮小與遊戲同時寫入的空窗。
fn unchanged(path: &Path, old: Option<&FileEntry>) -> Result<()> {
    let ok = match (fs::symlink_metadata(path), old) {
        (Ok(meta), Some(old)) => meta.len() == old.size && modified(&meta) == old.modified_at,
        (Ok(meta), None) => meta.is_dir(),
        (Err(e), None) => e.kind() == io::ErrorKind::NotFound,
        (Err(_), Some(_)) => false,
    };
    if ok { Ok(()) } else { Err(Error::LocalChanged) }
}

/// 替換存檔。失敗時呼叫端必須以 journal 執行 `recover`。
pub fn swap(staged: &[Staged]) -> Result<()> {
    for s in staged {
        let renamed = s
            .write
            .iter()
            .filter_map(|(e, old, _)| old.as_ref().filter(|o| o.path != e.path));
        for entry in s.delete.iter().chain(renamed) {
            let path = s.target.resolve(&entry.path);
            unchanged(&path, Some(entry))?;
            fs::remove_file(&path).map_err(Error::io(&path))?;
            remove_empty_parents(&s.target.path, &path);
        }
        for (entry, old, from) in &s.write {
            let path = s.target.resolve(&entry.path);
            unchanged(&path, old.as_ref().filter(|o| o.path == entry.path))?;
            if path.is_dir() {
                fs::remove_dir(&path).map_err(Error::io(&path))?;
            }
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(Error::io(parent))?;
            }
            fs::rename(from, &path).map_err(Error::io(&path))?;
        }
    }
    for s in staged {
        // 清不掉只是佔空間，不影響結果
        let _ = fs::remove_dir_all(staging_dir(&s.target));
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
    for target in &journal.targets {
        for file in &target.files {
            let Some(new) = &file.new else { continue };
            if file.old.as_ref().is_some_and(|o| o.hash == *new) || !file.path.is_file() {
                continue;
            }
            if hash_file(&file.path)? == *new {
                fs::remove_file(&file.path).map_err(Error::io(&file.path))?;
                remove_empty_parents(&target.root, &file.path);
            }
        }
        for file in &target.files {
            let Some(old) = &file.old else { continue };
            if !file.path.exists() {
                // 先寫到旁邊再改名，避免回復途中當機留下半個檔案
                let temp = target.backup.join(".recover");
                copy_verified(&backup_file(&target.backup, &old.path), &temp, old)?;
                if let Some(parent) = file.path.parent() {
                    fs::create_dir_all(parent).map_err(Error::io(parent))?;
                }
                fs::rename(&temp, &file.path).map_err(Error::io(&file.path))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn recovers_after_crash_at_the_end() {
        let c = case(LOCAL, REMOTE);
        let s = staged(&c);
        backup(std::slice::from_ref(&c.change), "b1").unwrap();
        swap(&s).unwrap();
        recover(&journal(&s, "b1")).unwrap();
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
