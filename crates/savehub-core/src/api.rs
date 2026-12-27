use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ureq::http::{Method, Request, Response};
use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, Body, SendBody};

use crate::hashing::hash_file;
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
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub id: String,
    pub device_id: String,
    pub device_name: String,
    pub pinned: bool,
    pub file_count: u64,
    pub total_bytes: u64,
    pub latest_file_modified_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub purge_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    #[serde(flatten)]
    pub summary: Summary,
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

pub struct Api {
    agent: Agent,
    tokens: Box<dyn TokenStore>,
    /// refresh 會同時換掉兩個 token，持有此鎖才能送出，避免同時換發而被登出。
    session: Mutex<Session>,
}

const JSON_LIMIT: u64 = 64 << 20;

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
        }
    }

    fn session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn logged_in(&self) -> bool {
        self.tokens.load().is_some()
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
        let mut session = self.session();
        let response = self.send(&server, Method::POST, "/auth/login", None, Some(&body))?;
        let login: LoginResponse = read(response)?;
        session.server = server;
        self.keep(&mut session, login.tokens)?;
        Ok(login.device.id)
    }

    pub fn logout(&self) -> Result<()> {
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
        self.tokens.save(None).map_err(Error::Invalid)
    }

    /// 取得可用的 access token；`rejected` 是剛被 server 拒絕的那個。
    fn access(&self, rejected: Option<&str>) -> Result<(String, String)> {
        let mut session = self.session();
        if let Some((token, expires)) = &session.access
            && *expires > Instant::now()
            && rejected != Some(token)
        {
            return Ok((session.server.clone(), token.clone()));
        }
        let refresh = self.tokens.load().ok_or(Error::LoggedOut)?;
        let response = self.send(
            &session.server,
            Method::POST,
            "/auth/refresh",
            None,
            Some(&json!({ "refreshToken": refresh })),
        )?;
        match read::<Tokens>(response) {
            Ok(tokens) => self.keep(&mut session, tokens)?,
            Err(Error::Api { status: 401, .. }) => {
                session.access = None;
                self.tokens.save(None).map_err(Error::Invalid)?;
                return Err(Error::LoggedOut);
            }
            Err(e) => return Err(e),
        }
        let token = session.access.as_ref().map(|a| a.0.clone()).ok_or(Error::LoggedOut)?;
        Ok((session.server.clone(), token))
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

    fn request(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Response<Body>> {
        let (server, token) = self.access(None)?;
        let response = self.send(&server, method.clone(), path, Some(&token), body)?;
        if response.status() != 401 {
            return Ok(response);
        }
        let (server, token) = self.access(Some(&token))?;
        self.send(&server, method, path, Some(&token), body)
    }

    fn call<T: DeserializeOwned>(&self, method: Method, path: &str, body: Option<Value>) -> Result<T> {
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
        self.list_games(false)
    }

    /// 已刪除、仍在寬限期內可救回的遊戲。
    pub fn deleted_games(&self) -> Result<Vec<Game>> {
        self.list_games(true)
    }

    fn list_games(&self, deleted: bool) -> Result<Vec<Game>> {
        #[derive(Deserialize)]
        struct List {
            games: Vec<Game>,
        }
        let mut out = Vec::new();
        for page in 1.. {
            let path = format!("/games?deleted={deleted}&perPage=100&page={page}");
            let list: List = self.call(Method::GET, &path, None)?;
            let last = list.games.len() < 100;
            out.extend(list.games);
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
        self.call(
            Method::GET,
            &format!("/games/{game_id}/snapshots?perPage=20&page={page}"),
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

    /// 指定遊戲所有未解決的衝突；每台裝置最多一個。
    pub fn open_conflicts(&self, game_id: &str) -> Result<Vec<Conflict>> {
        #[derive(Deserialize)]
        struct List {
            conflicts: Vec<Conflict>,
        }
        let list: List = self.call(Method::GET, &format!("/conflicts?gameId={game_id}&perPage=100"), None)?;
        Ok(list.conflicts)
    }

    pub fn conflict(&self, id: &str) -> Result<ConflictDetail> {
        self.call(Method::GET, &format!("/conflicts/{id}"), None)
    }

    pub fn resolve(&self, id: &str, resolution: &str, expected_latest: &str) -> Result<()> {
        let body = json!({ "resolution": resolution, "expectedLatestSnapshotId": expected_latest });
        self.call_empty(Method::POST, &format!("/conflicts/{id}/resolve"), Some(body))
    }

    /// 上傳一個檔案，從 server 已收到的位置續傳。
    pub fn upload(&self, hash: &str, path: &Path, size: u64, max_chunk: u64) -> Result<()> {
        let head = self.request(Method::HEAD, &format!("/blobs/{hash}"), None)?;
        let mut offset = match head.status().as_u16() {
            200 => return Ok(()),
            404 => upload_offset(&head).unwrap_or(0),
            _ => return check(head).map(|_| ()),
        };
        if offset > size {
            return Err(Error::LocalChanged);
        }
        loop {
            let end = size.min(offset + max_chunk);
            let (server, token) = self.access(None)?;
            let mut request = Request::builder()
                .method(Method::PUT)
                .uri(format!("{server}/api/v1/blobs/{hash}"))
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Length", end - offset);
            if offset > 0 || end < size {
                request = request.header("Content-Range", format!("bytes {offset}-{}/{size}", end - 1));
            }
            let mut file = File::open(path).map_err(Error::io(path))?;
            if file.metadata().map_err(Error::io(path))?.len() != size {
                return Err(Error::LocalChanged);
            }
            file.seek(SeekFrom::Start(offset)).map_err(Error::io(path))?;
            let mut body = file.take(end - offset);
            let request = request
                .body(SendBody::from_reader(&mut body))
                .map_err(|e| Error::Invalid(format!("無法建立請求：{e}")))?;
            let response = self.agent.run(request).map_err(network)?;
            match (response.status().as_u16(), upload_offset(&response)) {
                (204, _) => return Ok(()),
                (202, Some(next)) if next > offset => offset = next,
                _ => {
                    // 檔案在掃描後改變時 hash 會不符
                    return match check(response) {
                        Err(e) if e.code() == "blob_hash_mismatch" => Err(Error::LocalChanged),
                        Err(e) => Err(e),
                        Ok(_) => Err(Error::Network("上傳進度異常".into())),
                    };
                }
            }
        }
    }

    /// 下載到 `to`，已有的部分內容會續傳；完成後必定通過 hash 驗證。
    pub fn download(&self, entry: &FileEntry, to: &Path) -> Result<()> {
        let mut offset = fs::metadata(to).map(|m| m.len()).unwrap_or(0);
        if offset > entry.size {
            offset = 0;
        }
        if offset < entry.size || entry.size == 0 {
            let (server, token) = self.access(None)?;
            let mut request = Request::builder()
                .uri(format!("{server}/api/v1/blobs/{}", entry.hash))
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept-Encoding", "identity");
            if offset > 0 {
                request = request.header("Range", format!("bytes={offset}-"));
            }
            let request = request
                .body(())
                .map_err(|e| Error::Invalid(format!("無法建立請求：{e}")))?;
            let mut response = check(self.agent.run(request).map_err(network)?)?;
            let mut file = File::options()
                .create(true)
                .write(true)
                .truncate(false)
                .open(to)
                .map_err(Error::io(to))?;
            // 200 代表從頭開始，不可接在既有內容後面
            if response.status() != 206 {
                offset = 0;
            }
            file.set_len(offset)
                .and_then(|()| file.seek(SeekFrom::Start(offset)))
                .map_err(Error::io(to))?;
            let mut body = response.body_mut().as_reader().take(entry.size - offset + 1);
            let mut buf = vec![0; 256 * 1024];
            loop {
                let n = body.read(&mut buf).map_err(|e| Error::Network(e.to_string()))?;
                if n == 0 {
                    break;
                }
                std::io::Write::write_all(&mut file, &buf[..n]).map_err(Error::io(to))?;
            }
        }
        if hash_file(to)? == entry.hash {
            return Ok(());
        }
        fs::remove_file(to).map_err(Error::io(to))?;
        Err(Error::Network("下載內容與 hash 不符，將重新下載".into()))
    }
}

fn upload_offset(response: &Response<Body>) -> Option<u64> {
    response.headers().get("Upload-Offset")?.to_str().ok()?.parse().ok()
}

fn check(mut response: Response<Body>) -> Result<Response<Body>> {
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
    use super::{Game, normalize_server};
    use serde_json::json;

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
}
