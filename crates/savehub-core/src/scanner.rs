use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::hashing::{hash_file, modified};
use crate::manifest::{FileEntry, check_paths, fold};
use crate::{APP_DIR, Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    File,
    Directory,
}

/// 本裝置已綁定的同步目標。
#[derive(Clone)]
pub struct Target {
    pub id: String,
    pub key: String,
    pub kind: Kind,
    pub path: PathBuf,
    pub rules: Rules,
}

impl Target {
    /// 清單路徑對應的實際位置；檔案目標固定為 `.`。
    pub fn resolve(&self, rel: &str) -> PathBuf {
        match self.kind {
            Kind::File => self.path.clone(),
            Kind::Directory => rel.split('/').fold(self.path.clone(), |p, s| p.join(s)),
        }
    }

    /// 存放備份與暫存檔的位置，與目標在同一磁碟才能原子改名。
    pub fn app_dir(&self) -> PathBuf {
        match self.kind {
            Kind::File => self.path.parent().unwrap_or(Path::new("")).join(APP_DIR),
            Kind::Directory => self.path.join(APP_DIR),
        }
    }

    /// 單檔在替換或清空時可能不存在，持續比對其父目錄。
    pub(crate) fn real_directory(&self) -> Result<PathBuf> {
        let dir = match self.kind {
            Kind::Directory => &self.path,
            Kind::File => self.path.parent().ok_or_else(|| Error::Invalid("找不到存檔上層目錄".into()))?,
        };
        fs::canonicalize(dir).map_err(Error::io(dir))
    }

    pub fn covers(&self, entry: &FileEntry) -> bool {
        self.kind == Kind::File || self.rules.allows(&entry.path)
    }

    /// 只留下目前規則涵蓋的檔案；被排除的檔案不比較、不寫入也不刪除。
    pub fn covered(&self, entries: &[FileEntry]) -> Vec<FileEntry> {
        entries.iter().filter(|e| self.covers(e)).cloned().collect()
    }

    pub fn check(&self, entries: &[FileEntry]) -> Result<()> {
        match self.kind {
            Kind::Directory => check_paths(entries),
            Kind::File if entries.len() <= 1 && entries.iter().all(|e| e.path == ".") => Ok(()),
            Kind::File => Err(Error::Invalid(format!("目標「{}」的檔案清單不正確", self.key))),
        }
    }
}

/// 相對路徑的 glob 規則，不分大小寫，`*` 不跨越 `/`。排除規則符合目錄時整個目錄都排除。
#[derive(Clone)]
pub struct Rules {
    include: GlobSet,
    exclude: GlobSet,
}

impl Rules {
    pub fn new(include: &[String], exclude: &[String]) -> Result<Rules> {
        let build = |patterns: &[String]| {
            let mut set = GlobSetBuilder::new();
            for pattern in patterns {
                set.add(
                    GlobBuilder::new(pattern)
                        .literal_separator(true)
                        .case_insensitive(true)
                        .backslash_escape(false)
                        .build()?,
                );
            }
            set.build()
        };
        let bad = |e: globset::Error| Error::Invalid(format!("過濾規則錯誤：{e}"));
        Ok(Rules {
            include: build(include).map_err(bad)?,
            exclude: build(exclude).map_err(bad)?,
        })
    }

    fn excludes(&self, rel: &str) -> bool {
        self.exclude.is_match(rel) || fold(rel.rsplit('/').next().unwrap_or(rel)) == APP_DIR
    }

    pub fn allows(&self, rel: &str) -> bool {
        (self.include.is_empty() || self.include.is_match(rel))
            && !rel
                .match_indices('/')
                .map(|(i, _)| &rel[..i])
                .chain([rel])
                .any(|part| self.excludes(part))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cached {
    pub size: u64,
    pub modified_ns: i64,
    pub hash: String,
}

pub type HashCache = HashMap<String, Cached>;

/// 掃描整個目標並更新 `cache`。任何錯誤都讓整次掃描失敗，不回傳部分結果，
/// 否則讀不到的檔案會被當成已刪除。
pub fn scan(target: &Target, cache: &mut HashCache) -> Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    let old = std::mem::take(cache);
    match target.kind {
        Kind::Directory => walk(target, &target.path, "", &old, cache, &mut entries)?,
        Kind::File => match fs::metadata(&target.path) {
            Ok(meta) if meta.is_file() => {
                entries.push(read_entry(&target.path, ".", &old, cache)?);
            }
            Ok(_) => return Err(Error::Invalid(format!("{} 不是檔案", target.path.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // 上層目錄也不存在時可能是磁碟沒掛載，不能當成檔案已刪除
                let parent = target.path.parent().unwrap_or(Path::new("/"));
                fs::read_dir(parent).map_err(Error::io(parent))?;
            }
            Err(e) => return Err(Error::io(&target.path)(e)),
        },
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    target.check(&entries)?;
    Ok(entries)
}

fn walk(
    target: &Target,
    dir: &Path,
    prefix: &str,
    old: &HashCache,
    cache: &mut HashCache,
    out: &mut Vec<FileEntry>,
) -> Result<()> {
    for item in fs::read_dir(dir).map_err(Error::io(dir))? {
        let item = item.map_err(Error::io(dir))?;
        let path = item.path();
        let kind = item.file_type().map_err(Error::io(&path))?;
        // 不跟隨 symlink 與 Windows junction，避免同步到目標以外的檔案
        if kind.is_symlink() {
            continue;
        }
        let name = item.file_name();
        let Some(name) = name.to_str() else {
            return Err(Error::Invalid(format!("檔名不是有效的 Unicode：{}", path.display())));
        };
        let rel = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        if kind.is_dir() {
            if !target.rules.excludes(&rel) {
                walk(target, &path, &rel, old, cache, out)?;
            }
        } else if target.rules.allows(&rel) {
            out.push(read_entry(&path, &rel, old, cache)?);
        }
    }
    Ok(())
}

fn read_entry(path: &Path, rel: &str, old: &HashCache, cache: &mut HashCache) -> Result<FileEntry> {
    let stat = || fs::metadata(path).map_err(Error::io(path));
    let before = stat()?;
    let modified_at = modified(&before);
    let modified_ns = modified_at.as_nanosecond() as i64;
    let hash = match old.get(rel) {
        Some(c) if c.size == before.len() && c.modified_ns == modified_ns => c.hash.clone(),
        _ => {
            let hash = hash_file(path)?;
            let after = stat()?;
            if after.len() != before.len() || modified(&after) != modified_at {
                return Err(Error::LocalChanged);
            }
            hash
        }
    };
    // 剛寫入的檔案可能在同一個時間刻度內再次改變，先不快取
    let settled = before.modified().is_ok_and(|t| {
        SystemTime::now()
            .duration_since(t)
            .is_ok_and(|d| d > Duration::from_secs(3))
    });
    if settled {
        cache.insert(
            rel.into(),
            Cached {
                size: before.len(),
                modified_ns,
                hash: hash.clone(),
            },
        );
    }
    Ok(FileEntry {
        path: rel.into(),
        hash,
        size: before.len(),
        modified_at,
    })
}

#[cfg(test)]
pub(crate) fn test_target(kind: Kind, path: &Path, exclude: &[&str]) -> Target {
    let exclude: Vec<_> = exclude.iter().map(|s| s.to_string()).collect();
    Target {
        id: "id".into(),
        key: "save".into(),
        kind,
        path: path.into(),
        rules: Rules::new(&["**/*".into()], &exclude).unwrap(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(target: &Target) -> Vec<String> {
        let entries = scan(target, &mut HashCache::new()).unwrap();
        entries.into_iter().map(|e| e.path).collect()
    }

    #[test]
    fn scans_directory_recursively_with_rules() {
        let dir = tempfile::tempdir().unwrap();
        for path in [
            "a.sav",
            "sub/deep/b.sav",
            ".savehub/x",
            "sub/.savehub/y",
            "Cache/c",
            "log/x.TMP",
        ] {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "1").unwrap();
        }
        let target = test_target(Kind::Directory, dir.path(), &["cache", "**/*.tmp"]);
        assert_eq!(paths(&target), ["a.sav", "sub/deep/b.sav"]);
        assert!(!target.rules.allows("cache/deep/x"));
    }

    #[test]
    fn missing_root_is_an_error_but_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let scan = |kind, path: &str| scan(&test_target(kind, &dir.path().join(path), &[]), &mut HashCache::new());
        assert!(scan(Kind::Directory, "none").is_err());
        assert!(scan(Kind::File, "none/save.dat").is_err());
        assert_eq!(scan(Kind::File, "save.dat").unwrap(), []);
        fs::write(dir.path().join("save.dat"), "1").unwrap();
        assert_eq!(scan(Kind::File, "save.dat").unwrap()[0].path, ".");
        assert!(scan(Kind::Directory, "save.dat").is_err());
    }

    #[test]
    fn cache_is_used_only_when_size_and_time_match() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        let target = test_target(Kind::Directory, dir.path(), &[]);
        let write = |text: &str, age| {
            fs::write(&path, text).unwrap();
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        };
        let mut cache = HashCache::new();
        write("1", 0);
        scan(&target, &mut cache).unwrap();
        assert!(cache.is_empty(), "剛寫入的檔案不可快取");
        write("1", 100);
        scan(&target, &mut cache).unwrap();
        cache.get_mut("a").unwrap().hash = "cached".into();
        let _ = scan(&target, &mut cache);
        assert_eq!(cache["a"].hash, "cached");
        write("2", 50);
        let entries = scan(&target, &mut cache).unwrap();
        assert_eq!(entries[0].hash, crate::hashing::hash_bytes(b"2"));
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), "1").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        assert!(paths(&test_target(Kind::Directory, dir.path(), &[])).is_empty());
    }
}
