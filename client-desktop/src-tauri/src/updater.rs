//! Windows 選用簽章更新模組（採用官方 `tauri-plugin-updater`）。
//!
//! 只有在建置時透過 Tauri `--config` 覆寫提供受信任 `https://` 更新端點與 minisign 公鑰，
//! 且目標平台為 Windows 時才會啟用；未配置時預設停用，不註冊 updater plugin，不做任何不安全 fallback。
//! 檢查與安裝均由使用者主動觸發並二次確認，同步操作進行中禁止安裝與重啟。

use std::error::Error as StdError;
use std::sync::{Arc, Mutex};

use savehub_core::engine::{Engine, Status};
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::App;
use crate::auto_sync::Remote;

type Reply<T> = Result<T, String>;

const SUPPORTED_PLATFORM: bool = cfg!(target_os = "windows");

const DISABLED_UNCONFIGURED: &str = "此建置未配置受信任 HTTPS 更新端點與簽章公鑰，已停用簽章更新。";
const DISABLED_UNSUPPORTED_OS: &str = "目前僅在 Windows NSIS 建置提供選用簽章更新。";
const SYNCING_BLOCK_MESSAGE: &str = "目前有遊戲正在同步，請等待同步完成後再安裝更新。";
const SYNCING_ABORT_MESSAGE: &str = "下載期間有遊戲開始同步，已取消安裝與重啟。請等待同步完成後再試。";

#[derive(Debug, PartialEq, Eq)]
enum ConfigState {
    Unconfigured,
    Configured,
    Invalid(String),
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub date: Option<String>,
    pub notes: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterStatus {
    pub supported_platform: bool,
    pub enabled: bool,
    pub current_version: String,
    pub reason: Option<String>,
    pub syncing: bool,
    pub busy: bool,
    pub available: Option<UpdateInfo>,
}

#[derive(Default)]
struct Pending {
    update: Option<Update>,
    busy: bool,
}

pub struct UpdaterState {
    enabled: bool,
    reason: Option<String>,
    pending: Arc<Mutex<Pending>>,
}

struct BusyGuard {
    pending: Arc<Mutex<Pending>>,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).busy = false;
    }
}

impl UpdaterState {
    fn enabled() -> Self {
        Self {
            enabled: true,
            reason: None,
            pending: Arc::new(Mutex::new(Pending::default())),
        }
    }

    fn disabled(reason: impl Into<String>) -> Self {
        Self {
            enabled: false,
            reason: Some(reason.into()),
            pending: Arc::new(Mutex::new(Pending::default())),
        }
    }
}

/// 依建置期注入的 `plugins.updater` 設定決定是否啟用官方 updater plugin。
pub fn init(app: &mut tauri::App) -> Result<(), Box<dyn StdError>> {
    let config = parse_config(app.config().plugins.0.get("updater"));
    if !SUPPORTED_PLATFORM {
        app.manage(UpdaterState::disabled(DISABLED_UNSUPPORTED_OS));
        return Ok(());
    }
    match config {
        ConfigState::Configured => {
            app.handle().plugin(tauri_plugin_updater::Builder::new().build())?;
            app.manage(UpdaterState::enabled());
        }
        ConfigState::Unconfigured => {
            app.manage(UpdaterState::disabled(DISABLED_UNCONFIGURED));
        }
        ConfigState::Invalid(reason) => {
            app.manage(UpdaterState::disabled(format!("更新設定無效，已停用簽章更新：{reason}")));
        }
    }
    Ok(())
}

fn parse_config(raw: Option<&Value>) -> ConfigState {
    let Some(raw) = raw else {
        return ConfigState::Unconfigured;
    };
    if raw.is_null() {
        return ConfigState::Unconfigured;
    }
    let Some(obj) = raw.as_object() else {
        return ConfigState::Invalid("plugins.updater 必須是 JSON 物件".into());
    };
    if obj
        .get("dangerousInsecureTransportProtocol")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return ConfigState::Invalid("禁止啟用不安全的傳輸協定".into());
    }
    let Some(pubkey) = obj.get("pubkey").and_then(Value::as_str) else {
        return ConfigState::Invalid("缺少簽章公鑰 pubkey".into());
    };
    if let Err(err) = validate_pubkey(pubkey) {
        return ConfigState::Invalid(err);
    }
    let Some(items) = obj.get("endpoints").and_then(Value::as_array) else {
        return ConfigState::Invalid("缺少更新端點 endpoints".into());
    };
    if items.is_empty() {
        return ConfigState::Invalid("更新端點清單不可為空".into());
    }
    for item in items {
        let Some(url) = item.as_str() else {
            return ConfigState::Invalid("更新端點必須為字串".into());
        };
        if let Err(err) = validate_https_endpoint(url) {
            return ConfigState::Invalid(err);
        }
    }
    ConfigState::Configured
}

fn validate_pubkey(raw: &str) -> Result<(), String> {
    let key = raw.trim();
    if key.is_empty() || key != raw {
        return Err("簽章公鑰不可為空或含前後空白".into());
    }
    if key.len() < 32 || key.len() % 4 != 0 {
        return Err("簽章公鑰格式不正確".into());
    }
    let upper = key.to_ascii_uppercase();
    for forbidden in ["YOUR_", "REPLACE", "TODO", "EXAMPLE", "DUMMY", "FAKE", "PLACEHOLDER"] {
        if upper.contains(forbidden) {
            return Err("簽章公鑰不可使用預設佔位字串".into());
        }
    }
    let bytes = key.as_bytes();
    let pad = bytes.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 {
        return Err("簽章公鑰 Base64 填充不正確".into());
    }
    let body = &bytes[..bytes.len() - pad];
    if !body
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
    {
        return Err("簽章公鑰不是有效的標準 Base64 編碼".into());
    }
    Ok(())
}

fn validate_https_endpoint(raw: &str) -> Result<(), String> {
    if raw.is_empty() || raw.trim() != raw || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("更新端點不可為空或包含空白字元".into());
    }
    let Some(rest) = raw.strip_prefix("https://") else {
        return Err("更新端點必須使用 https://".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return Err("更新端點缺少主機名稱".into());
    }
    if authority.contains('@') {
        return Err("更新端點不可包含帳號密碼資訊".into());
    }
    let host = extract_host(authority)?;
    if is_disallowed_host(&host) {
        return Err("更新端點不可使用本機位址或範例網域".into());
    }
    Ok(())
}

fn extract_host(authority: &str) -> Result<String, String> {
    if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_bracket.split_once(']') else {
            return Err("更新端點 IPv6 主機格式錯誤".into());
        };
        if ipv6.is_empty() {
            return Err("更新端點主機名稱不可為空".into());
        }
        if !tail.is_empty() {
            let Some(port) = tail.strip_prefix(':') else {
                return Err("更新端點主機連接埠格式錯誤".into());
            };
            validate_port(port)?;
        }
        return Ok(ipv6.to_ascii_lowercase());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if host.is_empty() || host.contains(':') {
        return Err("更新端點主機名稱格式錯誤".into());
    }
    if let Some(port) = port {
        validate_port(port)?;
    }
    Ok(host.to_ascii_lowercase())
}

fn validate_port(port: &str) -> Result<(), String> {
    let parsed: u16 = port.parse().map_err(|_| "更新端點連接埠無效".to_string())?;
    if parsed == 0 {
        return Err("更新端點連接埠無效".into());
    }
    Ok(())
}

fn is_disallowed_host(host: &str) -> bool {
    let trimmed = host.trim_end_matches('.');
    if trimmed.is_empty() {
        return true;
    }
    if matches!(
        trimmed,
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0" | "example.com" | "example.org" | "example.net"
    ) {
        return true;
    }
    trimmed.ends_with(".localhost")
        || trimmed.ends_with(".local")
        || trimmed.ends_with(".example")
        || trimmed.ends_with(".example.com")
        || trimmed.ends_with(".example.org")
        || trimmed.ends_with(".example.net")
        || trimmed.ends_with(".invalid")
        || trimmed.ends_with(".test")
}

fn is_syncing_status(status: Option<&Status>) -> bool {
    matches!(status, Some(Status::Syncing { .. }))
}

fn has_active_sync(engine: &Engine, remote: &Mutex<Remote>) -> bool {
    let remote_ids: Vec<String> = {
        let remote = remote.lock().unwrap_or_else(|e| e.into_inner());
        remote.games.iter().map(|g| g.id.clone()).collect()
    };
    if remote_ids
        .iter()
        .any(|id| is_syncing_status(engine.status(id).as_ref()))
    {
        return true;
    }
    if let Ok(paths) = engine.store.all_paths()
        && paths
            .iter()
            .any(|(id, _)| is_syncing_status(engine.status(id).as_ref()))
    {
        return true;
    }
    false
}

fn summarize(update: &Update) -> UpdateInfo {
    let date = update
        .raw_json
        .get("pub_date")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| update.date.map(|d| d.to_string()));
    let notes = update
        .body
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    UpdateInfo {
        version: update.version.clone(),
        current_version: update.current_version.clone(),
        date,
        notes,
    }
}

#[tauri::command]
pub fn updater_status(
    handle: AppHandle,
    app: State<'_, App>,
    updater: State<'_, UpdaterState>,
) -> UpdaterStatus {
    let pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
    UpdaterStatus {
        supported_platform: SUPPORTED_PLATFORM,
        enabled: updater.enabled,
        current_version: handle.package_info().version.to_string(),
        reason: updater.reason.clone(),
        syncing: has_active_sync(&app.engine, &app.remote),
        busy: pending.busy,
        available: pending.update.as_ref().map(summarize),
    }
}

#[tauri::command]
pub async fn updater_check(
    handle: AppHandle,
    updater: State<'_, UpdaterState>,
) -> Reply<Option<UpdateInfo>> {
    if !updater.enabled {
        return Err(updater
            .reason
            .clone()
            .unwrap_or_else(|| DISABLED_UNCONFIGURED.into()));
    }
    let _guard = {
        let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.busy {
            return Err("正在檢查或安裝更新，請稍候。".into());
        }
        pending.busy = true;
        BusyGuard {
            pending: updater.pending.clone(),
        }
    };

    let checker = handle
        .updater()
        .map_err(|e| format!("無法初始化簽章更新器：{e}"))?;
    let found = checker
        .check()
        .await
        .map_err(|e| format!("檢查更新失敗：{e}"))?;

    if let Some(update) = found {
        validate_https_endpoint(update.download_url.as_str())
            .map_err(|e| format!("更新套件下載網址未通過安全檢查：{e}"))?;
        let info = summarize(&update);
        updater.pending.lock().unwrap_or_else(|e| e.into_inner()).update = Some(update);
        return Ok(Some(info));
    }

    updater.pending.lock().unwrap_or_else(|e| e.into_inner()).update = None;
    Ok(None)
}

#[tauri::command]
pub async fn updater_install(
    app: State<'_, App>,
    updater: State<'_, UpdaterState>,
    version: String,
) -> Reply<()> {
    if !updater.enabled {
        return Err(updater
            .reason
            .clone()
            .unwrap_or_else(|| DISABLED_UNCONFIGURED.into()));
    }
    if has_active_sync(&app.engine, &app.remote) {
        return Err(SYNCING_BLOCK_MESSAGE.into());
    }

    let (update, _guard) = {
        let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.busy {
            return Err("正在檢查或安裝更新，請稍候。".into());
        }
        let matches = pending
            .update
            .as_ref()
            .is_some_and(|u| u.version == version);
        if !matches {
            return Err("找不到對應的待安裝更新，請先重新檢查更新。".into());
        }
        let update = pending.update.take().expect("checked above");
        pending.busy = true;
        (
            update,
            BusyGuard {
                pending: updater.pending.clone(),
            },
        )
    };

    let bytes = match update.download(|_, _| {}, || {}).await {
        Ok(bytes) => bytes,
        Err(e) => {
            updater.pending.lock().unwrap_or_else(|e| e.into_inner()).update = Some(update);
            return Err(format!("下載或驗證更新簽章失敗：{e}"));
        }
    };

    // 下載完成後再次確認沒有同步開始，避免安裝程式在寫入存檔途中關閉 SaveHub。
    if has_active_sync(&app.engine, &app.remote) {
        updater.pending.lock().unwrap_or_else(|e| e.into_inner()).update = Some(update);
        return Err(SYNCING_ABORT_MESSAGE.into());
    }

    let (update, result) = tauri::async_runtime::spawn_blocking(move || {
        let result = update.install(&bytes);
        (update, result)
    })
    .await
    .map_err(|e| format!("啟動更新安裝失敗：{e}"))?;

    if let Err(e) = result {
        updater.pending.lock().unwrap_or_else(|e| e.into_inner()).update = Some(update);
        return Err(format!("安裝更新失敗：{e}"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SAMPLE_BASE64_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkKUlc=";

    #[test]
    fn unconfigured_updater_stays_disabled() {
        assert_eq!(parse_config(None), ConfigState::Unconfigured);
        assert_eq!(parse_config(Some(&Value::Null)), ConfigState::Unconfigured);
    }

    #[test]
    fn valid_https_and_pubkey_enables_config() {
        let cfg = json!({
            "pubkey": SAMPLE_BASE64_PUBKEY,
            "endpoints": ["https://releases.savehub.app/windows/latest.json"]
        });
        assert_eq!(parse_config(Some(&cfg)), ConfigState::Configured);
    }

    #[test]
    fn rejects_http_endpoint_and_insecure_flag() {
        let http_cfg = json!({
            "pubkey": SAMPLE_BASE64_PUBKEY,
            "endpoints": ["http://updates.savehub.app/latest.json"]
        });
        assert!(matches!(parse_config(Some(&http_cfg)), ConfigState::Invalid(_)));

        let insecure_cfg = json!({
            "pubkey": SAMPLE_BASE64_PUBKEY,
            "endpoints": ["https://updates.savehub.app/latest.json"],
            "dangerousInsecureTransportProtocol": true
        });
        assert!(matches!(parse_config(Some(&insecure_cfg)), ConfigState::Invalid(_)));
    }

    #[test]
    fn rejects_placeholder_pubkey_and_local_or_example_hosts() {
        let placeholder_key = json!({
            "pubkey": "YOUR_PUBLIC_KEY_BASE64_VALUE_HERE_00",
            "endpoints": ["https://updates.savehub.app/latest.json"]
        });
        assert!(matches!(parse_config(Some(&placeholder_key)), ConfigState::Invalid(_)));

        for bad_url in [
            "https://localhost/latest.json",
            "https://127.0.0.1:8443/latest.json",
            "https://[::1]/latest.json",
            "https://example.com/latest.json",
            "https://releases.example.org/latest.json",
            "https://host.example/latest.json",
            "https://host.invalid/latest.json",
            "https://user:pass@updates.savehub.app/latest.json",
        ] {
            assert!(
                validate_https_endpoint(bad_url).is_err(),
                "應拒絕不安全或佔位端點：{bad_url}"
            );
        }
    }

    #[test]
    fn detects_syncing_status_guard() {
        assert!(is_syncing_status(Some(&Status::Syncing { done: 1, total: 3 })));
        assert!(!is_syncing_status(Some(&Status::Synced)));
        assert!(!is_syncing_status(None));
    }
}
