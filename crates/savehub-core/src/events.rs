//! WebSocket 即時通知接收、去重背壓與自動重連模組（ADR-019）。
//!
//! 本模組只負責連線 `GET /api/v1/events` 並將伺服器推送的 [`ChangeEvent`]
//! 合併為有界的重讀提示（[`ReloadPlan`]），絕不直接修改存檔或本機 SQLite。
//! 輪詢仍是唯一的正確性來源；桌面端與 CLI 端收到提示後應觸發原本的 REST 重讀與同步流程。

use std::collections::BTreeSet;
use std::fmt;
use std::io::ErrorKind;
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustls_platform_verifier::BuilderVerifierExt;
use serde::Deserialize;
use tungstenite::client::IntoClientRequest;
use tungstenite::handshake::HandshakeError;
use tungstenite::http::Uri;
use tungstenite::http::header::{AUTHORIZATION, HeaderValue, RETRY_AFTER};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::protocol::frame::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Connector, Message, WebSocket, client_tls_with_config};
use uuid::Uuid;

use crate::api::{Api, EventSlotGuard, normalize_server};
use crate::engine::Engine;
use crate::{Error, Result};

/// 75 秒內未收到任何 frame（包含 ping / pong / 文字訊息）即視為斷線。
pub const DEFAULT_SILENCE_TIMEOUT: Duration = Duration::from_secs(75);
/// 收到事件後預設等待 1 秒，將短時間內的多則提示合併成一次重讀。
pub const DEFAULT_COALESCE_WINDOW: Duration = Duration::from_secs(1);
/// 待交付提示的有界上限；超過時合併為單次 `full_resync` 避免記憶體成長。
pub const DEFAULT_MAX_PENDING_EVENTS: usize = 64;
/// 指數退避起始時間。
pub const DEFAULT_BACKOFF_INITIAL: Duration = Duration::from_secs(1);
/// 指數退避上限時間。
pub const DEFAULT_BACKOFF_MAX: Duration = Duration::from_secs(60);
/// `Retry-After` 標頭可接受的最大等待上限，避免異常標頭導致長期停滯。
pub const DEFAULT_MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);
/// 斷線、未連線、429、503 或舊版伺服器降級時的建議輪詢週期。
pub const DEFAULT_NORMAL_POLL_INTERVAL: Duration = Duration::from_secs(60);
/// 即時通知連線健康（已收到 `resync`）時可放寬的輪詢週期。
pub const DEFAULT_CONNECTED_POLL_INTERVAL: Duration = Duration::from_secs(300);

pub const CLOSE_CODE_SERVER_SHUTDOWN: u16 = 1001;
pub const CLOSE_CODE_POLICY_VIOLATION: u16 = 1008;
pub const CLOSE_CODE_TRY_AGAIN_LATER: u16 = 1013;
pub const CLOSE_CODE_TOKEN_INVALID: u16 = 4401;
pub const CLOSE_CODE_REPLACED: u16 = 4409;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_READ_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_WS_FRAME_BYTES: usize = 64 * 1024;
const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024;
const WS_READ_BUFFER_BYTES: usize = 16 * 1024;
const WS_WRITE_BUFFER_BYTES: usize = 4 * 1024;
const WS_MAX_WRITE_BUFFER_BYTES: usize = 16 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// 封裝 access token，確保 `Debug` 輸出永遠遮罩而不外洩機密。
#[derive(Clone, PartialEq, Eq)]
pub struct SecretToken(String);

impl SecretToken {
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// 握手所需的連線憑證。`Debug` 永遠遮罩 token。
#[derive(Clone, Debug)]
pub struct EventCredentials {
    pub server: String,
    pub token: SecretToken,
    pub generation: u64,
}

/// 代表此裝置目前持有的唯一即時通知連線名額；釋放後才能建立下一條連線。
pub struct EventSlot {
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl EventSlot {
    /// 以布林旗標建立互斥名額；已占用時回傳錯誤。
    pub fn from_flag(flag: Arc<AtomicBool>) -> Result<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::Invalid("此裝置已存在進行中的即時通知連線".into()))?;
        Ok(Self {
            release: Some(Box::new(move || {
                flag.store(false, Ordering::Release);
            })),
        })
    }

    fn from_api_guard(guard: EventSlotGuard) -> Self {
        Self {
            release: Some(Box::new(move || drop(guard))),
        }
    }
}

impl Drop for EventSlot {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

/// 提供即時通知所需的認證協調、世代追蹤與單裝置連線名額。
///
/// 預設已為 [`Api`] 與 [`Engine`] 實作；實作端應與 REST 共用唯一的 refresh 鎖。
pub trait EventAuth: Send + Sync {
    /// 取得可用憑證；`rejected` 為剛遭伺服器拒絕（401 / 4401）的 access token。
    fn credentials(&self, rejected: Option<&str>) -> Result<EventCredentials>;
    /// 目前 session 世代；登入、refresh 或登出時必須遞增，連線靠它發現 token 已換掉。
    fn auth_generation(&self) -> u64;
    /// 目前是否仍處於登入狀態。
    fn is_logged_in(&self) -> bool;
    /// 取得每裝置至多一條連線的互斥名額。
    fn acquire_slot(&self) -> Result<EventSlot>;
    /// 註冊認證狀態異動的喚醒回呼（以弱參考保存，避免記憶體洩漏）。
    fn subscribe_changes(&self, wake: Weak<dyn Fn() + Send + Sync>);
}

impl EventAuth for Api {
    fn credentials(&self, rejected: Option<&str>) -> Result<EventCredentials> {
        let (server, token, generation) = self.event_access(rejected)?;
        Ok(EventCredentials {
            server,
            token: SecretToken::new(token),
            generation,
        })
    }

    fn auth_generation(&self) -> u64 {
        Api::auth_generation(self)
    }

    fn is_logged_in(&self) -> bool {
        Api::logged_in(self)
    }

    fn acquire_slot(&self) -> Result<EventSlot> {
        Ok(EventSlot::from_api_guard(self.acquire_event_slot()?))
    }

    fn subscribe_changes(&self, wake: Weak<dyn Fn() + Send + Sync>) {
        self.subscribe_auth_changes(wake);
    }
}

impl EventAuth for Engine {
    fn credentials(&self, rejected: Option<&str>) -> Result<EventCredentials> {
        self.api.credentials(rejected)
    }

    fn auth_generation(&self) -> u64 {
        self.api.auth_generation()
    }

    fn is_logged_in(&self) -> bool {
        self.api.is_logged_in()
    }

    fn acquire_slot(&self) -> Result<EventSlot> {
        self.api.acquire_slot()
    }

    fn subscribe_changes(&self, wake: Weak<dyn Fn() + Send + Sync>) {
        self.api.subscribe_changes(wake);
    }
}

/// 伺服器透過 `GET /api/v1/events` 送出的單一重讀提示。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ChangeEvent {
    /// 可能漏掉提示或訂閱剛生效，必須重讀全部資料。
    Resync,
    /// `GET /games` 中的資料已改變。
    GameChanged { game_id: String },
    /// `GET /games/{gameId}/sync-targets` 中的目標或綁定已改變。
    TargetChanged { game_id: String },
    /// 正在顯示的 `GET /games/{gameId}/snapshots` 已改變。
    SnapshotChanged { game_id: String },
    /// `GET /conflicts` 與 `GET /games` 中的衝突狀態已改變。
    ConflictChanged { game_id: String },
}

#[derive(Deserialize)]
struct WireChangeEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, rename = "gameId")]
    game_id: Option<String>,
}

impl ChangeEvent {
    /// 解析伺服器送出的 JSON 提示。
    ///
    /// 依 OpenAPI 契約容忍未知欄位；遇到不認得的 `type` 或缺少必要 `gameId` 時視同 `Resync`。
    pub fn parse_json(text: &str) -> Result<Self> {
        let wire: WireChangeEvent = serde_json::from_str(text)?;
        let game_id = wire.game_id.map(|id| id.trim().to_string()).filter(|id| !id.is_empty());
        let event = match (wire.kind.as_str(), game_id) {
            ("resync", _) => Self::Resync,
            ("game.changed", Some(game_id)) => Self::GameChanged { game_id },
            ("target.changed", Some(game_id)) => Self::TargetChanged { game_id },
            ("snapshot.changed", Some(game_id)) => Self::SnapshotChanged { game_id },
            ("conflict.changed", Some(game_id)) => Self::ConflictChanged { game_id },
            _ => Self::Resync,
        };
        Ok(event)
    }
}

/// 合併、去重且有界的重讀提示批次。
///
/// 只告訴呼叫端該透過 REST 重讀哪些資料，不帶任何存檔內容，也不執行任何檔案寫入。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReloadPlan {
    /// `true` 代表收到 `resync`、未知事件類型或待處理事件超過有界上限，必須重讀全部資料。
    pub full_resync: bool,
    /// 需要重讀 `GET /games`（包含 `game.changed` 與 `conflict.changed`）。
    pub reload_games: bool,
    /// 發生 `game.changed` 的遊戲 ID（已去重）。
    pub changed_games: BTreeSet<String>,
    /// 需要重讀 `GET /games/{gameId}/sync-targets` 的遊戲 ID（已去重）。
    pub reload_targets: BTreeSet<String>,
    /// 需要重讀正在顯示的 `GET /games/{gameId}/snapshots` 的遊戲 ID（已去重）。
    pub reload_snapshots: BTreeSet<String>,
    /// 需要重讀 `GET /conflicts` 與 `GET /games` 的遊戲 ID（已去重）。
    pub reload_conflicts: BTreeSet<String>,
}

impl ReloadPlan {
    /// 是否尚未累積任何重讀提示。
    pub fn is_empty(&self) -> bool {
        !self.full_resync && !self.reload_games && self.distinct_count() == 0
    }

    /// 目前緩衝中的去重事件總數（`full_resync` 狀態下回傳 0）。
    pub fn distinct_count(&self) -> usize {
        self.changed_games.len()
            + self.reload_targets.len()
            + self.reload_snapshots.len()
            + self.reload_conflicts.len()
    }

    /// 合併一則事件；重複事件會被忽略，超過 `max_pending` 時直接折疊為 `full_resync`。
    pub fn push(&mut self, event: ChangeEvent, max_pending: usize) {
        if self.full_resync {
            return;
        }
        let cap = max_pending.max(1);
        match event {
            ChangeEvent::Resync => self.collapse_to_resync(),
            ChangeEvent::GameChanged { game_id } => {
                if self.changed_games.contains(&game_id) {
                    return;
                }
                if self.distinct_count() >= cap {
                    self.collapse_to_resync();
                    return;
                }
                self.reload_games = true;
                self.changed_games.insert(game_id);
            }
            ChangeEvent::TargetChanged { game_id } => {
                if self.reload_targets.contains(&game_id) {
                    return;
                }
                if self.distinct_count() >= cap {
                    self.collapse_to_resync();
                    return;
                }
                self.reload_targets.insert(game_id);
            }
            ChangeEvent::SnapshotChanged { game_id } => {
                if self.reload_snapshots.contains(&game_id) {
                    return;
                }
                if self.distinct_count() >= cap {
                    self.collapse_to_resync();
                    return;
                }
                self.reload_snapshots.insert(game_id);
            }
            ChangeEvent::ConflictChanged { game_id } => {
                if self.reload_conflicts.contains(&game_id) {
                    return;
                }
                if self.distinct_count() >= cap {
                    self.collapse_to_resync();
                    return;
                }
                self.reload_games = true;
                self.reload_conflicts.insert(game_id);
            }
        }
    }

    /// 合併另一份 `ReloadPlan`，保留去重與有界上限不變量。
    pub fn merge(&mut self, other: ReloadPlan, max_pending: usize) {
        if self.full_resync {
            return;
        }
        if other.full_resync {
            self.collapse_to_resync();
            return;
        }
        for game_id in other.changed_games {
            self.push(ChangeEvent::GameChanged { game_id }, max_pending);
        }
        for game_id in other.reload_targets {
            self.push(ChangeEvent::TargetChanged { game_id }, max_pending);
        }
        for game_id in other.reload_snapshots {
            self.push(ChangeEvent::SnapshotChanged { game_id }, max_pending);
        }
        for game_id in other.reload_conflicts {
            self.push(ChangeEvent::ConflictChanged { game_id }, max_pending);
        }
        if other.reload_games {
            self.reload_games = true;
        }
    }

    /// 是否需要呼叫 `GET /games`。
    pub fn needs_games_reload(&self) -> bool {
        self.full_resync || self.reload_games
    }

    /// 指定遊戲是否需要重讀 `GET /games/{gameId}/sync-targets`。
    pub fn needs_targets_reload(&self, game_id: &str) -> bool {
        self.full_resync || self.reload_targets.contains(game_id)
    }

    /// 指定遊戲是否需要重讀 `GET /games/{gameId}/snapshots`。
    pub fn needs_snapshots_reload(&self, game_id: &str) -> bool {
        self.full_resync || self.reload_snapshots.contains(game_id)
    }

    /// 是否需要重讀衝突列表 `GET /conflicts`。
    pub fn needs_conflicts_reload(&self) -> bool {
        self.full_resync || !self.reload_conflicts.is_empty()
    }

    fn collapse_to_resync(&mut self) {
        self.full_resync = true;
        self.reload_games = true;
        self.changed_games.clear();
        self.reload_targets.clear();
        self.reload_snapshots.clear();
        self.reload_conflicts.clear();
    }
}

/// 可重試斷線的分類，供觀測與 UI 顯示（不含任何機密或原始標頭）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisconnectReason {
    Network,
    SilenceTimeout,
    ServerShutdown,
    EventsUnavailable,
    RateLimited,
    AuthRefreshed,
    Closed { code: Option<u16> },
    ServerError { status: u16 },
}

/// 不再自動重連的終止原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// 呼叫端主動關閉。
    Shutdown,
    /// 收到關閉碼 `4409`，同裝置已建立較新的連線，禁止自動重連。
    ReplacedByNewerConnection,
    /// 已登出、refresh token 過期或裝置已被撤銷。
    LoggedOut,
    /// 握手回應 `404`，代表舊版伺服器不支援 WebSocket，本次執行改採純輪詢。
    UnsupportedServer,
    /// 收到 `1008` 等不可重試的協定違規關閉碼。
    ProtocolViolation { code: u16 },
    /// 握手收到 `400`、`403`、`426`、重導向（`3xx`）或其他不可重試 `4xx`。
    ClientRejected { status: u16 },
    /// 伺服器網址或安全政策驗證失敗。
    InvalidConfiguration(String),
}

/// 即時通知連線生命週期狀態。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    /// 正在建立連線或等待初始 `resync`。
    Connecting,
    /// 已完成握手並收到初始 `resync`，可將輪詢放寬至 5 分鐘。
    Connected,
    /// 斷線、429、503 或暫時性錯誤，等待退避後重連；應恢復一般輪詢週期。
    Reconnecting {
        reason: DisconnectReason,
        retry_after: Duration,
        attempt: u32,
    },
    /// 已停止重連；若是 `UnsupportedServer` 等情境，呼叫端應繼續保留輪詢。
    Stopped(StopReason),
}

impl ConnectionState {
    pub fn is_connected(&self) -> bool {
        matches!(self, Self::Connected)
    }

    pub fn is_stopped(&self) -> bool {
        matches!(self, Self::Stopped(_))
    }

    /// 伺服器為不支援 `/api/v1/events` 的舊版，本次執行應完全依賴輪詢。
    pub fn is_legacy_polling_only(&self) -> bool {
        matches!(self, Self::Stopped(StopReason::UnsupportedServer))
    }

    /// 依目前連線狀態回傳建議的 REST 輪詢週期：
    /// 僅在 `Connected` 時放寬至 `connected`（預設 5 分鐘），其餘狀態皆維持 `normal`（預設 60 秒）。
    pub fn recommended_poll_interval(&self, normal: Duration, connected: Duration) -> Duration {
        if self.is_connected() { connected } else { normal }
    }
}

/// 交付給呼叫端的即時通知訊息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventNotice {
    /// 合併去重後的重讀提示；呼叫端應據此執行 REST 重讀或觸發輪詢。
    Reload(ReloadPlan),
    /// 連線狀態變更（供調整輪詢間隔與顯示連線狀態）。
    StateChanged(ConnectionState),
}

/// 即時通知連線與退避參數設定。
#[derive(Clone)]
pub struct EventConfig {
    pub silence_timeout: Duration,
    pub coalesce_window: Duration,
    pub max_pending_events: usize,
    pub backoff_initial: Duration,
    pub backoff_max: Duration,
    pub max_retry_after: Duration,
    pub connect_timeout: Duration,
    pub handshake_timeout: Duration,
    pub write_timeout: Duration,
    pub read_poll_interval: Duration,
    /// 有新事件或狀態變更時呼叫（僅用於喚醒外部事件迴圈，不可阻塞）。
    pub on_wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for EventConfig {
    fn default() -> Self {
        Self {
            silence_timeout: DEFAULT_SILENCE_TIMEOUT,
            coalesce_window: DEFAULT_COALESCE_WINDOW,
            max_pending_events: DEFAULT_MAX_PENDING_EVENTS,
            backoff_initial: DEFAULT_BACKOFF_INITIAL,
            backoff_max: DEFAULT_BACKOFF_MAX,
            max_retry_after: DEFAULT_MAX_RETRY_AFTER,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            read_poll_interval: DEFAULT_READ_POLL_INTERVAL,
            on_wake: None,
        }
    }
}

impl fmt::Debug for EventConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventConfig")
            .field("silence_timeout", &self.silence_timeout)
            .field("coalesce_window", &self.coalesce_window)
            .field("max_pending_events", &self.max_pending_events)
            .field("backoff_initial", &self.backoff_initial)
            .field("backoff_max", &self.backoff_max)
            .field("max_retry_after", &self.max_retry_after)
            .field("connect_timeout", &self.connect_timeout)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("write_timeout", &self.write_timeout)
            .field("read_poll_interval", &self.read_poll_interval)
            .field("has_on_wake", &self.on_wake.is_some())
            .finish()
    }
}

/// 依既有安全政策將伺服器網址轉為 WebSocket 事件端點：
/// - 遠端只允許 `https://` -> `wss://<host>/api/v1/events`
/// - 本機開發（`localhost`、`127.0.0.1`、`[::1]`）允許 `http://` -> `ws://<host>/api/v1/events`
/// - 禁止包含使用者資訊、query 或 fragment，避免憑證出現在 URL 中
pub fn events_ws_url(server: &str) -> Result<String> {
    let normalized = normalize_server(server)?;
    let uri: Uri = normalized
        .parse()
        .map_err(|_| Error::Invalid("伺服器網址格式錯誤".into()))?;
    if uri.query().is_some() || normalized.contains('#') {
        return Err(Error::Invalid("伺服器網址不可包含 query 或 fragment".into()));
    }
    if let Some(authority) = uri.authority()
        && authority.as_str().contains('@')
    {
        return Err(Error::Invalid("伺服器網址不可包含帳密資訊".into()));
    }
    let scheme = match uri.scheme_str() {
        Some("https") => "wss",
        Some("http") if is_local_host(uri.host()) => "ws",
        _ => return Err(Error::Invalid("伺服器網址必須以 https:// 開頭".into())),
    };
    let rest = normalized
        .split_once("://")
        .map(|(_, rest)| rest)
        .ok_or_else(|| Error::Invalid("伺服器網址格式錯誤".into()))?;
    Ok(format!("{scheme}://{rest}/api/v1/events"))
}

fn is_local_host(host: Option<&str>) -> bool {
    matches!(host, Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// 計算指數退避 + 隨機延遲，並套用伺服器回傳的 `Retry-After`。
///
/// `jitter_unit` 須落於 `0.0..=1.0`。
pub fn compute_backoff(
    attempt: u32,
    initial: Duration,
    max: Duration,
    jitter_unit: f64,
    retry_after: Option<Duration>,
    max_retry_after: Duration,
) -> Duration {
    let initial = initial.max(Duration::from_millis(1));
    let max = max.max(initial);
    let unit = jitter_unit.clamp(0.0, 1.0);
    let factor = 1u32.checked_shl(attempt.min(16)).unwrap_or(u32::MAX);
    let raw = initial.saturating_mul(factor).min(max);
    let jittered = if raw < max {
        let extra = Duration::from_secs_f64((raw.as_secs_f64() * 0.25) * unit);
        raw.saturating_add(extra).min(max)
    } else {
        // 到達上限時於 [0.75 * max, max] 之間分散，避免多台裝置同時重連
        let floor = Duration::from_secs_f64(max.as_secs_f64() * 0.75).max(initial);
        let span = max.saturating_sub(floor);
        floor.saturating_add(Duration::from_secs_f64(span.as_secs_f64() * unit))
    };
    match retry_after {
        Some(ra) => jittered.max(ra.min(max_retry_after)),
        None => jittered,
    }
}

/// 解析 RFC 9110 `Retry-After` 標頭，支援非負整數秒數與 IMF-fixdate 格式。
pub fn parse_retry_after(raw: &str, now: SystemTime) -> Option<Duration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.parse::<u64>().ok().map(Duration::from_secs);
    }
    let target = parse_imf_fixdate(trimmed)?;
    Some(target.duration_since(now).unwrap_or(Duration::ZERO))
}

/// 嚴格解析 RFC 9110 IMF-fixdate（例如 `Sun, 06 Nov 1994 08:49:37 GMT`）。
fn parse_imf_fixdate(raw: &str) -> Option<SystemTime> {
    let (weekday, rest) = raw.split_once(", ")?;
    if !matches!(weekday, "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun") {
        return None;
    }
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 5 || parts[4] != "GMT" {
        return None;
    }
    let day = parse_fixed_u32(parts[0], 2)?;
    let month = match parts[1] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year = parse_fixed_u32(parts[2], 4)? as i64;
    if year < 1970 || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let time_parts: Vec<&str> = parts[3].split(':').collect();
    if time_parts.len() != 3 {
        return None;
    }
    let hour = parse_fixed_u32(time_parts[0], 2)?;
    let minute = parse_fixed_u32(time_parts[1], 2)?;
    let second = parse_fixed_u32(time_parts[2], 2)?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    let secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(u64::from(hour) * 3_600)?
        .checked_add(u64::from(minute) * 60)?
        .checked_add(u64::from(second.min(59)))?;
    UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

fn parse_fixed_u32(raw: &str, len: usize) -> Option<u32> {
    if raw.len() != len || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn random_unit() -> f64 {
    // 使用既有 uuid v4（底層為作業系統隨機數）取得 [0.0, 1.0] 的隨機係數
    let bits = (Uuid::new_v4().as_u128() >> 75) as u64; // 53 bits 對應 f64 精確度
    (bits as f64) / (((1u64 << 53) - 1) as f64)
}

struct ControlState {
    shutdown: bool,
    auth_changed: bool,
    handshake_socket: Option<TcpStream>,
}

struct SharedControl {
    state: Mutex<ControlState>,
    cvar: Condvar,
}

impl SharedControl {
    fn new() -> Self {
        Self {
            state: Mutex::new(ControlState {
                shutdown: false,
                auth_changed: false,
                handshake_socket: None,
            }),
            cvar: Condvar::new(),
        }
    }

    fn is_shutdown(&self) -> bool {
        lock(&self.state).shutdown
    }

    fn clear_auth_changed(&self) {
        lock(&self.state).auth_changed = false;
    }

    fn notify_auth_changed(&self) {
        let mut guard = lock(&self.state);
        guard.auth_changed = true;
        self.cvar.notify_all();
    }

    fn set_handshake_socket(&self, tcp: Option<TcpStream>) {
        let abort = {
            let mut guard = lock(&self.state);
            if guard.shutdown {
                guard.handshake_socket = None;
                tcp
            } else {
                guard.handshake_socket = tcp;
                None
            }
        };
        if let Some(socket) = abort {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    fn request_shutdown(&self) {
        let socket = {
            let mut guard = lock(&self.state);
            guard.shutdown = true;
            self.cvar.notify_all();
            guard.handshake_socket.take()
        };
        if let Some(socket) = socket {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    /// 可中斷地等待退避時間；收到關機或認證更新時立即醒來。
    fn wait_backoff(&self, delay: Duration) -> BackoffWake {
        let deadline = Instant::now() + delay;
        let mut guard = lock(&self.state);
        loop {
            if guard.shutdown {
                return BackoffWake::Shutdown;
            }
            if guard.auth_changed {
                guard.auth_changed = false;
                return BackoffWake::AuthChanged;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return BackoffWake::Elapsed;
            }
            let (next, _) = self
                .cvar
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
    }
}

enum BackoffWake {
    Elapsed,
    AuthChanged,
    Shutdown,
}

struct QueueState {
    pending: ReloadPlan,
    first_event_at: Option<Instant>,
    state: ConnectionState,
    last_delivered_state: Option<ConnectionState>,
    closed: bool,
}

struct SharedQueue {
    state: Mutex<QueueState>,
    cvar: Condvar,
    max_pending_events: usize,
    on_wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl SharedQueue {
    fn new(max_pending_events: usize, on_wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            state: Mutex::new(QueueState {
                pending: ReloadPlan::default(),
                first_event_at: None,
                state: ConnectionState::Connecting,
                last_delivered_state: None,
                closed: false,
            }),
            cvar: Condvar::new(),
            max_pending_events: max_pending_events.max(1),
            on_wake,
        }
    }

    fn push_event(&self, event: ChangeEvent) {
        {
            let mut q = lock(&self.state);
            let was_empty = q.pending.is_empty();
            q.pending.push(event, self.max_pending_events);
            if was_empty && !q.pending.is_empty() {
                q.first_event_at = Some(Instant::now());
            }
            self.cvar.notify_all();
        }
        self.fire_wake();
    }

    fn set_state(&self, next: ConnectionState) {
        let changed = {
            let mut q = lock(&self.state);
            if q.state != next {
                q.state = next;
                self.cvar.notify_all();
                true
            } else {
                false
            }
        };
        if changed {
            self.fire_wake();
        }
    }

    fn mark_closed(&self) {
        {
            let mut q = lock(&self.state);
            q.closed = true;
            self.cvar.notify_all();
        }
        self.fire_wake();
    }

    fn current_state(&self) -> ConnectionState {
        lock(&self.state).state.clone()
    }

    fn fire_wake(&self) {
        if let Some(cb) = &self.on_wake {
            cb();
        }
    }
}

/// 確保背景執行緒無論正常結束或 panic 都會關閉接收端並釋放單裝置名額。
struct WorkerGuard {
    queue: Arc<SharedQueue>,
    control: Arc<SharedControl>,
    _slot: EventSlot,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.control.set_handshake_socket(None);
        self.queue.mark_closed();
    }
}

/// 即時通知背景連線的控制握把。
///
/// 每個 `Api` / `Engine` 實例同時至多允許存在一條連線；釋放或呼叫 [`shutdown`](Self::shutdown) 後會關閉連線並等待執行緒結束。
pub struct EventSubscriber {
    control: Arc<SharedControl>,
    queue: Arc<SharedQueue>,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// 保持強參考以維持向 `EventAuth` 註冊的弱參考監聽器存活。
    _auth_listener: Arc<dyn Fn() + Send + Sync>,
}

impl EventSubscriber {
    /// 以自訂 [`EventAuth`] 啟動即時通知連線。
    pub fn start(auth: Arc<dyn EventAuth>, config: EventConfig) -> Result<(Self, EventReceiver)> {
        let slot = auth.acquire_slot()?;
        let control = Arc::new(SharedControl::new());
        let queue = Arc::new(SharedQueue::new(config.max_pending_events, config.on_wake.clone()));

        let control_for_auth = Arc::clone(&control);
        let auth_listener: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            control_for_auth.notify_auth_changed();
        });
        auth.subscribe_changes(Arc::downgrade(&auth_listener));

        let receiver = EventReceiver {
            queue: Arc::clone(&queue),
            coalesce_window: config.coalesce_window,
        };

        let worker_control = Arc::clone(&control);
        let worker_queue = Arc::clone(&queue);
        let handle = thread::Builder::new()
            .name("savehub-events".into())
            .spawn(move || {
                let _guard = WorkerGuard {
                    queue: Arc::clone(&worker_queue),
                    control: Arc::clone(&worker_control),
                    _slot: slot,
                };
                run_worker(auth, config, worker_control, worker_queue);
            })
            .map_err(|e| Error::Invalid(format!("無法啟動即時通知執行緒：{e}")))?;

        Ok((
            Self {
                control,
                queue,
                thread: Mutex::new(Some(handle)),
                _auth_listener: auth_listener,
            },
            receiver,
        ))
    }

    /// 供 Windows 桌面端或 Linux CLI 直接以 `Arc<Engine>` 啟動即時通知連線。
    pub fn start_for_engine(engine: Arc<Engine>, config: EventConfig) -> Result<(Self, EventReceiver)> {
        Self::start(engine, config)
    }

    /// 以 `Arc<Api>` 啟動即時通知連線。
    pub fn start_for_api(api: Arc<Api>, config: EventConfig) -> Result<(Self, EventReceiver)> {
        Self::start(api, config)
    }

    /// 查詢目前的連線狀態。
    pub fn state(&self) -> ConnectionState {
        self.queue.current_state()
    }

    /// 讓退避中的連線立即以目前憑證重試；連線中的 session 只看 [`EventAuth::auth_generation`] 是否改變。
    pub fn notify_auth_updated(&self) {
        self.control.notify_auth_changed();
    }

    /// 要求優雅關閉連線並等待背景執行緒結束。重複呼叫安全無害。
    pub fn shutdown(&self) {
        self.control.request_shutdown();
        if let Some(handle) = lock(&self.thread).take()
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for EventSubscriber {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 接收合併、去重後重讀提示與連線狀態變化的消費端。
pub struct EventReceiver {
    queue: Arc<SharedQueue>,
    coalesce_window: Duration,
}

impl EventReceiver {
    /// 查詢目前連線狀態。
    pub fn state(&self) -> ConnectionState {
        self.queue.current_state()
    }

    /// 阻塞等待下一筆狀態變更或已過合併窗口的 [`ReloadPlan`]；背景執行緒停止且資料排空後回傳 `None`。
    pub fn recv(&self) -> Option<EventNotice> {
        self.recv_inner(None).ok()
    }

    /// 最多等待 `timeout` 取得下一筆通知；已到合併窗口時會準時喚醒。
    pub fn recv_timeout(&self, timeout: Duration) -> std::result::Result<EventNotice, RecvTimeoutError> {
        self.recv_inner(Some(Instant::now() + timeout))
    }

    /// 非阻塞讀取：若有狀態變更或合併窗口已到期的提示立即回傳，否則回傳 `None`。
    pub fn try_recv(&self) -> Option<EventNotice> {
        self.recv_inner(Some(Instant::now())).ok()
    }

    fn recv_inner(&self, deadline: Option<Instant>) -> std::result::Result<EventNotice, RecvTimeoutError> {
        let mut q = lock(&self.queue.state);
        loop {
            if q.last_delivered_state.as_ref() != Some(&q.state) {
                let state = q.state.clone();
                q.last_delivered_state = Some(state.clone());
                return Ok(EventNotice::StateChanged(state));
            }

            if !q.pending.is_empty() {
                let ready_at = q.first_event_at.map(|t| t + self.coalesce_window);
                let now = Instant::now();
                if q.closed || ready_at.is_none_or(|at| now >= at) {
                    let plan = std::mem::take(&mut q.pending);
                    q.first_event_at = None;
                    return Ok(EventNotice::Reload(plan));
                }
                let wait_until = match (deadline, ready_at) {
                    (Some(d), Some(r)) => d.min(r),
                    (None, Some(r)) => r,
                    (Some(d), None) => d,
                    (None, None) => now,
                };
                let remaining = wait_until.saturating_duration_since(now);
                if remaining.is_zero() {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Err(RecvTimeoutError::Timeout);
                    }
                    continue;
                }
                let (next, _) = self
                    .queue
                    .cvar
                    .wait_timeout(q, remaining)
                    .unwrap_or_else(|e| e.into_inner());
                q = next;
                continue;
            }

            if q.closed {
                return Err(RecvTimeoutError::Disconnected);
            }

            match deadline {
                Some(d) => {
                    let remaining = d.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(RecvTimeoutError::Timeout);
                    }
                    let (next, _) = self
                        .queue
                        .cvar
                        .wait_timeout(q, remaining)
                        .unwrap_or_else(|e| e.into_inner());
                    q = next;
                }
                None => {
                    q = self.queue.cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }
}

#[derive(Debug)]
enum HandshakeFailure {
    Http { status: u16, retry_after: Option<Duration> },
    Network,
    InvalidConfig(String),
    Shutdown,
}

enum SessionOutcome {
    Stop(StopReason),
    AuthChanged,
    TokenRejected,
    Retryable {
        reason: DisconnectReason,
        retry_after: Option<Duration>,
    },
}

fn run_worker(
    auth: Arc<dyn EventAuth>,
    config: EventConfig,
    control: Arc<SharedControl>,
    queue: Arc<SharedQueue>,
) {
    let mut backoff_attempt: u32 = 0;
    let mut rejected_token: Option<SecretToken> = None;
    let mut consecutive_auth_failures: u32 = 0;
    let mut consecutive_auth_reconnects: u32 = 0;

    loop {
        if control.is_shutdown() {
            queue.set_state(ConnectionState::Stopped(StopReason::Shutdown));
            return;
        }

        queue.set_state(ConnectionState::Connecting);
        control.clear_auth_changed();

        let creds = match auth.credentials(rejected_token.as_ref().map(SecretToken::expose)) {
            Ok(creds) => {
                rejected_token = None;
                // 上面可能剛由這條執行緒自己換新 token，那次喚醒不算外部變更
                control.clear_auth_changed();
                if auth.auth_generation() != creds.generation {
                    continue;
                }
                creds
            }
            Err(Error::LoggedOut) | Err(Error::Api { status: 401, .. }) => {
                queue.set_state(ConnectionState::Stopped(StopReason::LoggedOut));
                return;
            }
            Err(Error::Invalid(msg)) => {
                queue.set_state(ConnectionState::Stopped(StopReason::InvalidConfiguration(msg)));
                return;
            }
            Err(_) => {
                let delay = compute_backoff(
                    backoff_attempt,
                    config.backoff_initial,
                    config.backoff_max,
                    random_unit(),
                    None,
                    config.max_retry_after,
                );
                queue.set_state(ConnectionState::Reconnecting {
                    reason: DisconnectReason::Network,
                    retry_after: delay,
                    attempt: backoff_attempt,
                });
                backoff_attempt = backoff_attempt.saturating_add(1);
                match control.wait_backoff(delay) {
                    BackoffWake::Shutdown => {
                        queue.set_state(ConnectionState::Stopped(StopReason::Shutdown));
                        return;
                    }
                    BackoffWake::AuthChanged | BackoffWake::Elapsed => continue,
                }
            }
        };

        let ws_url = match events_ws_url(&creds.server) {
            Ok(url) => url,
            Err(e) => {
                queue.set_state(ConnectionState::Stopped(StopReason::InvalidConfiguration(
                    e.to_string(),
                )));
                return;
            }
        };

        let outcome = match connect_ws(&ws_url, &creds.token, &config, &control) {
            Ok(ws) => run_connected_session(
                ws,
                creds.generation,
                &auth,
                &config,
                &control,
                &queue,
                &mut backoff_attempt,
                &mut consecutive_auth_failures,
                &mut consecutive_auth_reconnects,
            ),
            Err(HandshakeFailure::Shutdown) => SessionOutcome::Stop(StopReason::Shutdown),
            Err(HandshakeFailure::InvalidConfig(msg)) => SessionOutcome::Stop(StopReason::InvalidConfiguration(msg)),
            Err(HandshakeFailure::Network) => SessionOutcome::Retryable {
                reason: DisconnectReason::Network,
                retry_after: None,
            },
            Err(HandshakeFailure::Http { status, retry_after }) => classify_http_status(status, retry_after),
        };

        match outcome {
            SessionOutcome::Stop(reason) => {
                queue.set_state(ConnectionState::Stopped(reason));
                return;
            }
            SessionOutcome::AuthChanged => {
                if !auth.is_logged_in() {
                    queue.set_state(ConnectionState::Stopped(StopReason::LoggedOut));
                    return;
                }
                consecutive_auth_reconnects = consecutive_auth_reconnects.saturating_add(1);
                if consecutive_auth_reconnects <= 1 {
                    continue;
                }
                let delay = compute_backoff(
                    backoff_attempt,
                    config.backoff_initial,
                    config.backoff_max,
                    random_unit(),
                    None,
                    config.max_retry_after,
                );
                queue.set_state(ConnectionState::Reconnecting {
                    reason: DisconnectReason::AuthRefreshed,
                    retry_after: delay,
                    attempt: backoff_attempt,
                });
                backoff_attempt = backoff_attempt.saturating_add(1);
                if matches!(control.wait_backoff(delay), BackoffWake::Shutdown) {
                    queue.set_state(ConnectionState::Stopped(StopReason::Shutdown));
                    return;
                }
            }
            SessionOutcome::TokenRejected => {
                rejected_token = Some(creds.token);
                consecutive_auth_failures = consecutive_auth_failures.saturating_add(1);
                if consecutive_auth_failures <= 1 {
                    // 第一次 401/4401 立刻交由唯一的 refresh 流程處理（若正在換發則等待完成）
                    continue;
                }
                let delay = compute_backoff(
                    backoff_attempt,
                    config.backoff_initial,
                    config.backoff_max,
                    random_unit(),
                    None,
                    config.max_retry_after,
                );
                queue.set_state(ConnectionState::Reconnecting {
                    reason: DisconnectReason::AuthRefreshed,
                    retry_after: delay,
                    attempt: backoff_attempt,
                });
                backoff_attempt = backoff_attempt.saturating_add(1);
                if matches!(control.wait_backoff(delay), BackoffWake::Shutdown) {
                    queue.set_state(ConnectionState::Stopped(StopReason::Shutdown));
                    return;
                }
            }
            SessionOutcome::Retryable { reason, retry_after } => {
                let delay = compute_backoff(
                    backoff_attempt,
                    config.backoff_initial,
                    config.backoff_max,
                    random_unit(),
                    retry_after,
                    config.max_retry_after,
                );
                queue.set_state(ConnectionState::Reconnecting {
                    reason,
                    retry_after: delay,
                    attempt: backoff_attempt,
                });
                backoff_attempt = backoff_attempt.saturating_add(1);
                match control.wait_backoff(delay) {
                    BackoffWake::Shutdown => {
                        queue.set_state(ConnectionState::Stopped(StopReason::Shutdown));
                        return;
                    }
                    BackoffWake::AuthChanged => {
                        if !auth.is_logged_in() {
                            queue.set_state(ConnectionState::Stopped(StopReason::LoggedOut));
                            return;
                        }
                    }
                    BackoffWake::Elapsed => {}
                }
            }
        }
    }
}

fn classify_http_status(status: u16, retry_after: Option<Duration>) -> SessionOutcome {
    match status {
        401 => SessionOutcome::TokenRejected,
        404 => SessionOutcome::Stop(StopReason::UnsupportedServer),
        429 => SessionOutcome::Retryable {
            reason: DisconnectReason::RateLimited,
            retry_after,
        },
        503 => SessionOutcome::Retryable {
            reason: DisconnectReason::EventsUnavailable,
            retry_after,
        },
        408 | 500..=599 => SessionOutcome::Retryable {
            reason: DisconnectReason::ServerError { status },
            retry_after,
        },
        // 絕不跟隨重導向（避免 Authorization 標頭外洩），400/403/426 等 4xx 亦不可原樣重試
        300..=499 => SessionOutcome::Stop(StopReason::ClientRejected { status }),
        _ => SessionOutcome::Retryable {
            reason: DisconnectReason::ServerError { status },
            retry_after,
        },
    }
}

fn classify_close_code(code: Option<u16>) -> SessionOutcome {
    match code {
        Some(CLOSE_CODE_REPLACED) => SessionOutcome::Stop(StopReason::ReplacedByNewerConnection),
        Some(CLOSE_CODE_POLICY_VIOLATION) => SessionOutcome::Stop(StopReason::ProtocolViolation {
            code: CLOSE_CODE_POLICY_VIOLATION,
        }),
        Some(CLOSE_CODE_TOKEN_INVALID) => SessionOutcome::TokenRejected,
        Some(CLOSE_CODE_SERVER_SHUTDOWN) => SessionOutcome::Retryable {
            reason: DisconnectReason::ServerShutdown,
            retry_after: None,
        },
        Some(CLOSE_CODE_TRY_AGAIN_LATER) => SessionOutcome::Retryable {
            reason: DisconnectReason::EventsUnavailable,
            retry_after: None,
        },
        other => SessionOutcome::Retryable {
            reason: DisconnectReason::Closed { code: other },
            retry_after: None,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn run_connected_session(
    mut ws: WebSocket<MaybeTlsStream<TcpStream>>,
    connected_generation: u64,
    auth: &Arc<dyn EventAuth>,
    config: &EventConfig,
    control: &Arc<SharedControl>,
    queue: &Arc<SharedQueue>,
    backoff_attempt: &mut u32,
    consecutive_auth_failures: &mut u32,
    consecutive_auth_reconnects: &mut u32,
) -> SessionOutcome {
    let poll_slice = config
        .read_poll_interval
        .min(config.silence_timeout)
        .max(Duration::from_millis(10));
    if set_stream_timeouts(&ws, Some(poll_slice), Some(config.write_timeout)).is_err() {
        return SessionOutcome::Retryable {
            reason: DisconnectReason::Network,
            retry_after: None,
        };
    }

    let mut last_frame_at = Instant::now();

    loop {
        if control.is_shutdown() {
            close_gracefully(&mut ws, "client shutting down");
            return SessionOutcome::Stop(StopReason::Shutdown);
        }
        if auth.auth_generation() != connected_generation {
            close_gracefully(&mut ws, "session updated");
            if !auth.is_logged_in() {
                return SessionOutcome::Stop(StopReason::LoggedOut);
            }
            return SessionOutcome::AuthChanged;
        }

        match ws.read() {
            Ok(Message::Text(text)) => {
                last_frame_at = Instant::now();
                match ChangeEvent::parse_json(text.as_str()) {
                    Ok(event) => {
                        if matches!(event, ChangeEvent::Resync) {
                            // 只有收到 resync 代表訂閱已真正生效，才重設退避與錯誤計數
                            *backoff_attempt = 0;
                            *consecutive_auth_failures = 0;
                            *consecutive_auth_reconnects = 0;
                            queue.set_state(ConnectionState::Connected);
                        }
                        queue.push_event(event);
                    }
                    Err(_) => {
                        close_gracefully(&mut ws, "invalid event payload");
                        return SessionOutcome::Retryable {
                            reason: DisconnectReason::Network,
                            retry_after: None,
                        };
                    }
                }
            }
            Ok(Message::Ping(_)) => {
                last_frame_at = Instant::now();
                // tungstenite 收到 Ping 會自動排隊 Pong，立刻 flush 避免超過伺服器 10 秒心跳時限
                if ws.flush().is_err() {
                    return SessionOutcome::Retryable {
                        reason: DisconnectReason::Network,
                        retry_after: None,
                    };
                }
            }
            Ok(Message::Pong(_)) | Ok(Message::Binary(_)) | Ok(Message::Frame(_)) => {
                // 依契約客戶端絕不送出任何文字或二進位資料訊息
                last_frame_at = Instant::now();
            }
            Ok(Message::Close(frame)) => {
                let code = frame.as_ref().map(|f| u16::from(f.code));
                let _ = ws.flush();
                return classify_close_code(code);
            }
            Err(tungstenite::Error::Io(ref err))
                if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) =>
            {
                if last_frame_at.elapsed() >= config.silence_timeout {
                    close_gracefully(&mut ws, "heartbeat timeout");
                    return SessionOutcome::Retryable {
                        reason: DisconnectReason::SilenceTimeout,
                        retry_after: None,
                    };
                }
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return SessionOutcome::Retryable {
                    reason: DisconnectReason::Closed { code: None },
                    retry_after: None,
                };
            }
            Err(_) => {
                return SessionOutcome::Retryable {
                    reason: DisconnectReason::Network,
                    retry_after: None,
                };
            }
        }
    }
}

fn close_gracefully(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>, reason: &str) {
    let frame = CloseFrame {
        code: CloseCode::Normal,
        reason: reason.into(),
    };
    let _ = ws.close(Some(frame));
    let _ = ws.flush();
}

fn build_handshake_request(
    ws_url: &str,
    token: &SecretToken,
) -> std::result::Result<tungstenite::handshake::client::Request, HandshakeFailure> {
    let raw_token = token.expose();
    if raw_token.is_empty() || raw_token.bytes().any(|b| b == b'\r' || b == b'\n') {
        return Err(HandshakeFailure::InvalidConfig("access token 格式無效".into()));
    }
    let mut request = ws_url
        .into_client_request()
        .map_err(|_| HandshakeFailure::InvalidConfig("無法建立 WebSocket 握手請求".into()))?;
    let mut auth_header = HeaderValue::from_str(&format!("Bearer {raw_token}"))
        .map_err(|_| HandshakeFailure::InvalidConfig("access token 格式無效".into()))?;
    auth_header.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, auth_header);
    Ok(request)
}

fn build_tls_connector(ws_url: &str) -> std::result::Result<Connector, HandshakeFailure> {
    let uri: Uri = ws_url
        .parse()
        .map_err(|_| HandshakeFailure::InvalidConfig("WebSocket 網址格式錯誤".into()))?;
    match uri.scheme_str() {
        Some("wss") => {
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let mut tls_config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| HandshakeFailure::InvalidConfig(format!("無法初始化 TLS 協定版本：{e}")))?
                .with_platform_verifier()
                .map_err(|e| HandshakeFailure::InvalidConfig(format!("無法載入系統憑證驗證器：{e}")))?
                .with_no_client_auth();
            // 明確宣告 HTTP/1.1，避免反向代理或 CDN 升級為 HTTP/2 而破壞 RFC 6455 握手
            tls_config.alpn_protocols = vec![b"http/1.1".to_vec()];
            Ok(Connector::Rustls(Arc::new(tls_config)))
        }
        Some("ws") if is_local_host(uri.host()) => Ok(Connector::Plain),
        _ => Err(HandshakeFailure::InvalidConfig(
            "非本機 WebSocket 連線必須使用 wss://".into(),
        )),
    }
}

fn connect_ws(
    ws_url: &str,
    token: &SecretToken,
    config: &EventConfig,
    control: &SharedControl,
) -> std::result::Result<WebSocket<MaybeTlsStream<TcpStream>>, HandshakeFailure> {
    if control.is_shutdown() {
        return Err(HandshakeFailure::Shutdown);
    }
    let uri: Uri = ws_url
        .parse()
        .map_err(|_| HandshakeFailure::InvalidConfig("WebSocket 網址格式錯誤".into()))?;
    let host = uri
        .host()
        .ok_or_else(|| HandshakeFailure::InvalidConfig("WebSocket 網址缺少主機名稱".into()))?;
    let port = uri.port_u16().unwrap_or(match uri.scheme_str() {
        Some("wss") => 443,
        Some("ws") => 80,
        _ => return Err(HandshakeFailure::InvalidConfig("不支援的 WebSocket 協定".into())),
    });

    let request = build_handshake_request(ws_url, token)?;
    let connector = build_tls_connector(ws_url)?;

    let tcp = connect_tcp(host, port, config.connect_timeout).map_err(|_| {
        if control.is_shutdown() {
            HandshakeFailure::Shutdown
        } else {
            HandshakeFailure::Network
        }
    })?;
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(Some(config.handshake_timeout));
    let _ = tcp.set_write_timeout(Some(config.handshake_timeout));
    if let Ok(cancel_handle) = tcp.try_clone() {
        control.set_handshake_socket(Some(cancel_handle));
    }

    let ws_config = WebSocketConfig::default()
        .read_buffer_size(WS_READ_BUFFER_BYTES)
        .write_buffer_size(WS_WRITE_BUFFER_BYTES)
        .max_write_buffer_size(WS_MAX_WRITE_BUFFER_BYTES)
        .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_WS_FRAME_BYTES));

    let handshake_deadline = Instant::now() + config.handshake_timeout;
    let mut attempt = client_tls_with_config(request, tcp, Some(ws_config), Some(connector));
    let result = loop {
        match attempt {
            Ok((ws, _response)) => break Ok(ws),
            Err(HandshakeError::Interrupted(mid)) => {
                if control.is_shutdown() {
                    break Err(HandshakeFailure::Shutdown);
                }
                if Instant::now() >= handshake_deadline {
                    break Err(HandshakeFailure::Network);
                }
                attempt = mid.handshake();
            }
            Err(HandshakeError::Failure(tungstenite::Error::Http(response))) => {
                let status = response.status().as_u16();
                let retry_after = response
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|raw| parse_retry_after(raw, SystemTime::now()));
                break Err(HandshakeFailure::Http { status, retry_after });
            }
            Err(HandshakeError::Failure(_)) => {
                if control.is_shutdown() {
                    break Err(HandshakeFailure::Shutdown);
                }
                break Err(HandshakeFailure::Network);
            }
        }
    };
    control.set_handshake_socket(None);
    result
}

fn connect_tcp(host: &str, port: u16, timeout: Duration) -> std::io::Result<TcpStream> {
    // http::Uri::host() 對 IPv6 會保留中括號（例如 "[::1]"），解析位址前須移除
    let lookup_host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let addrs: Vec<SocketAddr> = (lookup_host, port).to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(std::io::Error::new(
            ErrorKind::AddrNotAvailable,
            "找不到可用的伺服器位址",
        ));
    }
    let deadline = Instant::now() + timeout;
    let mut last_err = None;
    for (idx, addr) in addrs.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let left = (addrs.len() - idx) as u32;
        let slice = remaining
            .checked_div(left)
            .unwrap_or(remaining)
            .max(Duration::from_millis(250))
            .min(remaining);
        match TcpStream::connect_timeout(addr, slice) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::new(ErrorKind::TimedOut, "連線逾時")))
}

fn set_stream_timeouts(
    ws: &WebSocket<MaybeTlsStream<TcpStream>>,
    read: Option<Duration>,
    write: Option<Duration>,
) -> std::io::Result<()> {
    let tcp = match ws.get_ref() {
        MaybeTlsStream::Plain(tcp) => tcp,
        MaybeTlsStream::Rustls(tls) => tls.get_ref(),
        _ => return Ok(()),
    };
    tcp.set_read_timeout(read)?;
    tcp.set_write_timeout(write)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::atomic::AtomicU64;

    use tungstenite::handshake::server::{ErrorResponse, Request, Response};

    use super::*;

    #[test]
    fn ws_url_enforces_tls_and_forbids_credentials_in_url() {
        assert_eq!(
            events_ws_url("https://save.example/").unwrap(),
            "wss://save.example/api/v1/events"
        );
        assert_eq!(
            events_ws_url("https://save.example/sub/").unwrap(),
            "wss://save.example/sub/api/v1/events"
        );
        assert_eq!(
            events_ws_url("http://localhost:8080").unwrap(),
            "ws://localhost:8080/api/v1/events"
        );
        assert_eq!(
            events_ws_url("http://127.0.0.1:8080").unwrap(),
            "ws://127.0.0.1:8080/api/v1/events"
        );
        assert_eq!(
            events_ws_url("http://[::1]:8080").unwrap(),
            "ws://[::1]:8080/api/v1/events"
        );

        for bad in [
            "http://save.example",
            "http://localhost.evil.example",
            "https://save.example?token=secret",
            "https://save.example#frag",
            "https://user:pass@save.example",
            "ftp://save.example",
            "",
        ] {
            assert!(events_ws_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn secret_token_and_request_do_not_leak_in_debug() {
        let token = SecretToken::new("super-secret-access-token");
        let creds = EventCredentials {
            server: "https://save.example".into(),
            token: token.clone(),
            generation: 1,
        };
        let debug = format!("{creds:?}");
        assert!(!debug.contains("super-secret-access-token"));
        assert!(debug.contains("[REDACTED]"));

        let req = build_handshake_request("wss://save.example/api/v1/events", &token).unwrap();
        let auth = req.headers().get(AUTHORIZATION).unwrap();
        assert!(auth.is_sensitive());
        assert_eq!(auth.to_str().unwrap(), "Bearer super-secret-access-token");
        assert!(req.headers().get("Origin").is_none());
        assert!(req.headers().get("Sec-WebSocket-Protocol").is_none());
        assert!(req.headers().get("Sec-WebSocket-Extensions").is_none());
        assert!(!format!("{:?}", req.headers()).contains("super-secret-access-token"));
    }

    #[test]
    fn parses_change_events_and_degrades_unknown_types_to_resync() {
        assert_eq!(ChangeEvent::parse_json(r#"{"type":"resync"}"#).unwrap(), ChangeEvent::Resync);
        assert_eq!(
            ChangeEvent::parse_json(r#"{"type":"game.changed","gameId":"g1","extra":123}"#).unwrap(),
            ChangeEvent::GameChanged { game_id: "g1".into() }
        );
        assert_eq!(
            ChangeEvent::parse_json(r#"{"type":"target.changed","gameId":"g2"}"#).unwrap(),
            ChangeEvent::TargetChanged { game_id: "g2".into() }
        );
        assert_eq!(
            ChangeEvent::parse_json(r#"{"type":"snapshot.changed","gameId":"g3"}"#).unwrap(),
            ChangeEvent::SnapshotChanged { game_id: "g3".into() }
        );
        assert_eq!(
            ChangeEvent::parse_json(r#"{"type":"conflict.changed","gameId":"g4"}"#).unwrap(),
            ChangeEvent::ConflictChanged { game_id: "g4".into() }
        );
        // 未來新增的事件類型或缺少 gameId 一律降級為 resync
        assert_eq!(
            ChangeEvent::parse_json(r#"{"type":"catalog.updated","gameId":"g5"}"#).unwrap(),
            ChangeEvent::Resync
        );
        assert_eq!(
            ChangeEvent::parse_json(r#"{"type":"game.changed"}"#).unwrap(),
            ChangeEvent::Resync
        );
        assert_eq!(
            ChangeEvent::parse_json(r#"{"type":"game.changed","gameId":"   "}"#).unwrap(),
            ChangeEvent::Resync
        );
        assert!(ChangeEvent::parse_json("not-json").is_err());
    }

    #[test]
    fn reload_plan_deduplicates_and_collapses_on_backpressure() {
        let mut plan = ReloadPlan::default();
        assert!(plan.is_empty());

        for _ in 0..10 {
            plan.push(ChangeEvent::GameChanged { game_id: "g1".into() }, 4);
        }
        assert_eq!(plan.distinct_count(), 1);
        assert!(plan.needs_games_reload());
        assert!(!plan.full_resync);

        plan.push(ChangeEvent::ConflictChanged { game_id: "g2".into() }, 4);
        plan.push(ChangeEvent::TargetChanged { game_id: "g3".into() }, 4);
        plan.push(ChangeEvent::SnapshotChanged { game_id: "g4".into() }, 4);
        assert_eq!(plan.distinct_count(), 4);
        assert!(plan.needs_conflicts_reload());
        assert!(plan.needs_targets_reload("g3"));
        assert!(plan.needs_snapshots_reload("g4"));
        assert!(!plan.full_resync);

        // 超過有界上限 4 -> 折疊為 full_resync 並釋放個別集合
        plan.push(ChangeEvent::GameChanged { game_id: "g5".into() }, 4);
        assert!(plan.full_resync);
        assert_eq!(plan.distinct_count(), 0);
        assert!(plan.needs_games_reload());
        assert!(plan.needs_targets_reload("any"));
        assert!(plan.needs_snapshots_reload("any"));
        assert!(plan.needs_conflicts_reload());
    }

    #[test]
    fn backoff_respects_bounds_jitter_and_retry_after() {
        let init = Duration::from_secs(1);
        let max = Duration::from_secs(60);
        let cap = Duration::from_secs(3600);

        assert_eq!(compute_backoff(0, init, max, 0.0, None, cap), Duration::from_secs(1));
        assert_eq!(compute_backoff(0, init, max, 1.0, None, cap), Duration::from_millis(1250));
        assert_eq!(compute_backoff(1, init, max, 0.0, None, cap), Duration::from_secs(2));
        assert_eq!(compute_backoff(2, init, max, 0.0, None, cap), Duration::from_secs(4));
        assert_eq!(compute_backoff(5, init, max, 0.0, None, cap), Duration::from_secs(32));
        // 上限 60s 時在 [45s, 60s] 之間加入隨機延遲
        assert_eq!(compute_backoff(6, init, max, 0.0, None, cap), Duration::from_secs(45));
        assert_eq!(compute_backoff(6, init, max, 1.0, None, cap), Duration::from_secs(60));
        assert_eq!(compute_backoff(20, init, max, 1.0, None, cap), Duration::from_secs(60));

        // 有 Retry-After 時取較大者，但受 max_retry_after 約束
        assert_eq!(
            compute_backoff(0, init, max, 0.0, Some(Duration::from_secs(15)), cap),
            Duration::from_secs(15)
        );
        assert_eq!(
            compute_backoff(0, init, max, 0.0, Some(Duration::from_secs(99999)), cap),
            cap
        );
    }

    #[test]
    fn parses_retry_after_seconds_and_http_date() {
        let now = UNIX_EPOCH + Duration::from_secs(784_111_700);
        assert_eq!(parse_retry_after("42", now), Some(Duration::from_secs(42)));
        assert_eq!(parse_retry_after(" 0 ", now), Some(Duration::ZERO));
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", now),
            Some(Duration::from_secs(77))
        );
        // 過去的時間回傳 0
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:40:00 GMT", now),
            Some(Duration::ZERO)
        );
        assert_eq!(parse_retry_after("-5", now), None);
        assert_eq!(parse_retry_after("not-a-date", now), None);
    }

    #[test]
    fn polling_interval_relaxes_only_when_connected() {
        let normal = DEFAULT_NORMAL_POLL_INTERVAL;
        let connected = DEFAULT_CONNECTED_POLL_INTERVAL;
        assert_eq!(ConnectionState::Connecting.recommended_poll_interval(normal, connected), normal);
        assert_eq!(
            ConnectionState::Connected.recommended_poll_interval(normal, connected),
            connected
        );
        assert_eq!(
            ConnectionState::Reconnecting {
                reason: DisconnectReason::RateLimited,
                retry_after: Duration::from_secs(10),
                attempt: 1,
            }
            .recommended_poll_interval(normal, connected),
            normal
        );
        assert_eq!(
            ConnectionState::Stopped(StopReason::UnsupportedServer).recommended_poll_interval(normal, connected),
            normal
        );
        assert!(ConnectionState::Stopped(StopReason::UnsupportedServer).is_legacy_polling_only());
    }

    #[test]
    fn close_codes_and_http_statuses_decide_whether_to_reconnect() {
        assert!(matches!(
            classify_close_code(Some(4409)),
            SessionOutcome::Stop(StopReason::ReplacedByNewerConnection)
        ));
        assert!(matches!(
            classify_close_code(Some(1008)),
            SessionOutcome::Stop(StopReason::ProtocolViolation { code: 1008 })
        ));
        assert!(matches!(classify_close_code(Some(4401)), SessionOutcome::TokenRejected));
        for code in [Some(1001), Some(1013), Some(1000), None] {
            assert!(matches!(classify_close_code(code), SessionOutcome::Retryable { .. }), "{code:?}");
        }

        assert!(matches!(classify_http_status(401, None), SessionOutcome::TokenRejected));
        assert!(matches!(
            classify_http_status(404, None),
            SessionOutcome::Stop(StopReason::UnsupportedServer)
        ));
        // 重導向不可跟隨，否則權杖會送到其他主機
        for status in [302, 400, 403, 426] {
            assert!(matches!(
                classify_http_status(status, None),
                SessionOutcome::Stop(StopReason::ClientRejected { .. })
            ));
        }
        for status in [429, 503] {
            let wait = Duration::from_secs(10);
            assert!(matches!(
                classify_http_status(status, Some(wait)),
                SessionOutcome::Retryable { retry_after: Some(d), .. } if d == wait
            ));
        }
    }

    struct FakeAuth {
        server: String,
        generation: AtomicU64,
        logged_in: AtomicBool,
        /// 下一次取得憑證時先換新 token，如同 access token 已過期。
        expired: AtomicBool,
        slot: Arc<AtomicBool>,
        listeners: Mutex<Vec<Weak<dyn Fn() + Send + Sync>>>,
    }

    impl FakeAuth {
        fn new(listener: &TcpListener, expired: bool) -> Arc<Self> {
            Arc::new(Self {
                server: format!("http://{}", listener.local_addr().unwrap()),
                generation: AtomicU64::new(0),
                logged_in: AtomicBool::new(true),
                expired: AtomicBool::new(expired),
                slot: Arc::default(),
                listeners: Mutex::default(),
            })
        }

        fn bump(&self) {
            self.generation.fetch_add(1, Ordering::SeqCst);
            for wake in lock(&self.listeners).iter().filter_map(Weak::upgrade) {
                wake();
            }
        }

        fn logout(&self) {
            self.logged_in.store(false, Ordering::SeqCst);
            self.bump();
        }
    }

    impl EventAuth for FakeAuth {
        fn credentials(&self, rejected: Option<&str>) -> Result<EventCredentials> {
            if !self.is_logged_in() {
                return Err(Error::LoggedOut);
            }
            if self.expired.swap(false, Ordering::SeqCst) || rejected.is_some() {
                self.bump();
            }
            let generation = self.auth_generation();
            Ok(EventCredentials {
                server: self.server.clone(),
                token: SecretToken::new(format!("token-{generation}")),
                generation,
            })
        }

        fn auth_generation(&self) -> u64 {
            self.generation.load(Ordering::SeqCst)
        }

        fn is_logged_in(&self) -> bool {
            self.logged_in.load(Ordering::SeqCst)
        }

        fn acquire_slot(&self) -> Result<EventSlot> {
            EventSlot::from_flag(self.slot.clone())
        }

        fn subscribe_changes(&self, wake: Weak<dyn Fn() + Send + Sync>) {
            lock(&self.listeners).push(wake);
        }
    }

    fn fast_config() -> EventConfig {
        EventConfig {
            coalesce_window: Duration::ZERO,
            backoff_initial: Duration::from_millis(10),
            backoff_max: Duration::from_millis(20),
            read_poll_interval: Duration::from_millis(10),
            ..EventConfig::default()
        }
    }

    /// 接受一條連線、確認權杖只在標頭中，再送出 `resync`。
    fn accept(listener: &TcpListener, token: &str) -> WebSocket<TcpStream> {
        let (tcp, _) = listener.accept().unwrap();
        let expected = format!("Bearer {token}");
        let check = |request: &Request, response: Response| -> std::result::Result<Response, ErrorResponse> {
            assert_eq!(request.uri().to_string(), "/api/v1/events");
            assert_eq!(request.headers().get(AUTHORIZATION).unwrap().to_str().unwrap(), expected);
            Ok(response)
        };
        let mut ws = tungstenite::accept_hdr(tcp, check).unwrap();
        ws.send(Message::text(r#"{"type":"resync"}"#)).unwrap();
        ws
    }

    fn close(mut ws: WebSocket<TcpStream>, code: u16) {
        let frame = CloseFrame {
            code: CloseCode::from(code),
            reason: "".into(),
        };
        let _ = ws.close(Some(frame));
        while ws.read().is_ok() {}
    }

    #[test]
    fn replaced_connection_stops_and_own_refresh_does_not_reconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let auth = FakeAuth::new(&listener, true);
        let (replace, wait) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let ws = accept(&listener, "token-1");
            wait.recv().unwrap();
            close(ws, CLOSE_CODE_REPLACED);
            listener
        });
        let (subscriber, receiver) = EventSubscriber::start(auth.clone(), fast_config()).unwrap();
        assert!(EventSubscriber::start(auth, fast_config()).is_err(), "每台裝置只能有一條連線");
        replace.send(()).unwrap();

        let mut plans = Vec::new();
        while let Some(notice) = receiver.recv() {
            if let EventNotice::Reload(plan) = notice {
                plans.push(plan);
            }
        }
        assert!(plans.iter().any(|p| p.full_resync));
        assert_eq!(
            subscriber.state(),
            ConnectionState::Stopped(StopReason::ReplacedByNewerConnection)
        );
        let listener = server.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        thread::sleep(Duration::from_millis(200));
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn rejected_token_is_refreshed_and_logout_stops() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let auth = FakeAuth::new(&listener, false);
        let (reconnected, wait) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            close(accept(&listener, "token-0"), CLOSE_CODE_TOKEN_INVALID);
            let mut ws = accept(&listener, "token-1");
            reconnected.send(()).unwrap();
            while ws.read().is_ok() {}
        });
        let (subscriber, receiver) = EventSubscriber::start(auth.clone(), fast_config()).unwrap();
        wait.recv_timeout(Duration::from_secs(10)).unwrap();
        auth.logout();
        while receiver.recv().is_some() {}
        assert_eq!(subscriber.state(), ConnectionState::Stopped(StopReason::LoggedOut));
        server.join().unwrap();
    }

    #[test]
    fn silent_connection_is_dropped_and_shutdown_interrupts_backoff() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let auth = FakeAuth::new(&listener, false);
        let server = thread::spawn(move || {
            let mut ws = accept(&listener, "token-0");
            while ws.read().is_ok() {}
        });
        let config = EventConfig {
            silence_timeout: Duration::from_millis(200),
            backoff_initial: Duration::from_secs(60),
            backoff_max: Duration::from_secs(60),
            ..fast_config()
        };
        let (subscriber, receiver) = EventSubscriber::start(auth, config).unwrap();
        loop {
            let notice = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
            if let EventNotice::StateChanged(ConnectionState::Reconnecting { reason, .. }) = notice {
                assert_eq!(reason, DisconnectReason::SilenceTimeout);
                break;
            }
        }
        let started = Instant::now();
        subscriber.shutdown();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(subscriber.state(), ConnectionState::Stopped(StopReason::Shutdown));
        server.join().unwrap();
    }
}
