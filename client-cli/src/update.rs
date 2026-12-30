//! Linux CLI 明確手動更新：查詢 GitHub 最新穩定版，校驗 digest 後替換同目錄執行檔。
//!
//! 只在使用者執行 `savehub update` 時下載與安裝，不在背景自動更新。
//! 資產完整性以 GitHub Release API 提供的 `digest`（`sha256:<hex>`）為準。

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use flate2::read::GzDecoder;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tar::EntryType;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig};

use crate::cli::{CliError, GlobalOptions};
use crate::paths::DataPaths;
use crate::ui;

const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/CrystalVibe28/GameSave-SyncTool/releases/latest";
const ASSET_NAME: &str = "savehub-cli-linux-amd64.tar.gz";
const USER_AGENT: &str = concat!("savehub-cli/", env!("CARGO_PKG_VERSION"));
const MAX_JSON_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;
const MAX_BINARY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestRelease {
    pub version: String,
    pub tag_name: String,
    pub asset_size: u64,
    pub digest_hex: String,
    pub download_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CheckReport {
    current_version: String,
    latest_version: String,
    update_available: bool,
    digest: String,
    daemon_running: bool,
}

/// 執行 `savehub update` 或 `savehub update --check`。
pub fn run(global: &GlobalOptions, check_only: bool) -> Result<(), CliError> {
    require_linux_amd64()?;
    let daemon_running = daemon_is_running(global)?;
    let latest = fetch_latest_release()?;
    let current = parse_stable_version(CURRENT_VERSION).map_err(CliError::general)?;
    let remote = parse_stable_version(&latest.version).map_err(CliError::general)?;
    let update_available = remote > current;
    let report = CheckReport {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: latest.version.clone(),
        update_available,
        digest: format!("sha256:{}", latest.digest_hex),
        daemon_running,
    };

    if check_only {
        return print_check(global, &report);
    }
    if !update_available {
        return print_up_to_date(global, &report);
    }
    if daemon_running {
        return Err(CliError::action_required(
            "savehubd 正在運作，尚未替換執行檔。請先執行 `savehub daemon stop` 或 `systemctl --user stop savehubd`，再重新執行 `savehub update`。",
        ));
    }

    let install_dir = install_dir_from_current_exe()?;
    apply_update(&latest, &install_dir)?;
    print_updated(global, &report, &install_dir)
}

fn print_check(global: &GlobalOptions, report: &CheckReport) -> Result<(), CliError> {
    if global.json {
        return ui::print_json(&json!({
            "checked": true,
            "updated": false,
            "currentVersion": report.current_version,
            "latestVersion": report.latest_version,
            "updateAvailable": report.update_available,
            "asset": ASSET_NAME,
            "digest": report.digest,
            "daemonRunning": report.daemon_running,
        }));
    }
    println!("目前版本：{}", report.current_version);
    println!("最新穩定版：{}", report.latest_version);
    if report.update_available {
        println!("有可用更新。請先停止 savehubd，再執行 `savehub update`。");
    } else if parse_stable_version(&report.latest_version).ok() < parse_stable_version(&report.current_version).ok() {
        println!("本機版本新於 GitHub 最新穩定版，不會降級。");
    } else {
        println!("已是最新穩定版。");
    }
    if report.daemon_running {
        println!("savehubd 正在運作；實際更新前須先停止它。");
    }
    Ok(())
}

fn print_up_to_date(global: &GlobalOptions, report: &CheckReport) -> Result<(), CliError> {
    if global.json {
        return ui::print_json(&json!({
            "checked": true,
            "updated": false,
            "currentVersion": report.current_version,
            "latestVersion": report.latest_version,
            "updateAvailable": false,
            "asset": ASSET_NAME,
            "digest": report.digest,
            "daemonRunning": report.daemon_running,
        }));
    }
    if parse_stable_version(&report.latest_version).ok() < parse_stable_version(&report.current_version).ok() {
        println!(
            "本機版本 {} 新於 GitHub 最新穩定版 {}，不會降級。",
            report.current_version, report.latest_version
        );
    } else {
        println!("已是最新穩定版 {}，沒有替換執行檔。", report.current_version);
    }
    Ok(())
}

fn print_updated(global: &GlobalOptions, report: &CheckReport, install_dir: &Path) -> Result<(), CliError> {
    if global.json {
        return ui::print_json(&json!({
            "checked": true,
            "updated": true,
            "currentVersion": report.current_version,
            "latestVersion": report.latest_version,
            "updateAvailable": true,
            "asset": ASSET_NAME,
            "digest": report.digest,
            "daemonRunning": false,
            "installDir": install_dir.display().to_string(),
        }));
    }
    println!(
        "已將 {} 與同目錄的 savehubd 更新為 {}。",
        install_dir.join("savehub").display(),
        report.latest_version
    );
    println!("若使用 systemd，請執行 `systemctl --user start savehubd` 重新啟動常駐同步。");
    Ok(())
}

fn require_linux_amd64() -> Result<(), CliError> {
    if !cfg!(target_os = "linux") {
        return Err(CliError::general("savehub update 僅支援 Linux"));
    }
    if env::consts::ARCH != "x86_64" {
        return Err(CliError::general(format!(
            "目前架構是 {}，Linux 更新只提供 x86_64 的 {ASSET_NAME}",
            env::consts::ARCH
        )));
    }
    Ok(())
}

fn daemon_is_running(global: &GlobalOptions) -> Result<bool, CliError> {
    if savehubd_process_running() {
        return Ok(true);
    }
    let paths = DataPaths::resolve(global.data_dir.as_deref()).map_err(CliError::general)?;
    let socket = paths.daemon_socket_path().map_err(CliError::general)?;
    match std::os::unix::net::UnixStream::connect(&socket) {
        Ok(_) => Ok(true),
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => Ok(false),
        Err(e) => Err(CliError::general(format!(
            "無法確認 savehubd 是否正在運作（{}）：{e}",
            socket.display()
        ))),
    }
}

fn savehubd_process_running() -> bool {
    let Ok(uid) = current_uid() else {
        return false;
    };
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str() else {
            continue;
        };
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let comm = fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
        if comm.trim() != "savehubd" {
            continue;
        }
        if process_uid(&entry.path()) == Some(uid) {
            return true;
        }
    }
    false
}

fn current_uid() -> Result<u32, CliError> {
    let status =
        fs::read_to_string("/proc/self/status").map_err(|e| CliError::general(format!("無法讀取目前使用者：{e}")))?;
    parse_status_uid(&status).ok_or_else(|| CliError::general("無法判斷目前使用者"))
}

fn process_uid(proc_dir: &Path) -> Option<u32> {
    let status = fs::read_to_string(proc_dir.join("status")).ok()?;
    parse_status_uid(&status)
}

fn parse_status_uid(status: &str) -> Option<u32> {
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("Uid:") else {
            continue;
        };
        return rest.split_whitespace().next()?.parse().ok();
    }
    None
}

fn fetch_latest_release() -> Result<LatestRelease, CliError> {
    let agent = update_agent();
    let body = https_get(
        &agent,
        LATEST_RELEASE_URL,
        "application/vnd.github+json",
        MAX_JSON_BYTES,
    )?;
    parse_latest_release(&body)
}

fn update_agent() -> Agent {
    Agent::config_builder()
        .https_only(true)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .timeout_global(Some(Duration::from_secs(180)))
        .user_agent(USER_AGENT)
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

fn https_get(agent: &Agent, url: &str, accept: &str, limit: u64) -> Result<Vec<u8>, CliError> {
    let mut current = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        validate_https_url(&current)?;
        let response = agent
            .get(&current)
            .header("Accept", accept)
            .header("X-GitHub-Api-Version", "2022-11-28")
            .call()
            .map_err(|e| CliError::offline(format!("無法連線到 GitHub：{e}")))?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| CliError::general("GitHub 轉址缺少 Location"))?;
            current = resolve_redirect(&current, location)?;
            continue;
        }
        if status == 404 {
            return Err(CliError::general("找不到 GitHub 最新穩定版或指定資產"));
        }
        if !(200..300).contains(&status) {
            return Err(CliError::offline(format!("GitHub 回應 HTTP {status}")));
        }
        let mut reader = response.into_body().into_reader();
        return read_limited(&mut reader, limit);
    }
    Err(CliError::general("GitHub 轉址次數過多"))
}

fn download_asset(url: &str, expected_size: u64, expected_digest: &str, dest: &Path) -> Result<(), CliError> {
    if expected_size == 0 || expected_size > MAX_ASSET_BYTES {
        return Err(CliError::general(format!("發行資產大小 {expected_size} 超出允許範圍")));
    }
    let agent = update_agent();
    let mut current = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        validate_https_url(&current)?;
        let mut response = agent
            .get(&current)
            .header("Accept", "application/octet-stream")
            .call()
            .map_err(|e| CliError::offline(format!("無法下載更新檔：{e}")))?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| CliError::general("下載轉址缺少 Location"))?;
            current = resolve_redirect(&current, location)?;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(CliError::offline(format!("下載更新檔失敗，HTTP {status}")));
        }
        if let Some(len) = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            && len != expected_size
        {
            return Err(CliError::general(format!(
                "下載大小與 GitHub 登記不符（標頭 {len}，登記 {expected_size}）"
            )));
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dest)
            .map_err(|e| CliError::general(format!("無法建立下載暫存檔：{e}")))?;
        let mut hasher = Sha256::new();
        let mut reader = response.body_mut().with_config().limit(expected_size + 1).reader();
        let mut buf = [0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| CliError::offline(format!("讀取更新檔失敗：{e}")))?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > expected_size {
                let _ = fs::remove_file(dest);
                return Err(CliError::general("下載內容大於 GitHub 登記的資產大小"));
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])
                .map_err(|e| CliError::general(format!("寫入下載暫存檔失敗：{e}")))?;
        }
        file.sync_all()
            .map_err(|e| CliError::general(format!("無法同步下載暫存檔：{e}")))?;
        if written != expected_size {
            let _ = fs::remove_file(dest);
            return Err(CliError::general(format!(
                "下載大小與 GitHub 登記不符（實際 {written}，登記 {expected_size}）"
            )));
        }
        let actual = hex_digest(&hasher.finalize());
        if actual != expected_digest {
            let _ = fs::remove_file(dest);
            return Err(CliError::general(
                "下載檔的 SHA-256 與 GitHub 提供的 digest 不符，已丟棄暫存檔",
            ));
        }
        return Ok(());
    }
    Err(CliError::general("下載轉址次數過多"))
}

fn read_limited(reader: &mut impl Read, limit: u64) -> Result<Vec<u8>, CliError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| CliError::offline(format!("讀取 GitHub 回應失敗：{e}")))?;
        if n == 0 {
            break;
        }
        if buf.len() as u64 + n as u64 > limit {
            return Err(CliError::general("GitHub 回應超過允許大小"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

fn parse_latest_release(body: &[u8]) -> Result<LatestRelease, CliError> {
    let release: GithubRelease =
        serde_json::from_slice(body).map_err(|e| CliError::general(format!("無法解析 GitHub Release 回應：{e}")))?;
    if release.draft {
        return Err(CliError::general("最新 Release 仍是草稿，拒絕更新"));
    }
    if release.prerelease {
        return Err(CliError::general("最新 Release 是預發行版本，只接受穩定版"));
    }
    let version = parse_release_tag(&release.tag_name)?;
    let mut matched = release.assets.into_iter().filter(|a| a.name == ASSET_NAME);
    let asset = matched
        .next()
        .ok_or_else(|| CliError::general(format!("最新穩定版沒有資產 {ASSET_NAME}")))?;
    if matched.next().is_some() {
        return Err(CliError::general(format!("最新穩定版有多個同名資產 {ASSET_NAME}")));
    }
    if asset.state != "uploaded" {
        return Err(CliError::general(format!(
            "資產 {ASSET_NAME} 狀態不是 uploaded（{}）",
            asset.state
        )));
    }
    let digest_hex = parse_sha256_digest(asset.digest.as_deref())?;
    validate_https_url(&asset.browser_download_url)?;
    if asset.size == 0 || asset.size > MAX_ASSET_BYTES {
        return Err(CliError::general(format!("資產大小 {} 超出允許範圍", asset.size)));
    }
    Ok(LatestRelease {
        version,
        tag_name: release.tag_name,
        asset_size: asset.size,
        digest_hex,
        download_url: asset.browser_download_url,
    })
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

fn parse_release_tag(tag: &str) -> Result<String, CliError> {
    let version = tag
        .strip_prefix('v')
        .ok_or_else(|| CliError::general(format!("發行標籤「{tag}」必須是 v 加上穩定版號")))?;
    parse_stable_version(version).map_err(CliError::general)?;
    if tag != format!("v{version}") {
        return Err(CliError::general(format!("發行標籤「{tag}」格式不嚴格")));
    }
    Ok(version.to_string())
}

fn parse_stable_version(raw: &str) -> Result<(u64, u64, u64), String> {
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.len() != 3 {
        return Err(format!("版本號「{raw}」必須是 MAJOR.MINOR.PATCH"));
    }
    let mut nums = [0u64; 3];
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("版本號「{raw}」含有非數字"));
        }
        if part.len() > 1 && part.starts_with('0') {
            return Err(format!("版本號「{raw}」不可有前導零"));
        }
        nums[i] = part.parse().map_err(|_| format!("版本號「{raw}」超出範圍"))?;
    }
    Ok((nums[0], nums[1], nums[2]))
}

fn parse_sha256_digest(digest: Option<&str>) -> Result<String, CliError> {
    let raw = digest
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CliError::general("GitHub 未提供資產 digest，拒絕在無法校驗時更新"))?;
    let hex = raw
        .strip_prefix("sha256:")
        .ok_or_else(|| CliError::general(format!("資產 digest 不是 sha256：「{raw}」")))?;
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(CliError::general("資產 digest 的 SHA-256 格式不正確"));
    }
    Ok(hex.to_string())
}

fn validate_https_url(url: &str) -> Result<(), CliError> {
    let uri: ureq::http::Uri = url
        .parse()
        .map_err(|_| CliError::general(format!("網址格式錯誤：{url}")))?;
    if uri.scheme_str() != Some("https") {
        return Err(CliError::general(format!("只允許 HTTPS 網址：{url}")));
    }
    if uri
        .authority()
        .is_some_and(|a| a.as_str().contains('@') || a.port_u16().is_some_and(|p| p != 443))
    {
        return Err(CliError::general("更新網址不可含帳密或非 443 埠"));
    }
    let host = uri
        .host()
        .ok_or_else(|| CliError::general(format!("網址缺少主機名稱：{url}")))?;
    if !allowed_update_host(host) {
        return Err(CliError::general(format!("更新網址主機不在允許清單：{host}")));
    }
    Ok(())
}

fn allowed_update_host(host: &str) -> bool {
    host == "github.com"
        || host == "api.github.com"
        || host == "githubusercontent.com"
        || host.ends_with(".githubusercontent.com")
}

fn resolve_redirect(current: &str, location: &str) -> Result<String, CliError> {
    let next = if location.starts_with("https://") {
        location.to_string()
    } else if location.starts_with('/') {
        let uri: ureq::http::Uri = current.parse().map_err(|_| CliError::general("目前網址無法解析"))?;
        format!(
            "https://{}{location}",
            uri.host().ok_or_else(|| CliError::general("目前網址缺少主機"))?
        )
    } else {
        return Err(CliError::general(format!("拒絕非 HTTPS 轉址：{location}")));
    };
    validate_https_url(&next)?;
    Ok(next)
}

fn apply_update(latest: &LatestRelease, install_dir: &Path) -> Result<(), CliError> {
    ensure_install_dir(install_dir)?;
    let _lock = UpdateLock::acquire(install_dir)?;
    let staging = private_staging_dir(install_dir)?;
    let archive_path = staging.path().join(ASSET_NAME);
    download_asset(
        &latest.download_url,
        latest.asset_size,
        &latest.digest_hex,
        &archive_path,
    )?;
    let extracted = extract_linux_cli_archive(&archive_path, staging.path())?;
    install_extracted(install_dir, staging.path(), &extracted)
}

fn install_dir_from_current_exe() -> Result<PathBuf, CliError> {
    let exe = env::current_exe().map_err(|e| CliError::general(format!("無法取得目前執行檔路徑：{e}")))?;
    let resolved = fs::canonicalize(&exe).unwrap_or(exe);
    let name = resolved
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| CliError::general("目前執行檔名稱無效"))?;
    if name != "savehub" {
        return Err(CliError::general(
            "只能從名為 savehub 的執行檔更新同目錄的 savehub 與 savehubd",
        ));
    }
    resolved
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| CliError::general("無法判斷執行檔所在目錄"))
}

fn ensure_install_dir(dir: &Path) -> Result<(), CliError> {
    let meta = fs::symlink_metadata(dir).map_err(|e| CliError::general(format!("無法讀取安裝目錄：{e}")))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(CliError::general("安裝目錄必須是實際目錄，不可為符號連結"));
    }
    Ok(())
}

#[derive(Debug)]
struct UpdateLock {
    _dir: File,
}

impl UpdateLock {
    fn acquire(install_dir: &Path) -> Result<Self, CliError> {
        let dir =
            File::open(install_dir).map_err(|e| CliError::general(format!("無法開啟安裝目錄以取得更新鎖：{e}")))?;
        let rc = unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            let busy = err.kind() == io::ErrorKind::WouldBlock
                || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN);
            if busy {
                return Err(CliError::action_required(
                    "另一個 savehub update 正在替換這個目錄的執行檔，已拒絕同時更新。",
                ));
            }
            return Err(CliError::general(format!("無法鎖定安裝目錄：{err}")));
        }
        Ok(Self { _dir: dir })
    }
}

fn private_staging_dir(install_dir: &Path) -> Result<tempfile::TempDir, CliError> {
    let staging = tempfile::Builder::new()
        .prefix(".savehub-update-")
        .tempdir_in(install_dir)
        .map_err(|e| CliError::general(format!("無法在安裝目錄建立暫存目錄：{e}")))?;
    fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o700))
        .map_err(|e| CliError::general(format!("無法設定暫存目錄權限：{e}")))?;
    let meta = fs::symlink_metadata(staging.path()).map_err(|e| CliError::general(format!("無法檢查暫存目錄：{e}")))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(CliError::general("暫存目錄必須是實際目錄"));
    }
    Ok(staging)
}

#[derive(Debug)]
struct ExtractedBins {
    savehub: PathBuf,
    savehubd: PathBuf,
}

fn extract_linux_cli_archive(archive: &Path, dest_dir: &Path) -> Result<ExtractedBins, CliError> {
    let file = File::open(archive).map_err(|e| CliError::general(format!("無法開啟已校驗的壓縮檔：{e}")))?;
    let decoder = GzDecoder::new(file);
    let limited = decoder.take(MAX_DECOMPRESSED_BYTES + 1);
    extract_tar_binaries(limited, dest_dir)
}

fn extract_tar_binaries(reader: impl Read, dest_dir: &Path) -> Result<ExtractedBins, CliError> {
    let mut archive = tar::Archive::new(reader);
    archive.set_overwrite(false);
    archive.set_preserve_permissions(false);
    archive.set_unpack_xattrs(false);
    let mut savehub = None;
    let mut savehubd = None;
    let mut saw_service = false;
    let entries = archive
        .entries()
        .map_err(|e| CliError::general(format!("無法讀取更新包：{e}")))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| CliError::general(format!("更新包項目無法讀取：{e}")))?;
        let entry_type = entry.header().entry_type();
        if matches!(
            entry_type,
            EntryType::XHeader | EntryType::XGlobalHeader | EntryType::GNULongName | EntryType::GNULongLink
        ) {
            continue;
        }
        if !entry_type.is_file() {
            return Err(CliError::general(format!(
                "更新包含有不允許的項目類型：{}",
                entry
                    .path()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| "?".into())
            )));
        }
        let path = entry
            .path()
            .map_err(|e| CliError::general(format!("更新包路徑無效：{e}")))?;
        let name = path
            .to_str()
            .ok_or_else(|| CliError::general("更新包路徑不是有效 UTF-8"))?;
        let base = allowed_archive_name(name)?.to_string();
        let size = entry.size();
        if size > MAX_BINARY_BYTES || (base != "savehubd.service" && size == 0) {
            return Err(CliError::general(format!("{base} 大小不合法")));
        }
        let mut data = Vec::new();
        entry
            .by_ref()
            .take(MAX_BINARY_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(|e| CliError::general(format!("無法讀取更新包中的 {base}：{e}")))?;
        if data.len() as u64 != size {
            return Err(CliError::general(format!("{base} 內容長度與 tar 標頭不符")));
        }
        match base.as_str() {
            "savehubd.service" => {
                if saw_service {
                    return Err(CliError::general("更新包重複包含 savehubd.service"));
                }
                saw_service = true;
            }
            "savehub" => {
                if savehub.is_some() {
                    return Err(CliError::general("更新包重複包含 savehub"));
                }
                savehub = Some(write_extracted_binary(dest_dir, "savehub", &data)?);
            }
            "savehubd" => {
                if savehubd.is_some() {
                    return Err(CliError::general("更新包重複包含 savehubd"));
                }
                savehubd = Some(write_extracted_binary(dest_dir, "savehubd", &data)?);
            }
            _ => unreachable!(),
        }
    }
    let savehub = savehub.ok_or_else(|| CliError::general("更新包缺少 savehub"))?;
    let savehubd = savehubd.ok_or_else(|| CliError::general("更新包缺少 savehubd"))?;
    Ok(ExtractedBins { savehub, savehubd })
}

fn allowed_archive_name(name: &str) -> Result<&str, CliError> {
    let trimmed = name.strip_prefix("./").unwrap_or(name);
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed == "."
        || trimmed == ".."
        || Path::new(trimmed).is_absolute()
    {
        return Err(CliError::general(format!("更新包含有不安全路徑：{name}")));
    }
    match trimmed {
        "savehub" | "savehubd" | "savehubd.service" => Ok(trimmed),
        other => Err(CliError::general(format!("更新包含有未預期的檔案：{other}"))),
    }
}

fn write_extracted_binary(dir: &Path, name: &str, data: &[u8]) -> Result<PathBuf, CliError> {
    if data.is_empty() || data.len() as u64 > MAX_BINARY_BYTES {
        return Err(CliError::general(format!("{name} 大小不合法")));
    }
    verify_linux_amd64_elf(name, data)?;
    let path = dir.join(name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&path)
        .map_err(|e| CliError::general(format!("無法寫入解壓後的 {name}：{e}")))?;
    file.write_all(data)
        .map_err(|e| CliError::general(format!("無法寫入解壓後的 {name}：{e}")))?;
    file.sync_all()
        .map_err(|e| CliError::general(format!("無法同步解壓後的 {name}：{e}")))?;
    Ok(path)
}

fn verify_linux_amd64_elf(name: &str, data: &[u8]) -> Result<(), CliError> {
    if data.len() < 20 || data[0..4] != [0x7f, b'E', b'L', b'F'] {
        return Err(CliError::general(format!("{name} 不是 ELF 執行檔")));
    }
    if data[4] != 2 || data[5] != 1 {
        return Err(CliError::general(format!("{name} 不是 64 位元小端序 ELF")));
    }
    let machine = u16::from_le_bytes([data[18], data[19]]);
    if machine != 62 {
        return Err(CliError::general(format!("{name} 不是 x86_64 執行檔")));
    }
    Ok(())
}

#[cfg(test)]
fn install_binaries(install_dir: &Path, staging_dir: &Path) -> Result<(), CliError> {
    let _lock = UpdateLock::acquire(install_dir)?;
    let extracted = ExtractedBins {
        savehub: staging_dir.join("savehub"),
        savehubd: staging_dir.join("savehubd"),
    };
    install_extracted(install_dir, staging_dir, &extracted)
}

fn install_extracted(install_dir: &Path, staging_dir: &Path, extracted: &ExtractedBins) -> Result<(), CliError> {
    ensure_install_dir(install_dir)?;
    ensure_private_staging(staging_dir, install_dir)?;
    let dest_cli = install_dir.join("savehub");
    let dest_daemon = install_dir.join("savehubd");
    reject_unsafe_target(&dest_cli)?;
    reject_unsafe_target(&dest_daemon)?;
    reject_unsafe_source(&extracted.savehub)?;
    reject_unsafe_source(&extracted.savehubd)?;
    chmod_exec(&extracted.savehub)?;
    chmod_exec(&extracted.savehubd)?;

    let backup_cli = hard_link_backup(&dest_cli, &staging_dir.join("savehub.bak"))?;
    if let Err(err) = fs::rename(&extracted.savehub, &dest_cli) {
        return Err(CliError::general(format!("無法替換 savehub：{err}")));
    }

    let backup_daemon = match hard_link_backup(&dest_daemon, &staging_dir.join("savehubd.bak")) {
        Ok(path) => path,
        Err(err) => {
            restore_from_backup(&backup_cli, &dest_cli)?;
            return Err(err);
        }
    };
    if let Err(err) = fs::rename(&extracted.savehubd, &dest_daemon) {
        restore_from_backup(&backup_daemon, &dest_daemon)?;
        restore_from_backup(&backup_cli, &dest_cli)?;
        return Err(CliError::general(format!(
            "無法替換 savehubd，已嘗試還原原本的 savehub：{err}"
        )));
    }

    sync_dir(install_dir)?;
    Ok(())
}

fn ensure_private_staging(staging_dir: &Path, install_dir: &Path) -> Result<(), CliError> {
    let staging_meta =
        fs::symlink_metadata(staging_dir).map_err(|e| CliError::general(format!("無法讀取暫存目錄：{e}")))?;
    if !staging_meta.is_dir() || staging_meta.file_type().is_symlink() {
        return Err(CliError::general("暫存路徑必須是實際目錄"));
    }
    let staging_canon =
        fs::canonicalize(staging_dir).map_err(|e| CliError::general(format!("無法解析暫存目錄：{e}")))?;
    let install_canon =
        fs::canonicalize(install_dir).map_err(|e| CliError::general(format!("無法解析安裝目錄：{e}")))?;
    if staging_canon.parent() != Some(install_canon.as_path()) {
        return Err(CliError::general("暫存目錄必須位於安裝目錄內"));
    }
    Ok(())
}

fn reject_unsafe_source(path: &Path) -> Result<(), CliError> {
    let meta =
        fs::symlink_metadata(path).map_err(|e| CliError::general(format!("找不到已解壓的 {}：{e}", path.display())))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(CliError::general(format!(
            "暫存執行檔必須是一般檔案：{}",
            path.display()
        )));
    }
    Ok(())
}

fn chmod_exec(path: &Path) -> Result<(), CliError> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .map_err(|e| CliError::general(format!("無法設定 {} 權限：{e}", path.display())))?;
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|e| CliError::general(format!("無法同步 {}：{e}", path.display())))
}

fn hard_link_backup(dest: &Path, backup: &Path) -> Result<Option<PathBuf>, CliError> {
    match fs::symlink_metadata(dest) {
        Ok(_) => {
            fs::hard_link(dest, backup).map_err(|e| {
                CliError::general(format!(
                    "無法以 hard link 備份 {}：{e}。原路徑維持不變。",
                    dest.display()
                ))
            })?;
            Ok(Some(backup.to_path_buf()))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(CliError::general(format!("無法檢查 {}：{e}", dest.display()))),
    }
}

fn restore_from_backup(backup: &Option<PathBuf>, dest: &Path) -> Result<(), CliError> {
    let Some(backup) = backup else {
        if dest.exists() {
            fs::remove_file(dest)
                .map_err(|e| CliError::general(format!("無法移除未完成的 {}：{e}", dest.display())))?;
        }
        return Ok(());
    };
    fs::rename(backup, dest)
        .map_err(|e| CliError::general(format!("無法把 {} 還原回 {}：{e}", backup.display(), dest.display())))
}

fn reject_unsafe_target(path: &Path) -> Result<(), CliError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(CliError::general(format!("拒絕覆寫符號連結：{}", path.display())));
            }
            if !meta.is_file() {
                return Err(CliError::general(format!("安裝目標不是一般檔案：{}", path.display())));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CliError::general(format!("無法檢查 {}：{e}", path.display()))),
    }
}

fn sync_dir(dir: &Path) -> Result<(), CliError> {
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| CliError::general(format!("無法同步安裝目錄：{e}")))
}

fn hex_digest(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::{Cursor, Write};

    fn sample_release_json(digest: &str, url: &str, tag: &str, prerelease: bool) -> Vec<u8> {
        json!({
            "tag_name": tag,
            "draft": false,
            "prerelease": prerelease,
            "assets": [{
                "name": ASSET_NAME,
                "state": "uploaded",
                "size": 12,
                "digest": digest,
                "browser_download_url": url
            }]
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn parses_strict_stable_versions_and_tags() {
        assert_eq!(parse_stable_version("0.0.2").unwrap(), (0, 0, 2));
        assert_eq!(parse_release_tag("v1.2.3").unwrap(), "1.2.3");
        for bad in ["v0.0.2", "0.0", "0.0.2-rc1", "01.0.0", "0.0.2.0", ""] {
            assert!(parse_stable_version(bad).is_err(), "{bad}");
        }
        for bad in ["0.0.2", "v0.0.2-beta", "v01.0.0", "v0.0"] {
            assert!(parse_release_tag(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn requires_github_sha256_digest_and_https_asset() {
        let ok = sample_release_json(
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "https://github.com/CrystalVibe28/GameSave-SyncTool/releases/download/v0.0.3/savehub-cli-linux-amd64.tar.gz",
            "v0.0.3",
            false,
        );
        let parsed = parse_latest_release(&ok).unwrap();
        assert_eq!(parsed.version, "0.0.3");
        assert_eq!(parsed.digest_hex.len(), 64);

        let missing = sample_release_json(
            "",
            "https://github.com/CrystalVibe28/GameSave-SyncTool/releases/download/v0.0.3/savehub-cli-linux-amd64.tar.gz",
            "v0.0.3",
            false,
        );
        assert!(parse_latest_release(&missing).unwrap_err().message.contains("digest"));

        let http = sample_release_json(
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "http://github.com/CrystalVibe28/GameSave-SyncTool/releases/download/v0.0.3/savehub-cli-linux-amd64.tar.gz",
            "v0.0.3",
            false,
        );
        assert!(parse_latest_release(&http).unwrap_err().message.contains("HTTPS"));

        let pre = sample_release_json(
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "https://github.com/CrystalVibe28/GameSave-SyncTool/releases/download/v0.0.3/savehub-cli-linux-amd64.tar.gz",
            "v0.0.3",
            true,
        );
        assert!(parse_latest_release(&pre).unwrap_err().message.contains("預發行"));
    }

    #[test]
    fn rejects_http_redirects_and_unknown_hosts() {
        assert!(validate_https_url("https://objects.githubusercontent.com/foo").is_ok());
        assert!(validate_https_url("https://evil.example/foo").is_err());
        assert!(resolve_redirect("https://github.com/a", "http://github.com/b").is_err());
        assert!(resolve_redirect("https://github.com/a", "https://evil.example/b").is_err());
        assert_eq!(
            resolve_redirect("https://github.com/a", "/CrystalVibe28/x").unwrap(),
            "https://github.com/CrystalVibe28/x"
        );
    }

    #[test]
    fn extracts_only_expected_linux_amd64_binaries() {
        let dir = tempfile::tempdir().unwrap();
        let tar = tar_with(&[
            ("savehub", &fake_elf(), tar::EntryType::Regular),
            ("savehubd", &fake_elf(), tar::EntryType::Regular),
            ("savehubd.service", b"[Unit]\n", tar::EntryType::Regular),
        ]);
        let extracted = extract_tar_binaries(Cursor::new(tar), dir.path()).unwrap();
        assert!(extracted.savehub.ends_with("savehub"));
        assert!(extracted.savehubd.ends_with("savehubd"));
        assert_eq!(fs::read(extracted.savehub).unwrap(), fake_elf());
    }

    #[test]
    fn rejects_path_traversal_links_and_wrong_arch() {
        let dir = tempfile::tempdir().unwrap();
        let traversal = raw_tar_with_name("../savehub", &fake_elf());
        assert!(extract_tar_binaries(Cursor::new(traversal), dir.path()).is_err());

        let symlink = tar_with_link("savehub", "target", tar::EntryType::Symlink);
        assert!(extract_tar_binaries(Cursor::new(symlink), dir.path()).is_err());

        let mut elf = fake_elf();
        elf[18] = 3; // EM_386
        let wrong = tar_with(&[
            ("savehub", &elf, tar::EntryType::Regular),
            ("savehubd", &fake_elf(), tar::EntryType::Regular),
        ]);
        assert!(
            extract_tar_binaries(Cursor::new(wrong), dir.path())
                .unwrap_err()
                .message
                .contains("x86_64")
        );
    }

    #[test]
    fn install_replaces_both_binaries_and_keeps_original_paths() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("savehub"), b"old-cli").unwrap();
        fs::write(dir.path().join("savehubd"), b"old-daemon").unwrap();
        let staging = dir.path().join("stage");
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("savehub"), fake_elf()).unwrap();
        fs::write(staging.join("savehubd"), fake_elf()).unwrap();
        install_binaries(dir.path(), &staging).unwrap();
        assert_eq!(fs::read(dir.path().join("savehub")).unwrap(), fake_elf());
        assert_eq!(fs::read(dir.path().join("savehubd")).unwrap(), fake_elf());
        assert!(dir.path().join("savehub").is_file());
        assert!(dir.path().join("savehubd").is_file());

        let blocked = dir.path().join("savehubd");
        fs::remove_file(&blocked).unwrap();
        fs::create_dir(&blocked).unwrap();
        fs::write(staging.join("savehub"), fake_elf()).unwrap();
        fs::write(staging.join("savehubd"), fake_elf()).unwrap();
        let err = install_binaries(dir.path(), &staging).unwrap_err();
        assert!(err.message.contains("不是一般檔案"));
        assert_eq!(fs::read(dir.path().join("savehub")).unwrap(), fake_elf());
        assert!(dir.path().join("savehub").exists());
    }

    #[test]
    fn refuses_concurrent_updates_of_the_same_directory() {
        let dir = tempfile::tempdir().unwrap();
        let held = UpdateLock::acquire(dir.path()).unwrap();
        let err = UpdateLock::acquire(dir.path()).unwrap_err();
        assert_eq!(err.code, crate::cli::exit_code::ACTION_REQUIRED);
        assert!(err.message.contains("同時更新"));
        drop(held);
        UpdateLock::acquire(dir.path()).unwrap();
    }

    #[test]
    fn gzip_roundtrip_extracts_release_layout() {
        let dir = tempfile::tempdir().unwrap();
        let tar = tar_with(&[
            ("savehub", &fake_elf(), tar::EntryType::Regular),
            ("savehubd", &fake_elf(), tar::EntryType::Regular),
            ("savehubd.service", b"unit", tar::EntryType::Regular),
        ]);
        let archive = dir.path().join(ASSET_NAME);
        let mut encoder = GzEncoder::new(File::create(&archive).unwrap(), Compression::default());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap();
        let extracted = extract_linux_cli_archive(&archive, dir.path()).unwrap();
        assert!(extracted.savehub.exists());
        assert!(extracted.savehubd.exists());
    }

    fn fake_elf() -> Vec<u8> {
        let mut data = vec![0u8; 64];
        data[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        data[4] = 2;
        data[5] = 1;
        data[18] = 62;
        data[19] = 0;
        data
    }

    fn tar_with(entries: &[(&str, &[u8], tar::EntryType)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, data, entry_type) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_entry_type(*entry_type);
            header.set_cksum();
            builder.append_data(&mut header, *name, *data).unwrap();
        }
        builder.into_inner().unwrap()
    }

    fn tar_with_link(name: &str, target: &str, entry_type: tar::EntryType) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o777);
        header.set_entry_type(entry_type);
        builder.append_link(&mut header, name, target).unwrap();
        builder.into_inner().unwrap()
    }

    /// 產生含 `..` 的惡意 tar；`tar` crate 的 Builder 會拒絕這種路徑。
    fn raw_tar_with_name(name: &str, data: &[u8]) -> Vec<u8> {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[156] = b'0';
        let size = format!("{:011o}", data.len());
        header[124..135].copy_from_slice(size.as_bytes());
        header[257..262].copy_from_slice(b"ustar");
        let mut sum = 0u32;
        for (i, byte) in header.iter().enumerate() {
            sum += if (148..156).contains(&i) { 32 } else { *byte as u32 };
        }
        let chk = format!("{sum:06o}\0 ");
        header[148..156].copy_from_slice(chk.as_bytes());
        let mut out = header.to_vec();
        out.extend_from_slice(data);
        out.extend(std::iter::repeat(0).take((512 - (data.len() % 512)) % 512));
        out.extend(std::iter::repeat(0).take(1024));
        out
    }
}
