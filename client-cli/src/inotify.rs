//! 以 inotify 即時得知存檔目錄有變動。只用來喚醒監看迴圈，實際變更一律由指紋掃描判斷。
//! 只有確定是排除檔案的事件才忽略；目錄本身改變、監看失效與事件佇列溢位一律重新掃描。

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::watch::{DirWatcher, WatchTargets};

const MASK: u32 = libc::IN_MODIFY
    | libc::IN_ATTRIB
    | libc::IN_CLOSE_WRITE
    | libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_ONLYDIR;

/// `struct inotify_event` 固定欄位的長度，之後接 `len` 位元組的名稱。
const HEADER: usize = 16;

/// 監看編號對應的目錄；同一目錄可能以不同路徑登記。
type Watches = HashMap<i32, HashSet<PathBuf>>;

#[derive(Default)]
struct State {
    targets: Arc<WatchTargets>,
    watches: Watches,
    /// 上一輪登記的目錄；掃描期間仍有效，結束時移除沒有再登記的。
    previous: Watches,
}

pub struct Inotify {
    file: File,
    failed: AtomicBool,
    state: Mutex<State>,
}

impl Inotify {
    pub fn new() -> io::Result<Self> {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            // fd 剛建立且沒有其他擁有者
            file: unsafe { File::from_raw_fd(fd) },
            failed: AtomicBool::new(false),
            state: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 等到有事件並清空目前累積的事件，回傳是否需要重新掃描。
    /// 失敗後 `watch` 一律回報失敗，監看迴圈才會改用較短的掃描間隔。
    pub fn wait(&self) -> io::Result<bool> {
        let result = self.read_events();
        if result.is_err() {
            self.failed.store(true, Ordering::SeqCst);
        }
        result
    }

    fn read_events(&self) -> io::Result<bool> {
        let mut poll = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        while unsafe { libc::poll(&mut poll, 1, -1) } < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
        let mut buf = [0u8; 16 * 1024];
        let mut rescan = false;
        loop {
            match (&self.file).read(&mut buf) {
                Ok(len) => rescan |= self.needs_rescan(&buf[..len]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(rescan),
                Err(e) => return Err(e),
            }
        }
    }

    fn needs_rescan(&self, mut events: &[u8]) -> bool {
        let state = self.state();
        while let Some((header, rest)) = events.split_at_checked(HEADER) {
            let field = |at: usize| u32::from_ne_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
            let (name, next) = rest.split_at(rest.len().min(field(12) as usize));
            let name = name.split(|b| *b == 0).next().unwrap_or_default();
            if state.affected(field(0) as i32, field(4), OsStr::from_bytes(name)) {
                return true;
            }
            events = next;
        }
        false
    }
}

impl State {
    fn affected(&self, wd: i32, mask: u32, name: &OsStr) -> bool {
        if mask & libc::IN_Q_OVERFLOW != 0 {
            return true;
        }
        // 找不到的編號屬於已停止監看的目錄
        let mut dirs = [&self.watches, &self.previous].into_iter().filter_map(|w| w.get(&wd)).flatten();
        // 沒有名稱代表目錄本身被改名、刪除、卸載或改變權限
        dirs.any(|dir| {
            name.is_empty()
                || self
                    .targets
                    .values()
                    .flatten()
                    .any(|t| t.affected_by(&dir.join(name), mask & libc::IN_ISDIR != 0))
        })
    }
}

impl DirWatcher for Inotify {
    fn begin_scan(&self, targets: Arc<WatchTargets>) {
        let mut state = self.state();
        state.targets = targets;
        state.previous = std::mem::take(&mut state.watches);
    }

    /// 監看單一目錄（不含子目錄）。核心對同一目錄只保留一個監看，因此每次掃描都可重複呼叫。
    fn watch(&self, dir: &Path) -> bool {
        let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else {
            return false;
        };
        if self.failed.load(Ordering::SeqCst) {
            return false;
        }
        // 先取得鎖再加入，事件才不會在登記路徑之前被判為無關
        let mut state = self.state();
        let wd = unsafe { libc::inotify_add_watch(self.file.as_raw_fd(), path.as_ptr(), MASK) };
        if wd >= 0 {
            state.watches.entry(wd).or_default().insert(dir.into());
        }
        wd >= 0
    }

    fn finish_scan(&self) {
        let mut state = self.state();
        for wd in std::mem::take(&mut state.previous).into_keys() {
            if !state.watches.contains_key(&wd) {
                // 目錄已刪除時核心已自行移除，失敗可忽略
                unsafe { libc::inotify_rm_watch(self.file.as_raw_fd(), wd) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use savehub_core::scanner::Kind;

    use super::*;
    use crate::watch::WatchTarget;

    fn scan(inotify: &Inotify, root: &Path, exclude: &[&str], dirs: &[&str]) {
        let exclude: Vec<_> = exclude.iter().map(|s| s.to_string()).collect();
        let target = |path: PathBuf, kind| WatchTarget::new(path, kind, &["**/*.sav".into()], &exclude).unwrap();
        let targets = vec![
            target(root.join("save"), Kind::Directory),
            target(root.join("config.ini"), Kind::File),
        ];
        inotify.begin_scan(Arc::new(WatchTargets::from([("g1".into(), targets)])));
        for dir in dirs {
            assert!(inotify.watch(&root.join(dir)));
        }
        inotify.finish_scan();
    }

    /// 事件在檔案操作返回前就已排入佇列，因此 `wait` 不會阻塞。
    #[test]
    fn only_events_within_scan_rules_request_a_rescan() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("save/slots")).unwrap();
        let inotify = Inotify::new().unwrap();
        scan(&inotify, root, &["logs", "**/debug.sav"], &["", "save", "save/slots"]);
        let after = |action: &dyn Fn()| {
            action();
            inotify.wait().unwrap()
        };

        for ignored in ["other.ini", "save/game.log", "save/debug.sav", "save/slots/debug.sav"] {
            assert!(!after(&|| fs::write(root.join(ignored), "1").unwrap()), "{ignored}");
        }
        for reserved in ["save/logs", "save/.savehub"] {
            assert!(!after(&|| fs::create_dir(root.join(reserved)).unwrap()), "{reserved}");
        }
        for relevant in ["config.ini", "save/a.sav", "save/slots/b.sav"] {
            assert!(after(&|| fs::write(root.join(relevant), "1").unwrap()), "{relevant}");
        }
        // 同一批事件中只要有一個有關就要重新掃描
        assert!(after(&|| {
            fs::write(root.join("save/game.log"), "2").unwrap();
            fs::write(root.join("save/a.sav"), "2").unwrap();
            fs::write(root.join("save/game.log"), "3").unwrap();
        }));
        assert!(inotify.state().affected(-1, libc::IN_Q_OVERFLOW, OsStr::new("")), "事件遺失");
    }

    #[test]
    fn directory_changes_request_a_rescan_and_drop_stale_watches() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("save/slots/deep")).unwrap();
        let inotify = Inotify::new().unwrap();
        let all = ["", "save", "save/slots", "save/slots/deep"];
        scan(&inotify, root, &["logs"], &all);
        assert!(!inotify.watch(&root.join("missing")));

        // 改成排除的名稱：先重新掃描，之後不再監看底下的目錄
        fs::rename(root.join("save/slots"), root.join("save/logs")).unwrap();
        assert!(inotify.wait().unwrap());
        scan(&inotify, root, &["logs"], &all[..2]);
        assert!(!inotify.wait().unwrap(), "停止監看本身不可要求重新掃描");
        fs::write(root.join("save/logs/deep/x.sav"), "1").unwrap();
        fs::write(root.join("save/game.log"), "1").unwrap();
        assert!(!inotify.wait().unwrap());

        // 改回納入的名稱
        fs::rename(root.join("save/logs"), root.join("save/slots")).unwrap();
        assert!(inotify.wait().unwrap());
        scan(&inotify, root, &["logs"], &all);
        fs::write(root.join("save/slots/deep/x.sav"), "2").unwrap();
        assert!(inotify.wait().unwrap());

        // 規則變更後立即以新規則判斷
        scan(&inotify, root, &["logs", "slots"], &all[..2]);
        let _ = inotify.wait().unwrap();
        fs::write(root.join("save/slots/deep/x.sav"), "3").unwrap();
        fs::write(root.join("save/game.log"), "2").unwrap();
        assert!(!inotify.wait().unwrap());

        fs::remove_dir_all(root.join("save")).unwrap();
        assert!(inotify.wait().unwrap(), "目標目錄被刪除");
    }

    #[test]
    fn read_failure_disables_watching() {
        let dir = tempfile::tempdir().unwrap();
        let inotify = Inotify::new().unwrap();
        assert!(inotify.watch(dir.path()));
        let fd = inotify.file.as_raw_fd();
        let folder = File::open(dir.path()).unwrap();
        // 暫時換成目錄的 fd，讓讀取失敗
        let original = unsafe { File::from_raw_fd(libc::dup(fd)) };
        assert!(unsafe { libc::dup2(folder.as_raw_fd(), fd) } >= 0);
        assert!(inotify.wait().is_err());
        assert!(unsafe { libc::dup2(original.as_raw_fd(), fd) } >= 0);
        assert!(!inotify.watch(dir.path()), "沒有人讀取事件時不可回報監看有效");
    }
}
