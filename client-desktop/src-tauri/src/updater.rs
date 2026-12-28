//! Windows 選用簽章更新模組（採用官方 `tauri-plugin-updater`）。
//!
//! 只有在建置時透過 Tauri `--config` 覆寫提供受信任 `https://` 更新端點與 minisign 公鑰，
//! 且目標平台為 Windows 時才會啟用；未配置時預設停用，不註冊 updater plugin，不做任何不安全 fallback。
//! 檢查與安裝均由使用者主動觸發並二次確認。安裝時暫停同步引擎直到程序結束，不會中斷存檔寫入。

use std::fmt::Display;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use minisign_verify::PublicKey;
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_updater::{Update, UpdaterBuilder, UpdaterExt};

use crate::App;

type Reply<T> = Result<T, String>;

const SUPPORTED_PLATFORM: bool = cfg!(target_os = "windows");

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 每次等待資料的上限，收到資料就重新計時，因此不限制大型安裝檔的總下載時間。
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// 向一個端點檢查更新的總時間上限；plugin 不會把它套用到下載。
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);

const DISABLED_UNCONFIGURED: &str = "此建置未配置受信任 HTTPS 更新端點與簽章公鑰，已停用簽章更新。";
const DISABLED_UNSUPPORTED_OS: &str = "目前僅在 Windows NSIS 建置提供選用簽章更新。";
const SYNCING_BLOCK_MESSAGE: &str = "目前正在同步、匯出或變更同步設定，請等待完成後再安裝更新。";
const SYNCING_ABORT_MESSAGE: &str = "下載期間開始了新的同步或匯出，已取消安裝與重啟。請等待完成後再試。";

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

/// 依建置期注入的 `plugins.updater` 設定決定是否啟用官方 updater plugin。更新是選用功能，失敗時不可影響啟動。
pub fn init(app: &mut tauri::App) {
    let state = if SUPPORTED_PLATFORM {
        let config = parse_config(app.config().plugins.0.get("updater"));
        start(config, || app.handle().plugin(tauri_plugin_updater::Builder::new().build()))
    } else {
        UpdaterState::disabled(DISABLED_UNSUPPORTED_OS)
    };
    app.manage(state);
}

/// 只有通過檢查的設定才呼叫 `register`。plugin 的解析可能比 `parse_config` 嚴格
/// （例如同一選項以兩種寫法重複出現），此時停用更新，不改用較寬鬆的設定重試。
fn start<E: Display>(config: ConfigState, register: impl FnOnce() -> Result<(), E>) -> UpdaterState {
    match config {
        ConfigState::Configured => match register() {
            Ok(()) => UpdaterState::enabled(),
            Err(e) => UpdaterState::disabled(format!(
                "更新功能無法啟動，已停用簽章更新；同步等其他功能不受影響。請向提供這個安裝檔的人回報：{e}"
            )),
        },
        ConfigState::Unconfigured => UpdaterState::disabled(DISABLED_UNCONFIGURED),
        ConfigState::Invalid(reason) => UpdaterState::disabled(format!("更新設定無效，已停用簽章更新：{reason}")),
    }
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
    // plugin 同時接受 camelCase 與 kebab-case，並且會套用到檢查與下載；日後新增的 dangerous 選項也一併拒絕
    for (key, value) in obj {
        let unsafe_option = key.starts_with("dangerous") || key == "allowDowngrades" || key == "allow-downgrades";
        if unsafe_option && *value != Value::Bool(false) {
            return ConfigState::Invalid(format!("禁止使用不安全的選項 {key}"));
        }
    }
    // 更新清單本身沒有簽章；不核對簽章內的版本，舊安裝檔就能冒充新版
    let signed_version = obj.get("requireSignedVersion").or_else(|| obj.get("require-signed-version"));
    if signed_version != Some(&Value::Bool(true)) {
        return ConfigState::Invalid("必須啟用 requireSignedVersion".into());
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

/// 與 plugin 驗證簽章時的解碼方式相同：Base64 內是 minisign 的 `.pub` 檔。
fn validate_pubkey(raw: &str) -> Result<(), String> {
    let text = STANDARD.decode(raw).ok().and_then(|bytes| String::from_utf8(bytes).ok());
    match text.map(|text| PublicKey::decode(&text)) {
        Some(Ok(_)) => Ok(()),
        _ => Err("簽章公鑰不是有效的 minisign 公鑰".into()),
    }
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

/// 檢查與下載共用的連線限制。`https_only` 也涵蓋轉址，plugin 預設會跟著轉址降為 HTTP，而且沒有逾時。
fn restrict(builder: UpdaterBuilder) -> UpdaterBuilder {
    builder.timeout(CHECK_TIMEOUT).configure_client(|client| {
        client
            .https_only(true)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
    })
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
        syncing: app.engine.pause().is_none(),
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

    let checker = restrict(handle.updater_builder())
        .build()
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
    if app.engine.pause().is_none() {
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

    let engine = app.engine.clone();
    let (update, result) = tauri::async_runtime::spawn_blocking(move || {
        // 安裝程式啟動後 plugin 會直接結束程序，因此暫停到那時為止；安裝失敗才會放開並恢復同步
        let Some(_paused) = engine.pause() else {
            return (update, Err(SYNCING_ABORT_MESSAGE.to_string()));
        };
        // plugin 啟動安裝程式前已清掉通知區圖示等資源，失敗後需要重新啟動才會恢復
        let result = update
            .install(&bytes)
            .map_err(|e| format!("安裝更新失敗，請重新啟動 SaveHub 後再試：{e}"));
        (update, result)
    })
    .await
    .map_err(|e| format!("啟動更新安裝失敗：{e}"))?;

    if result.is_err() {
        updater.pending.lock().unwrap_or_else(|e| e.into_inner()).update = Some(update);
    }
    result
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// minisign 文件的公開範例公鑰，不對應任何 SaveHub 金鑰。
    const SAMPLE_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkKUldRZjZMUkNHQTlpNTNtbFllY080SXpUNTFUR1Bwdld1Y05TQ2gxQ0JNMFFUYUxuNzNZN0dGTzMK";

    fn valid() -> Value {
        json!({
            "pubkey": SAMPLE_PUBKEY,
            "endpoints": ["https://releases.savehub.app/windows/latest.json"],
            "requireSignedVersion": true
        })
    }

    /// 有效設定只改一個欄位後應被拒絕。
    fn assert_rejected(key: &str, value: Value) {
        let mut cfg = valid();
        cfg[key] = value.clone();
        assert!(
            matches!(parse_config(Some(&cfg)), ConfigState::Invalid(_)),
            "應拒絕 {key} = {value}"
        );
    }

    #[test]
    fn unconfigured_updater_stays_disabled() {
        assert_eq!(parse_config(None), ConfigState::Unconfigured);
        assert_eq!(parse_config(Some(&Value::Null)), ConfigState::Unconfigured);
    }

    #[test]
    fn plugin_failure_disables_updates_instead_of_failing_startup() {
        let state = start(ConfigState::Configured, || Err("duplicate field `requireSignedVersion`"));
        assert!(!state.enabled);
        assert!(state.reason.unwrap().contains("duplicate field"), "要向使用者說明原因");

        let state = start(ConfigState::Configured, || Ok::<(), String>(()));
        assert!(state.enabled && state.reason.is_none());
    }

    #[test]
    fn unchecked_config_never_registers_plugin() {
        for config in [ConfigState::Unconfigured, ConfigState::Invalid("不安全".into())] {
            let state = start(config, || -> Result<(), String> { panic!("不可註冊 plugin") });
            assert!(!state.enabled && state.reason.is_some());
        }
    }

    /// 即使 plugin 的設定允許明文，`restrict` 仍要在連線前擋下。
    #[test]
    fn plain_http_is_refused_before_connecting() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().plugins.0.insert(
            "updater".into(),
            json!({
                "pubkey": SAMPLE_PUBKEY,
                "endpoints": [format!("http://{}/latest.json", server.local_addr().unwrap())],
                "dangerousInsecureTransportProtocol": true
            }),
        );
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().build())
            .build(context)
            .unwrap();

        let updater = restrict(app.handle().updater_builder()).build().unwrap();
        assert!(tauri::async_runtime::block_on(updater.check()).is_err());
        let refused = server.accept().expect_err("不可建立明文連線");
        assert_eq!(refused.kind(), std::io::ErrorKind::WouldBlock);
    }

    #[test]
    fn valid_https_and_pubkey_enables_config() {
        assert_eq!(parse_config(Some(&valid())), ConfigState::Configured);
    }

    #[test]
    fn rejects_every_unsafe_option_in_both_spellings() {
        for key in [
            "dangerousInsecureTransportProtocol",
            "dangerous-insecure-transport-protocol",
            "dangerousAcceptInvalidCerts",
            "dangerous-accept-invalid-certs",
            "dangerousAcceptInvalidHostnames",
            "dangerous-accept-invalid-hostnames",
            "allowDowngrades",
            "allow-downgrades",
        ] {
            assert_rejected(key, json!(true));
            // 非布林值不可被當成未啟用
            assert_rejected(key, json!("true"));
            let mut cfg = valid();
            cfg[key] = json!(false);
            assert_eq!(parse_config(Some(&cfg)), ConfigState::Configured);
        }
    }

    #[test]
    fn requires_signed_version() {
        assert_rejected("requireSignedVersion", json!(false));
        assert_rejected("requireSignedVersion", Value::Null);
    }

    #[test]
    fn rejects_invalid_pubkey() {
        for key in [
            "",
            "YOUR_PUBLIC_KEY_BASE64_VALUE_HERE_00",
            // 是 Base64，但內容不是完整的 minisign 公鑰
            "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkKUlc=",
        ] {
            assert_rejected("pubkey", json!(key));
        }
        assert_rejected("pubkey", Value::Null);
    }

    #[test]
    fn rejects_missing_or_untrusted_endpoints() {
        assert_rejected("endpoints", json!([]));
        assert_rejected("endpoints", Value::Null);
        for url in [
            "http://updates.savehub.app/latest.json",
            "https://localhost/latest.json",
            "https://127.0.0.1:8443/latest.json",
            "https://[::1]/latest.json",
            "https://example.com/latest.json",
            "https://releases.example.org/latest.json",
            "https://host.example/latest.json",
            "https://host.invalid/latest.json",
            "https://user:pass@updates.savehub.app/latest.json",
        ] {
            assert_rejected("endpoints", json!([url]));
        }
    }
}
