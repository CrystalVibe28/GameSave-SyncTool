//! 版本管理（備註、遊戲封存）與安全匯出的共用 API。
//! 端點與欄位依據版本管理契約；舊版 server 缺少新欄位時以預設值解讀。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::Path;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use ureq::http::Method;
use zip::ZipArchive;

use crate::api::{Api, Game, Snapshot};
use crate::manifest::{FileEntry, check_paths, fold};
use crate::{Error, Result};

pub use crate::api::SnapshotSummary;

impl Game {
    /// `archivedAt` 不為 null 即為已封存（唯讀，停止自動清理）。
    pub fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }
}

impl Api {
    /// 設定或清空 snapshot 備註；傳入空字串即清空，server 會移除前後空白並回傳完整 snapshot。
    pub fn update_snapshot_note(&self, id: &str, note: &str) -> Result<Snapshot> {
        self.call(
            Method::PUT,
            &format!("/snapshots/{id}/note"),
            Some(json!({ "note": note })),
        )
    }

    /// 封存遊戲；可安全重送。封存期間可瀏覽、下載、匯出與調整綁定，但不可寫入存檔變更。
    pub fn archive_game(&self, id: &str) -> Result<Game> {
        self.call(Method::POST, &format!("/games/{id}/archive"), None)
    }

    /// 解除封存，恢復同步、變更與保留策略；可安全重送。
    pub fn unarchive_game(&self, id: &str) -> Result<Game> {
        self.call(Method::POST, &format!("/games/{id}/unarchive"), None)
    }

    /// 串流下載指定版本的 ZIP 匯出並驗證後才寫入 `to`；既有檔案不會被覆寫。
    pub fn export_snapshot(&self, id: &str, to: &Path) -> Result<ExportManifest> {
        self.export_snapshot_with_progress(id, to, |_| {})
    }

    /// 同 [`Api::export_snapshot`]，`on_progress` 以「已驗證的未壓縮位元組數」回報進度。
    pub fn export_snapshot_with_progress(
        &self,
        id: &str,
        to: &Path,
        on_progress: impl FnMut(u64),
    ) -> Result<ExportManifest> {
        self.export_snapshot_with_limits(id, to, &ExportLimits::default(), on_progress)
    }

    /// 可自訂資源上限的匯出；不支援續傳，失敗時清除暫存檔且不留下部分結果。
    pub fn export_snapshot_with_limits(
        &self,
        id: &str,
        to: &Path,
        limits: &ExportLimits,
        on_progress: impl FnMut(u64),
    ) -> Result<ExportManifest> {
        let response = self.request(Method::GET, &format!("/snapshots/{id}/export"), None)?;
        let mut response = crate::api::check(response)?;
        if response.status().as_u16() != 200 {
            return Err(Error::Network(format!("匯出回應非預期狀態碼：HTTP {}", response.status())));
        }
        let mut body = response.body_mut().as_reader();
        write_verified_export(&mut body, to, limits, on_progress)
    }
}

/// 匯出 `manifest.json` 的 `formatVersion`。
pub const EXPORT_FORMAT_VERSION: u32 = 1;

const MANIFEST_NAME: &str = "manifest.json";
const MAX_ARCHIVE_PATH_CHARS: usize = 1200;

/// 匯出時的資源上限，防止惡意或損壞的回應造成記憶體、CPU 或磁碟耗盡。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportLimits {
    /// 下載到本機的 ZIP 壓縮檔位元組上限。
    pub max_archive_bytes: u64,
    /// 所有檔案項目合計的未壓縮位元組上限。
    pub max_uncompressed_bytes: u64,
    /// `manifest.json` 未壓縮位元組上限。
    pub max_manifest_bytes: u64,
}

impl Default for ExportLimits {
    fn default() -> Self {
        Self {
            max_archive_bytes: 1 << 40,
            max_uncompressed_bytes: 4 << 40,
            max_manifest_bytes: 16 << 20,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportGame {
    pub id: String,
    pub name: String,
}

/// `ExportManifest.files[]` 的項目：一般 manifest 項目加上 `archivePath`。
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportFile {
    pub archive_path: String,
    pub target_key: String,
    #[serde(flatten)]
    pub file: FileEntry,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportManifest {
    pub format_version: u32,
    pub exported_at: Timestamp,
    pub game: ExportGame,
    pub snapshot: SnapshotSummary,
    pub target_keys: Vec<String>,
    pub files: Vec<ExportFile>,
}

/// 從串流接收者寫入目的地同檔案系統的暫存檔，驗證中央目錄、manifest、項目一一對應、
/// 大小、CRC32 與 SHA-256 後，才以不覆寫既有檔的方式發布到 `destination`。
/// 不解壓任何項目到檔案系統；所有失敗路徑都會刪除暫存檔。
pub fn write_verified_export(
    mut reader: impl Read,
    destination: &Path,
    limits: &ExportLimits,
    mut on_progress: impl FnMut(u64),
) -> Result<ExportManifest> {
    if destination.file_name().is_none() {
        return Err(Error::Invalid(format!("匯出目的地不是檔案路徑：{}", destination.display())));
    }
    refuse_existing(destination)?;

    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = NamedTempFile::new_in(parent).map_err(Error::io(parent))?;
    let temp_path = temp.path().to_path_buf();

    let mut archive_bytes = 0u64;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Network(format!("匯出串流中斷：{e}"))),
        };
        if n == 0 {
            break;
        }
        archive_bytes = archive_bytes
            .checked_add(n as u64)
            .ok_or_else(|| Error::Invalid("匯出檔大小溢位".into()))?;
        if archive_bytes > limits.max_archive_bytes {
            return Err(Error::Invalid("匯出檔超過壓縮大小上限".into()));
        }
        temp.write_all(&buf[..n]).map_err(Error::io(&temp_path))?;
    }
    temp.flush().map_err(Error::io(&temp_path))?;
    temp.as_file().sync_all().map_err(Error::io(&temp_path))?;

    let verify_file = temp.reopen().map_err(Error::io(&temp_path))?;
    let manifest = verify_zip(verify_file, limits, &mut on_progress)?;

    match temp.persist_noclobber(destination) {
        Ok(_) => Ok(manifest),
        Err(err) => {
            let source = io::Error::new(err.error.kind(), err.error.to_string());
            drop(err);
            Err(Error::Io { path: destination.to_path_buf(), source })
        }
    }
}

fn refuse_existing(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(Error::Io {
            path: path.to_path_buf(),
            source: io::Error::new(io::ErrorKind::AlreadyExists, "目的地已存在，不覆寫既有檔案"),
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::Io { path: path.to_path_buf(), source }),
    }
}

fn zip_err(context: &str, err: zip::result::ZipError) -> Error {
    Error::Invalid(format!("ZIP {context}驗證失敗：{err}"))
}

fn entry_err(context: &str, err: io::Error) -> Error {
    Error::Invalid(format!("ZIP 項目{context}驗證失敗：{err}"))
}

fn supported_compression(method: zip::CompressionMethod) -> bool {
    matches!(method, zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated)
}

fn valid_target_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    (1..=64).contains(&bytes.len())
        && matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9')
        && bytes.iter().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn verify_zip(
    reader: impl Read + Seek,
    limits: &ExportLimits,
    on_progress: &mut dyn FnMut(u64),
) -> Result<ExportManifest> {
    let mut archive = ZipArchive::new(reader).map_err(|e| zip_err("中央目錄", e))?;
    if archive.offset() != 0 {
        return Err(Error::Invalid("ZIP 開頭含有非預期的前置資料".into()));
    }
    if archive.has_duplicate_names() {
        return Err(Error::Invalid("ZIP 中央目錄含有重複項目名稱".into()));
    }
    archive
        .validate_header_consistency()
        .map_err(|e| zip_err("標頭一致性", e))?;

    let manifest = read_export_manifest(&mut archive, limits.max_manifest_bytes)?;
    let (expected, total_bytes) = validate_export_manifest(&manifest, limits)?;
    let expected_entries = expected
        .len()
        .checked_add(1)
        .ok_or_else(|| Error::Invalid("ZIP 項目數溢位".into()))?;
    if archive.len() != expected_entries {
        return Err(Error::Invalid(format!(
            "ZIP 項目數（{}）與 manifest（{expected_entries}）不符",
            archive.len()
        )));
    }

    let mut seen = HashSet::with_capacity(expected.len());
    let mut verified_total = 0u64;
    let mut buf = vec![0u8; 256 * 1024];
    on_progress(0);
    for index in 1..archive.len() {
        let mut file = archive.by_index(index).map_err(|e| zip_err("項目索引", e))?;
        let name = file
            .name()
            .map_err(|e| zip_err("項目名稱", e))?
            .into_owned();
        if file.name_raw() != name.as_bytes() {
            return Err(Error::Invalid(format!("ZIP 項目「{name}」的原始名稱編碼不一致")));
        }
        let Some(entry) = expected.get(name.as_str()).copied() else {
            return Err(Error::Invalid(format!("ZIP 含有 manifest 未列出的項目「{name}」")));
        };
        if !seen.insert(name.clone()) {
            return Err(Error::Invalid(format!("ZIP 含有重複項目「{name}」")));
        }
        if file.is_dir() || file.is_symlink() || file.encrypted() || !supported_compression(file.compression()) {
            return Err(Error::Invalid(format!("ZIP 項目「{name}」的類型或壓縮方式不安全")));
        }
        if file.enclosed_name().is_none_or(|p| p.as_path() != Path::new(&name)) {
            return Err(Error::Invalid(format!("ZIP 項目「{name}」不是安全的相對路徑")));
        }
        if file.size() != entry.file.size {
            return Err(Error::Invalid(format!("ZIP 項目「{name}」的宣告大小不符")));
        }

        let mut hasher = Sha256::new();
        let mut count = 0u64;
        loop {
            let n = file.read(&mut buf).map_err(|e| entry_err(&format!("「{name}」內容"), e))?;
            if n == 0 {
                break;
            }
            count = count
                .checked_add(n as u64)
                .ok_or_else(|| Error::Invalid(format!("ZIP 項目「{name}」大小溢位")))?;
            if count > entry.file.size {
                return Err(Error::Invalid(format!("ZIP 項目「{name}」解壓後超過預期大小")));
            }
            hasher.update(&buf[..n]);
        }
        let digest = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if count != entry.file.size || digest != entry.file.hash {
            return Err(Error::Invalid(format!("ZIP 項目「{name}」的大小或 SHA-256 不符")));
        }
        drop(file);

        verified_total = verified_total
            .checked_add(count)
            .ok_or_else(|| Error::Invalid("匯出總位元組數溢位".into()))?;
        on_progress(verified_total);
    }

    if verified_total != total_bytes
        || seen.len() != expected.len()
        || expected.keys().any(|key| !seen.contains(*key))
    {
        return Err(Error::Invalid("ZIP 項目與 manifest 不是一一對應".into()));
    }
    Ok(manifest)
}

fn read_export_manifest<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    max_manifest_bytes: u64,
) -> Result<ExportManifest> {
    let mut file = archive.by_index(0).map_err(|e| zip_err("第一個項目", e))?;
    let name = file.name().map_err(|e| zip_err("名稱", e))?.into_owned();
    if file.name_raw() != MANIFEST_NAME.as_bytes()
        || name != MANIFEST_NAME
        || file.enclosed_name().is_none_or(|p| p.as_path() != Path::new(MANIFEST_NAME))
    {
        return Err(Error::Invalid("ZIP 第一個項目必須是 manifest.json".into()));
    }
    if file.is_dir() || file.is_symlink() || file.encrypted() || !supported_compression(file.compression()) {
        return Err(Error::Invalid("manifest.json 的類型或壓縮方式不安全".into()));
    }
    let declared_size = file.size();
    if declared_size > max_manifest_bytes {
        return Err(Error::Invalid("manifest.json 超過大小上限".into()));
    }
    let mut bytes = Vec::new();
    let mut limited = (&mut file).take(max_manifest_bytes.saturating_add(1));
    limited.read_to_end(&mut bytes).map_err(|e| entry_err("manifest.json", e))?;
    drop(limited);
    if bytes.len() as u64 > max_manifest_bytes || bytes.len() as u64 != declared_size {
        return Err(Error::Invalid("manifest.json 的長度與大小宣告不符".into()));
    }
    serde_json::from_slice(&bytes).map_err(Error::from)
}

fn validate_export_manifest<'a>(
    manifest: &'a ExportManifest,
    limits: &ExportLimits,
) -> Result<(HashMap<&'a str, &'a ExportFile>, u64)> {
    if manifest.format_version != EXPORT_FORMAT_VERSION {
        return Err(Error::Invalid(format!(
            "不支援的匯出 formatVersion：{}",
            manifest.format_version
        )));
    }
    if manifest.files.len() as u64 != manifest.snapshot.file_count {
        return Err(Error::Invalid("manifest 的 files 數量與 snapshot.fileCount 不符".into()));
    }

    let mut target_keys = HashSet::with_capacity(manifest.target_keys.len());
    for key in &manifest.target_keys {
        if !valid_target_key(key) || !target_keys.insert(key.as_str()) {
            return Err(Error::Invalid(format!("manifest targetKeys 含有無效或重複的 key：「{key}」")));
        }
    }

    let mut expected: HashMap<&str, &ExportFile> = HashMap::with_capacity(manifest.files.len());
    let mut folded_paths = HashSet::with_capacity(manifest.files.len());
    let mut file_targets = HashSet::new();
    let mut target_counts: HashMap<&str, usize> = HashMap::new();
    let mut dir_targets: HashMap<&str, Vec<FileEntry>> = HashMap::new();
    let mut total_bytes = 0u64;
    for entry in &manifest.files {
        if !target_keys.contains(entry.target_key.as_str()) {
            return Err(Error::Invalid(format!("項目 targetKey「{}」不在 targetKeys 中", entry.target_key)));
        }
        *target_counts.entry(entry.target_key.as_str()).or_insert(0) += 1;
        if !valid_hash(&entry.file.hash) {
            return Err(Error::Invalid("manifest 含有格式錯誤的 SHA-256".into()));
        }
        total_bytes = total_bytes
            .checked_add(entry.file.size)
            .ok_or_else(|| Error::Invalid("manifest 總大小溢位".into()))?;

        let archive_path = if entry.file.path == "." {
            file_targets.insert(entry.target_key.as_str());
            format!("file-{}", entry.target_key)
        } else {
            dir_targets.entry(entry.target_key.as_str()).or_default().push(entry.file.clone());
            format!("dir-{}/{}", entry.target_key, entry.file.path)
        };
        if entry.archive_path != archive_path
            || entry.archive_path.chars().count() > MAX_ARCHIVE_PATH_CHARS
            || expected.insert(entry.archive_path.as_str(), entry).is_some()
            || !folded_paths.insert(fold(&entry.archive_path))
        {
            return Err(Error::Invalid(format!("不合法或重複的 archivePath「{}」", entry.archive_path)));
        }
    }

    for entries in dir_targets.values() {
        check_paths(entries)?;
    }
    for key in file_targets {
        if target_counts.get(key) != Some(&1) || dir_targets.contains_key(key) {
            return Err(Error::Invalid(format!("單檔目標「{key}」含有多餘或混合項目")));
        }
    }
    if total_bytes != manifest.snapshot.total_bytes {
        return Err(Error::Invalid("manifest 檔案大小總和與 snapshot.totalBytes 不符".into()));
    }
    if total_bytes > limits.max_uncompressed_bytes {
        return Err(Error::Invalid("匯出內容超過未壓縮大小上限".into()));
    }
    Ok((expected, total_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::api::{Summary, TokenStore};
    use serde_json::Value;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::thread;

    struct TestTokens(Mutex<Option<String>>);

    impl TokenStore for TestTokens {
        fn load(&self) -> Option<String> {
            self.0.lock().unwrap().clone()
        }
        fn save(&self, token: Option<&str>) -> std::result::Result<(), String> {
            *self.0.lock().unwrap() = token.map(str::to_owned);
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
                recorded.push(RecordedRequest { method, path, headers, body });
                stream.write_all(&reply).unwrap();
                stream.flush().unwrap();
            }
            recorded
        });
        (format!("http://{addr}"), handle)
    }

    fn http_reply(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn refresh_reply() -> Vec<u8> {
        http_reply(
            "200 OK",
            "application/json",
            br#"{"accessToken":"access-1","refreshToken":"refresh-2","expiresIn":3600}"#,
        )
    }

    fn error_reply(status: &str, code: &str) -> Vec<u8> {
        let body = json!({ "error": { "code": code, "message": code } });
        http_reply(status, "application/json", body.to_string().as_bytes())
    }

    fn game_json(id: &str, archived_at: Value) -> Value {
        json!({
            "id": id,
            "name": "遊戲",
            "configVersion": 3,
            "latest": null,
            "openConflictCount": 0,
            "deletedAt": null,
            "archivedAt": archived_at,
        })
    }

    fn summary_json(id: &str, note: Option<&str>) -> Value {
        let mut value = json!({
            "id": id,
            "deviceId": "d1",
            "deviceName": "桌機",
            "status": "completed",
            "pinned": false,
            "fileCount": 0,
            "totalBytes": 0,
            "latestFileModifiedAt": null,
            "createdAt": "2026-12-27T00:00:00Z",
            "completedAt": "2026-12-27T00:01:00Z",
            "purgeAt": null,
        });
        if let Some(note) = note {
            value["note"] = json!(note);
        }
        value
    }

    fn snapshot_json(note: Option<&str>) -> Vec<u8> {
        let mut value = summary_json("s1", note);
        value["gameId"] = json!("g1");
        value["targetKeys"] = json!(["save"]);
        value["manifest"] = json!({ "entries": [] });
        serde_json::to_vec(&value).unwrap()
    }

    #[test]
    fn legacy_responses_default_note_and_archived_at() {
        let legacy_game = json!({
            "id": "g1", "name": "G", "configVersion": 1, "latest": null,
            "openConflictCount": 0, "deletedAt": null,
        });
        let game: Game = serde_json::from_value(legacy_game).unwrap();
        assert!(!game.is_archived());
        assert!(game.archived_at.is_none());

        let archived = game_json("g1", json!("2026-12-27T01:00:00Z"));
        let game: Game = serde_json::from_value(archived).unwrap();
        assert!(game.is_archived());

        let summary: Summary = serde_json::from_value(summary_json("s1", None)).unwrap();
        assert_eq!(summary.note, "");
        let summary: Summary = serde_json::from_value(summary_json("s1", Some("最終章"))).unwrap();
        assert_eq!(summary.note, "最終章");

        let alias: SnapshotSummary = summary;
        assert_eq!(alias.note, "最終章");
    }

    #[test]
    fn note_and_archive_endpoints_send_expected_requests() {
        let replies = vec![
            refresh_reply(),
            http_reply("200 OK", "application/json", &snapshot_json(Some("通關路線"))),
            http_reply("200 OK", "application/json", &snapshot_json(Some(""))),
            http_reply("200 OK", "application/json", game_json("g1", json!("2026-12-27T01:00:00Z")).to_string().as_bytes()),
            http_reply("200 OK", "application/json", game_json("g1", Value::Null).to_string().as_bytes()),
        ];
        let (url, handle) = spawn_mock(replies);
        let api = Api::new(url, Box::new(TestTokens(Mutex::new(Some("refresh-token".into())))));

        let snap = api.update_snapshot_note("s1", "  通關路線  ").unwrap();
        assert_eq!(snap.summary.note, "通關路線");
        let snap = api.update_snapshot_note("s1", "").unwrap();
        assert_eq!(snap.summary.note, "");
        let game = api.archive_game("g1").unwrap();
        assert!(game.is_archived());
        let game = api.unarchive_game("g1").unwrap();
        assert!(!game.is_archived());

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 5);
        assert_eq!(reqs[0].path, "/api/v1/auth/refresh");
        assert_eq!(reqs[1].method, "PUT");
        assert_eq!(reqs[1].path, "/api/v1/snapshots/s1/note");
        assert_eq!(reqs[1].header("Authorization"), Some("Bearer access-1"));
        assert_eq!(
            serde_json::from_slice::<Value>(&reqs[1].body).unwrap(),
            json!({ "note": "  通關路線  " })
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&reqs[2].body).unwrap(),
            json!({ "note": "" })
        );
        assert_eq!(reqs[3].method, "POST");
        assert_eq!(reqs[3].path, "/api/v1/games/g1/archive");
        assert!(reqs[3].body.is_empty());
        assert_eq!(reqs[4].path, "/api/v1/games/g1/unarchive");
        assert!(reqs[4].body.is_empty());
    }

    #[test]
    fn old_server_404_and_archive_409_keep_error_codes() {
        let replies = vec![
            refresh_reply(),
            error_reply("404 Not Found", "not_found"),
            error_reply("404 Not Found", "not_found"),
        ];
        let (url, handle) = spawn_mock(replies);
        let api = Api::new(url, Box::new(TestTokens(Mutex::new(Some("refresh-token".into())))));

        for err in [
            api.update_snapshot_note("s1", "x").unwrap_err(),
            api.archive_game("g1").unwrap_err(),
        ] {
            assert!(matches!(err, Error::Api { status: 404, .. }));
            assert_eq!(err.code(), "not_found");
        }
        assert_eq!(handle.join().unwrap().len(), 3);

        let (url2, handle2) = spawn_mock(vec![refresh_reply(), error_reply("409 Conflict", "game_archived")]);
        let api2 = Api::new(url2, Box::new(TestTokens(Mutex::new(Some("refresh-token".into())))));
        let err = api2.archive_game("g2").unwrap_err();
        assert!(matches!(err, Error::Api { status: 409, .. }));
        assert_eq!(err.code(), "game_archived");
        assert_eq!(handle2.join().unwrap().len(), 2);
    }
}
