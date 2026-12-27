use crate::manifest::{FileEntry, same};

/// 一個已綁定目標的三方狀態，清單都已套用過濾規則。
pub struct State {
    pub key: String,
    pub local: Vec<FileEntry>,
    /// 本裝置最後成功同步的內容；從未同步過為 None。
    pub base: Option<Vec<FileEntry>>,
    /// 最新版的內容；最新版不含此目標時為 None。
    pub remote: Option<Vec<FileEntry>>,
    /// 最新版在此目標有檔案，包含被排除而不在 `remote` 的檔案。
    pub remote_exists: bool,
    pub linked: bool,
}

#[derive(Debug, PartialEq)]
pub enum Plan {
    UpToDate,
    /// 本機與遠端已相同，只需記錄。
    Adopt(Vec<String>),
    Download(Vec<String>),
    /// 首次連結且兩邊不同，由使用者選擇。
    Choose(Vec<String>),
    /// 本機清空了遠端仍有檔案的目標，需使用者確認。
    ConfirmEmpty(Vec<String>),
    Upload,
    /// 兩邊都改過；仍以舊的 base 上傳，讓 server 保存本地版本並建立衝突。
    Conflict,
}

pub fn plan(states: &[State]) -> Plan {
    let (mut adopt, mut download, mut choose, mut emptied) = (vec![], vec![], vec![], vec![]);
    let mut remote_changed = vec![];
    let mut local_changed = false;
    for s in states {
        let base = s.base.as_deref().unwrap_or_default();
        let remote = s.remote.as_deref();
        // 只剩被排除的檔案時也算：server 以完整清單判斷，未連結就上傳不同內容會被拒絕
        let first_link = s.remote_exists && (!s.linked || s.base.is_none());
        if remote.is_some_and(|r| same(&s.local, r)) {
            if first_link || s.base.is_none() || !same(base, &s.local) {
                adopt.push(s.key.clone());
            }
        } else if first_link {
            if s.local.is_empty() { &mut download } else { &mut choose }.push(s.key.clone());
        } else {
            if !same(&s.local, base) {
                local_changed = true;
                if s.local.is_empty() && s.remote_exists {
                    emptied.push(s.key.clone());
                }
            }
            if remote.is_some_and(|r| !same(r, base)) {
                remote_changed.push(s.key.clone());
            }
        }
    }
    let conflict = local_changed && !remote_changed.is_empty();
    if !local_changed {
        download.append(&mut remote_changed);
    }
    if !adopt.is_empty() {
        Plan::Adopt(adopt)
    } else if !download.is_empty() {
        Plan::Download(download)
    } else if !choose.is_empty() {
        Plan::Choose(choose)
    } else if !emptied.is_empty() {
        Plan::ConfirmEmpty(emptied)
    } else if conflict {
        Plan::Conflict
    } else if local_changed {
        Plan::Upload
    } else {
        Plan::UpToDate
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::entry;

    /// 每個字元代表一種內容，`-` 為空清單，`?` 為 None，`x` 為遠端只有被排除的檔案。
    fn state(key: &str, local: &str, base: &str, remote: &str, linked: bool) -> State {
        let files = |s: &str| match s {
            "?" => None,
            "-" | "x" => Some(vec![]),
            s => Some(vec![entry("f", s)]),
        };
        State {
            key: key.into(),
            local: files(local).unwrap(),
            base: files(base),
            remote: files(remote),
            remote_exists: !matches!(remote, "?" | "-"),
            linked,
        }
    }

    #[test]
    fn single_target() {
        let a = || vec!["a".to_string()];
        for (local, base, remote, linked, want) in [
            ("1", "1", "1", true, Plan::UpToDate),
            ("-", "?", "?", false, Plan::UpToDate),
            ("1", "?", "?", false, Plan::Upload),
            ("2", "1", "1", true, Plan::Upload),
            ("1", "1", "2", true, Plan::Download(a())),
            ("1", "1", "-", true, Plan::Download(a())),
            ("2", "1", "3", true, Plan::Conflict),
            ("2", "1", "2", true, Plan::Adopt(a())),
            ("-", "1", "1", true, Plan::ConfirmEmpty(a())),
            ("-", "1", "-", true, Plan::Adopt(a())),
            // 首次連結
            ("1", "?", "1", false, Plan::Adopt(a())),
            ("-", "?", "1", false, Plan::Download(a())),
            ("2", "?", "1", false, Plan::Choose(a())),
            // server 說已連結，但本機沒有 base：不能當成本機有變更而覆蓋遠端
            ("2", "?", "1", true, Plan::Choose(a())),
            // 重新登入成新裝置，binding 重設但本機仍有 base
            ("1", "1", "2", false, Plan::Choose(a())),
            ("1", "1", "1", false, Plan::Adopt(a())),
            // 遠端只剩被排除的檔案：沒有可比較的內容就直接連結，本機有檔案時仍要詢問
            ("-", "?", "x", false, Plan::Adopt(a())),
            ("-", "-", "x", false, Plan::Adopt(a())),
            ("2", "?", "x", false, Plan::Choose(a())),
            ("2", "-", "x", false, Plan::Choose(a())),
            ("2", "-", "x", true, Plan::Upload),
            ("-", "-", "x", true, Plan::UpToDate),
        ] {
            assert_eq!(
                plan(&[state("a", local, base, remote, linked)]),
                want,
                "{local} {base} {remote} {linked}"
            );
        }
    }

    #[test]
    fn changes_in_different_targets_still_conflict() {
        let states = [state("a", "2", "1", "1", true), state("b", "1", "1", "2", true)];
        assert_eq!(plan(&states), Plan::Conflict);
    }

    #[test]
    fn linking_comes_before_upload() {
        // 另一個目標有變更時，也要先連結只剩被排除檔案的目標，否則整批上傳都會被拒絕
        let states = [state("a", "2", "1", "1", true), state("b", "-", "-", "x", false)];
        assert_eq!(plan(&states), Plan::Adopt(vec!["b".into()]));
        let states = [state("a", "2", "1", "1", true), state("b", "1", "?", "2", false)];
        assert_eq!(plan(&states), Plan::Choose(vec!["b".into()]));
        let states = [state("a", "1", "1", "2", true), state("b", "1", "?", "2", false)];
        assert_eq!(plan(&states), Plan::Download(vec!["a".into()]));
    }
}
