use std::collections::{BTreeMap, HashMap};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::hashing::hash_bytes;
use crate::{APP_DIR, Error, Result};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub path: String,
    pub hash: String,
    pub size: u64,
    pub modified_at: Timestamp,
}

/// 以 `targetKey` 分組的檔案清單。
pub type Files = BTreeMap<String, Vec<FileEntry>>;

/// 與 server 的 Go `strings.ToLower` 一致：逐字元轉換，不做 Unicode 正規化。
pub fn fold(path: &str) -> String {
    path.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

fn by_path(entries: &[FileEntry]) -> HashMap<String, &FileEntry> {
    entries.iter().map(|e| (fold(&e.path), e)).collect()
}

/// 從 `from` 變成 `to` 需要的動作。只差大小寫的路徑視為同一個檔案，
/// 否則不分大小寫的檔案系統會與其他裝置互相覆寫而不斷產生新版本。
#[derive(Debug, Default, Serialize)]
pub struct Diff {
    pub added: Vec<FileEntry>,
    pub changed: Vec<FileEntry>,
    pub removed: Vec<FileEntry>,
}

pub fn diff(from: &[FileEntry], to: &[FileEntry]) -> Diff {
    let (old, new) = (by_path(from), by_path(to));
    let mut out = Diff::default();
    for entry in to {
        match old.get(&fold(&entry.path)) {
            None => out.added.push(entry.clone()),
            Some(o) if o.hash != entry.hash || o.size != entry.size => out.changed.push(entry.clone()),
            Some(_) => {}
        }
    }
    for entry in from {
        if !new.contains_key(&fold(&entry.path)) {
            out.removed.push(entry.clone());
        }
    }
    out
}

/// 內容是否相同；修改時間不列入比較。
pub fn same(a: &[FileEntry], b: &[FileEntry]) -> bool {
    let d = diff(a, b);
    d.added.is_empty() && d.changed.is_empty() && d.removed.is_empty()
}

/// 代表一份本機內容，用來確認執行時的檔案仍是使用者在畫面上看到的那份。
pub fn token(files: &Files) -> String {
    let mut text = String::new();
    for (key, entries) in files {
        let mut lines: Vec<_> = entries
            .iter()
            .map(|e| format!("{key}\0{}\0{}\0{}\n", e.path, e.size, e.hash))
            .collect();
        lines.sort();
        text.extend(lines);
    }
    hash_bytes(text.as_bytes())
}

/// 讓只差大小寫的目錄都採用先出現的寫法；server 會拒絕混用，因為它們在 Windows 上會合併。
pub fn align_dirs(entries: &mut [FileEntry]) {
    let mut seen: HashMap<String, String> = HashMap::new();
    for entry in entries {
        let Some((parent, name)) = entry.path.rsplit_once('/') else {
            continue;
        };
        let mut dir = String::new();
        for part in parent.split('/') {
            let next = if dir.is_empty() { part.into() } else { format!("{dir}/{part}") };
            dir = seen.entry(fold(&next)).or_insert(next).clone();
        }
        entry.path = format!("{dir}/{name}");
    }
}

/// 檢查目錄目標的清單能否安全寫入各平台。規則與 server 的 paths.go 相同，
/// 另外拒絕只差大小寫的目錄，因為它們在 Windows 上會合併。
pub fn check_paths(entries: &[FileEntry]) -> Result<()> {
    let mut seen: HashMap<String, (&str, bool)> = HashMap::new();
    for entry in entries {
        let path = entry.path.as_str();
        let bad = |why: &str| Err(Error::Invalid(format!("無法跨平台同步的檔名「{path}」：{why}")));
        if path.chars().count() > 1024 {
            return bad("路徑過長");
        }
        if entry.hash.len() != 64 || !entry.hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return bad("hash 格式錯誤");
        }
        if fold(path.split('/').next().unwrap_or_default()) == APP_DIR {
            return bad("與 SaveHub 的資料夾衝突");
        }
        if !path.split('/').all(portable_segment) {
            return bad("含有 Windows 不支援的字元或名稱");
        }
        let ends = path.match_indices('/').map(|(i, _)| (&path[..i], true));
        for (part, is_dir) in ends.chain([(path, false)]) {
            match seen.insert(fold(part), (part, is_dir)) {
                Some((old, true)) if is_dir && old == part => {}
                None => {}
                Some(_) => return bad("與另一個路徑重複或只差大小寫"),
            }
        }
    }
    Ok(())
}

fn portable_segment(segment: &str) -> bool {
    if segment.is_empty()
        || segment.len() > 255
        || segment.ends_with([' ', '.'])
        || segment.chars().any(|c| c.is_control() || "\\<>:\"|?*".contains(c))
    {
        return false;
    }
    let stem = segment.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_lowercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|rest| {
            let mut chars = rest.chars();
            chars.next().is_some_and(|c| c.is_ascii_digit() || "¹²³".contains(c)) && chars.next().is_none()
        })
    };
    !(matches!(stem.as_str(), "con" | "prn" | "aux" | "nul") || numbered("com") || numbered("lpt"))
}

#[cfg(test)]
pub(crate) fn entry(path: &str, content: &str) -> FileEntry {
    FileEntry {
        path: path.into(),
        hash: hash_bytes(content.as_bytes()),
        size: content.len() as u64,
        modified_at: Timestamp::UNIX_EPOCH,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_is_part_of_comparison_and_confirmation() {
        let first = vec![entry("slot", "save")];
        let mut changed = first.clone();
        changed[0].size += 1;
        assert!(!same(&first, &changed));
        assert_ne!(token(&[("save".into(), first)].into()), token(&[("save".into(), changed)].into()));
    }

    #[test]
    fn rejects_unsafe_paths() {
        for path in [
            "",
            ".",
            "..",
            "../x",
            "a/../b",
            "/abs",
            "a//b",
            "a/",
            "C:/x",
            "a\\b",
            "a\0b",
            "x.",
            "x ",
            "NUL",
            "con .txt",
            "a/COM1.sav",
            "lpt²",
            ".savehub/x",
            ".SaveHub/x",
        ] {
            assert!(check_paths(&[entry(path, "")]).is_err(), "{path:?}");
        }
        for path in [
            "a",
            "a/b.sav",
            "存檔/檔案 1.dat",
            "console",
            "com10",
            ".hidden",
            "a/.savehub/x",
        ] {
            assert!(check_paths(&[entry(path, "")]).is_ok(), "{path:?}");
        }
    }

    #[test]
    fn rejects_colliding_paths() {
        for pair in [["a", "A"], ["a", "a/b"], ["a/b", "A"], ["A/x", "a/y"], ["a", "a"]] {
            assert!(check_paths(&pair.map(|p| entry(p, ""))).is_err(), "{pair:?}");
        }
        assert!(check_paths(&[entry("a/x", ""), entry("a/y", ""), entry("b/x", "")]).is_ok());
    }

    #[test]
    fn aligned_directories_follow_the_first_spelling() {
        let mut entries = ["Save/a", "save/Sub/X.tmp", "SAVE/sub/y.tmp", "b"].map(|p| entry(p, ""));
        assert!(check_paths(&entries).is_err());
        align_dirs(&mut entries);
        assert_eq!(
            entries.each_ref().map(|e| e.path.as_str()),
            ["Save/a", "Save/Sub/X.tmp", "Save/Sub/y.tmp", "b"]
        );
        assert!(check_paths(&entries).is_ok());
    }

    #[test]
    fn diff_ignores_case_and_time() {
        let a = [entry("Dir/A", "1"), entry("b", "1"), entry("c", "1")];
        let mut b = [entry("dir/a", "1"), entry("b", "2"), entry("d", "1")];
        b[0].modified_at = Timestamp::constant(1_000_000, 0);
        let d = diff(&a, &b);
        let paths = |v: &[FileEntry]| v.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
        assert_eq!(
            (paths(&d.added), paths(&d.changed), paths(&d.removed)),
            (vec!["d".into()], vec!["b".into()], vec!["c".into()])
        );
        assert!(same(&a[..1], &b[..1]));
    }
}
