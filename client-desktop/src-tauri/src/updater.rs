//! Windows 選用簽章更新模組（採用官方 `tauri-plugin-updater`）。
//!
//! 只有在建置時透過 Tauri `--config` 覆寫提供受信任 `https://` 更新端點與 minisign 公鑰，
//! 且目標平台為 Windows 時才會啟用；未配置時預設停用，不註冊 updater plugin，不做任何不安全 fallback。
//! 手動檢查一律可用；啟動檢查與自動下載由使用者偏好決定，預設關閉。下載完成後仍須明確確認才安裝。
//! 安裝時暫停同步引擎直到程序結束，不會中斷存檔寫入。官方 plugin 會在下載與安裝前驗證 minisign 簽章。

use std::fmt::Display;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use minisign_verify::PublicKey;
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::{Update, UpdaterBuilder, UpdaterExt};

use crate::App;

type Reply<T> = Result<T, String>;

const SUPPORTED_PLATFORM: bool = cfg!(target_os = "windows");

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 每次等待資料的上限，收到資料就重新計時，因此不限制大型安裝檔的總下載時間。
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// 向一個端點檢查更新的總時間上限；plugin 不會把它套用到下載。
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
/// 下載進度事件最少間隔，避免每個資料塊都重繪畫面。
const PROGRESS_EMIT_STEP: u64 = 256 * 1024;

const PREF_CHECK_ON_START: &str = "updater.check_on_start";
const PREF_AUTO_DOWNLOAD: &str = "updater.auto_download";

const DISABLED_UNCONFIGURED: &str = "此建置未配置受信任 HTTPS 更新端點與簽章公鑰，已停用簽章更新。";
const DISABLED_UNSUPPORTED_OS: &str = "目前僅在 Windows NSIS 建置提供選用簽章更新。";
const SYNCING_BLOCK_MESSAGE: &str = "目前正在同步、匯出或變更同步設定，請等待完成後再安裝更新。";
const SYNCING_ABORT_MESSAGE: &str = "安裝前開始了新的同步或匯出，已取消安裝與重啟。請等待完成後再試。";
const NEED_DOWNLOAD_MESSAGE: &str = "請先下載並通過簽章驗證，再確認安裝。";

#[derive(Debug, PartialEq, Eq)]
enum ConfigState {
    Unconfigured,
    Configured,
    Invalid(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading,
    Ready,
    Installing,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::Downloading => "downloading",
            Self::Ready => "ready",
            Self::Installing => "installing",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Prefs {
    check_on_start: bool,
    auto_download: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub date: Option<String>,
    pub notes: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub version: String,
    pub downloaded: u64,
    pub total: Option<u64>,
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
    pub check_on_start: bool,
    pub auto_download: bool,
    pub phase: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub ready_to_install: bool,
    pub last_error: Option<String>,
}

#[derive(Default)]
struct Pending {
    update: Option<Update>,
    bytes: Option<Vec<u8>>,
    busy: bool,
    phase: Phase,
    downloaded: u64,
    total: Option<u64>,
    last_error: Option<String>,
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
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.busy = false;
        if matches!(pending.phase, Phase::Checking | Phase::Downloading | Phase::Installing) {
            pending.phase = if pending.bytes.is_some() { Phase::Ready } else { Phase::Idle };
        }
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
    let enabled = state.enabled;
    app.manage(state);
    if enabled {
        schedule_startup(app.handle().clone());
    }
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

fn pref_enabled(raw: Option<&str>) -> bool {
    raw == Some("1")
}

fn load_prefs(app: &App) -> Prefs {
    Prefs {
        check_on_start: pref_enabled(app.engine.store.setting(PREF_CHECK_ON_START).ok().flatten().as_deref()),
        auto_download: pref_enabled(app.engine.store.setting(PREF_AUTO_DOWNLOAD).ok().flatten().as_deref()),
    }
}

fn save_prefs(app: &App, prefs: Prefs) -> Reply<()> {
    app.engine
        .store
        .set_setting(PREF_CHECK_ON_START, if prefs.check_on_start { "1" } else { "0" })
        .map_err(|e| e.to_string())?;
    app.engine
        .store
        .set_setting(PREF_AUTO_DOWNLOAD, if prefs.auto_download { "1" } else { "0" })
        .map_err(|e| e.to_string())
}

fn ready_to_install(pending: &Pending) -> bool {
    pending.update.is_some() && pending.bytes.is_some()
}

/// 相同版本仍可能換成另一份安裝檔；簽章或下載網址不同時不可沿用舊位元組。
fn same_artifact(current: &Update, next: &Update) -> bool {
    same_release(
        &current.version,
        &current.signature,
        current.download_url.as_str(),
        &next.version,
        &next.signature,
        next.download_url.as_str(),
    )
}

fn same_release(version: &str, signature: &str, url: &str, next_version: &str, next_signature: &str, next_url: &str) -> bool {
    version == next_version && signature == next_signature && url == next_url
}

fn emit_changed(handle: &AppHandle) {
    let _ = handle.emit("updater-changed", ());
}

fn emit_progress(handle: &AppHandle, progress: DownloadProgress) {
    let _ = handle.emit("updater-progress", progress);
}

fn notify(handle: &AppHandle, body: impl Into<String>) {
    let _ = handle.notification().builder().title("SaveHub 更新").body(body.into()).show();
}

fn status_of(handle: &AppHandle, app: &App, updater: &UpdaterState) -> UpdaterStatus {
    let prefs = load_prefs(app);
    let pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
    UpdaterStatus {
        supported_platform: SUPPORTED_PLATFORM,
        enabled: updater.enabled,
        current_version: handle.package_info().version.to_string(),
        reason: updater.reason.clone(),
        syncing: app.engine.pause().is_none(),
        busy: pending.busy,
        available: pending.update.as_ref().map(summarize),
        check_on_start: prefs.check_on_start,
        auto_download: prefs.auto_download,
        phase: pending.phase.as_str().into(),
        downloaded: pending.downloaded,
        total: pending.total,
        ready_to_install: ready_to_install(&pending),
        last_error: pending.last_error.clone(),
    }
}

fn begin_busy(updater: &UpdaterState, phase: Phase) -> Reply<BusyGuard> {
    let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
    if pending.busy {
        return Err("正在檢查或安裝更新，請稍候。".into());
    }
    pending.busy = true;
    pending.phase = phase;
    pending.last_error = None;
    Ok(BusyGuard {
        pending: updater.pending.clone(),
    })
}

fn disabled_reason(updater: &UpdaterState) -> String {
    updater.reason.clone().unwrap_or_else(|| DISABLED_UNCONFIGURED.into())
}

async fn check_for_update(handle: &AppHandle, updater: &UpdaterState) -> Reply<Option<UpdateInfo>> {
    if !updater.enabled {
        return Err(disabled_reason(updater));
    }
    let _guard = begin_busy(updater, Phase::Checking)?;
    emit_changed(handle);

    let checker = restrict(handle.updater_builder())
        .build()
        .map_err(|e| format!("無法初始化簽章更新器：{e}"))?;
    let found = match checker.check().await {
        Ok(found) => found,
        Err(e) => {
            let message = format!("檢查更新失敗：{e}");
            updater.pending.lock().unwrap_or_else(|e| e.into_inner()).last_error = Some(message.clone());
            return Err(message);
        }
    };

    if let Some(update) = found {
        if let Err(e) = validate_https_endpoint(update.download_url.as_str()) {
            let message = format!("更新套件下載網址未通過安全檢查：{e}");
            updater.pending.lock().unwrap_or_else(|e| e.into_inner()).last_error = Some(message.clone());
            return Err(message);
        }
        let info = summarize(&update);
        let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
        let same_ready = pending.update.as_ref().is_some_and(|current| same_artifact(current, &update))
            && pending.bytes.is_some();
        if !same_ready {
            pending.bytes = None;
            pending.downloaded = 0;
            pending.total = None;
            pending.phase = Phase::Idle;
        } else {
            pending.phase = Phase::Ready;
        }
        pending.update = Some(update);
        drop(pending);
        return Ok(Some(info));
    }

    let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
    pending.update = None;
    pending.bytes = None;
    pending.downloaded = 0;
    pending.total = None;
    pending.phase = Phase::Idle;
    drop(pending);
    Ok(None)
}

async fn download_update(handle: &AppHandle, updater: &UpdaterState, version: &str) -> Reply<()> {
    if !updater.enabled {
        return Err(disabled_reason(updater));
    }
    // 先佔住 busy，再核對版本，避免檢查更新在選取與下載之間換掉 pending。
    let _guard = begin_busy(updater, Phase::Downloading)?;
    let update = {
        let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
        let Some(update) = pending.update.as_ref().filter(|item| item.version == version) else {
            drop(pending);
            return Err("找不到對應的待下載更新，請先重新檢查更新。".into());
        };
        if pending.bytes.is_some() {
            pending.phase = Phase::Ready;
            drop(pending);
            return Ok(());
        }
        let update = update.clone();
        pending.downloaded = 0;
        pending.total = None;
        drop(pending);
        update
    };
    emit_changed(handle);
    emit_progress(
        handle,
        DownloadProgress {
            version: version.to_owned(),
            downloaded: 0,
            total: None,
        },
    );

    let progress_handle = handle.clone();
    let progress_pending = updater.pending.clone();
    let progress_version = version.to_owned();
    let mut last_emitted = 0u64;
    let bytes = match update
        .download(
            |chunk, total| {
                let mut pending = progress_pending.lock().unwrap_or_else(|e| e.into_inner());
                pending.downloaded = pending.downloaded.saturating_add(chunk as u64);
                pending.total = total;
                let downloaded = pending.downloaded;
                drop(pending);
                if downloaded == chunk as u64
                    || downloaded.saturating_sub(last_emitted) >= PROGRESS_EMIT_STEP
                    || total.is_some_and(|size| downloaded >= size)
                {
                    last_emitted = downloaded;
                    emit_progress(
                        &progress_handle,
                        DownloadProgress {
                            version: progress_version.clone(),
                            downloaded,
                            total,
                        },
                    );
                }
            },
            || {},
        )
        .await
    {
        Ok(bytes) => bytes,
        Err(e) => {
            let message = format!("下載或驗證更新簽章失敗：{e}");
            let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.bytes = None;
            pending.phase = Phase::Idle;
            pending.last_error = Some(message.clone());
            drop(pending);
            emit_changed(handle);
            return Err(message);
        }
    };

    let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
    let still_same = pending.update.as_ref().is_some_and(|current| same_artifact(current, &update));
    if !still_same {
        pending.bytes = None;
        pending.phase = Phase::Idle;
        let message = "下載完成時待安裝更新已變更，已捨棄這次下載。請重新檢查更新。".to_string();
        pending.last_error = Some(message.clone());
        drop(pending);
        emit_changed(handle);
        return Err(message);
    }
    pending.bytes = Some(bytes);
    pending.phase = Phase::Ready;
    pending.last_error = None;
    let downloaded = pending.downloaded;
    let total = pending.total.or(Some(downloaded));
    pending.total = total;
    drop(pending);
    emit_progress(
        handle,
        DownloadProgress {
            version: version.to_owned(),
            downloaded,
            total,
        },
    );
    emit_changed(handle);
    Ok(())
}

async fn maybe_auto_download(handle: &AppHandle, app: &App, updater: &UpdaterState, found: &Option<UpdateInfo>) {
    if !load_prefs(app).auto_download {
        return;
    }
    let Some(info) = found else {
        return;
    };
    let already_ready = {
        let pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
        ready_to_install(&pending)
    };
    if already_ready {
        return;
    }
    if let Err(error) = download_update(handle, updater, &info.version).await {
        let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.last_error = Some(error);
    }
}

fn schedule_startup(handle: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let updater = handle.state::<UpdaterState>();
        if !updater.enabled {
            return;
        }
        let app = handle.state::<App>();
        if !load_prefs(&app).check_on_start {
            return;
        }
        match check_for_update(&handle, &updater).await {
            Ok(found) => {
                maybe_auto_download(&handle, &app, &updater, &found).await;
                emit_changed(&handle);
                let pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(update) = pending.update.as_ref() {
                    let version = update.version.clone();
                    let ready = pending.bytes.is_some();
                    drop(pending);
                    if ready {
                        notify(&handle, format!("SaveHub v{version} 已下載並通過簽章驗證，請到設定確認安裝。"));
                    } else {
                        notify(&handle, format!("發現 SaveHub v{version}，請到設定下載並確認安裝。"));
                    }
                }
            }
            Err(error) => {
                updater.pending.lock().unwrap_or_else(|e| e.into_inner()).last_error = Some(error);
                emit_changed(&handle);
            }
        }
    });
}

#[tauri::command]
pub fn updater_status(handle: AppHandle, app: State<'_, App>, updater: State<'_, UpdaterState>) -> UpdaterStatus {
    status_of(&handle, &app, &updater)
}

#[tauri::command]
pub fn updater_set_prefs(
    handle: AppHandle,
    app: State<'_, App>,
    updater: State<'_, UpdaterState>,
    check_on_start: bool,
    auto_download: bool,
) -> Reply<UpdaterStatus> {
    save_prefs(
        &app,
        Prefs {
            check_on_start,
            auto_download,
        },
    )?;
    Ok(status_of(&handle, &app, &updater))
}

#[tauri::command]
pub async fn updater_check(
    handle: AppHandle,
    app: State<'_, App>,
    updater: State<'_, UpdaterState>,
) -> Reply<Option<UpdateInfo>> {
    let found = check_for_update(&handle, &updater).await?;
    maybe_auto_download(&handle, &app, &updater, &found).await;
    emit_changed(&handle);
    Ok(found)
}

#[tauri::command]
pub async fn updater_download(
    handle: AppHandle,
    updater: State<'_, UpdaterState>,
    version: String,
) -> Reply<()> {
    download_update(&handle, &updater, &version).await
}

#[tauri::command]
pub async fn updater_install(
    handle: AppHandle,
    app: State<'_, App>,
    updater: State<'_, UpdaterState>,
    version: String,
) -> Reply<()> {
    if !updater.enabled {
        return Err(disabled_reason(&updater));
    }
    if app.engine.pause().is_none() {
        return Err(SYNCING_BLOCK_MESSAGE.into());
    }

    let (update, bytes, _guard) = {
        let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.busy {
            return Err("正在檢查或安裝更新，請稍候。".into());
        }
        let matches = pending.update.as_ref().is_some_and(|item| item.version == version);
        if !matches {
            return Err("找不到對應的待安裝更新，請先重新檢查更新。".into());
        }
        let Some(bytes) = pending.bytes.take() else {
            return Err(NEED_DOWNLOAD_MESSAGE.into());
        };
        let update = pending.update.take().expect("checked above");
        pending.busy = true;
        pending.phase = Phase::Installing;
        pending.last_error = None;
        (
            update,
            bytes,
            BusyGuard {
                pending: updater.pending.clone(),
            },
        )
    };
    emit_changed(&handle);

    let engine = app.engine.clone();
    let (update, bytes, result) = tauri::async_runtime::spawn_blocking(move || {
        // 安裝程式啟動後 plugin 會直接結束程序，因此暫停到那時為止；安裝失敗才會放開並恢復同步
        let Some(_paused) = engine.pause() else {
            return (update, bytes, Err(SYNCING_ABORT_MESSAGE.to_string()));
        };
        // plugin 啟動安裝程式前已清掉通知區圖示等資源，失敗後需要重新啟動才會恢復
        let result = update
            .install(&bytes)
            .map_err(|e| format!("安裝更新失敗，請重新啟動 SaveHub 後再試：{e}"));
        (update, bytes, result)
    })
    .await
    .map_err(|e| format!("啟動更新安裝失敗：{e}"))?;

    if let Err(error) = &result {
        let mut pending = updater.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.update = Some(update);
        pending.bytes = Some(bytes);
        pending.phase = Phase::Ready;
        pending.last_error = Some(error.clone());
        drop(pending);
        emit_changed(&handle);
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

    #[test]
    fn prefs_default_off_and_only_accept_stored_one() {
        assert!(!pref_enabled(None));
        assert!(!pref_enabled(Some("")));
        assert!(!pref_enabled(Some("0")));
        assert!(!pref_enabled(Some("true")));
        assert!(pref_enabled(Some("1")));
        assert_eq!(Prefs::default(), Prefs { check_on_start: false, auto_download: false });
    }

    #[test]
    fn same_version_keeps_bytes_only_when_signature_and_url_match() {
        assert!(same_release(
            "0.0.3",
            "sig-a",
            "https://releases.savehub.app/a.exe",
            "0.0.3",
            "sig-a",
            "https://releases.savehub.app/a.exe",
        ));
        assert!(!same_release(
            "0.0.3",
            "sig-a",
            "https://releases.savehub.app/a.exe",
            "0.0.3",
            "sig-b",
            "https://releases.savehub.app/a.exe",
        ));
        assert!(!same_release(
            "0.0.3",
            "sig-a",
            "https://releases.savehub.app/a.exe",
            "0.0.3",
            "sig-a",
            "https://releases.savehub.app/b.exe",
        ));
        assert!(!same_release(
            "0.0.3",
            "sig-a",
            "https://releases.savehub.app/a.exe",
            "0.0.4",
            "sig-a",
            "https://releases.savehub.app/a.exe",
        ));
    }

    #[test]
    fn install_requires_verified_bytes() {
        let mut pending = Pending::default();
        assert!(!ready_to_install(&pending));
        pending.bytes = Some(vec![1, 2, 3]);
        assert!(!ready_to_install(&pending), "沒有對應的更新資訊時不可安裝");
        pending.bytes = None;
        pending.phase = Phase::Ready;
        assert!(!ready_to_install(&pending), "沒有已驗證下載內容時不可安裝");
    }

    #[test]
    fn busy_guard_restores_ready_or_idle_phase() {
        let pending = Arc::new(Mutex::new(Pending {
            busy: true,
            phase: Phase::Downloading,
            bytes: Some(vec![9]),
            ..Pending::default()
        }));
        drop(BusyGuard { pending: pending.clone() });
        {
            let state = pending.lock().unwrap();
            assert!(!state.busy);
            assert_eq!(state.phase, Phase::Ready);
        }

        pending.lock().unwrap().bytes = None;
        pending.lock().unwrap().busy = true;
        pending.lock().unwrap().phase = Phase::Checking;
        drop(BusyGuard { pending: pending.clone() });
        let state = pending.lock().unwrap();
        assert!(!state.busy);
        assert_eq!(state.phase, Phase::Idle);
    }
}
