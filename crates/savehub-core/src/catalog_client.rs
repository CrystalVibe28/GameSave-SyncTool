//! 自架遊戲規則清單（ADR-018）的共用客戶端 API、分伺服器與帳號隔離快取，以及投稿安全預檢。
//!
//! 本模組對接自架伺服器 `/api/v1/game-catalog/*` 端點與 `crate::catalog`：
//! - 完整清單下載（`GET /game-catalog/bundle`）一律通過 `Catalog::from_json_str` 驗證後才寫入本機快取。
//! - 快取以「正規化伺服器位址 + 帳號」隔離，避免跨伺服器或跨帳號污染。
//! - `revision` 只與同一伺服器與帳號的既有快取比對（不同即整份更新，支援 NAS 備份還原造成版號變小），
//!   絕不與內建清單的 `revision` 混比。
//! - 離線、舊版伺服器（404 / 405 / 501）或伺服器清單驗證失敗時，不阻擋手動同步，沿用同範圍快取，沒有快取才用內建清單。
//! - 投稿只送出純 metadata 的 `CatalogGame`（狀態由 server 固定為 `pending`），送出前驗證無本機絕對路徑、
//!   無腳本或憑證字樣；管理員審核與匯入更新只存在於 NAS 本機 `savehub-api catalog` CLI。

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use ureq::http::Method;
use uuid::Uuid;

use crate::api::{Api, check, normalize_server};
use crate::catalog::{CATALOG_SCHEMA_VERSION, Catalog, CatalogGame, MAX_CATALOG_BYTES, Platform};
use crate::hashing::hash_bytes;
use crate::scanner::Kind;
use crate::store::Store;
use crate::{Error, Result};

/// 單筆投稿請求 JSON 上限（與 server `maxCatalogBody` / OpenAPI 一致：256 KiB）。
pub const MAX_SUBMISSION_BYTES: usize = 256 * 1024;
const CACHE_ENVELOPE_VERSION: u32 = 1;
const CACHE_SOURCE_SERVER: &str = "server";
// 清單以 JSON 字串存入快取，引號、反斜線與換行跳脫後最多變成兩倍大
const MAX_CACHE_FILE_BYTES: u64 = 2 * (MAX_CATALOG_BYTES as u64) + 32 * 1024;
const MAX_QUERY_CHARS: usize = 128;

const EXECUTABLE_SUFFIXES: &[&str] = &[
    ".exe", ".bat", ".cmd", ".ps1", ".sh", ".bash", ".msi", ".dll", ".com", ".scr",
];

const SECRET_MARKERS: &[&str] = &[
    "-----begin ",
    "password=",
    "passwd=",
    "pwd=",
    "token=",
    "secret=",
    "api_key=",
    "apikey=",
    "authorization:",
];

const EMBEDDED_UNIX_PATHS: &[&str] = &[
    "/home/",
    "/users/",
    "/root/",
    "/mnt/",
    "/var/",
    "/etc/",
    "/opt/",
    "/media/",
    "/volumes/",
    "/sdcard/",
    "/storage/emulated/",
];

const ENV_REFERENCES: &[&str] = &["$home", "$user", "$env:", "${"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaginationMeta {
    pub total: u64,
    pub page: u32,
    pub per_page: u32,
    pub total_pages: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    pub id: String,
    pub version: u32,
    pub game: CatalogGame,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntryPage {
    pub entries: Vec<CatalogEntry>,
    pub revision: u64,
    pub meta: PaginationMeta,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntriesQuery {
    pub query: Option<String>,
    pub platform: Option<Platform>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubmissionStatus {
    Pending,
    Approved,
    Rejected,
}

impl SubmissionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSubmission {
    pub id: String,
    pub game: CatalogGame,
    pub status: SubmissionStatus,
    pub review_note: String,
    pub catalog_entry_id: Option<String>,
    pub created_at: Timestamp,
    pub reviewed_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSubmissionPage {
    pub submissions: Vec<CatalogSubmission>,
    pub meta: PaginationMeta,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSubmissionsQuery {
    pub status: Option<SubmissionStatus>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

/// 投稿前的純本機安全預覽結果；不含任何網路請求，也不讀取任何本機遊戲存檔。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionPreview {
    pub game: CatalogGame,
    pub pretty_json: String,
    pub byte_len: usize,
    pub max_bytes: usize,
    pub privacy_checks: Vec<String>,
}

/// 清單實際採用來源。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogSource {
    /// 本次剛從目前自架伺服器下載並驗證通過的清單。
    ServerFresh,
    /// 目前伺服器與帳號專屬的已驗證本機快取。
    ServerCache,
    /// 內建清單（尚未登入、舊版伺服器、離線且無快取，或伺服器清單驗證失敗時）。
    Builtin,
}

/// 無法從伺服器更新清單時的回退原因；不會阻擋同步流程。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogFallbackReason {
    NotLoggedIn,
    Offline,
    ServerUnsupported,
    InvalidServerCatalog,
    ServerError,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedCatalog {
    pub catalog: Catalog,
    pub source: CatalogSource,
    pub revision: u64,
    pub fallback_reason: Option<CatalogFallbackReason>,
    pub notice: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedCatalog {
    pub catalog: Catalog,
    pub raw_json: String,
    pub revision: u64,
}

/// 快取隔離範圍：每個「正規化伺服器位址 + 帳號」各自獨立，不互相覆寫或共用 `revision`。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogCacheScope {
    pub server: String,
    pub username: String,
}

impl CatalogCacheScope {
    pub fn new(server: &str, username: &str) -> Result<Self> {
        let server = normalize_server(server)?;
        let username = username.trim();
        if username.is_empty() {
            return Err(Error::Invalid("使用者名稱不可為空".into()));
        }
        Ok(Self {
            server,
            username: username.to_string(),
        })
    }

    /// 從本機 `Store` 讀取目前登入的伺服器與帳號；尚未登入或缺少設定時回傳 `Ok(None)`。
    pub fn from_store(store: &Store) -> Result<Option<Self>> {
        let Some(server) = store.setting("server")?.filter(|s| !s.trim().is_empty()) else {
            return Ok(None);
        };
        let Some(username) = store.setting("username")?.filter(|u| !u.trim().is_empty()) else {
            return Ok(None);
        };
        Ok(Some(Self::new(&server, &username)?))
    }

    pub fn cache_key(&self) -> String {
        hash_bytes(format!("{}\0{}", self.server, self.username).as_bytes())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedCatalogEnvelope {
    cache_version: u32,
    source_kind: String,
    server: String,
    username: String,
    revision: u64,
    raw_json: String,
}

/// 以 `(server, username)` 隔離的本機清單快取；只保存通過驗證的自架伺服器清單，不保存內建清單。
#[derive(Clone, Debug)]
pub struct CatalogCache {
    dir: PathBuf,
}

impl CatalogCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_for(&self, scope: &CatalogCacheScope) -> PathBuf {
        self.dir.join(format!("catalog-{}.json", scope.cache_key()))
    }

    /// 讀取並重新驗證指定範圍的快取。找不到檔案時回傳 `Ok(None)`。
    pub fn load(&self, scope: &CatalogCacheScope) -> Result<Option<CachedCatalog>> {
        let path = self.path_for(scope);
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(Error::io(&path)(err)),
        };
        if !meta.is_file() || meta.len() > MAX_CACHE_FILE_BYTES {
            return Err(Error::Invalid("清單快取檔案大小或型別異常".into()));
        }
        let text = fs::read_to_string(&path).map_err(Error::io(&path))?;
        let env: CachedCatalogEnvelope = serde_json::from_str(&text)?;
        if env.cache_version != CACHE_ENVELOPE_VERSION || env.source_kind != CACHE_SOURCE_SERVER {
            return Err(Error::Invalid("清單快取版本或來源標記不相容".into()));
        }
        if env.server != scope.server || env.username != scope.username {
            return Err(Error::Invalid("清單快取與目前伺服器或帳號不相符".into()));
        }
        let catalog = Catalog::from_json_str(&env.raw_json)?;
        if catalog.revision != env.revision {
            return Err(Error::Invalid("清單快取修訂版號與內容不一致".into()));
        }
        Ok(Some(CachedCatalog {
            revision: catalog.revision,
            catalog,
            raw_json: env.raw_json,
        }))
    }

    /// 以「寫入暫存檔後原子改名」方式保存通過驗證的伺服器清單，避免中斷留下半份檔案。
    pub fn save(&self, scope: &CatalogCacheScope, raw_json: &str, catalog: &Catalog) -> Result<()> {
        if raw_json.len() > MAX_CATALOG_BYTES {
            return Err(Error::Invalid("清單內容超過 4 MiB 上限".into()));
        }
        catalog.validate()?;
        fs::create_dir_all(&self.dir).map_err(Error::io(&self.dir))?;
        let envelope = CachedCatalogEnvelope {
            cache_version: CACHE_ENVELOPE_VERSION,
            source_kind: CACHE_SOURCE_SERVER.into(),
            server: scope.server.clone(),
            username: scope.username.clone(),
            revision: catalog.revision,
            raw_json: raw_json.to_string(),
        };
        let encoded = serde_json::to_vec(&envelope)?;
        let target = self.path_for(scope);
        let temp = self.dir.join(format!(".tmp-{}.json", Uuid::new_v4()));
        let write_result = (|| -> Result<()> {
            let mut file = fs::File::create(&temp).map_err(Error::io(&temp))?;
            file.write_all(&encoded).map_err(Error::io(&temp))?;
            file.sync_all().map_err(Error::io(&temp))?;
            drop(file);
            fs::rename(&temp, &target).map_err(Error::io(&target))?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        write_result
    }

    pub fn remove(&self, scope: &CatalogCacheScope) -> Result<()> {
        let path = self.path_for(scope);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(Error::io(&path)(err)),
        }
    }

    /// 純離線載入：若有目前伺服器與帳號的已驗證快取就使用它，否則回退到內建清單。
    pub fn load_offline(&self, scope: Option<&CatalogCacheScope>) -> Result<ResolvedCatalog> {
        if let Some(scope) = scope {
            match self.load(scope) {
                Ok(Some(cached)) => {
                    return Ok(ResolvedCatalog {
                        catalog: cached.catalog,
                        source: CatalogSource::ServerCache,
                        revision: cached.revision,
                        fallback_reason: None,
                        notice: None,
                    });
                }
                Ok(None) => {}
                Err(err) => {
                    return builtin_resolved(
                        None,
                        Some(format!("本機清單快取損毀，已改用內建清單（{err}）")),
                    );
                }
            }
        }
        builtin_resolved(None, None)
    }

    /// 與自架伺服器同步已核准清單。
    ///
    /// - 只比對**同一伺服器與帳號**的伺服器快取 `revision`（不同就整份下載取代，絕不與內建清單版本比對）。
    /// - 舊版伺服器（404/405/501）、斷線或驗證失敗時沿用同範圍快取，無快取則用內建清單。
    pub fn sync(
        &self,
        api: &Api,
        scope: Option<&CatalogCacheScope>,
        force_refresh: bool,
    ) -> Result<ResolvedCatalog> {
        if !api.logged_in() {
            return builtin_resolved(
                Some(CatalogFallbackReason::NotLoggedIn),
                Some("尚未登入伺服器，目前使用內建遊戲規則清單。".into()),
            );
        }
        let Some(scope) = scope else {
            return builtin_resolved(
                Some(CatalogFallbackReason::NotLoggedIn),
                Some("找不到目前登入的伺服器與帳號資訊，目前使用內建遊戲規則清單。".into()),
            );
        };
        let api_server = api.server();
        if !api_server.trim().is_empty() {
            let normalized = normalize_server(&api_server)?;
            if normalized != scope.server {
                return Err(Error::Invalid("清單快取範圍與目前連線伺服器不一致".into()));
            }
        }

        let (cached, corrupt_note) = match self.load(scope) {
            Ok(item) => (item, None),
            Err(err) => (None, Some(format!("既有本機快取無效，將重新向伺服器下載（{err}）"))),
        };

        if !force_refresh {
            match api.catalog_revision() {
                Ok(remote_revision) => {
                    // 關鍵規則：只比較「同伺服器與帳號快取」的 revision，不與內建清單版本比較；
                    // 只要不相等（含 NAS 還原備份造成版號變小）就整份重新下載。
                    if let Some(hit) = cached.as_ref().filter(|c| c.revision == remote_revision) {
                        return Ok(ResolvedCatalog {
                            catalog: hit.catalog.clone(),
                            source: CatalogSource::ServerCache,
                            revision: hit.revision,
                            fallback_reason: None,
                            notice: None,
                        });
                    }
                }
                Err(err) => return fallback_from_error(err, cached, corrupt_note),
            }
        }

        match api.catalog_bundle_raw() {
            Ok((raw_json, catalog)) => {
                let revision = catalog.revision;
                let notice = match self.save(scope, &raw_json, &catalog) {
                    Ok(()) => None,
                    Err(err) => Some(format!("已從伺服器載入最新清單，但寫入本機快取失敗：{err}")),
                };
                Ok(ResolvedCatalog {
                    catalog,
                    source: CatalogSource::ServerFresh,
                    revision,
                    fallback_reason: None,
                    notice,
                })
            }
            Err(err) => fallback_from_error(err, cached, corrupt_note),
        }
    }
}

fn builtin_resolved(
    fallback_reason: Option<CatalogFallbackReason>,
    notice: Option<String>,
) -> Result<ResolvedCatalog> {
    let builtin = Catalog::builtin()?.clone();
    let revision = builtin.revision;
    Ok(ResolvedCatalog {
        catalog: builtin,
        source: CatalogSource::Builtin,
        revision,
        fallback_reason,
        notice,
    })
}

fn fallback_from_error(
    err: Error,
    cached: Option<CachedCatalog>,
    corrupt_note: Option<String>,
) -> Result<ResolvedCatalog> {
    if matches!(err, Error::LoggedOut) {
        return builtin_resolved(
            Some(CatalogFallbackReason::NotLoggedIn),
            Some("登入狀態已失效，目前使用內建遊戲規則清單；請重新登入。".into()),
        );
    }

    let (reason, prefix) = match &err {
        err if is_server_unsupported(err) => (
            CatalogFallbackReason::ServerUnsupported,
            "目前連線的伺服器尚未提供遊戲規則清單（舊版伺服器）",
        ),
        Error::Network(_) => (
            CatalogFallbackReason::Offline,
            "目前無法連線到伺服器",
        ),
        Error::Json(_) | Error::Invalid(_) => (
            CatalogFallbackReason::InvalidServerCatalog,
            "伺服器回傳的清單內容未通過安全或格式驗證",
        ),
        _ => (
            CatalogFallbackReason::ServerError,
            "無法從伺服器取得最新遊戲規則清單",
        ),
    };

    if let Some(cached) = cached {
        return Ok(ResolvedCatalog {
            catalog: cached.catalog,
            source: CatalogSource::ServerCache,
            revision: cached.revision,
            fallback_reason: Some(reason),
            notice: Some(format!("{prefix}，已沿用上次通過驗證的本機快取（{err}）。")),
        });
    }

    let extra = corrupt_note.map(|n| format!("；{n}")).unwrap_or_default();
    builtin_resolved(
        Some(reason),
        Some(format!("{prefix}，已保留內建清單（{err}{extra}）。")),
    )
}

/// 判斷是否為舊版伺服器尚未實作 `/api/v1/game-catalog/*` 端點。
pub fn is_server_unsupported(err: &Error) -> bool {
    matches!(
        err,
        Error::Api {
            status: 404 | 405 | 501,
            code,
            ..
        } if code != "game_catalog_entry_not_found" && code != "game_catalog_submission_not_found"
    )
}

impl Api {
    /// 下載完整的已核准清單原始 JSON 並完成 `Catalog::from_json_str` 驗證（上限 4 MiB）。
    pub fn catalog_bundle_raw(&self) -> Result<(String, Catalog)> {
        let mut response = check(self.request(Method::GET, "/game-catalog/bundle", None)?)?;
        let limit = (MAX_CATALOG_BYTES as u64).saturating_add(1);
        let mut reader = response.body_mut().as_reader().take(limit);
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|e| Error::Network(e.to_string()))?;
        if bytes.len() > MAX_CATALOG_BYTES {
            return Err(Error::Invalid("伺服器回傳的遊戲清單超過 4 MiB 上限".into()));
        }
        let raw = String::from_utf8(bytes)
            .map_err(|_| Error::Invalid("伺服器回傳的遊戲清單不是有效的 UTF-8".into()))?;
        let catalog = Catalog::from_json_str(&raw)?;
        Ok((raw, catalog))
    }

    /// 讀取自架伺服器的完整已核准遊戲清單。
    pub fn catalog_bundle(&self) -> Result<Catalog> {
        self.catalog_bundle_raw().map(|(_, catalog)| catalog)
    }

    /// 以最小負載查詢伺服器目前核准清單的 `revision`。
    pub fn catalog_revision(&self) -> Result<u64> {
        #[derive(Deserialize)]
        struct RevisionOnly {
            revision: u64,
        }
        let resp: RevisionOnly = self.call(Method::GET, "/game-catalog/entries?page=1&perPage=1", None)?;
        if resp.revision == 0 {
            return Err(Error::Invalid("伺服器回傳的清單 revision 無效".into()));
        }
        Ok(resp.revision)
    }

    /// 依名稱、別名、ID、引擎或平台搜尋伺服器上的已核准規則。
    pub fn catalog_entries(&self, query: &CatalogEntriesQuery) -> Result<CatalogEntryPage> {
        let path = build_entries_path(query)?;
        self.call(Method::GET, &path, None)
    }

    /// 依伺服器規則 UUID 取得單一已核准規則。
    pub fn catalog_entry(&self, entry_id: &str) -> Result<CatalogEntry> {
        validate_path_id(entry_id, "規則 ID")?;
        self.call(Method::GET, &format!("/game-catalog/entries/{entry_id}"), None)
    }

    /// 投稿一筆規則供 NAS 管理者審核；送出前強制執行本機安全與隱私驗證。
    ///
    /// 伺服器固定將新投稿建立為 `pending`，client 無法指定審核狀態。
    pub fn submit_catalog_game(&self, game: &CatalogGame) -> Result<CatalogSubmission> {
        let preview = prepare_catalog_submission(game)?;
        let body = serde_json::to_value(&preview.game)?;
        self.call(Method::POST, "/game-catalog/submissions", Some(body))
    }

    /// 查看目前登入帳號自己的投稿清單（不揭露其他使用者投稿）。
    pub fn my_catalog_submissions(&self, query: &CatalogSubmissionsQuery) -> Result<CatalogSubmissionPage> {
        let path = build_submissions_path(query)?;
        self.call(Method::GET, &path, None)
    }

    /// 查看目前登入帳號的單筆投稿詳情。
    pub fn my_catalog_submission(&self, submission_id: &str) -> Result<CatalogSubmission> {
        validate_path_id(submission_id, "投稿 ID")?;
        self.call(Method::GET, &format!("/game-catalog/submissions/{submission_id}"), None)
    }
}

/// 正規化並完整驗證一筆準備投稿的 `CatalogGame`，回傳可直接呈現給使用者的 JSON 預覽。
///
/// 本函式為純記憶體操作，不會存取本機檔案系統，也不會發出網路請求；
/// 規則同時對齊 `Catalog::validate` 與 server `validateCatalogGame`，確保不洩漏本機絕對路徑、
/// 憑證字樣或腳本檔案。
pub fn prepare_catalog_submission(game: &CatalogGame) -> Result<SubmissionPreview> {
    let mut normalized = game.clone();
    normalized.id = normalized.id.trim().to_string();
    normalized.name = normalized.name.trim().to_string();
    normalized.aliases = normalized
        .aliases
        .into_iter()
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
        .collect();
    normalized.engine = normalized
        .engine
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty());
    for source in &mut normalized.sources {
        source.url = source.url.trim().to_string();
        source.title = source.title.trim().to_string();
        source.verified_at = source.verified_at.trim().to_string();
    }
    for profile in &mut normalized.profiles {
        profile.id = profile.id.trim().to_string();
        profile.anchor_path = profile.anchor_path.trim().to_string();
        profile.markers = profile
            .markers
            .iter()
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .collect();
        profile.install_dir_names = profile
            .install_dir_names
            .iter()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .collect();
        profile.note = profile
            .note
            .as_ref()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty());
        for target in &mut profile.targets {
            target.key = target.key.trim().to_string();
            target.relative_path = target.relative_path.trim().to_string();
            target.include_patterns = target
                .include_patterns
                .iter()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            target.exclude_patterns = target
                .exclude_patterns
                .iter()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
        }
    }

    // 先通過 Rust Catalog 核心驗證（slug、欄位長度、跨平台 glob、相對路徑、重疊與 platform/base 組合）
    let wrapper = Catalog {
        schema_version: CATALOG_SCHEMA_VERSION,
        revision: 1,
        games: vec![normalized.clone()],
    };
    wrapper.validate()?;

    // 再套用與伺服器一致（且加強隱私防護）的額外檢查
    check_safe_metadata_text("遊戲名稱", &normalized.name)?;
    for alias in &normalized.aliases {
        check_safe_metadata_text("遊戲別名", alias)?;
    }
    if let Some(engine) = &normalized.engine {
        check_safe_metadata_text("遊戲引擎", engine)?;
    }
    for source in &normalized.sources {
        check_safe_source_url(&source.url)?;
        check_no_secret("來源網址", &source.url)?;
        check_safe_metadata_text("來源標題", &source.title)?;
    }
    for profile in &normalized.profiles {
        check_safe_rel_path("anchorPath", &profile.anchor_path)?;
        for marker in &profile.markers {
            check_safe_rel_path("marker", marker)?;
        }
        for dir in &profile.install_dir_names {
            check_safe_rel_path("installDirNames", dir)?;
        }
        if let Some(note) = &profile.note {
            check_safe_metadata_text("profile 說明", note)?;
        }
        for target in &profile.targets {
            check_safe_rel_path("relativePath", &target.relative_path)?;
            // glob 驗證不擋冒號，磁碟機路徑必須在這裡拒絕
            for pattern in target.include_patterns.iter().chain(&target.exclude_patterns) {
                check_safe_rel_path("include / exclude 規則", pattern)?;
                if contains_drive_path(pattern) {
                    return Err(Error::Invalid(format!(
                        "include / exclude 規則不可使用本機絕對路徑：{pattern}"
                    )));
                }
                check_no_secret("include / exclude 規則", pattern)?;
            }
            if target.kind == Kind::File {
                let lower = target.relative_path.to_ascii_lowercase();
                if EXECUTABLE_SUFFIXES.iter().any(|ext| lower.ends_with(ext)) {
                    return Err(Error::Invalid(format!(
                        "目標 {} 的檔案路徑 {} 是腳本或可執行檔，不可投稿為存檔規則",
                        target.key, target.relative_path
                    )));
                }
            }
        }
    }

    let compact_bytes = serde_json::to_vec(&normalized)?;
    if compact_bytes.len() > MAX_SUBMISSION_BYTES {
        return Err(Error::Invalid(format!(
            "投稿內容為 {} bytes，超過上限 {} bytes（256 KiB）",
            compact_bytes.len(),
            MAX_SUBMISSION_BYTES
        )));
    }
    let pretty_json = serde_json::to_string_pretty(&normalized)?;

    Ok(SubmissionPreview {
        game: normalized,
        pretty_json,
        byte_len: compact_bytes.len(),
        max_bytes: MAX_SUBMISSION_BYTES,
        privacy_checks: vec![
            "僅包含規則 metadata，未讀取也不包含任何遊戲存檔檔案內容".into(),
            "未發現常見格式的本機絕對路徑、磁碟機代號、家目錄或環境變數".into(),
            "未發現可執行檔／腳本存檔目標、指令替換語法或常見的密碼／Token 字樣".into(),
            "所有 include / exclude 規則皆符合跨平台 glob 子集".into(),
            "無法自動辨識：相對路徑、檔名規則、說明文字與來源網址中的個人名稱或帳號，送出前請逐項看過下方 JSON".into(),
        ],
    })
}

fn check_safe_metadata_text(field: &str, value: &str) -> Result<()> {
    let lower = value.to_ascii_lowercase();
    if value.contains('\\') || value.starts_with('/') || value.starts_with('~') {
        return Err(Error::Invalid(format!("{field} 不可包含本機絕對路徑或反斜線")));
    }
    if contains_drive_path(value) || EMBEDDED_UNIX_PATHS.iter().any(|prefix| lower.contains(prefix)) {
        return Err(Error::Invalid(format!(
            "{field} 疑似包含本機絕對路徑，請移除個人路徑後再投稿"
        )));
    }
    if value.contains("~/")
        || contains_percent_variable(value)
        || ENV_REFERENCES.iter().any(|reference| lower.contains(reference))
    {
        return Err(Error::Invalid(format!(
            "{field} 不可包含家目錄（~/）或環境變數，請改用文字說明"
        )));
    }
    if value.contains('`') || value.contains("$(") {
        return Err(Error::Invalid(format!("{field} 不可包含指令替換語法")));
    }
    check_no_secret(field, value)
}

fn check_no_secret(field: &str, value: &str) -> Result<()> {
    let lower = value.to_ascii_lowercase();
    if SECRET_MARKERS.iter().any(|marker| lower.contains(marker)) {
        return Err(Error::Invalid(format!("{field} 疑似包含憑證或密鑰內容，請先移除")));
    }
    Ok(())
}

/// 找出 `%APPDATA%` 這類成對的變數；「完成度 100%」之類的百分比不算。
fn contains_percent_variable(value: &str) -> bool {
    let parts: Vec<&str> = value.split('%').collect();
    // 頭尾兩段各只有一側有 %，不可能是變數名稱
    parts.len() > 2
        && parts[1..parts.len() - 1].iter().any(|name| {
            name.starts_with(|c: char| c.is_ascii_alphabetic())
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')'))
        })
}

/// 磁碟機代號前面不會是英數字，`https://` 的 `s:/` 不算。
fn contains_drive_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.windows(3).enumerate().any(|(i, w)| {
        w[0].is_ascii_alphabetic()
            && w[1] == b':'
            && matches!(w[2], b'/' | b'\\')
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
    })
}

fn check_safe_rel_path(field: &str, value: &str) -> Result<()> {
    if value.starts_with('~') || value.contains('$') || value.contains('%') {
        return Err(Error::Invalid(format!(
            "{field} 不可使用家目錄（~）或環境變數（$ / %）：{value}"
        )));
    }
    Ok(())
}

fn check_safe_source_url(raw: &str) -> Result<()> {
    let Some(rest) = raw.strip_prefix("https://") else {
        return Err(Error::Invalid("來源網址必須以 https:// 開頭".into()));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(Error::Invalid(
            "來源網址必須包含有效主機名稱，且不可夾帶帳號或密碼".into(),
        ));
    }
    let host = if let Some(inner) = authority.strip_prefix('[') {
        inner.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    if host.is_empty() {
        return Err(Error::Invalid("來源網址缺少主機名稱".into()));
    }
    Ok(())
}

fn build_entries_path(query: &CatalogEntriesQuery) -> Result<String> {
    let mut params = Vec::new();
    if let Some(q) = query.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if q.chars().count() > MAX_QUERY_CHARS || q.chars().any(char::is_control) {
            return Err(Error::Invalid(format!(
                "搜尋關鍵字最多 {MAX_QUERY_CHARS} 字且不可含控制字元"
            )));
        }
        params.push(format!("q={}", percent_encode(q)));
    }
    if let Some(platform) = query.platform {
        let value = match platform {
            Platform::Windows => "windows",
            Platform::Linux => "linux",
        };
        params.push(format!("platform={value}"));
    }
    if let Some(page) = query.page {
        if page == 0 {
            return Err(Error::Invalid("page 必須大於等於 1".into()));
        }
        params.push(format!("page={page}"));
    }
    if let Some(per_page) = query.per_page {
        if !(1..=100).contains(&per_page) {
            return Err(Error::Invalid("perPage 必須介於 1 到 100".into()));
        }
        params.push(format!("perPage={per_page}"));
    }
    if params.is_empty() {
        Ok("/game-catalog/entries".into())
    } else {
        Ok(format!("/game-catalog/entries?{}", params.join("&")))
    }
}

fn build_submissions_path(query: &CatalogSubmissionsQuery) -> Result<String> {
    let mut params = Vec::new();
    if let Some(status) = query.status {
        params.push(format!("status={}", status.as_str()));
    }
    if let Some(page) = query.page {
        if page == 0 {
            return Err(Error::Invalid("page 必須大於等於 1".into()));
        }
        params.push(format!("page={page}"));
    }
    if let Some(per_page) = query.per_page {
        if !(1..=100).contains(&per_page) {
            return Err(Error::Invalid("perPage 必須介於 1 到 100".into()));
        }
        params.push(format!("perPage={per_page}"));
    }
    if params.is_empty() {
        Ok("/game-catalog/submissions".into())
    } else {
        Ok(format!("/game-catalog/submissions?{}", params.join("&")))
    }
}

fn validate_path_id(id: &str, label: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !ok {
        return Err(Error::Invalid(format!("{label} 格式錯誤")));
    }
    Ok(())
}

fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread;

    use super::*;
    use crate::api::TokenStore;
    use crate::catalog::{EntryKind, LocationBase, RuleProfile, Runtime, SourceKind, SourceReference, TargetTemplate};

    struct StaticTokens(Option<String>);

    impl TokenStore for StaticTokens {
        fn load(&self) -> Option<String> {
            self.0.clone()
        }
        fn save(&self, _token: Option<&str>) -> std::result::Result<(), String> {
            Ok(())
        }
    }

    struct RecordedRequest {
        method: String,
        target: String,
        body: Vec<u8>,
    }

    fn spawn_mock(responses: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<RecordedRequest>>) {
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
                let target = parts.next().unwrap_or_default().to_string();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_length];
                if content_length > 0 {
                    reader.read_exact(&mut body).unwrap();
                }
                recorded.push(RecordedRequest { method, target, body });
                stream.write_all(&reply).unwrap();
                stream.flush().unwrap();
            }
            recorded
        });
        (format!("http://{addr}"), handle)
    }

    fn http_json(status: &str, body: &str) -> Vec<u8> {
        let bytes = body.as_bytes();
        format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            bytes.len(),
            body
        )
        .into_bytes()
    }

    fn api_for(url: String) -> Api {
        let api = Api::new(url, Box::new(StaticTokens(Some("refresh".into()))));
        api.set_test_access_token("access");
        api
    }

    fn sample_game(id: &str, name: &str) -> CatalogGame {
        CatalogGame {
            id: id.into(),
            name: name.into(),
            aliases: vec!["測試別名".into()],
            engine: Some("RPG Maker MV".into()),
            entry_kind: EntryKind::Game,
            steam_app_id: None,
            sources: vec![SourceReference {
                url: "https://example.com/save-guide".into(),
                title: "公開存檔位置說明".into(),
                kind: SourceKind::OfficialWiki,
                verified_at: "2026-12-27".into(),
            }],
            profiles: vec![RuleProfile {
                id: "win-docs".into(),
                platforms: vec![Platform::Windows],
                runtime: Runtime::Native,
                base: LocationBase::Documents,
                anchor_path: "My Games/Sample".into(),
                markers: vec!["settings.ini".into()],
                install_dir_names: vec![],
                targets: vec![TargetTemplate {
                    key: "save".into(),
                    kind: Kind::Directory,
                    relative_path: "Saves".into(),
                    include_patterns: vec!["*.sav".into()],
                    exclude_patterns: vec![],
                }],
                note: Some("一般存檔目錄".into()),
            }],
        }
    }

    fn bundle_json(revision: u64, game: CatalogGame) -> String {
        serde_json::to_string(&Catalog {
            schema_version: CATALOG_SCHEMA_VERSION,
            revision,
            games: vec![game],
        })
        .unwrap()
    }

    #[test]
    fn cache_isolates_by_server_and_account() {
        let dir = tempfile::tempdir().unwrap();
        let cache = CatalogCache::new(dir.path());

        let s1_alice = CatalogCacheScope::new("https://nas-a.example/", "alice").unwrap();
        let s1_bob = CatalogCacheScope::new("https://nas-a.example", "bob").unwrap();
        let s2_alice = CatalogCacheScope::new("https://nas-b.example", "alice").unwrap();

        let game_a = sample_game("game-a", "Game A");
        let raw_a = bundle_json(4, game_a);
        let cat_a = Catalog::from_json_str(&raw_a).unwrap();
        cache.save(&s1_alice, &raw_a, &cat_a).unwrap();

        // 同伺服器不同帳號、不同伺服器同帳號皆不應讀到 alice@nas-a 的快取
        assert!(cache.load(&s1_bob).unwrap().is_none());
        assert!(cache.load(&s2_alice).unwrap().is_none());

        let loaded = cache.load(&s1_alice).unwrap().unwrap();
        assert_eq!(loaded.revision, 4);
        assert_eq!(loaded.catalog.games[0].id, "game-a");

        // 接近 4 MiB 上限的清單跳脫後約兩倍大，仍須能從快取讀回
        let padded = format!("{}{raw_a}", "\n".repeat(MAX_CATALOG_BYTES - raw_a.len()));
        cache.save(&s1_alice, &padded, &cat_a).unwrap();
        assert_eq!(cache.load(&s1_alice).unwrap().unwrap().revision, 4);
    }

    #[test]
    fn sync_compares_same_source_revision_not_builtin_and_handles_decrease() {
        let dir = tempfile::tempdir().unwrap();
        let cache = CatalogCache::new(dir.path());
        let game_v1 = sample_game("custom-nas-game", "NAS Game v1");
        let game_v2 = sample_game("custom-nas-game-restored", "NAS Restored");
        let bundle_rev1 = bundle_json(1, game_v1);
        let bundle_rev1_after_restore = bundle_json(1, game_v2.clone());
        let bundle_rev3 = bundle_json(3, game_v2);

        // 1. 即使 server revision == 1（與內建 revision 相同），因尚無同來源快取，仍須下載伺服器清單。
        // 2. 下次同步 revision 相同（1 == 1）直接命中快取，不重抓 /bundle。
        // 3. 伺服器升版到 3 -> 重新下載。
        // 4. NAS 從備份還原使 revision 從 3 降回 1 -> 不同即重新下載取代。
        let (url, handle) = spawn_mock(vec![
            http_json("200 OK", r#"{"entries":[],"revision":1,"meta":{"total":1,"page":1,"perPage":1,"totalPages":1}}"#),
            http_json("200 OK", &bundle_rev1),
            http_json("200 OK", r#"{"entries":[],"revision":1,"meta":{"total":1,"page":1,"perPage":1,"totalPages":1}}"#),
            http_json("200 OK", r#"{"entries":[],"revision":3,"meta":{"total":1,"page":1,"perPage":1,"totalPages":1}}"#),
            http_json("200 OK", &bundle_rev3),
            http_json("200 OK", r#"{"entries":[],"revision":1,"meta":{"total":1,"page":1,"perPage":1,"totalPages":1}}"#),
            http_json("200 OK", &bundle_rev1_after_restore),
        ]);
        let api = api_for(url.clone());
        let scope = CatalogCacheScope::new(&url, "alice").unwrap();

        let r1 = cache.sync(&api, Some(&scope), false).unwrap();
        assert_eq!(r1.source, CatalogSource::ServerFresh);
        assert_eq!(r1.revision, 1);
        assert_eq!(r1.catalog.games[0].id, "custom-nas-game");

        let r2 = cache.sync(&api, Some(&scope), false).unwrap();
        assert_eq!(r2.source, CatalogSource::ServerCache);
        assert_eq!(r2.revision, 1);

        let r3 = cache.sync(&api, Some(&scope), false).unwrap();
        assert_eq!(r3.source, CatalogSource::ServerFresh);
        assert_eq!(r3.revision, 3);

        let r4 = cache.sync(&api, Some(&scope), false).unwrap();
        assert_eq!(r4.source, CatalogSource::ServerFresh);
        assert_eq!(r4.revision, 1);
        assert_eq!(r4.catalog.games[0].id, "custom-nas-game-restored");

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 7);
        assert_eq!(reqs[0].target, "/api/v1/game-catalog/entries?page=1&perPage=1");
        assert_eq!(reqs[1].target, "/api/v1/game-catalog/bundle");
        assert_eq!(reqs[2].target, "/api/v1/game-catalog/entries?page=1&perPage=1");
    }

    #[test]
    fn old_server_and_offline_fall_back_safely_without_clobbering_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = CatalogCache::new(dir.path());

        // 舊版伺服器（404）保留內建清單
        let (old_url, handle) = spawn_mock(vec![
            b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 19\r\n\r\n404 page not found\n".to_vec(),
        ]);
        let old_api = api_for(old_url.clone());
        let old_scope = CatalogCacheScope::new(&old_url, "alice").unwrap();
        let res = cache.sync(&old_api, Some(&old_scope), false).unwrap();
        assert_eq!(res.source, CatalogSource::Builtin);
        assert_eq!(res.fallback_reason, Some(CatalogFallbackReason::ServerUnsupported));
        assert!(handle.join().unwrap().len() == 1);

        // 伺服器降版後沿用先前的同範圍快取，與離線偵測使用的清單一致
        let (downgraded_url, handle) =
            spawn_mock(vec![b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".to_vec()]);
        let downgraded_scope = CatalogCacheScope::new(&downgraded_url, "alice").unwrap();
        let old_raw = bundle_json(5, sample_game("before-downgrade", "Before Downgrade"));
        cache
            .save(&downgraded_scope, &old_raw, &Catalog::from_json_str(&old_raw).unwrap())
            .unwrap();
        let res = cache.sync(&api_for(downgraded_url), Some(&downgraded_scope), false).unwrap();
        assert_eq!(res.source, CatalogSource::ServerCache);
        assert_eq!(res.fallback_reason, Some(CatalogFallbackReason::ServerUnsupported));
        handle.join().unwrap();

        // 斷線時：沒有快取 -> 內建清單；有同範圍快取 -> 沿用快取
        let dead_url = "http://127.0.0.1:1".to_string();
        let dead_api = api_for(dead_url.clone());
        let dead_scope = CatalogCacheScope::new(&dead_url, "alice").unwrap();
        let offline_no_cache = cache.sync(&dead_api, Some(&dead_scope), false).unwrap();
        assert_eq!(offline_no_cache.source, CatalogSource::Builtin);
        assert_eq!(offline_no_cache.fallback_reason, Some(CatalogFallbackReason::Offline));

        let raw = bundle_json(9, sample_game("cached-only", "Cached Game"));
        let parsed = Catalog::from_json_str(&raw).unwrap();
        cache.save(&dead_scope, &raw, &parsed).unwrap();

        let offline_with_cache = cache.sync(&dead_api, Some(&dead_scope), false).unwrap();
        assert_eq!(offline_with_cache.source, CatalogSource::ServerCache);
        assert_eq!(offline_with_cache.revision, 9);
        assert_eq!(offline_with_cache.fallback_reason, Some(CatalogFallbackReason::Offline));

        // 伺服器回傳不合法 JSON 時不可覆寫既有快取
        let (bad_url, handle) = spawn_mock(vec![
            http_json("200 OK", r#"{"entries":[],"revision":10,"meta":{"total":1,"page":1,"perPage":1,"totalPages":1}}"#),
            http_json("200 OK", r#"{"schemaVersion":99,"revision":10,"games":[]}"#),
        ]);
        let bad_api = api_for(bad_url.clone());
        let bad_scope = CatalogCacheScope::new(&bad_url, "alice").unwrap();
        cache.save(&bad_scope, &raw, &parsed).unwrap();
        let fallback = cache.sync(&bad_api, Some(&bad_scope), false).unwrap();
        assert_eq!(fallback.source, CatalogSource::ServerCache);
        assert_eq!(fallback.revision, 9);
        assert_eq!(fallback.fallback_reason, Some(CatalogFallbackReason::InvalidServerCatalog));
        assert!(handle.join().unwrap().len() == 2);
    }

    #[test]
    fn search_entries_and_submissions_encode_queries_and_parse_responses() {
        let game = sample_game("rpg-test", "RPG 測試");
        let game_json = serde_json::to_string(&game).unwrap();
        let entries_resp = format!(
            r#"{{"entries":[{{"id":"00000000-0000-0000-0000-000000000010","version":2,"game":{game_json},"createdAt":"2026-12-27T12:00:00Z","updatedAt":"2026-12-27T12:30:00Z"}}],"revision":5,"meta":{{"total":1,"page":1,"perPage":20,"totalPages":1}}}}"#
        );
        let sub_resp = format!(
            r#"{{"id":"00000000-0000-0000-0000-000000000020","game":{game_json},"status":"pending","reviewNote":"","catalogEntryId":null,"createdAt":"2026-12-27T13:00:00Z","reviewedAt":null}}"#
        );
        let list_sub_resp = format!(
            r#"{{"submissions":[{sub_resp}],"meta":{{"total":1,"page":1,"perPage":20,"totalPages":1}}}}"#
        );

        let (url, handle) = spawn_mock(vec![
            http_json("200 OK", &entries_resp),
            http_json("201 Created", &sub_resp),
            http_json("200 OK", &list_sub_resp),
        ]);
        let api = api_for(url);

        let page = api
            .catalog_entries(&CatalogEntriesQuery {
                query: Some("RPG 測試&別名".into()),
                platform: Some(Platform::Windows),
                page: Some(1),
                per_page: Some(20),
            })
            .unwrap();
        assert_eq!(page.revision, 5);
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].game.id, "rpg-test");

        let created = api.submit_catalog_game(&game).unwrap();
        assert_eq!(created.status, SubmissionStatus::Pending);

        let mine = api
            .my_catalog_submissions(&CatalogSubmissionsQuery {
                status: Some(SubmissionStatus::Pending),
                page: Some(1),
                per_page: Some(20),
            })
            .unwrap();
        assert_eq!(mine.submissions.len(), 1);
        assert_eq!(mine.submissions[0].id, created.id);

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 3);
        assert!(reqs[0].target.contains("platform=windows"));
        assert!(reqs[0].target.contains("%26"));
        assert!(reqs[0].body.is_empty());
        assert_eq!(reqs[1].method, "POST");
        assert_eq!(reqs[1].target, "/api/v1/game-catalog/submissions");
        let posted: serde_json::Value = serde_json::from_slice(&reqs[1].body).unwrap();
        assert_eq!(posted["id"], "rpg-test");
        assert_eq!(posted["name"], "RPG 測試");
        let posted_text = String::from_utf8(reqs[1].body.clone()).unwrap();
        assert!(!posted_text.contains("refresh"));
        assert!(!posted_text.contains("access"));
        assert!(!posted_text.to_ascii_lowercase().contains("token="));
        assert!(!posted_text.contains("/home/"));
        assert_eq!(reqs[2].target, "/api/v1/game-catalog/submissions?status=pending&page=1&perPage=20");
        assert!(reqs[2].body.is_empty());
    }

    #[test]
    fn submission_validation_blocks_absolute_paths_secrets_and_executables() {
        let base = sample_game("safe-game", "Safe Game");
        let preview = prepare_catalog_submission(&base).unwrap();
        assert!(preview.byte_len > 0 && preview.byte_len <= MAX_SUBMISSION_BYTES);

        // 本機絕對路徑（Windows 與 Unix）不可出現於文字或路徑欄位
        let mut leaky_note = base.clone();
        leaky_note.profiles[0].note = Some(r"我的存檔在 C:\Users\alice\Documents\Save".into());
        assert!(prepare_catalog_submission(&leaky_note).is_err());

        let mut leaky_unix = base.clone();
        leaky_unix.profiles[0].note = Some("位於 /home/alice/saves".into());
        assert!(prepare_catalog_submission(&leaky_unix).is_err());

        let mut env_path = base.clone();
        env_path.profiles[0].anchor_path = "%APPDATA%/Game".into();
        assert!(prepare_catalog_submission(&env_path).is_err());

        // glob 也不可夾帶絕對路徑、家目錄或環境變數
        for pattern in ["C:/Users/alice/*.sav", "~/saves/*", "%APPDATA%/Game/*"] {
            let mut leaky_glob = base.clone();
            leaky_glob.profiles[0].targets[0].include_patterns = vec![pattern.into()];
            assert!(prepare_catalog_submission(&leaky_glob).is_err(), "{pattern}");
        }

        // 說明文字裡的家目錄、環境變數與外接磁碟路徑
        for note in [
            "存檔在 ~/saves 內",
            "位於 %APPDATA%/Game",
            "位於 $HOME/x",
            "位於 $env:APPDATA/Game",
            "備份在 /media/alice/disk",
        ] {
            let mut leaky = base.clone();
            leaky.profiles[0].note = Some(note.into());
            assert!(prepare_catalog_submission(&leaky).is_err(), "{note}");
        }

        // 一般網址、百分比與金額不可誤擋
        for note in ["見 https://example.com/guide", "完成度 100% 與 50% 都會存檔", "售價 $20"] {
            let mut fine = base.clone();
            fine.profiles[0].note = Some(note.into());
            assert!(prepare_catalog_submission(&fine).is_ok(), "{note}");
        }

        // 無法自動辨識的部分必須明說，不可宣稱已完全排除個資
        assert!(preview.privacy_checks.iter().any(|check| check.contains("無法自動辨識")));

        // 憑證字樣
        let mut secret = base.clone();
        secret.profiles[0].note = Some("token=abcd1234".into());
        assert!(prepare_catalog_submission(&secret).is_err());

        let mut secret_url = base.clone();
        secret_url.sources[0].url = "https://example.com/wiki?token=abcd1234".into();
        assert!(prepare_catalog_submission(&secret_url).is_err());

        // 含帳密的來源網址
        let mut userinfo = base.clone();
        userinfo.sources[0].url = "https://user:pass@example.com/wiki".into();
        assert!(prepare_catalog_submission(&userinfo).is_err());

        // 可執行檔目標
        let mut exe = base;
        exe.profiles[0].targets[0].kind = Kind::File;
        exe.profiles[0].targets[0].relative_path = "launch.exe".into();
        assert!(prepare_catalog_submission(&exe).is_err());
    }
}
