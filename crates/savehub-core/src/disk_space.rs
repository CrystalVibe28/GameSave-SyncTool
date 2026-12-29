//! 寫入前確認可用空間。空間不足時回報 `ErrorKind::StorageFull`，與實際寫滿磁碟的錯誤相同。
// shortcut: 只計檔案內容，未計磁碟區塊進位、目錄與資料庫；大量小檔在臨界空間仍可能寫滿，屆時由寫入錯誤中止

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use crate::{Error, Result};

#[cfg(test)]
thread_local! {
    /// 測試用：把所有磁碟的可用空間視為固定值。
    pub(crate) static TEST_AVAILABLE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// 確認 `path` 所在磁碟還能再寫入 `need` 位元組；`path` 可以尚未存在。
pub(crate) fn ensure(path: &Path, need: u64) -> Result<()> {
    ensure_all([(path.to_path_buf(), need)])
}

/// 同一磁碟上的需求合併計算，任何一個磁碟不足就失敗。
pub(crate) fn ensure_all(needs: impl IntoIterator<Item = (PathBuf, u64)>) -> Result<()> {
    let mut totals = HashMap::new();
    for (path, need) in needs.into_iter().filter(|(_, need)| *need > 0) {
        let dir = path.ancestors().find(|p| p.is_dir()).unwrap_or(Path::new("."));
        let (volume, free) = volume(dir).map_err(Error::io(dir))?;
        #[cfg(test)]
        let free = TEST_AVAILABLE.get().unwrap_or(free);
        let total = totals.entry(volume).or_insert(0u64);
        *total = total.saturating_add(need);
        if *total > free {
            return Err(Error::io(dir)(io::Error::new(
                io::ErrorKind::StorageFull,
                format!("可用空間不足，至少需要 {total} 位元組，目前剩餘 {free} 位元組"),
            )));
        }
    }
    Ok(())
}

/// 磁碟的識別與目前使用者可用的位元組數。
#[cfg(unix)]
fn volume(dir: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let stat = rustix::fs::statvfs(dir)?;
    // 部分虛擬檔案系統不提供容量，全部回報 0；不能當成空間不足
    let free = if stat.f_blocks == 0 {
        u64::MAX
    } else {
        stat.f_bavail.saturating_mul(stat.f_frsize)
    };
    Ok((std::fs::metadata(dir)?.dev(), free))
}

#[cfg(windows)]
fn volume(dir: &Path) -> io::Result<(Vec<u16>, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumePathNameW};
    // 展開連結與長路徑；部分虛擬磁碟不支援，此時沿用原路徑
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.into());
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    // 結果不會比輸入長超過一個結尾反斜線；相對路徑會展開成磁碟根目錄，因此至少保留 MAX_PATH
    let mut root = vec![0u16; wide.len().max(260) + 1];
    // SAFETY: `wide` 以 NUL 結尾，`root` 的長度與傳入值一致
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // 去掉結尾多餘的長度，同一磁碟的識別才會相等
    root.truncate(root.iter().position(|c| *c == 0).map_or(root.len(), |end| end + 1));
    let mut free = 0;
    // SAFETY: `root` 由上一個呼叫寫入並以 NUL 結尾，不需要的輸出可傳 null
    if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((root, free))
}

#[cfg(test)]
pub(crate) fn is_full(result: Result<()>) -> bool {
    matches!(result, Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::StorageFull)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_needs_on_the_same_volume() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a/not/created"), dir.path().join("b"));
        ensure(&a, 1).unwrap();
        assert!(is_full(ensure(&a, u64::MAX)));
        TEST_AVAILABLE.set(Some(10));
        ensure_all([(a.clone(), 4), (b.clone(), 6)]).unwrap();
        assert!(is_full(ensure_all([(a.clone(), 5), (b.clone(), 6)])));
        assert!(is_full(ensure_all([(a.clone(), u64::MAX), (b, 6)])));
        TEST_AVAILABLE.set(Some(0));
        ensure(&a, 0).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn keeps_volumes_apart_and_accepts_unknown_capacity() {
        let dir = tempfile::tempdir().unwrap();
        // procfs 不提供容量，且與暫存目錄不是同一個磁碟
        ensure_all([("/proc".into(), u64::MAX), (dir.path().into(), 1)]).unwrap();
    }
}
