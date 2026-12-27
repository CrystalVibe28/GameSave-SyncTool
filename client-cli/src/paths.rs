//! Linux XDG 資料目錄、路徑正規化與單實例鎖。

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

/// SaveHub CLI 本機狀態目錄結構。
/// 遵循 XDG Base Directory 規範，集中存放 `client.db` 與單實例鎖。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataPaths {
    pub root: PathBuf,
    pub db_path: PathBuf,
    pub lock_path: PathBuf,
    pub token_file_path: PathBuf,
}

impl DataPaths {
    pub fn resolve(override_dir: Option<&Path>) -> Result<Self, String> {
        let env_data = std::env::var_os("SAVEHUB_DATA_DIR").map(PathBuf::from);
        let xdg_data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let cwd = std::env::current_dir().map_err(|e| format!("無法取得目前工作目錄：{e}"))?;
        let root = resolve_data_dir_with(
            override_dir,
            env_data.as_deref(),
            xdg_data.as_deref(),
            home.as_deref(),
            &cwd,
        )?;
        Ok(Self::from_root(root))
    }

    pub fn from_root(root: PathBuf) -> Self {
        let db_path = root.join("client.db");
        let lock_path = root.join("savehub.lock");
        let token_file_path = root.join("refresh-token");
        Self {
            root,
            db_path,
            lock_path,
            token_file_path,
        }
    }

    /// 確保資料目錄存在、非符號連結，且在 Unix 上限制為 `0700`。
    pub fn ensure_ready(&self) -> Result<(), String> {
        ensure_private_dir(&self.root)
    }

    /// 後期 `savehubd` daemon 的 IPC socket 預留路徑（優先使用 `$XDG_RUNTIME_DIR/savehub/savehubd.sock`）。
    pub fn daemon_socket_path(&self) -> PathBuf {
        let xdg_runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        resolve_daemon_socket_with(xdg_runtime.as_deref(), &self.root)
    }

    /// 依優先序解析 `savehubd` 本機控制 socket 路徑：
    /// `--socket` > `SAVEHUB_DAEMON_SOCKET` > `$XDG_RUNTIME_DIR/savehub/savehubd.sock` > `<data_dir>/savehubd.sock`。
    pub fn resolve_daemon_socket(&self, override_socket: Option<&Path>) -> Result<PathBuf, String> {
        let env_socket = std::env::var_os("SAVEHUB_DAEMON_SOCKET").map(PathBuf::from);
        let xdg_runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let cwd = std::env::current_dir().map_err(|e| format!("無法取得目前工作目錄：{e}"))?;
        let path = resolve_daemon_socket_override_with(
            override_socket,
            env_socket.as_deref(),
            xdg_runtime.as_deref(),
            &self.root,
            home.as_deref(),
            &cwd,
        );
        validate_unix_socket_path(&path)?;
        Ok(path)
    }
}

/// 依優先序解析資料目錄：`--data-dir` > `SAVEHUB_DATA_DIR` > `$XDG_DATA_HOME/savehub` > `$HOME/.local/share/savehub`。
pub fn resolve_data_dir_with(
    override_dir: Option<&Path>,
    env_data_dir: Option<&Path>,
    xdg_data_home: Option<&Path>,
    home: Option<&Path>,
    cwd: &Path,
) -> Result<PathBuf, String> {
    if let Some(dir) = override_dir.filter(|p| !p.as_os_str().is_empty()) {
        return Ok(normalize_path_with(dir, home, cwd));
    }
    if let Some(dir) = env_data_dir.filter(|p| !p.as_os_str().is_empty()) {
        return Ok(normalize_path_with(dir, home, cwd));
    }
    // 依 XDG Base Directory 規範，XDG_DATA_HOME 必須為絕對路徑，否則忽略。
    if let Some(xdg) = xdg_data_home.filter(|p| p.is_absolute()) {
        return Ok(lexical_clean(&xdg.join("savehub")));
    }
    if let Some(home) = home.filter(|p| !p.as_os_str().is_empty()) {
        return Ok(lexical_clean(&home.join(".local").join("share").join("savehub")));
    }
    Err("無法判斷 Linux 資料目錄，請設定 HOME、XDG_DATA_HOME 或以 --data-dir 指定位置".into())
}

/// 依 XDG 規範解析後期 daemon IPC socket 路徑。
pub fn resolve_daemon_socket_with(xdg_runtime_dir: Option<&Path>, data_root: &Path) -> PathBuf {
    if let Some(runtime) = xdg_runtime_dir.filter(|p| p.is_absolute()) {
        lexical_clean(&runtime.join("savehub").join("savehubd.sock"))
    } else {
        lexical_clean(&data_root.join("savehubd.sock"))
    }
}

/// 依完整優先序解析 daemon IPC socket 路徑（含 `--socket` 與 `SAVEHUB_DAEMON_SOCKET`）。
pub fn resolve_daemon_socket_override_with(
    override_socket: Option<&Path>,
    env_socket: Option<&Path>,
    xdg_runtime_dir: Option<&Path>,
    data_root: &Path,
    home: Option<&Path>,
    cwd: &Path,
) -> PathBuf {
    if let Some(sock) = override_socket.filter(|p| !p.as_os_str().is_empty()) {
        return normalize_path_with(sock, home, cwd);
    }
    if let Some(sock) = env_socket.filter(|p| !p.as_os_str().is_empty()) {
        return normalize_path_with(sock, home, cwd);
    }
    resolve_daemon_socket_with(xdg_runtime_dir, data_root)
}

/// 檢查 Unix domain socket 路徑長度（Linux `sockaddr_un.sun_path` 上限為 108 位元組含結尾 NUL）。
pub fn validate_unix_socket_path(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("Unix socket 路徑不可為空".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        const MAX_UNIX_SOCKET_BYTES: usize = 104;
        let len = path.as_os_str().as_bytes().len();
        if len > MAX_UNIX_SOCKET_BYTES {
            return Err(format!(
                "Unix socket 路徑過長（{len} 位元組，上限 {MAX_UNIX_SOCKET_BYTES} 位元組）：{}。請以 --socket 或 SAVEHUB_DAEMON_SOCKET 指定較短路徑。",
                path.display()
            ));
        }
    }
    Ok(())
}

/// 將使用者輸入的同步目標路徑轉成乾淨的絕對路徑（展開 `~` 並處理相對路徑，但不追蹤符號連結）。
pub fn resolve_user_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("路徑不可為空".into());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let cwd = std::env::current_dir().map_err(|e| format!("無法取得目前工作目錄：{e}"))?;
    Ok(normalize_path_with(Path::new(trimmed), home.as_deref(), &cwd))
}

pub fn normalize_path_with(raw: &Path, home: Option<&Path>, cwd: &Path) -> PathBuf {
    let expanded = if let Some(text) = raw.to_str() {
        if text == "~" {
            home.map(Path::to_path_buf).unwrap_or_else(|| raw.to_path_buf())
        } else if let Some(rest) = text.strip_prefix("~/") {
            home.map(|h| h.join(rest)).unwrap_or_else(|| raw.to_path_buf())
        } else {
            raw.to_path_buf()
        }
    } else {
        raw.to_path_buf()
    };
    let abs = if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    };
    lexical_clean(&abs)
}

/// 純字串層級正規化 `.` 與 `..`，不存取檔案系統也不展開 symlink。
pub fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(comp.as_os_str()),
            },
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// 建立並驗證私有目錄（拒絕 symlink，Unix 上驗證擁有者並強制 `0700`）。
pub fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("拒絕使用符號連結作為私有目錄：{}", dir.display()));
            }
            if !meta.is_dir() {
                return Err(format!("私有目錄路徑不是資料夾：{}", dir.display()));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let euid = unsafe { libc::geteuid() };
                if meta.uid() != euid {
                    return Err(format!(
                        "拒絕使用非目前使用者擁有的私有目錄：{}（擁有者 uid={}，目前 euid={}）",
                        dir.display(),
                        meta.uid(),
                        euid
                    ));
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            create_dir_0700(dir)?;
        }
        Err(e) => {
            return Err(format!("無法檢查私有目錄 {}：{e}", dir.display()));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("無法設定私有目錄 {} 權限為 0700：{e}", dir.display()))?;
    }
    Ok(())
}

fn create_dir_0700(dir: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| format!("無法建立資料目錄 {}：{e}", dir.display()))
}

/// 將已存在的私有狀態檔（例如 `client.db`）權限收緊為 `0600`。
pub fn harden_private_file(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("拒絕使用符號連結作為本機狀態檔：{}", path.display()));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("無法設定 {} 權限為 0600：{e}", path.display()))?;
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("無法檢查檔案 {}：{e}", path.display())),
    }
}

/// 避免同一個資料目錄被多個 `savehub` 程序同時存取而造成 refresh token 競爭登出。
pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    pub fn acquire(lock_path: &Path) -> Result<Self, String> {
        if let Ok(meta) = fs::symlink_metadata(lock_path)
            && meta.file_type().is_symlink()
        {
            return Err(format!("拒絕使用符號連結作為鎖定檔：{}", lock_path.display()));
        }
        let mut opts = OpenOptions::new();
        opts.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = opts
            .open(lock_path)
            .map_err(|e| format!("無法開啟鎖定檔 {}：{e}", lock_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                let busy = err.kind() == io::ErrorKind::WouldBlock
                    || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                    || err.raw_os_error() == Some(libc::EAGAIN);
                if busy {
                    return Err(
                        "另一個 SaveHub 程序（例如 `savehubd` 常駐服務、前景 `savehub watch` 或其他同步指令）正在使用同一個資料目錄。\n\
                         為避免同時寫入 SQLite、競爭存檔或重複換發 refresh token，無法並發執行。\n\
                         若 `savehubd` 正在執行，請改用 `savehub daemon status` / `savehub daemon sync`；\n\
                         需要執行互動式指令（如登入、還原或解決衝突）時，請先執行 `savehub daemon stop`（或 `systemctl --user stop savehubd`）。"
                            .into(),
                    );
                }
                return Err(format!("無法取得程序鎖定 {}：{err}", lock_path.display()));
            }
        }
        Ok(Self { _file: file })
    }

    /// 以非阻塞方式檢查鎖定檔目前是否正被其他程序持有（不建立新檔案，也不干擾既有程序）。
    pub fn is_held(lock_path: &Path) -> bool {
        let meta = match fs::symlink_metadata(lock_path) {
            Ok(m) if !m.file_type().is_symlink() && m.is_file() => m,
            _ => return false,
        };
        let _ = meta;
        let mut opts = OpenOptions::new();
        opts.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let Ok(file) = opts.open(lock_path) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                return err.kind() == io::ErrorKind::WouldBlock
                    || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                    || err.raw_os_error() == Some(libc::EAGAIN);
            }
            let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
            false
        }
        #[cfg(not(unix))]
        {
            let _ = file;
            false
        }
    }
}

/// 取得 Linux 預設裝置名稱（上限 64 字元，符合 API 規格）。
pub fn default_device_name() -> String {
    if let Ok(name) = std::env::var("HOSTNAME") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return truncate_chars(trimmed, 64);
        }
    }
    if let Ok(content) = fs::read_to_string("/etc/hostname") {
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            return truncate_chars(trimmed, 64);
        }
    }
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(name) = std::str::from_utf8(&buf[..end]) {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    return truncate_chars(trimmed, 64);
                }
            }
        }
    }
    "linux-device".into()
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_xdg_and_override_precedence() {
        let cwd = Path::new("/work");
        let home = Path::new("/home/alice");
        let xdg = Path::new("/data/xdg");
        let env_dir = Path::new("/env/savehub");
        let flag_dir = Path::new("custom/dir");

        assert_eq!(
            resolve_data_dir_with(Some(flag_dir), Some(env_dir), Some(xdg), Some(home), cwd).unwrap(),
            PathBuf::from("/work/custom/dir")
        );
        assert_eq!(
            resolve_data_dir_with(None, Some(env_dir), Some(xdg), Some(home), cwd).unwrap(),
            PathBuf::from("/env/savehub")
        );
        assert_eq!(
            resolve_data_dir_with(None, None, Some(xdg), Some(home), cwd).unwrap(),
            PathBuf::from("/data/xdg/savehub")
        );
        // XDG_DATA_HOME 為相對路徑時必須忽略，改用 ~/.local/share/savehub
        assert_eq!(
            resolve_data_dir_with(None, None, Some(Path::new("relative/xdg")), Some(home), cwd).unwrap(),
            PathBuf::from("/home/alice/.local/share/savehub")
        );
        assert_eq!(
            resolve_data_dir_with(None, None, None, Some(home), cwd).unwrap(),
            PathBuf::from("/home/alice/.local/share/savehub")
        );
        assert!(resolve_data_dir_with(None, None, None, None, cwd).is_err());
    }

    #[test]
    fn expands_tilde_and_cleans_paths() {
        let cwd = Path::new("/work/sub");
        let home = Path::new("/home/bob");
        assert_eq!(
            normalize_path_with(Path::new("~/Games/./RPG/../Save"), Some(home), cwd),
            PathBuf::from("/home/bob/Games/Save")
        );
        assert_eq!(
            normalize_path_with(Path::new("../saves/slot1"), Some(home), cwd),
            PathBuf::from("/work/saves/slot1")
        );
    }

    #[test]
    fn daemon_socket_prefers_xdg_runtime_dir() {
        let root = Path::new("/home/bob/.local/share/savehub");
        assert_eq!(
            resolve_daemon_socket_with(Some(Path::new("/run/user/1000")), root),
            PathBuf::from("/run/user/1000/savehub/savehubd.sock")
        );
        assert_eq!(
            resolve_daemon_socket_with(Some(Path::new("relative")), root),
            PathBuf::from("/home/bob/.local/share/savehub/savehubd.sock")
        );
        assert_eq!(
            resolve_daemon_socket_with(None, root),
            PathBuf::from("/home/bob/.local/share/savehub/savehubd.sock")
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_and_instance_lock_work_and_reject_symlinks() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("savehub");
        let paths = DataPaths::from_root(data_dir.clone());
        paths.ensure_ready().unwrap();

        let mode = fs::metadata(&data_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        let lock1 = InstanceLock::acquire(&paths.lock_path).unwrap();
        assert!(InstanceLock::acquire(&paths.lock_path).is_err(), "同目錄不可同時取得第二把鎖");
        drop(lock1);
        assert!(InstanceLock::acquire(&paths.lock_path).is_ok(), "釋放後應可重新取得鎖");

        let link = temp.path().join("link-dir");
        std::os::unix::fs::symlink(&data_dir, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err(), "不可允許符號連結作為資料目錄");
    }
}
