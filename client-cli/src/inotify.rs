//! 以 inotify 即時得知存檔目錄有變動。只用來喚醒監看迴圈，實際變更一律由指紋掃描判斷，
//! 因此不解析事件內容，事件佇列溢位也不會漏掉變更。

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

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

pub struct Inotify(File);

impl Inotify {
    pub fn new() -> io::Result<Self> {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // fd 剛建立且沒有其他擁有者
        Ok(Self(unsafe { File::from_raw_fd(fd) }))
    }

    /// 監看單一目錄（不含子目錄）。核心對同一目錄只保留一個監看，因此每次掃描都可重複呼叫。
    pub fn watch(&self, dir: &Path) -> bool {
        let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else {
            return false;
        };
        unsafe { libc::inotify_add_watch(self.0.as_raw_fd(), path.as_ptr(), MASK) >= 0 }
    }

    /// 等到有事件，並清空目前累積的事件。
    pub fn wait(&self) -> io::Result<()> {
        let mut poll = libc::pollfd {
            fd: self.0.as_raw_fd(),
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
        loop {
            match (&self.0).read(&mut buf) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::Duration;

    use super::*;

    #[test]
    fn wakes_on_change_and_rejects_non_directories() {
        let dir = tempfile::tempdir().unwrap();
        let inotify = Arc::new(Inotify::new().unwrap());
        assert!(inotify.watch(dir.path()));
        assert!(inotify.watch(dir.path()), "重複加入同一目錄必須成功");
        assert!(!inotify.watch(&dir.path().join("missing")));

        let (tx, rx) = mpsc::channel();
        let waiter = inotify.clone();
        thread::spawn(move || tx.send(waiter.wait().is_ok()));
        fs::write(dir.path().join("slot.sav"), "v1").unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        assert!(!inotify.watch(&dir.path().join("slot.sav")));
    }
}
