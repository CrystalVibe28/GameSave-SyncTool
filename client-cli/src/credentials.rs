//! 安全的密碼讀取與 Linux refresh token 保存。
//!
//! 安全原則：
//! 1. 密碼絕不接受命令列參數、絕不寫入檔案或 SQLite，並在離開作用域時覆寫記憶體。
//! 2. Refresh token 優先使用 Freedesktop Secret Service（`secret-tool`，透過 stdin 傳入）。
//! 3. 若無系統金鑰圈，絕不靜默寫入明文檔；僅在使用者明確指定 `--token-store file`
//!    或 `SAVEHUB_TOKEN_STORE=file` 時，以 `0600` 權限與原子寫入存放於私有資料目錄。

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{Ordering, compiler_fence};
use std::sync::Mutex;

use savehub_core::api::TokenStore;
use savehub_core::hashing::hash_bytes;

use crate::paths::ensure_private_dir;

/// 在記憶體中暫存敏感字串（如密碼），`Debug` 永遠遮罩、`Drop` 時覆寫清零。
pub struct SecretString {
    inner: String,
}

impl SecretString {
    pub fn new(inner: String) -> Self {
        Self { inner }
    }

    pub fn as_str(&self) -> &str {
        &self.inner
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        // SAFETY: 寫入 0x00 仍是有效 UTF-8，且即將釋放不再讀取。
        let bytes = unsafe { self.inner.as_bytes_mut() };
        for byte in bytes {
            unsafe {
                std::ptr::write_volatile(byte, 0);
            }
        }
        compiler_fence(Ordering::SeqCst);
        self.inner.clear();
    }
}

/// 登入時使用者要求的憑證儲存方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenStorePreference {
    /// 優先使用系統 Secret Service；不可用時直接失敗並提示操作，不靜默降級明文檔。
    Auto,
    /// 強制使用 Freedesktop Secret Service（`secret-tool`）。
    SecretService,
    /// 明確同意以 `0600` 檔案存放於本機私有資料目錄（適合無桌面環境的 headless Linux）。
    File,
}

impl TokenStorePreference {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "secret-service" | "keyring" => Ok(Self::SecretService),
            "file" => Ok(Self::File),
            other => Err(format!(
                "不支援的 --token-store 選項「{other}」，可用值為：auto、secret-service、file"
            )),
        }
    }

    pub fn from_flag_or_env(flag: Option<Self>) -> Result<Self, String> {
        if let Some(pref) = flag {
            return Ok(pref);
        }
        if let Ok(env) = std::env::var("SAVEHUB_TOKEN_STORE")
            && !env.trim().is_empty()
        {
            return Self::parse(&env);
        }
        Ok(Self::Auto)
    }
}

/// 實際啟用的憑證儲存後端（僅將後端名稱記錄於 settings，絕不存 token）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenBackend {
    SecretService,
    File,
}

impl TokenBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SecretService => "secret-service",
            Self::File => "file",
        }
    }

    pub fn from_setting(raw: Option<&str>) -> Self {
        match raw {
            Some("file") => Self::File,
            _ => Self::SecretService,
        }
    }
}

/// 依資料目錄路徑計算穩定的 profile 識別碼，避免多個 `--data-dir` 互相覆蓋金鑰圈項目。
pub fn profile_id_for_dir(data_dir: &Path) -> String {
    let digest = hash_bytes(data_dir.to_string_lossy().as_bytes());
    digest[..16].to_string()
}

/// 依使用者偏好解析實際可用的後端，於送出登入請求前先驗證。
pub fn resolve_login_backend(pref: TokenStorePreference) -> Result<TokenBackend, String> {
    match pref {
        TokenStorePreference::File => Ok(TokenBackend::File),
        TokenStorePreference::SecretService => {
            probe_secret_service()?;
            Ok(TokenBackend::SecretService)
        }
        TokenStorePreference::Auto => match probe_secret_service() {
            Ok(()) => Ok(TokenBackend::SecretService),
            Err(reason) => Err(format!(
                "找不到可用的系統金鑰圈（Secret Service）：{reason}\n\
                 為避免未經同意將 refresh token 以明文檔案寫入磁碟，登入已中止。\n\
                 請二選一：\n\
                 1. 安裝並啟用桌面 Secret Service（例如 libsecret-tools 與 gnome-keyring / kwallet）；\n\
                 2. 若為無桌面環境且知悉風險，改以 `--token-store file`（或設定 SAVEHUB_TOKEN_STORE=file）\n\
                    以 0600 權限保存 refresh token 於本機資料目錄。"
            )),
        },
    }
}

/// Linux CLI 使用的 `TokenStore` 實作。
pub struct LinuxTokenStore {
    profile_id: String,
    token_file: PathBuf,
    backend: Mutex<TokenBackend>,
}

impl LinuxTokenStore {
    pub fn new(data_dir: &Path, token_file: PathBuf, backend: TokenBackend) -> Self {
        Self {
            profile_id: profile_id_for_dir(data_dir),
            token_file,
            backend: Mutex::new(backend),
        }
    }

    pub fn backend(&self) -> TokenBackend {
        *self.backend.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 讀取前檢查憑證儲存是否可用。金鑰圈讀取失敗不可當成未登入。
    pub fn verify_storage(&self) -> Result<(), String> {
        match self.backend() {
            TokenBackend::File => {
                let _ = load_token_file(&self.token_file)?;
            }
            TokenBackend::SecretService => {
                let _ = load_secret_service_checked(&self.profile_id)?;
            }
        }
        Ok(())
    }

    /// 切換回 Secret Service 時清理舊的明文 token 檔案。
    pub fn purge_file_token(&self) -> Result<(), String> {
        remove_token_file(&self.token_file)
    }
}

impl TokenStore for LinuxTokenStore {
    fn load(&self) -> Option<String> {
        match self.backend() {
            TokenBackend::SecretService => load_secret_service_checked(&self.profile_id).ok().flatten(),
            TokenBackend::File => match load_token_file(&self.token_file) {
                Ok(token) => token,
                Err(err) => {
                    eprintln!("安全警告：{err}");
                    None
                }
            },
        }
    }

    fn save(&self, token: Option<&str>) -> Result<(), String> {
        match self.backend() {
            TokenBackend::SecretService => save_secret_service(&self.profile_id, token),
            TokenBackend::File => save_token_file(&self.token_file, token),
        }
    }
}

fn has_dbus_session() -> bool {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .is_some_and(|dir| dir.join("bus").exists())
}

fn probe_secret_service() -> Result<(), String> {
    if !has_dbus_session() {
        return Err("目前工作階段沒有 D-Bus session bus（DBUS_SESSION_BUS_ADDRESS 未設定）".into());
    }
    let output = Command::new("secret-tool")
        .args([
            "lookup",
            "application",
            "savehub",
            "service",
            "savehub-cli",
            "profile",
            "__savehub_probe__",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "系統未安裝 secret-tool（libsecret-tools）".into()
            } else {
                format!("無法執行 secret-tool：{e}")
            }
        })?;
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        return Err(stderr);
    }
    Ok(())
}

fn load_secret_service_checked(profile_id: &str) -> Result<Option<String>, String> {
    let output = Command::new("secret-tool")
        .args([
            "lookup",
            "application",
            "savehub",
            "service",
            "savehub-cli",
            "profile",
            profile_id,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "系統未安裝 secret-tool（libsecret-tools），無法讀取系統金鑰圈".into()
            } else {
                format!("無法執行 secret-tool 讀取登入狀態：{e}")
            }
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    classify_secret_lookup(output.status.success(), &stdout, &stderr)
}

/// `secret-tool lookup` 找不到項目時通常結束碼非 0 且沒有輸出；其餘失敗代表金鑰圈本身不可用。
fn classify_secret_lookup(success: bool, stdout: &str, stderr: &str) -> Result<Option<String>, String> {
    let token = stdout.trim_end_matches(['\r', '\n']);
    if success {
        return Ok((!token.is_empty()).then(|| token.to_string()));
    }
    if token.is_empty() && stderr.trim().is_empty() {
        return Ok(None);
    }
    Err(if stderr.trim().is_empty() {
        "無法從系統金鑰圈讀取登入狀態".into()
    } else {
        format!("無法從系統金鑰圈讀取登入狀態：{}", stderr.trim())
    })
}

fn save_secret_service(profile_id: &str, token: Option<&str>) -> Result<(), String> {
    match token {
        Some(token) => {
            let mut child = Command::new("secret-tool")
                .args([
                    "store",
                    "--label=SaveHub Refresh Token",
                    "application",
                    "savehub",
                    "service",
                    "savehub-cli",
                    "profile",
                    profile_id,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("無法執行 secret-tool 保存登入狀態：{e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(token.as_bytes())
                    .map_err(|e| format!("無法寫入憑證至 secret-tool：{e}"))?;
                stdin
                    .flush()
                    .map_err(|e| format!("無法送出憑證至 secret-tool：{e}"))?;
            }
            let output = child
                .wait_with_output()
                .map_err(|e| format!("等待 secret-tool 失敗：{e}"))?;
            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(if err.is_empty() {
                    "無法將登入狀態寫入系統金鑰圈（Secret Service）".into()
                } else {
                    format!("無法將登入狀態寫入系統金鑰圈：{err}")
                });
            }
            Ok(())
        }
        None => {
            let output = Command::new("secret-tool")
                .args([
                    "clear",
                    "application",
                    "savehub",
                    "service",
                    "savehub-cli",
                    "profile",
                    profile_id,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output();
            match output {
                Ok(out) if out.status.success() => Ok(()),
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    // 沒有項目時忽略；否則回報錯誤
                    if err.is_empty() {
                        Ok(())
                    } else {
                        Err(format!("無法從系統金鑰圈清除登入狀態：{err}"))
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("無法執行 secret-tool 清除登入狀態：{e}")),
            }
        }
    }
}

/// 讀取受 `0600` 權限保護的 token 檔；拒絕 symlink 與群組/其他人可讀寫的檔案。
pub fn load_token_file(path: &Path) -> Result<Option<String>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("無法檢查憑證檔 {}：{e}", path.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("拒絕讀取符號連結形式的憑證檔：{}", path.display()));
    }
    if !meta.is_file() {
        return Err(format!("憑證檔路徑不是一般檔案：{}", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "憑證檔 {} 權限為 {:04o}（過寬），拒絕讀取。請執行 `chmod 600` 後重試。",
                path.display(),
                mode
            ));
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("無法讀取憑證檔 {}：{e}", path.display()))?;
    let mut content = String::new();
    io::Read::read_to_string(&mut file, &mut content)
        .map_err(|e| format!("無法讀取憑證檔 {}：{e}", path.display()))?;
    let trimmed = content.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

/// 以原子改名與 `0600` 權限保存或清除 token 檔。
pub fn save_token_file(path: &Path, token: Option<&str>) -> Result<(), String> {
    match token {
        None => remove_token_file(path),
        Some(token) => {
            if let Some(parent) = path.parent() {
                ensure_private_dir(parent)?;
            }
            if let Ok(meta) = fs::symlink_metadata(path)
                && meta.file_type().is_symlink()
            {
                return Err(format!("拒絕覆寫符號連結形式的憑證檔：{}", path.display()));
            }
            let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
            let _ = fs::remove_file(&tmp);
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            let mut file = opts
                .open(&tmp)
                .map_err(|e| format!("無法建立暫存憑證檔 {}：{e}", tmp.display()))?;
            let write_res = file
                .write_all(token.as_bytes())
                .and_then(|()| file.sync_all());
            drop(file);
            if let Err(e) = write_res {
                let _ = fs::remove_file(&tmp);
                return Err(format!("無法寫入憑證檔：{e}"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Err(e) = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)) {
                    let _ = fs::remove_file(&tmp);
                    return Err(format!("無法設定憑證檔權限為 0600：{e}"));
                }
            }
            if let Err(e) = fs::rename(&tmp, path) {
                let _ = fs::remove_file(&tmp);
                return Err(format!("無法更新憑證檔 {}：{e}", path.display()));
            }
            Ok(())
        }
    }
}

/// 清除憑證檔前先以零位元組覆寫原長度，降低殘留風險。
pub fn remove_token_file(path: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("無法檢查憑證檔 {}：{e}", path.display())),
    };
    if meta.is_file() && !meta.file_type().is_symlink() {
        let len = meta.len().min(64 * 1024) as usize;
        if len > 0
            && let Ok(mut f) = OpenOptions::new().write(true).open(path)
        {
            let zeros = vec![0u8; len];
            let _ = f.write_all(&zeros).and_then(|()| f.sync_all());
        }
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("無法刪除憑證檔 {}：{e}", path.display())),
    }
}

/// 從終端機隱藏回顯讀取密碼（絕不顯示在螢幕上）。
pub fn read_password_interactive(prompt: &str) -> Result<SecretString, String> {
    #[cfg(unix)]
    {
        unix_read_password(prompt)
    }
    #[cfg(not(unix))]
    {
        let _ = prompt;
        Err("此平台不支援無回顯終端機密碼輸入，請使用 --password-stdin".into())
    }
}

/// 從標準輸入讀取密碼（搭配 `--password-stdin`，避免密碼出現在命令列與 shell 歷史）。
pub fn read_password_stdin() -> Result<SecretString, String> {
    let mut line = String::new();
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    reader
        .read_line(&mut line)
        .map_err(|e| format!("無法從標準輸入讀取密碼：{e}"))?;
    trim_newline(&mut line);
    let secret = SecretString::new(line);
    if secret.is_empty() {
        return Err("標準輸入未提供密碼".into());
    }
    Ok(secret)
}

fn trim_newline(s: &mut String) {
    while s.ends_with(['\n', '\r']) {
        s.pop();
    }
}

#[cfg(unix)]
fn unix_read_password(prompt: &str) -> Result<SecretString, String> {
    use std::os::unix::io::{AsRawFd, RawFd};

    struct EchoGuard {
        fd: RawFd,
        original: libc::termios,
    }

    impl Drop for EchoGuard {
        fn drop(&mut self) {
            unsafe {
                libc::tcsetattr(self.fd, libc::TCSANOW, &self.original);
            }
        }
    }

    fn disable_echo(fd: RawFd) -> Result<EchoGuard, String> {
        let mut original = std::mem::MaybeUninit::<libc::termios>::zeroed();
        let rc = unsafe { libc::tcgetattr(fd, original.as_mut_ptr()) };
        if rc != 0 {
            return Err(format!("無法取得終端機屬性：{}", io::Error::last_os_error()));
        }
        let original = unsafe { original.assume_init() };
        let mut hidden = original;
        hidden.c_lflag &= !libc::ECHO;
        let rc = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &hidden) };
        if rc != 0 {
            return Err(format!("無法關閉終端機密碼回顯：{}", io::Error::last_os_error()));
        }
        Ok(EchoGuard { fd, original })
    }

    // 優先使用 /dev/tty，即使 stdout 被重導也能在互動終端安全輸入密碼
    if let Ok(mut tty) = OpenOptions::new().read(true).write(true).open("/dev/tty") {
        let fd = tty.as_raw_fd();
        if unsafe { libc::isatty(fd) } == 1 {
            write!(tty, "{prompt}").map_err(|e| format!("無法顯示密碼提示：{e}"))?;
            tty.flush().map_err(|e| format!("無法輸出密碼提示：{e}"))?;
            let _guard = disable_echo(fd)?;
            let mut line = String::new();
            let mut reader = BufReader::new(&tty);
            let res = reader.read_line(&mut line);
            drop(_guard);
            let _ = writeln!(tty);
            let _ = tty.flush();
            res.map_err(|e| format!("讀取密碼失敗：{e}"))?;
            trim_newline(&mut line);
            return Ok(SecretString::new(line));
        }
    }

    if unsafe { libc::isatty(libc::STDIN_FILENO) } == 1 {
        let mut stderr = io::stderr();
        write!(stderr, "{prompt}").map_err(|e| format!("無法顯示密碼提示：{e}"))?;
        stderr.flush().map_err(|e| format!("無法輸出密碼提示：{e}"))?;
        let _guard = disable_echo(libc::STDIN_FILENO)?;
        let mut line = String::new();
        let stdin = io::stdin();
        let res = stdin.lock().read_line(&mut line);
        drop(_guard);
        let _ = writeln!(stderr);
        res.map_err(|e| format!("讀取密碼失敗：{e}"))?;
        trim_newline(&mut line);
        return Ok(SecretString::new(line));
    }

    Err("目前非互動式終端機，無法安全輸入密碼。請於終端機執行，或搭配 --password-stdin 從標準輸入傳入密碼。".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_string_redacts_debug() {
        let secret = SecretString::new("super-secret-password".into());
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
        assert_eq!(secret.as_str(), "super-secret-password");
    }

    #[test]
    fn parses_token_store_preferences() {
        assert_eq!(TokenStorePreference::parse("auto").unwrap(), TokenStorePreference::Auto);
        assert_eq!(
            TokenStorePreference::parse("secret-service").unwrap(),
            TokenStorePreference::SecretService
        );
        assert_eq!(
            TokenStorePreference::parse("keyring").unwrap(),
            TokenStorePreference::SecretService
        );
        assert_eq!(TokenStorePreference::parse("file").unwrap(), TokenStorePreference::File);
        assert!(TokenStorePreference::parse("plaintext").is_err());
    }

    #[test]
    fn secret_lookup_distinguishes_missing_token_from_keyring_failure() {
        assert_eq!(classify_secret_lookup(true, "refresh\n", "").unwrap().as_deref(), Some("refresh"));
        assert_eq!(classify_secret_lookup(true, "", "").unwrap(), None);
        assert_eq!(classify_secret_lookup(false, "", "").unwrap(), None);
        let err = classify_secret_lookup(false, "", "Cannot autolaunch D-Bus without X11 $DISPLAY").unwrap_err();
        assert!(err.contains("金鑰圈"));
        assert!(err.contains("D-Bus"));
    }

    #[test]
    fn profile_id_is_stable_and_distinguishes_dirs() {
        let a = profile_id_for_dir(Path::new("/home/alice/.local/share/savehub"));
        let b = profile_id_for_dir(Path::new("/home/bob/.local/share/savehub"));
        assert_eq!(a.len(), 16);
        assert_ne!(a, b);
        assert_eq!(a, profile_id_for_dir(Path::new("/home/alice/.local/share/savehub")));
    }

    #[cfg(unix)]
    #[test]
    fn file_token_enforces_0600_and_rejects_symlink_or_wide_perms() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("savehub");
        let file = dir.join("refresh-token");

        assert_eq!(load_token_file(&file).unwrap(), None);

        save_token_file(&file, Some("tok-abc-123")).unwrap();
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(load_token_file(&file).unwrap().as_deref(), Some("tok-abc-123"));

        // 權限放寬時必須拒絕讀取
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_token_file(&file).is_err());

        // 恢復 0600 後再清除
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        save_token_file(&file, None).unwrap();
        assert!(!file.exists());

        // 符號連結必須拒絕讀寫
        let target = temp.path().join("outside");
        fs::write(&target, "fake").unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert!(load_token_file(&file).is_err());
        assert!(save_token_file(&file, Some("new")).is_err());
    }
}
