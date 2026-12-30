use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ureq::http::{Method, Request, Response};
use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, Body, SendBody};

use crate::bandwidth::Paced;
use crate::disk_space::ensure;
use crate::hashing::{copy_hash, hash_file};
use crate::manifest::{FileEntry, Files};
use crate::scanner::Kind;
use crate::{Error, Result};

/// 保存 refresh token；Windows 使用認證管理員。
pub trait TokenStore: Send + Sync {
    fn load(&self) -> Option<String>;
    fn save(&self, token: Option<&str>) -> std::result::Result<(), String>;
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Game {
    pub id: String,
    pub name: String,
    pub config_version: i64,
    pub latest: Option<Summary>,
    pub open_conflict_count: i64,
    /// 最新版是否引用了遺失的 blob；舊版 server 未提供時為 false。
    #[serde(default)]
    pub has_missing_blobs: bool,
    pub deleted_at: Option<Timestamp>,
    /// 封存時間；舊版 server 未提供時視為未封存。
    #[serde(default)]
    pub archived_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub id: String,
    pub device_id: String,
    pub device_name: String,
    /// completed、conflicted 等 server 端 snapshot 狀態。
    #[serde(default)]
    pub status: String,
    pub pinned: bool,
    pub file_count: u64,
    pub total_bytes: u64,
    pub latest_file_modified_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub purge_at: Option<Timestamp>,
    /// 使用者備註；舊版 server 未提供時為空字串。
    #[serde(default)]
    pub note: String,
}

/// OpenAPI `SnapshotSummary` 的既有核心型別別名。
pub type SnapshotSummary = Summary;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    #[serde(flatten)]
    pub summary: Summary,
    pub game_id: String,
    target_keys: Vec<String>,
    manifest: Manifest,
}

#[derive(Clone, Debug, Deserialize)]
struct Manifest {
    entries: Vec<ManifestEntry>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestEntry {
    target_key: String,
    #[serde(flatten)]
    file: FileEntry,
}

impl Snapshot {
    pub(crate) fn comparison_files(&self) -> Result<Files> {
        let files = self.files();
        let entries = &self.manifest.entries;
        let keys: HashSet<_> = self.target_keys.iter().collect();
        if self.summary.status != "completed"
            || self.summary.id.is_empty()
            || self.summary.purge_at.is_some()
            || keys.is_empty()
            || keys.iter().any(|key| crate::catalog::validate_target_key(key).is_err())
            || keys.len() != self.target_keys.len()
            || files.len() != keys.len()
            || entries.len() as u64 != self.summary.file_count
            || entries.iter().try_fold(0u64, |sum, e| sum.checked_add(e.file.size)) != Some(self.summary.total_bytes)
        {
            return Err(Error::Invalid("伺服器最新版清單不完整".into()));
        }
        for group in files.values() {
            if let [file] = group.as_slice()
                && file.path == "."
                && file.hash.len() == 64
                && file.hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                continue;
            }
            crate::manifest::check_paths(group)?;
        }
        Ok(files)
    }

    /// 依目標分組；沒有檔案的目標是空清單，未涵蓋的目標不會出現。
    pub fn files(&self) -> Files {
        let mut out: Files = self.target_keys.iter().map(|k| (k.clone(), vec![])).collect();
        for entry in &self.manifest.entries {
            out.entry(entry.target_key.clone())
                .or_default()
                .push(entry.file.clone());
        }
        out
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncTarget {
    pub id: String,
    pub key: String,
    pub kind: Kind,
    pub include_patterns: Vec<String>,
    pub exclude_patterns: Vec<String>,
    #[serde(default)]
    pub bindings: Vec<Binding>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Binding {
    pub device_id: String,
    pub local_path_hint: String,
    pub linked: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub id: String,
    pub device_id: String,
    pub status: String,
    pub resolution: Option<String>,
    pub result_snapshot_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictDetail {
    pub conflict: Conflict,
    pub local_snapshot: Snapshot,
    pub latest_snapshot: Snapshot,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Created {
    pub snapshot_id: String,
    pub status: String,
    pub missing_blob_hashes: HashSet<String>,
    pub max_upload_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Retention {
    pub max_snapshots: u32,
    pub keep_daily_days: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tokens {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
}

#[derive(Deserialize)]
struct LoginResponse {
    #[serde(flatten)]
    tokens: Tokens,
    device: Device,
}

#[derive(Deserialize)]
struct Device {
    id: String,
}

#[derive(Default)]
struct Session {
    server: String,
    access: Option<(String, Instant)>,
}

type AuthListener = Weak<dyn Fn() + Send + Sync>;

/// 確保同一個 `Api` 實例（每台裝置）同時至多只有一條進行中的即時通知連線。
pub(crate) struct EventSlotGuard(Arc<AtomicBool>);

impl Drop for EventSlotGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct Api {
    agent: Agent,
    tokens: Box<dyn TokenStore>,
    /// refresh 會同時換掉兩個 token，持有此鎖才能送出，避免同時換發而被登出。
    session: Mutex<Session>,
    /// 每次登入、換新或登出遞增，供即時通知連線偵測認證狀態改變。
    auth_generation: AtomicU64,
    auth_listeners: Mutex<Vec<AuthListener>>,
    event_slot: Arc<AtomicBool>,
}

const JSON_LIMIT: u64 = 64 << 20;
const MAX_UPLOAD_CONFLICT_RETRIES: u32 = 5;
const MAX_UPLOAD_TOTAL_CONFLICTS: u32 = 16;

fn upload_in_progress_backoff(attempt: u32) -> Duration {
    #[cfg(test)]
    {
        Duration::from_millis(5 * u64::from(attempt.min(4)))
    }
    #[cfg(not(test))]
    {
        Duration::from_millis(200u64 << attempt.min(4))
    }
}

fn network(e: ureq::Error) -> Error {
    Error::Network(e.to_string())
}

/// 帳密與 token 不可經由明文 HTTP 傳送；只有本機開發例外。
pub fn normalize_server(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    let uri: ureq::http::Uri = url.parse().map_err(|_| Error::Invalid("伺服器網址格式錯誤".into()))?;
    let local = matches!(uri.host(), Some("localhost" | "127.0.0.1" | "[::1]"));
    match uri.scheme_str() {
        Some("https") => Ok(url.into()),
        Some("http") if local => Ok(url.into()),
        _ => Err(Error::Invalid("伺服器網址必須以 https:// 開頭".into())),
    }
}

impl Api {
    pub fn new(server: String, tokens: Box<dyn TokenStore>) -> Api {
        // 不設整體時限，大檔傳輸可能很久；改以單次讀寫的閒置時間判斷斷線。
        // 讀取要夠長，因為 server 收完最後一段後需要 fsync。
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_resolve(Some(Duration::from_secs(10)))
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_per_read(Some(Duration::from_secs(120)))
            .timeout_per_write(Some(Duration::from_secs(60)))
            .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
            .build()
            .into();
        Api {
            agent,
            tokens,
            session: Mutex::new(Session { server, access: None }),
            auth_generation: AtomicU64::new(0),
            auth_listeners: Mutex::new(Vec::new()),
            event_slot: Arc::new(AtomicBool::new(false)),
        }
    }

    fn session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn logged_in(&self) -> bool {
        self.tokens.load().is_some()
    }

    /// 目前連線的伺服器位址（尚未設定時為空字串）。
    pub fn server(&self) -> String {
        self.session().server.clone()
    }

    #[cfg(test)]
    pub(crate) fn set_test_access_token(&self, token: &str) {
        self.session().access = Some((token.into(), Instant::now() + Duration::from_secs(300)));
    }

    /// 每次登入、refresh 換新或登出後遞增；不含任何機密內容，可供即時通知偵測 token 異動。
    pub fn auth_generation(&self) -> u64 {
        self.auth_generation.load(Ordering::Acquire)
    }

    pub(crate) fn event_access(&self, rejected: Option<&str>) -> Result<(String, String, u64)> {
        self.access_with_generation(rejected)
    }

    pub(crate) fn acquire_event_slot(&self) -> Result<EventSlotGuard> {
        self.event_slot
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::Invalid("此裝置已存在進行中的即時通知連線".into()))?;
        Ok(EventSlotGuard(Arc::clone(&self.event_slot)))
    }

    pub(crate) fn subscribe_auth_changes(&self, listener: AuthListener) {
        let mut listeners = self.auth_listeners.lock().unwrap_or_else(|e| e.into_inner());
        listeners.retain(|weak| weak.strong_count() > 0);
        listeners.push(listener);
    }

    fn bump_auth_generation(&self) -> u64 {
        self.auth_generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn notify_auth_changed(&self) {
        let callbacks: Vec<Arc<dyn Fn() + Send + Sync>> = {
            let mut listeners = self.auth_listeners.lock().unwrap_or_else(|e| e.into_inner());
            let mut live = Vec::with_capacity(listeners.len());
            listeners.retain(|weak| {
                if let Some(cb) = weak.upgrade() {
                    live.push(cb);
                    true
                } else {
                    false
                }
            });
            live
        };
        for cb in callbacks {
            cb();
        }
    }

    fn keep(&self, session: &mut Session, t: Tokens) -> Result<()> {
        self.tokens.save(Some(&t.refresh_token)).map_err(Error::Invalid)?;
        // 提早一分鐘換新，避免大檔送到一半才過期
        let expires = Instant::now() + Duration::from_secs(t.expires_in.saturating_sub(60));
        session.access = Some((t.access_token, expires));
        Ok(())
    }

    /// 登入並回傳裝置 ID。
    pub fn login(
        &self,
        server: &str,
        username: &str,
        password: &str,
        installation_id: &str,
        device_name: &str,
    ) -> Result<String> {
        let server = normalize_server(server)?;
        let platform = if cfg!(windows) { "windows" } else { "linux" };
        let body = json!({
            "username": username, "password": password, "installationId": installation_id,
            "deviceName": device_name, "platform": platform,
        });
        let device_id = {
            let mut session = self.session();
            let response = self.send(&server, Method::POST, "/auth/login", None, Some(&body))?;
            let login: LoginResponse = read(response)?;
            session.server = server;
            self.keep(&mut session, login.tokens)?;
            self.bump_auth_generation();
            login.device.id
        };
        self.notify_auth_changed();
        Ok(device_id)
    }

    pub fn logout(&self) -> Result<()> {
        let result = {
            let mut session = self.session();
            if let Some(token) = self.tokens.load() {
                // 離線時仍可登出；伺服器上的 session 會自行過期或由其他裝置撤銷
                let _ = self.send(
                    &session.server,
                    Method::POST,
                    "/auth/logout",
                    None,
                    Some(&json!({ "refreshToken": token })),
                );
            }
            session.access = None;
            let saved = self.tokens.save(None).map_err(Error::Invalid);
            self.bump_auth_generation();
            saved
        };
        self.notify_auth_changed();
        result
    }

    /// 取得可用的 access token；`rejected` 是剛被 server 拒絕的那個。
    fn access(&self, rejected: Option<&str>) -> Result<(String, String)> {
        let (server, token, _) = self.access_with_generation(rejected)?;
        Ok((server, token))
    }

    /// 取得可用的 access token 與目前的 session 世代；`rejected` 是剛被 server 拒絕的那個。
    fn access_with_generation(&self, rejected: Option<&str>) -> Result<(String, String, u64)> {
        let mut notify = false;
        let result = {
            let mut session = self.session();
            if session.server.trim().is_empty() {
                Err(Error::LoggedOut)
            } else if let Some((token, expires)) = &session.access
                && *expires > Instant::now()
                && rejected != Some(token)
            {
                Ok((
                    session.server.clone(),
                    token.clone(),
                    self.auth_generation.load(Ordering::Acquire),
                ))
            } else {
                let refresh = self.tokens.load().ok_or(Error::LoggedOut)?;
                let response = self.send(
                    &session.server,
                    Method::POST,
                    "/auth/refresh",
                    None,
                    Some(&json!({ "refreshToken": refresh })),
                )?;
                match read::<Tokens>(response) {
                    Ok(tokens) => {
                        self.keep(&mut session, tokens)?;
                        let generation = self.bump_auth_generation();
                        notify = true;
                        let token = session.access.as_ref().map(|a| a.0.clone()).ok_or(Error::LoggedOut)?;
                        Ok((session.server.clone(), token, generation))
                    }
                    Err(Error::Api { status: 401, .. }) => {
                        session.access = None;
                        self.tokens.save(None).map_err(Error::Invalid)?;
                        self.bump_auth_generation();
                        notify = true;
                        Err(Error::LoggedOut)
                    }
                    Err(e) => Err(e),
                }
            }
        };
        if notify {
            self.notify_auth_changed();
        }
        result
    }

    fn send(
        &self,
        server: &str,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> Result<Response<Body>> {
        let mut request = Request::builder().method(method).uri(format!("{server}/api/v1{path}"));
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let bad = |e: ureq::http::Error| Error::Invalid(format!("無法建立請求：{e}"));
        match body {
            Some(body) => {
                let request = request
                    .header("Content-Type", "application/json")
                    .body(serde_json::to_vec(body)?);
                self.agent.run(request.map_err(bad)?)
            }
            None => self.agent.run(request.body(()).map_err(bad)?),
        }
        .map_err(network)
    }

    pub(crate) fn request(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Response<Body>> {
        let (server, token) = self.access(None)?;
        let response = self.send(&server, method.clone(), path, Some(&token), body)?;
        if response.status() != 401 {
            return Ok(response);
        }
        let (server, token) = self.access(Some(&token))?;
        self.send(&server, method, path, Some(&token), body)
    }

    pub(crate) fn call<T: DeserializeOwned>(&self, method: Method, path: &str, body: Option<Value>) -> Result<T> {
        read(self.request(method, path, body.as_ref())?)
    }

    fn call_empty(&self, method: Method, path: &str, body: Option<Value>) -> Result<()> {
        check(self.request(method, path, body.as_ref())?).map(|_| ())
    }

    /// 其他裝置會被登出，目前裝置不受影響。
    pub fn change_password(&self, current: &str, new: &str) -> Result<()> {
        let body = json!({ "currentPassword": current, "newPassword": new });
        self.call_empty(Method::POST, "/auth/password", Some(body))
    }

    pub fn devices(&self) -> Result<Value> {
        self.call(Method::GET, "/devices", None)
    }

    pub fn revoke_device(&self, id: &str) -> Result<()> {
        self.call_empty(Method::DELETE, &format!("/devices/{id}"), None)
    }

    pub fn storage(&self) -> Result<Value> {
        self.call(Method::GET, "/storage", None)
    }

    pub fn games(&self) -> Result<Vec<Game>> {
        self.list_games(false, Ok)
    }

    /// 已刪除、仍在寬限期內可救回的遊戲。
    /// 舊版 server 若忽略 `deleted=true` 而回傳現存遊戲，只保留帶有刪除時間的項目。
    pub fn deleted_games(&self) -> Result<Vec<Game>> {
        Ok(self
            .list_games(true, Ok)?
            .into_iter()
            .filter(|game| game.deleted_at.is_some())
            .collect())
    }

    pub(crate) fn list_games<T: DeserializeOwned>(
        &self,
        deleted: bool,
        mut read_game: impl FnMut(T) -> Result<Game>,
    ) -> Result<Vec<Game>> {
        #[derive(Deserialize)]
        struct List<T> {
            games: Vec<T>,
        }
        let mut out = Vec::new();
        for page in 1.. {
            let path = format!("/games?deleted={deleted}&perPage=100&page={page}");
            let list: List<T> = self.call(Method::GET, &path, None)?;
            let last = list.games.len() < 100;
            for game in list.games {
                out.push(read_game(game)?);
            }
            if last {
                break;
            }
        }
        Ok(out)
    }

    pub fn game(&self, id: &str) -> Result<Game> {
        self.call(Method::GET, &format!("/games/{id}"), None)
    }

    pub fn create_game(&self, name: &str) -> Result<Game> {
        self.call(Method::POST, "/games", Some(json!({ "name": name })))
    }

    /// 更新遊戲名稱。只送 `name`，其餘欄位、本機綁定與同步狀態都不改。
    pub fn update_game(&self, id: &str, name: &str) -> Result<Game> {
        let name = normalize_game_name(name)?;
        let game: Game = self.call(Method::PUT, &format!("/games/{id}"), Some(json!({ "name": name })))?;
        if game.id != id {
            return Err(Error::Invalid("伺服器回傳的遊戲資料不符，請重新整理".into()));
        }
        Ok(game)
    }

    pub fn delete_game(&self, id: &str) -> Result<()> {
        self.call_empty(Method::DELETE, &format!("/games/{id}"), None)
    }

    pub fn restore_game(&self, id: &str) -> Result<()> {
        self.call_empty(Method::POST, &format!("/games/{id}/restore"), None)
    }

    pub fn targets(&self, game_id: &str) -> Result<Vec<SyncTarget>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct List {
            sync_targets: Vec<SyncTarget>,
        }
        let list: List = self.call(Method::GET, &format!("/games/{game_id}/sync-targets"), None)?;
        Ok(list.sync_targets)
    }

    pub fn create_target(&self, game_id: &str, key: &str, kind: Kind) -> Result<SyncTarget> {
        self.call(
            Method::POST,
            &format!("/games/{game_id}/sync-targets"),
            Some(json!({ "key": key, "kind": kind })),
        )
    }

    pub fn update_target(&self, id: &str, include: &[String], exclude: &[String]) -> Result<SyncTarget> {
        let body = json!({ "includePatterns": include, "excludePatterns": exclude });
        self.call(Method::PUT, &format!("/sync-targets/{id}"), Some(body))
    }

    pub fn delete_target(&self, id: &str) -> Result<()> {
        self.call_empty(Method::DELETE, &format!("/sync-targets/{id}"), None)
    }

    pub fn bind(&self, id: &str, path: &str, linked: Option<bool>) -> Result<()> {
        let mut body = json!({ "localPathHint": path });
        if let Some(linked) = linked {
            body["linked"] = linked.into();
        }
        self.call_empty(Method::PUT, &format!("/sync-targets/{id}/binding"), Some(body))
    }

    pub fn unbind(&self, id: &str) -> Result<()> {
        self.call_empty(Method::DELETE, &format!("/sync-targets/{id}/binding"), None)
    }

    pub fn snapshots(&self, game_id: &str, page: u32) -> Result<Value> {
        self.snapshots_with_status(game_id, "completed", page)
    }

    /// 依狀態列出 snapshot 摘要：`completed`、`conflicted`（尚未淘汰的衝突版本）或 `trashed`（寬限期版本）。
    pub fn snapshots_with_status(&self, game_id: &str, status: &str, page: u32) -> Result<Value> {
        let status = snapshot_status(status);
        self.call(
            Method::GET,
            &format!("/games/{game_id}/snapshots?status={status}&perPage=20&page={page}"),
            None,
        )
    }

    pub fn snapshot(&self, id: &str) -> Result<Snapshot> {
        self.call(Method::GET, &format!("/snapshots/{id}"), None)
    }

    pub fn create_snapshot(&self, game_id: &str, body: Value) -> Result<Created> {
        self.call(Method::POST, &format!("/games/{game_id}/snapshots"), Some(body))
    }

    pub fn complete(&self, id: &str) -> Result<()> {
        self.call_empty(Method::POST, &format!("/snapshots/{id}/complete"), None)
    }

    pub fn fail(&self, id: &str) -> Result<()> {
        self.call_empty(Method::POST, &format!("/snapshots/{id}/fail"), None)
    }

    pub fn pin(&self, id: &str, pinned: bool) -> Result<()> {
        self.call_empty(
            Method::PUT,
            &format!("/snapshots/{id}/pin"),
            Some(json!({ "pinned": pinned })),
        )
    }

    pub fn publish(&self, id: &str, expected_latest: &str) -> Result<()> {
        let body = json!({ "expectedLatestSnapshotId": expected_latest });
        self.call_empty(Method::POST, &format!("/snapshots/{id}/publish"), Some(body))
    }

    pub fn retention(&self, game_id: &str) -> Result<Retention> {
        self.call(Method::GET, &format!("/games/{game_id}/retention"), None)
    }

    pub fn set_retention(&self, game_id: &str, r: &Retention) -> Result<Retention> {
        self.call(
            Method::PUT,
            &format!("/games/{game_id}/retention"),
            Some(serde_json::to_value(r)?),
        )
    }

    /// 指定遊戲所有未解決的衝突；每台裝置最多一個。超過一頁時會繼續載入後續頁，不漏掉其他裝置的衝突。
    pub fn open_conflicts(&self, game_id: &str) -> Result<Vec<Conflict>> {
        const PER_PAGE: usize = 100;
        #[derive(Deserialize)]
        struct Meta {
            #[serde(default, rename = "totalPages")]
            total_pages: u32,
        }
        #[derive(Deserialize)]
        struct List {
            conflicts: Vec<Conflict>,
            #[serde(default)]
            meta: Option<Meta>,
        }
        let mut out = Vec::new();
        for page in 1u32.. {
            let path = format!("/conflicts?gameId={game_id}&status=open&perPage={PER_PAGE}&page={page}");
            let list: List = self.call(Method::GET, &path, None)?;
            let count = list.conflicts.len();
            let total_pages = list.meta.as_ref().map(|m| m.total_pages);
            out.extend(list.conflicts);
            if page_done(page, count, PER_PAGE, total_pages) {
                break;
            }
        }
        Ok(out)
    }

    pub fn conflict(&self, id: &str) -> Result<ConflictDetail> {
        self.call(Method::GET, &format!("/conflicts/{id}"), None)
    }

    pub fn resolve(&self, id: &str, resolution: &str, expected_latest: &str) -> Result<()> {
        let body = json!({ "resolution": resolution, "expectedLatestSnapshotId": expected_latest });
        self.call_empty(Method::POST, &format!("/conflicts/{id}/resolve"), Some(body))
    }

    /// 回傳 `Ok(None)` 表示 blob 已存在（200）；`Ok(Some(offset))` 表示尚未完成（404）。
    fn head_blob_offset(&self, hash: &str) -> Result<Option<u64>> {
        let head = self.request(Method::HEAD, &format!("/blobs/{hash}"), None)?;
        match head.status().as_u16() {
            200 => Ok(None),
            404 => Ok(Some(upload_offset(&head).unwrap_or(0))),
            _ => match check(head) {
                Err(e) => Err(e),
                Ok(_) => Err(Error::Network("HEAD 回應狀態異常".into())),
            },
        }
    }

    /// 清理本機副本前，實際讀取 NAS 內容。HEAD 無法排除同大小的損壞。
    pub(crate) fn verifies_blob(&self, entry: &FileEntry) -> bool {
        let Ok(mut response) = self.request(Method::GET, &format!("/blobs/{}", entry.hash), None) else {
            return false;
        };
        if response.status().as_u16() != 200 || !has_identity_encoding(&response) {
            return false;
        }
        let mut body = Paced(response.body_mut().as_reader()).take(entry.size.saturating_add(1));
        copy_hash(&mut body, &mut std::io::sink()).is_ok_and(|hash| hash == entry.hash && body.limit() == 1)
    }

    /// 上傳一個檔案，從 server 已收到的位置續傳。
    pub fn upload(&self, hash: &str, path: &Path, size: u64, max_chunk: u64) -> Result<()> {
        self.upload_checked(hash, path, size, max_chunk, || Ok(()))
    }

    pub(crate) fn upload_checked(
        &self,
        hash: &str,
        path: &Path,
        size: u64,
        max_chunk: u64,
        before_put: impl Fn() -> Result<()>,
    ) -> Result<()> {
        if size > 0 && max_chunk == 0 {
            return Err(Error::Invalid("單次上傳大小上限不可為 0".into()));
        }
        let Some(mut offset) = self.head_blob_offset(hash)? else {
            return Ok(());
        };
        if offset > size {
            return Err(Error::LocalChanged);
        }
        if size > 0 && offset == size {
            return Err(Error::Network(
                "伺服器回報的續傳偏移量異常（已達檔案大小但尚未完成）".into(),
            ));
        }

        // 續傳也要驗證完整來源。只讀到預期大小再多一個位元組，避免遊戲持續追加而填滿暫存區。
        let source = File::open(path).map_err(Error::io(path))?;
        if source.metadata().map_err(Error::io(path))?.len() != size {
            return Err(Error::LocalChanged);
        }
        ensure(&std::env::temp_dir(), size)?;
        let mut file = tempfile::tempfile().map_err(Error::io(std::env::temp_dir()))?;
        let copied = copy_hash(&mut source.take(size.saturating_add(1)), &mut file).map_err(Error::io(path))?;
        if copied != hash || file.stream_position().map_err(Error::io(path))? != size {
            return Err(Error::LocalChanged);
        }
        // 從同一個匿名檔案讀回驗證，後續分段與重試都不再開啟遊戲存檔。
        file.rewind().map_err(Error::io(path))?;
        if copy_hash(&mut file, &mut std::io::sink()).map_err(Error::io(path))? != hash {
            return Err(Error::Invalid("上傳暫存副本驗證失敗，已中止".into()));
        }

        let mut chunk_conflicts = 0u32;
        let mut total_conflicts = 0u32;
        let mut auth_retried = false;

        loop {
            let end = size.min(offset.saturating_add(max_chunk));
            let chunk_len = end - offset;
            // 驗證暫存副本與等待續傳可能很久，重試同一段時也必須重新確認。
            before_put()?;
            let (server, token) = self.access(None)?;
            let mut request = Request::builder()
                .method(Method::PUT)
                .uri(format!("{server}/api/v1/blobs/{hash}"))
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Length", chunk_len);
            if offset > 0 || end < size {
                request = request.header("Content-Range", format!("bytes {offset}-{}/{size}", end - 1));
            }
            file.seek(SeekFrom::Start(offset)).map_err(Error::io(path))?;
            let mut body = Paced((&mut file).take(chunk_len));
            let request = request
                .body(SendBody::from_reader(&mut body))
                .map_err(|e| Error::Invalid(format!("無法建立請求：{e}")))?;
            let response = self.agent.run(request).map_err(network)?;
            let status = response.status().as_u16();
            let header_offset = upload_offset(&response);

            if status == 401 && !auth_retried {
                let _ = self.access(Some(&token))?;
                auth_retried = true;
                continue;
            }
            auth_retried = false;

            match (status, header_offset) {
                (204, _) => return Ok(()),
                (202, Some(next)) if next > offset && next < size => {
                    offset = next;
                    chunk_conflicts = 0;
                    continue;
                }
                (202, _) => return Err(Error::Network("上傳進度異常".into())),
                _ => {}
            }

            let err = match check(response) {
                Err(e) => e,
                Ok(_) => return Err(Error::Network("上傳回應狀態異常".into())),
            };
            match err.code() {
                // 檔案在掃描後改變時 hash 會不符
                "blob_hash_mismatch" => return Err(Error::LocalChanged),
                "upload_offset_mismatch" | "offset_mismatch" => {
                    chunk_conflicts += 1;
                    total_conflicts += 1;
                    if chunk_conflicts > MAX_UPLOAD_CONFLICT_RETRIES || total_conflicts > MAX_UPLOAD_TOTAL_CONFLICTS {
                        return Err(err);
                    }
                    let next = match header_offset {
                        Some(off) if size == 0 || off < size => off,
                        _ => match self.head_blob_offset(hash)? {
                            None => return Ok(()),
                            Some(off) => off,
                        },
                    };
                    if next > size {
                        return Err(Error::LocalChanged);
                    }
                    if size > 0 && next == size {
                        return Err(Error::Network(
                            "伺服器回報的續傳偏移量異常（已達檔案大小但尚未完成）".into(),
                        ));
                    }
                    offset = next;
                }
                "upload_in_progress" => {
                    chunk_conflicts += 1;
                    total_conflicts += 1;
                    if chunk_conflicts > MAX_UPLOAD_CONFLICT_RETRIES || total_conflicts > MAX_UPLOAD_TOTAL_CONFLICTS {
                        return Err(err);
                    }
                    std::thread::sleep(upload_in_progress_backoff(chunk_conflicts - 1));
                    let Some(next) = self.head_blob_offset(hash)? else {
                        return Ok(());
                    };
                    if next > size {
                        return Err(Error::LocalChanged);
                    }
                    if size > 0 && next == size {
                        // 另一端可能剛落盤中，保持目前 offset 並在有限重試內再次確認
                        continue;
                    }
                    offset = next;
                }
                _ => return Err(err),
            }
        }
    }

    /// 下載到 `to`，已有的部分內容會續傳；完成後必定通過 hash 驗證。
    pub fn download(&self, entry: &FileEntry, to: &Path) -> Result<()> {
        self.download_checked(entry, to, || Ok(()))
    }

    pub(crate) fn download_checked(
        &self,
        entry: &FileEntry,
        to: &Path,
        check_transfer: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let mut offset = fs::metadata(to).map(|m| m.len()).unwrap_or(0);
        ensure(to, entry.size.saturating_sub(offset))?;
        if offset > entry.size {
            offset = 0;
        }
        if offset < entry.size || entry.size == 0 {
            let mut restarted_from_416 = false;
            let mut auth_retried = false;

            loop {
                check_transfer()?;
                let requested_range = offset > 0;
                let (server, token) = self.access(None)?;
                let mut request = Request::builder()
                    .uri(format!("{server}/api/v1/blobs/{}", entry.hash))
                    .header("Authorization", format!("Bearer {token}"))
                    .header("Accept-Encoding", "identity");
                if requested_range {
                    request = request.header("Range", format!("bytes={offset}-"));
                }
                let request = request
                    .body(())
                    .map_err(|e| Error::Invalid(format!("無法建立請求：{e}")))?;
                let mut response = self.agent.run(request).map_err(network)?;
                let status = response.status().as_u16();

                if status == 401 && !auth_retried {
                    let _ = self.access(Some(&token))?;
                    auth_retried = true;
                    continue;
                }
                auth_retried = false;

                if status == 416 {
                    if let Some(raw_cr) = response.headers().get("Content-Range").and_then(|v| v.to_str().ok())
                        && let Some(total) = parse_content_range_416(raw_cr)
                        && total != entry.size
                    {
                        let _ = fs::remove_file(to);
                        return Err(Error::Network(format!(
                            "伺服器回報的檔案大小與預期不符（預期 {}，實際 {total}）",
                            entry.size
                        )));
                    }
                    if requested_range && !restarted_from_416 {
                        restarted_from_416 = true;
                        offset = 0;
                        continue;
                    }
                    return check(response).map(|_| ());
                }

                if status != 200 && status != 206 {
                    return match check(response) {
                        Err(e) => Err(e),
                        Ok(_) => Err(Error::Network(format!("下載回應非預期狀態碼：HTTP {status}"))),
                    };
                }

                if !has_identity_encoding(&response) {
                    return Err(Error::Network("伺服器回應了不支援的 Content-Encoding".into()));
                }
                if is_multipart_response(&response) {
                    return Err(Error::Network("不支援 multipart/byteranges 下載回應".into()));
                }

                let write_offset = if status == 206 {
                    if !requested_range || entry.size == 0 {
                        return Err(Error::Network("未請求 Range 卻收到 206 Partial Content".into()));
                    }
                    let Some(raw_cr) = response.headers().get("Content-Range").and_then(|v| v.to_str().ok()) else {
                        return Err(Error::Network("206 回應缺少有效的 Content-Range".into()));
                    };
                    let Some((start, end, total)) = parse_content_range_206(raw_cr) else {
                        return Err(Error::Network(format!("206 Content-Range 格式無效：{raw_cr}")));
                    };
                    if start != offset || total != entry.size || end != entry.size - 1 {
                        return Err(Error::Network(format!(
                            "206 Content-Range 與續傳預期不符：{raw_cr}（預期 bytes {offset}-{}/{}）",
                            entry.size - 1,
                            entry.size
                        )));
                    }
                    validate_content_length(&response, end - start + 1)?;
                    offset
                } else {
                    // 200 代表從頭開始，不可接在既有內容後面
                    validate_content_length(&response, entry.size)?;
                    0
                };

                let expected_len = entry.size - write_offset;
                let mut file = File::options()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .open(to)
                    .map_err(Error::io(to))?;
                file.set_len(write_offset)
                    .and_then(|()| file.seek(SeekFrom::Start(write_offset)))
                    .map_err(Error::io(to))?;
                let mut body = Paced(response.body_mut().as_reader()).take(expected_len.saturating_add(1));
                let mut buf = vec![0; 256 * 1024];
                let mut written = 0u64;
                loop {
                    // 每次寫完一段後都可停止，保留已落盤的部分供下次 Range 續傳。
                    check_transfer()?;
                    let n = body.read(&mut buf).map_err(|e| Error::Network(e.to_string()))?;
                    if n == 0 {
                        break;
                    }
                    written = written.saturating_add(n as u64);
                    if written > expected_len {
                        drop(file);
                        let _ = fs::remove_file(to);
                        return Err(Error::Network("下載內容超過預期大小".into()));
                    }
                    std::io::Write::write_all(&mut file, &buf[..n]).map_err(Error::io(to))?;
                }
                std::io::Write::flush(&mut file).map_err(Error::io(to))?;
                if written < expected_len {
                    return Err(Error::Network("下載未完成即中斷".into()));
                }
                break;
            }
        }
        if hash_file(to)? == entry.hash {
            return Ok(());
        }
        fs::remove_file(to).map_err(Error::io(to))?;
        Err(Error::Network("下載內容與 hash 不符，將重新下載".into()))
    }
}

/// 與 server `checkText`、Android `validateGameName` 對齊：去掉前後空白後 1 到 128 個字，且不含 NUL。
fn normalize_game_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Invalid("請輸入遊戲名稱".into()));
    }
    if name.chars().count() > 128 {
        return Err(Error::Invalid("遊戲名稱最多 128 個字元".into()));
    }
    if name.contains('\0') {
        return Err(Error::Invalid("遊戲名稱含有無效字元".into()));
    }
    Ok(name.to_string())
}

/// 白名單限制歷史查詢的 status 參數，避免未知值直接拼進 query。
fn snapshot_status(status: &str) -> &'static str {
    match status {
        "conflicted" => "conflicted",
        "trashed" => "trashed",
        _ => "completed",
    }
}

/// 判斷分頁是否已到最後一頁：優先依 server 回傳的 totalPages，並以防呆頁大小避免無限翻頁。
fn page_done(page: u32, count: usize, per_page: usize, total_pages: Option<u32>) -> bool {
    count < per_page || total_pages.is_some_and(|total| page >= total)
}

fn upload_offset(response: &Response<Body>) -> Option<u64> {
    parse_u64_digits(response.headers().get("Upload-Offset")?.to_str().ok()?.trim())
}

fn parse_u64_digits(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

/// 嚴格解析 206 Partial Content 的 `Content-Range: bytes <start>-<end>/<total>`。
fn parse_content_range_206(header: &str) -> Option<(u64, u64, u64)> {
    let rest = header.strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = parse_u64_digits(start)?;
    let end = parse_u64_digits(end)?;
    let total = parse_u64_digits(total)?;
    if start > end || end >= total {
        return None;
    }
    Some((start, end, total))
}

/// 嚴格解析 416 Range Not Satisfiable 的 `Content-Range: bytes */<total>`。
fn parse_content_range_416(header: &str) -> Option<u64> {
    let total = header.strip_prefix("bytes */")?;
    parse_u64_digits(total)
}

/// 核對 `Content-Encoding`：只允許未設定或全為 `identity`，拒絕壓縮或轉碼回應。
fn has_identity_encoding(response: &Response<Body>) -> bool {
    for val in response.headers().get_all("Content-Encoding") {
        let Ok(text) = val.to_str() else {
            return false;
        };
        let mut saw_token = false;
        for token in text.split(',') {
            let token = token.trim();
            if token.is_empty() || !token.eq_ignore_ascii_case("identity") {
                return false;
            }
            saw_token = true;
        }
        if !saw_token {
            return false;
        }
    }
    true
}

/// 檢查回應 `Content-Type` 是否為 `multipart/*`（例如 `multipart/byteranges`）。
fn is_multipart_response(response: &Response<Body>) -> bool {
    response
        .headers()
        .get("Content-Type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            let media = ct.split(';').next().unwrap_or_default().trim();
            media
                .as_bytes()
                .get(..10)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"multipart/"))
        })
}

fn validate_content_length(response: &Response<Body>, expected: u64) -> Result<()> {
    for val in response.headers().get_all("Content-Length") {
        let raw = val
            .to_str()
            .map_err(|_| Error::Network("Content-Length 標頭無效".into()))?
            .trim();
        let len = parse_u64_digits(raw).ok_or_else(|| Error::Network(format!("Content-Length 格式無效：{raw}")))?;
        if len != expected {
            return Err(Error::Network(format!(
                "Content-Length 與預期不符（{len} != {expected}）"
            )));
        }
    }
    Ok(())
}

pub(crate) fn check(mut response: Response<Body>) -> Result<Response<Body>> {
    #[derive(Deserialize)]
    struct Envelope {
        error: Detail,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Detail {
        code: String,
        message: String,
        conflict_id: Option<String>,
    }
    let status = response.status().as_u16();
    if response.status().is_success() {
        return Ok(response);
    }
    match response.body_mut().read_json::<Envelope>() {
        Ok(Envelope { error }) => Err(Error::Api {
            status,
            code: error.code,
            message: error.message,
            conflict_id: error.conflict_id,
        }),
        // 反向代理或 Cloudflare 的錯誤頁，視為伺服器暫時無法使用
        Err(_) if status >= 500 => Err(Error::Network(format!("HTTP {status}"))),
        Err(_) => Err(Error::Api {
            status,
            code: format!("http_{status}"),
            message: "伺服器回應異常，請確認網址".into(),
            conflict_id: None,
        }),
    }
}

fn read<T: DeserializeOwned>(response: Response<Body>) -> Result<T> {
    let mut response = check(response)?;
    response
        .body_mut()
        .with_config()
        .limit(JSON_LIMIT)
        .read_json()
        .map_err(network)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::{Duration, Instant};

    use jiff::Timestamp;
    use serde_json::json;

    use super::{
        Api, Game, MAX_UPLOAD_CONFLICT_RETRIES, TokenStore, normalize_game_name, normalize_server, page_done,
        parse_content_range_206, parse_content_range_416, snapshot_status,
    };
    use crate::Error;
    use crate::disk_space::{TEST_AVAILABLE, is_full};
    use crate::hashing::hash_bytes;
    use crate::manifest::FileEntry;

    #[test]
    fn comparison_rejects_an_incomplete_or_ambiguous_latest_manifest() {
        let original: super::Snapshot = serde_json::from_value(json!({
            "gameId":"g", "id":"v1", "deviceId":"d", "deviceName":"desktop",
            "status":"completed", "pinned":false, "fileCount":1, "totalBytes":1,
            "createdAt":"2026-01-01T00:00:00Z", "targetKeys":["save","config"],
            "manifest":{"entries":[{"targetKey":"save","path":".","hash":"1".repeat(64),
              "size":1,"modifiedAt":"2026-01-01T00:00:00Z"}]}
        })).unwrap();
        assert_eq!(original.comparison_files().unwrap()["config"].len(), 0);
        for keys in [vec!["save","save"], vec!["unknown"], vec!["save","../other"]] {
            let mut invalid = original.clone();
            invalid.target_keys = keys.into_iter().map(str::to_owned).collect();
            assert!(invalid.comparison_files().is_err());
        }
        let mut invalid = original.clone();
        invalid.summary.total_bytes = 0;
        assert!(invalid.comparison_files().is_err());
        let mut invalid = original;
        invalid.summary.status = "conflicted".into();
        assert!(invalid.comparison_files().is_err());
    }

    struct DummyTokens;

    impl TokenStore for DummyTokens {
        fn load(&self) -> Option<String> {
            Some("refresh-token".into())
        }
        fn save(&self, _token: Option<&str>) -> std::result::Result<(), String> {
            Ok(())
        }
    }

    struct RecordedRequest {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl RecordedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    fn spawn_mock(responses: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<RecordedRequest>>) {
        spawn_mock_with(responses, |_| {})
    }

    fn spawn_mock_with(
        responses: Vec<Vec<u8>>,
        mut before_reply: impl FnMut(&RecordedRequest) + Send + 'static,
    ) -> (String, thread::JoinHandle<Vec<RecordedRequest>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut recorded = Vec::new();
            for reply in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let mut headers = Vec::new();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':') {
                        let key = k.trim().to_string();
                        let val = v.trim().to_string();
                        if key.eq_ignore_ascii_case("content-length") {
                            content_length = val.parse().unwrap_or(0);
                        }
                        headers.push((key, val));
                    }
                }
                let mut body = vec![0u8; content_length];
                if content_length > 0 {
                    reader.read_exact(&mut body).unwrap();
                }
                let request = RecordedRequest {
                    method,
                    path,
                    headers,
                    body,
                };
                before_reply(&request);
                recorded.push(request);
                stream.write_all(&reply).unwrap();
                stream.flush().unwrap();
            }
            recorded
        });
        (format!("http://{addr}"), handle)
    }

    fn http_reply(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
        let has_cl = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-length"));
        if !has_cl && !status.starts_with("204") {
            out.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        for (k, v) in headers {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        out.push_str("\r\n");
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    fn api_for(url: String) -> Api {
        let api = Api::new(url, Box::new(DummyTokens));
        api.session().access = Some(("test-token".into(), Instant::now() + Duration::from_secs(300)));
        api
    }

    fn error_json(code: &str) -> Vec<u8> {
        format!(
            r#"{{"error":{{"code":"{code}","message":"{code}","requestId":"00000000-0000-0000-0000-000000000001"}}}}"#
        )
        .into_bytes()
    }

    fn game_json(id: &str, name: &str, deleted_at: Option<&str>) -> serde_json::Value {
        json!({
            "id": id,
            "name": name,
            "configVersion": 3,
            "latest": null,
            "openConflictCount": 0,
            "deletedAt": deleted_at,
            "archivedAt": null
        })
    }

    fn json_list_reply(games: serde_json::Value) -> Vec<u8> {
        let body = json!({ "games": games, "meta": { "total": 1, "page": 1, "perPage": 100, "totalPages": 1 } });
        http_reply(
            "200 OK",
            &[("Content-Type", "application/json")],
            body.to_string().as_bytes(),
        )
    }

    #[test]
    fn deleted_games_keeps_only_entries_with_deleted_at() {
        let (url, handle) = spawn_mock(vec![json_list_reply(json!([
            game_json("live", "仍在使用", None),
            game_json("gone", "已刪除", Some("2026-12-27T09:00:00Z")),
        ]))]);
        let games = api_for(url).deleted_games().unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].id, "gone");
        assert!(games[0].deleted_at.is_some());
        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "GET");
        assert!(reqs[0].path.contains("deleted=true"));
    }

    #[test]
    fn game_name_trims_and_rejects_invalid_values() {
        assert_eq!(normalize_game_name("  新名稱  ").unwrap(), "新名稱");
        assert!(normalize_game_name("").is_err());
        assert!(normalize_game_name("   ").is_err());
        assert!(normalize_game_name(&"字".repeat(129)).is_err());
        assert!(normalize_game_name("ok\0no").is_err());
        assert_eq!(normalize_game_name(&"字".repeat(128)).unwrap().chars().count(), 128);
    }

    #[test]
    fn update_game_sends_only_name_and_keeps_error_codes() {
        let body = game_json("g1", "新名稱", None).to_string();
        let (url, handle) = spawn_mock(vec![http_reply(
            "200 OK",
            &[("Content-Type", "application/json")],
            body.as_bytes(),
        )]);
        let game = api_for(url).update_game("g1", "  新名稱  ").unwrap();
        assert_eq!(game.name, "新名稱");
        assert_eq!(game.config_version, 3);
        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "PUT");
        assert_eq!(reqs[0].path, "/api/v1/games/g1");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&reqs[0].body).unwrap(),
            json!({ "name": "新名稱" })
        );

        let (url, handle) = spawn_mock(vec![http_reply(
            "409 Conflict",
            &[("Content-Type", "application/json")],
            &error_json("game_archived"),
        )]);
        let err = api_for(url).update_game("g1", "新名稱").unwrap_err();
        assert!(matches!(err, Error::Api { status: 409, .. }));
        assert_eq!(err.code(), "game_archived");
        assert_eq!(handle.join().unwrap().len(), 1);

        let (url, handle) = spawn_mock(vec![http_reply(
            "404 Not Found",
            &[("Content-Type", "application/json")],
            &error_json("game_not_found"),
        )]);
        let err = api_for(url).update_game("missing", "新名稱").unwrap_err();
        assert_eq!(err.code(), "game_not_found");
        assert_eq!(handle.join().unwrap().len(), 1);
    }

    #[test]
    fn game_missing_flag_is_optional() {
        let base = json!({
            "id": "g1", "name": "game", "configVersion": 1, "latest": null,
            "openConflictCount": 0, "deletedAt": null
        });
        let old: Game = serde_json::from_value(base.clone()).unwrap();
        assert!(!old.has_missing_blobs);
        let mut flagged = base;
        flagged["hasMissingBlobs"] = json!(true);
        let new: Game = serde_json::from_value(flagged).unwrap();
        assert!(new.has_missing_blobs);
        assert_eq!(serde_json::to_value(&new).unwrap()["hasMissingBlobs"], true);
    }

    #[test]
    fn server_url_requires_https() {
        assert_eq!(normalize_server(" https://a.example/ ").unwrap(), "https://a.example");
        assert!(normalize_server("http://localhost:8080").is_ok());
        for url in [
            "http://a.example",
            "http://localhost.evil.example",
            "a.example",
            "ftp://a",
            "",
        ] {
            assert!(normalize_server(url).is_err(), "{url}");
        }
    }

    #[test]
    fn history_status_is_whitelisted() {
        assert_eq!(snapshot_status("trashed"), "trashed");
        assert_eq!(snapshot_status("conflicted"), "conflicted");
        assert_eq!(snapshot_status("completed"), "completed");
        assert_eq!(snapshot_status("deleted&page=99"), "completed");
    }

    #[test]
    fn pagination_stops_without_dropping_pages() {
        // totalPages 未知時，滿頁就繼續、不滿頁才停
        assert!(!page_done(1, 100, 100, None));
        assert!(page_done(2, 37, 100, None));
        // totalPages 已知時，即使某頁恰好滿頁，超過總頁數仍須停止
        assert!(!page_done(1, 100, 100, Some(3)));
        assert!(!page_done(2, 100, 100, Some(3)));
        assert!(page_done(3, 100, 100, Some(3)));
        assert!(page_done(1, 0, 100, Some(1)));
    }

    #[test]
    fn parses_content_range_strictly() {
        assert_eq!(parse_content_range_206("bytes 0-9/10"), Some((0, 9, 10)));
        assert_eq!(parse_content_range_206("bytes 4-9/10"), Some((4, 9, 10)));
        for bad in [
            "bytes 9-4/10",
            "bytes 0-10/10",
            "bytes */10",
            "items 0-9/10",
            "bytes +0-9/10",
            "bytes 0-9/*",
            "bytes 0-9/10 extra",
        ] {
            assert_eq!(parse_content_range_206(bad), None, "{bad}");
        }
        assert_eq!(parse_content_range_416("bytes */10"), Some(10));
        assert_eq!(parse_content_range_416("bytes */0"), Some(0));
        assert_eq!(parse_content_range_416("bytes 0-9/10"), None);
    }

    #[test]
    fn background_rate_covers_both_directions_without_affecting_manual_sync() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("save.bin");
        let data = [23u8; 512];
        fs::write(&file, data).unwrap();
        let entry = FileEntry {
            path: "save.bin".into(),
            hash: hash_bytes(&data),
            size: 512,
            modified_at: Timestamp::UNIX_EPOCH,
        };
        let (url, handle) = spawn_mock(vec![
            http_reply("404 Not Found", &[], b""),
            http_reply("204 No Content", &[], b""),
            http_reply("200 OK", &[], &data),
            http_reply("200 OK", &[], &data),
        ]);
        let api = api_for(url);
        let start = Instant::now();
        crate::bandwidth::background(2, || {
            api.upload(&entry.hash, &file, entry.size, 1024).unwrap();
            api.download(&entry, &dir.path().join("copy")).unwrap();
            assert!(api.verifies_blob(&entry));
        });
        assert!(start.elapsed() >= Duration::from_millis(749));
        assert_eq!(crate::bandwidth::block_size(65536), 65536);
        assert_eq!(handle.join().unwrap()[1].body, data);
    }

    #[test]
    fn upload_uses_one_verified_copy_across_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("save.bin");
        fs::write(&file, b"11112222").unwrap();
        let game = file.clone();
        let (url, handle) = spawn_mock_with(
            vec![
                http_reply("404 Not Found", &[], b""),
                http_reply("202 Accepted", &[("Upload-Offset", "4")], b""),
                http_reply("204 No Content", &[], b""),
            ],
            move |request| {
                if request.header("Content-Range") == Some("bytes 0-3/8") {
                    fs::write(&game, b"33334444").unwrap();
                }
            },
        );
        api_for(url).upload(&hash_bytes(b"11112222"), &file, 8, 4).unwrap();
        let requests = handle.join().unwrap();
        assert_eq!(requests[1].body, b"1111");
        assert_eq!(requests[2].body, b"2222");
        assert_eq!(fs::read(&file).unwrap(), b"33334444");
    }

    #[test]
    fn upload_stops_before_sending_when_the_verified_copy_does_not_fit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("save.bin");
        fs::write(&file, b"11112222").unwrap();
        // 副本固定是整個檔案，不因只剩後半段待傳而減少
        let head = || http_reply("404 Not Found", &[("Upload-Offset", "4")], b"");
        let (url, handle) = spawn_mock(vec![head()]);
        TEST_AVAILABLE.set(Some(7));
        assert!(is_full(api_for(url).upload(&hash_bytes(b"11112222"), &file, 8, 8)));
        assert_eq!(handle.join().unwrap().len(), 1);

        let (url, handle) = spawn_mock(vec![head(), http_reply("204 No Content", &[], b"")]);
        TEST_AVAILABLE.set(Some(8));
        api_for(url).upload(&hash_bytes(b"11112222"), &file, 8, 8).unwrap();
        assert_eq!(handle.join().unwrap()[1].body, b"2222");
    }

    #[test]
    fn cancelled_download_stops_inside_one_file_and_resumes_from_the_saved_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("partial");
        let data = vec![42; 4096];
        let entry = FileEntry {
            path: "save.bin".into(),
            hash: hash_bytes(&data),
            size: data.len() as u64,
            modified_at: Timestamp::UNIX_EPOCH,
        };
        let (url, handle) = spawn_mock(vec![http_reply("200 OK", &[], &data)]);
        let result = crate::bandwidth::background(4, || {
            api_for(url).download_checked(&entry, &dst, || {
                if dst.metadata().is_ok_and(|m| m.len() > 0) {
                    return Err(Error::Cancelled);
                }
                Ok(())
            })
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        handle.join().unwrap();
        let saved = fs::read(&dst).unwrap();
        let offset = saved.len();
        assert!((1..=1024).contains(&offset));
        assert_eq!(saved, data[..offset]);
        let range = format!("bytes {offset}-4095/4096");
        let (url, handle) = spawn_mock(vec![http_reply("206 Partial Content", &[("Content-Range", &range)], &data[offset..])]);
        api_for(url).download(&entry, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), data);
        handle.join().unwrap();
    }

    #[test]
    fn download_checks_only_the_remaining_bytes_and_keeps_the_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"0123456789";
        let entry = FileEntry {
            path: "save.bin".into(),
            hash: hash_bytes(data),
            size: 10,
            modified_at: Timestamp::UNIX_EPOCH,
        };
        let dst = dir.path().join("partial");
        fs::write(&dst, &data[..4]).unwrap();
        let resume = http_reply("206 Partial Content", &[("Content-Range", "bytes 4-9/10")], &data[4..]);
        // 不足時不應送出任何請求；沒有伺服器可連，送出就會是 Network 錯誤
        TEST_AVAILABLE.set(Some(5));
        assert!(is_full(api_for("http://127.0.0.1:9".into()).download(&entry, &dst)));
        assert_eq!(fs::read(&dst).unwrap(), &data[..4]);

        let (url, handle) = spawn_mock(vec![resume]);
        TEST_AVAILABLE.set(Some(6));
        api_for(url).download(&entry, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), data);
        handle.join().unwrap();
        // 已完整下載時不需要空間
        TEST_AVAILABLE.set(Some(0));
        api_for("http://127.0.0.1:9".into()).download(&entry, &dst).unwrap();
    }

    #[test]
    fn upload_checks_entire_source_before_resuming() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("save.bin");
        // 只有伺服器已收到的前半段變動，仍須中止，不能只驗證待傳的後半段。
        fs::write(&file, b"33332222").unwrap();
        let (url, handle) = spawn_mock(vec![http_reply("404 Not Found", &[("Upload-Offset", "4")], b"")]);
        let err = api_for(url).upload(&hash_bytes(b"11112222"), &file, 8, 4).unwrap_err();
        assert!(matches!(err, Error::LocalChanged), "{err}");
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "HEAD");
    }

    #[test]
    fn upload_retries_409_offset_mismatch_with_header_and_head() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("save.bin");
        let data = b"01234567";
        fs::write(&file, data).unwrap();
        let hash = hash_bytes(data);

        // 情境 1：409 帶有 Upload-Offset，直接依該位置續傳
        let (url, handle) = spawn_mock(vec![
            http_reply("404 Not Found", &[("Upload-Offset", "0"), ("Content-Length", "0")], b""),
            http_reply(
                "409 Conflict",
                &[("Content-Type", "application/json"), ("Upload-Offset", "4")],
                &error_json("upload_offset_mismatch"),
            ),
            http_reply("204 No Content", &[], b""),
        ]);
        api_for(url).upload(&hash, &file, data.len() as u64, 4).unwrap();
        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[1].header("Content-Range"), Some("bytes 0-3/8"));
        assert_eq!(reqs[2].header("Content-Range"), Some("bytes 4-7/8"));
        assert_eq!(reqs[2].body, b"4567");

        // 情境 2：409 未帶 Upload-Offset，改以 HEAD 查詢續傳偏移量
        let (url, handle) = spawn_mock(vec![
            http_reply("404 Not Found", &[("Upload-Offset", "0"), ("Content-Length", "0")], b""),
            http_reply(
                "409 Conflict",
                &[("Content-Type", "application/json")],
                &error_json("upload_offset_mismatch"),
            ),
            http_reply("404 Not Found", &[("Upload-Offset", "4"), ("Content-Length", "0")], b""),
            http_reply("204 No Content", &[], b""),
        ]);
        api_for(url).upload(&hash, &file, data.len() as u64, 4).unwrap();
        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[2].method, "HEAD");
        assert_eq!(reqs[3].header("Content-Range"), Some("bytes 4-7/8"));
    }

    #[test]
    fn upload_retries_409_in_progress_and_stops_at_limit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("save.bin");
        let data = b"abcdef";
        fs::write(&file, data).unwrap();
        let hash = hash_bytes(data);

        // 對方完成後 HEAD 回 200 直接結束
        let (url, handle) = spawn_mock(vec![
            http_reply("404 Not Found", &[("Upload-Offset", "0"), ("Content-Length", "0")], b""),
            http_reply(
                "409 Conflict",
                &[("Content-Type", "application/json")],
                &error_json("upload_in_progress"),
            ),
            http_reply("200 OK", &[("Content-Length", "6")], b""),
        ]);
        api_for(url).upload(&hash, &file, data.len() as u64, 6).unwrap();
        assert_eq!(handle.join().unwrap().len(), 3);

        // 持續 409 upload_in_progress 時只重試有限次數
        let mut replies = vec![http_reply(
            "404 Not Found",
            &[("Upload-Offset", "0"), ("Content-Length", "0")],
            b"",
        )];
        for _ in 0..MAX_UPLOAD_CONFLICT_RETRIES {
            replies.push(http_reply(
                "409 Conflict",
                &[("Content-Type", "application/json")],
                &error_json("upload_in_progress"),
            ));
            replies.push(http_reply(
                "404 Not Found",
                &[("Upload-Offset", "0"), ("Content-Length", "0")],
                b"",
            ));
        }
        replies.push(http_reply(
            "409 Conflict",
            &[("Content-Type", "application/json")],
            &error_json("upload_in_progress"),
        ));
        let (url, handle) = spawn_mock(replies);
        let err = api_for(url).upload(&hash, &file, data.len() as u64, 6).unwrap_err();
        assert_eq!(err.code(), "upload_in_progress");
        assert_eq!(handle.join().unwrap().len(), (1 + 2 * MAX_UPLOAD_CONFLICT_RETRIES + 1) as usize);
    }

    #[test]
    fn upload_rejects_stuck_offset_equal_to_size() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("save.bin");
        let data = b"1234";
        fs::write(&file, data).unwrap();
        let hash = hash_bytes(data);
        let (url, handle) = spawn_mock(vec![http_reply(
            "404 Not Found",
            &[("Upload-Offset", "4"), ("Content-Length", "0")],
            b"",
        )]);
        let err = api_for(url).upload(&hash, &file, data.len() as u64, 4).unwrap_err();
        assert!(matches!(err, Error::Network(_)));
        assert_eq!(handle.join().unwrap().len(), 1);
    }

    #[test]
    fn download_206_validates_range_and_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"0123456789";
        let entry = FileEntry {
            path: "save.bin".into(),
            hash: hash_bytes(data),
            size: data.len() as u64,
            modified_at: Timestamp::UNIX_EPOCH,
        };

        // 合法 206 續傳成功並通過整檔校驗
        let ok_path = dir.path().join("ok.bin");
        fs::write(&ok_path, &data[..4]).unwrap();
        let (url, handle) = spawn_mock(vec![http_reply(
            "206 Partial Content",
            &[
                ("Content-Type", "application/octet-stream"),
                ("Content-Range", "bytes 4-9/10"),
                ("Content-Encoding", "identity"),
            ],
            &data[4..],
        )]);
        api_for(url).download(&entry, &ok_path).unwrap();
        assert_eq!(fs::read(&ok_path).unwrap(), data);
        assert_eq!(handle.join().unwrap()[0].header("Range"), Some("bytes=4-"));

        // 錯誤 Content-Range 與非 identity 編碼與 multipart 皆須拒絕且不破壞部分檔
        for headers in [
            vec![("Content-Range", "bytes 0-9/10")],
            vec![("Content-Range", "bytes 4-8/10")],
            vec![("Content-Type", "application/octet-stream")],
            vec![
                ("Content-Range", "bytes 4-9/10"),
                ("Content-Encoding", "gzip"),
            ],
            vec![
                ("Content-Range", "bytes 4-9/10"),
                ("Content-Type", "multipart/byteranges; boundary=x"),
            ],
        ] {
            let bad_path = dir.path().join("bad.bin");
            fs::write(&bad_path, &data[..4]).unwrap();
            let (url, handle) = spawn_mock(vec![http_reply("206 Partial Content", &headers, &data[4..])]);
            let err = api_for(url).download(&entry, &bad_path).unwrap_err();
            assert!(matches!(err, Error::Network(_)));
            assert_eq!(fs::read(&bad_path).unwrap(), &data[..4]);
            handle.join().unwrap();
        }
    }

    #[test]
    fn download_handles_416_and_preserves_full_hash_verification() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"0123456789";
        let entry = FileEntry {
            path: "save.bin".into(),
            hash: hash_bytes(data),
            size: data.len() as u64,
            modified_at: Timestamp::UNIX_EPOCH,
        };

        // 416 後改從頭下載完整 200，並通過整檔校驗
        let dst = dir.path().join("recovered.bin");
        fs::write(&dst, b"xxxx").unwrap();
        let (url, handle) = spawn_mock(vec![
            http_reply(
                "416 Range Not Satisfiable",
                &[("Content-Type", "application/json"), ("Content-Range", "bytes */10")],
                &error_json("range_not_satisfiable"),
            ),
            http_reply("200 OK", &[("Content-Type", "application/octet-stream")], data),
        ]);
        api_for(url).download(&entry, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), data);
        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].header("Range"), Some("bytes=4-"));
        assert_eq!(reqs[1].header("Range"), None);

        // 416 後重抓的完整內容若損壞，仍會因整檔校驗失敗而刪除並報錯
        let corrupt = dir.path().join("corrupt.bin");
        fs::write(&corrupt, b"xxxx").unwrap();
        let (url, handle) = spawn_mock(vec![
            http_reply(
                "416 Range Not Satisfiable",
                &[("Content-Type", "application/json"), ("Content-Range", "bytes */10")],
                &error_json("range_not_satisfiable"),
            ),
            http_reply("200 OK", &[("Content-Type", "application/octet-stream")], b"XXXXXXXXXX"),
        ]);
        let err = api_for(url).download(&entry, &corrupt).unwrap_err();
        assert!(matches!(err, Error::Network(_)));
        assert!(!corrupt.exists());
        handle.join().unwrap();
    }

    #[test]
    fn event_slot_allows_only_one_active_connection_per_api() {
        let api = api_for("http://127.0.0.1:9".into());
        let first = api.acquire_event_slot().unwrap();
        assert!(api.acquire_event_slot().is_err());
        drop(first);
        let second = api.acquire_event_slot().unwrap();
        drop(second);
    }

    #[test]
    fn auth_generation_and_listeners_notify_on_refresh_and_logout() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (url, handle) = spawn_mock(vec![
            http_reply(
                "200 OK",
                &[("Content-Type", "application/json")],
                br#"{"accessToken":"new-access","refreshToken":"new-refresh","expiresIn":900}"#,
            ),
            http_reply("204 No Content", &[], b""),
        ]);
        let api = api_for(url);
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&hits);
        let listener: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            hits_cb.fetch_add(1, Ordering::SeqCst);
        });
        api.subscribe_auth_changes(Arc::downgrade(&listener));

        let g0 = api.auth_generation();
        let (_, token, g1) = api.event_access(Some("test-token")).unwrap();
        assert_eq!(token, "new-access");
        assert!(g1 > g0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        api.logout().unwrap();
        assert!(api.auth_generation() > g1);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        handle.join().unwrap();
    }
}
