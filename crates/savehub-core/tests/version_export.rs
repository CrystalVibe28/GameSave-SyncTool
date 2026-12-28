use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;

use jiff::Timestamp;
use savehub_core::api::{Api, Summary, TokenStore};
use savehub_core::hashing::hash_bytes;
use savehub_core::manifest::FileEntry;
use savehub_core::versioning::{
    EXPORT_FORMAT_VERSION, ExportFile, ExportGame, ExportLimits, ExportManifest, write_verified_export,
};
use savehub_core::{Error, Result};
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

struct Fixture {
    manifest: ExportManifest,
    payloads: Vec<(String, Vec<u8>)>,
}

fn fixture() -> Fixture {
    let files: [(&str, &str, &str, &[u8]); 4] = [
        ("save", "slot1/a.sav", "dir-save/slot1/a.sav", b"hello save"),
        ("save", "深/存檔.sav", "dir-save/深/存檔.sav", "unicode 存檔內容".as_bytes()),
        ("save", "empty.bin", "dir-save/empty.bin", b""),
        ("con", ".", "file-con", b"cfg-content"),
    ];
    let mut entries = Vec::new();
    let mut payloads = Vec::new();
    let mut total_bytes = 0u64;
    for (target_key, path, archive_path, content) in files {
        total_bytes += content.len() as u64;
        entries.push(ExportFile {
            archive_path: archive_path.into(),
            target_key: target_key.into(),
            file: FileEntry {
                path: path.into(),
                hash: hash_bytes(content),
                size: content.len() as u64,
                modified_at: Timestamp::UNIX_EPOCH,
            },
        });
        payloads.push((archive_path.to_string(), content.to_vec()));
    }
    let file_count = entries.len() as u64;
    Fixture {
        manifest: ExportManifest {
            format_version: EXPORT_FORMAT_VERSION,
            exported_at: Timestamp::UNIX_EPOCH,
            game: ExportGame { id: "g1".into(), name: "遊戲名稱".into() },
            snapshot: Summary {
                id: "s1".into(),
                device_id: "d1".into(),
                device_name: "桌機".into(),
                status: "completed".into(),
                pinned: false,
                file_count,
                total_bytes,
                latest_file_modified_at: None,
                created_at: Timestamp::UNIX_EPOCH,
                completed_at: Some(Timestamp::UNIX_EPOCH),
                purge_at: None,
                note: "版本備註".into(),
            },
            target_keys: vec!["con".into(), "empty".into(), "save".into()],
            files: entries,
        },
        payloads,
    }
}

fn write_zip(
    manifest_json: &[u8],
    entries: &[(String, Vec<u8>)],
    manifest_first: bool,
    method: CompressionMethod,
    stream: bool,
) -> Vec<u8> {
    let options = SimpleFileOptions::default().compression_method(method);
    macro_rules! fill {
        ($writer:expr) => {{
            if manifest_first {
                $writer.start_file("manifest.json", options.clone()).unwrap();
                $writer.write_all(manifest_json).unwrap();
            }
            for (name, data) in entries {
                $writer.start_file(name.as_str(), options.clone()).unwrap();
                $writer.write_all(data).unwrap();
            }
            if !manifest_first {
                $writer.start_file("manifest.json", options.clone()).unwrap();
                $writer.write_all(manifest_json).unwrap();
            }
        }};
    }
    if stream {
        let mut writer = ZipWriter::new_stream(Vec::new());
        fill!(writer);
        writer.finish().unwrap().into_inner()
    } else {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        fill!(writer);
        writer.finish().unwrap().into_inner()
    }
}

fn valid_zip(f: &Fixture, method: CompressionMethod, stream: bool) -> Vec<u8> {
    let json = serde_json::to_vec(&f.manifest).unwrap();
    write_zip(&json, &f.payloads, true, method, stream)
}

fn run_reader(bytes: &[u8], dest: &Path, limits: &ExportLimits) -> Result<ExportManifest> {
    write_verified_export(Cursor::new(bytes.to_vec()), dest, limits, |_| {})
}

fn dir_names(dir: &Path) -> Vec<OsString> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

fn assert_clean_failure(dir: &Path, dest: &Path, result: Result<ExportManifest>) {
    assert!(result.is_err(), "預期失敗的匯出卻成功");
    assert!(!dest.exists(), "失敗時不應建立正式檔案");
    assert!(dir_names(dir).is_empty(), "失敗後目錄仍有暫存檔或殘留項目");
}

struct InspectingReader {
    inner: Cursor<Vec<u8>>,
    dir: PathBuf,
    dest: PathBuf,
    checked: bool,
    only_temp_existed: bool,
}

impl Read for InspectingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.checked = true;
        self.only_temp_existed &= !self.dest.exists() && dir_names(&self.dir).len() == 1;
        Ok(n)
    }
}

#[test]
fn accepts_go_style_and_seekable_exports_without_extracting_files() {
    let f = fixture();
    for (stream, method) in [
        (true, CompressionMethod::Deflated),
        (false, CompressionMethod::Deflated),
        (false, CompressionMethod::Stored),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("savehub-s1.zip");
        let bytes = valid_zip(&f, method, stream);
        let mut reader = InspectingReader {
            inner: Cursor::new(bytes.clone()),
            dir: dir.path().to_path_buf(),
            dest: dest.clone(),
            checked: false,
            only_temp_existed: true,
        };
        let mut progress = Vec::new();
        let manifest = write_verified_export(
            &mut reader,
            &dest,
            &ExportLimits::default(),
            |done| progress.push(done),
        )
        .unwrap();

        assert!(reader.checked && reader.only_temp_existed, "下載中應只寫目的地旁的暫存檔");
        assert_eq!(fs::read(&dest).unwrap(), bytes);
        assert_eq!(manifest.format_version, 1);
        assert_eq!(manifest.snapshot.note, "版本備註");
        assert_eq!(manifest.target_keys, f.manifest.target_keys);
        assert_eq!(manifest.files, f.manifest.files);
        assert_eq!(progress.first(), Some(&0));
        assert_eq!(progress.last(), Some(&f.manifest.snapshot.total_bytes));
        assert!(progress.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(dir_names(dir.path()), vec![OsString::from("savehub-s1.zip")]);
    }
}

#[test]
fn ignores_unknown_manifest_fields_and_keeps_empty_targets() {
    let f = fixture();
    let mut value = serde_json::to_value(&f.manifest).unwrap();
    value["unknownFutureField"] = json!({ "nested": true });
    for entry in value["files"].as_array_mut().unwrap() {
        entry["unknownFileField"] = json!(42);
    }
    let json = serde_json::to_vec(&value).unwrap();
    let bytes = write_zip(&json, &f.payloads, true, CompressionMethod::Deflated, true);
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out.zip");
    let got = run_reader(&bytes, &dest, &ExportLimits::default()).unwrap();
    assert!(got.target_keys.contains(&"empty".to_string()));
    assert!(got.snapshot.note == "版本備註");
}

#[test]
fn rejects_wrong_format_version_and_manifest_order() {
    let f = fixture();
    let mut wrong_version = f.manifest_json_value();
    wrong_version["formatVersion"] = json!(2);
    let wrong_version_bytes = write_zip(
        &serde_json::to_vec(&wrong_version).unwrap(),
        &f.payloads,
        true,
        CompressionMethod::Deflated,
        true,
    );

    let manifest_last = write_zip(
        &serde_json::to_vec(&f.manifest).unwrap(),
        &f.payloads,
        false,
        CompressionMethod::Deflated,
        false,
    );

    for bytes in [wrong_version_bytes, manifest_last] {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.zip");
        let res = run_reader(&bytes, &dest, &ExportLimits::default());
        assert_clean_failure(dir.path(), &dest, res);
    }
}

impl Fixture {
    fn manifest_json_value(&self) -> Value {
        serde_json::to_value(&self.manifest).unwrap()
    }
}

#[test]
fn rejects_missing_extra_duplicate_and_unlisted_zip_entries() {
    let f = fixture();
    let json = serde_json::to_vec(&f.manifest).unwrap();

    let mut missing = f.payloads.clone();
    missing.pop();
    let mut extra = f.payloads.clone();
    extra.push(("dir-save/not-in-manifest.sav".into(), b"extra".to_vec()));

    let mut duplicate_manifest = f.manifest_json_value();
    let first = duplicate_manifest["files"][0].clone();
    let added_size = first["size"].as_u64().unwrap();
    let files_array = duplicate_manifest["files"].as_array_mut().unwrap();
    files_array.push(first);
    let duplicate_count = files_array.len() as u64;
    duplicate_manifest["snapshot"]["fileCount"] = json!(duplicate_count);
    duplicate_manifest["snapshot"]["totalBytes"] = json!(f.manifest.snapshot.total_bytes + added_size);

    let cases = [
        write_zip(&json, &missing, true, CompressionMethod::Deflated, true),
        write_zip(&json, &extra, true, CompressionMethod::Deflated, false),
        write_zip(&serde_json::to_vec(&duplicate_manifest).unwrap(), &f.payloads, true, CompressionMethod::Stored, false),
    ];
    for bytes in cases {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.zip");
        assert_clean_failure(dir.path(), &dest, run_reader(&bytes, &dest, &ExportLimits::default()));
    }

    // 同長度名稱替換，製作中央目錄含兩個相同名稱的 ZIP。
    let mut small = fixture();
    small.manifest.files.truncate(2);
    small.payloads.truncate(2);
    small.manifest.files[0].file.path = "a".into();
    small.manifest.files[0].archive_path = "dir-save/a".into();
    small.manifest.files[1].file.path = "b".into();
    small.manifest.files[1].archive_path = "dir-save/b".into();
    small.manifest.target_keys = vec!["save".into()];
    small.payloads[0].0 = "dir-save/a".into();
    small.payloads[1].0 = "dir-save/b".into();
    // 同步調整 hash 與大小欄位維持一致，讓重複名稱成為唯一失敗原因。
    small.manifest.files[0].file.hash = hash_bytes(&small.payloads[0].1);
    small.manifest.files[1].file.hash = hash_bytes(&small.payloads[1].1);
    small.manifest.snapshot.file_count = 2;
    small.manifest.snapshot.total_bytes =
        small.manifest.files.iter().map(|e| e.file.size).sum();

    let mut bytes = valid_zip(&small, CompressionMethod::Stored, false);
    let needle = b"dir-save/b";
    let positions: Vec<usize> = (0..=bytes.len() - needle.len())
        .filter(|&i| &bytes[i..i + needle.len()] == needle)
        .collect();
    assert!(positions.len() >= 2, "至少應找到 local 與 central 的檔名");
    // 最後兩處是 local header 與 central directory（manifest.json 的內容在最前面）。
    for &pos in &positions[positions.len() - 2..] {
        bytes[pos..pos + needle.len()].copy_from_slice(b"dir-save/a");
    }
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out.zip");
    assert_clean_failure(dir.path(), &dest, run_reader(&bytes, &dest, &ExportLimits::default()));
}

#[test]
fn rejects_size_hash_crc_and_summary_mismatches() {
    let mut wrong_size = fixture();
    wrong_size.manifest.files[0].file.size += 1;
    wrong_size.manifest.snapshot.total_bytes = wrong_size.manifest.files.iter().map(|e| e.file.size).sum();
    let wrong_size_bytes = valid_zip(&wrong_size, CompressionMethod::Deflated, false);

    // CRC 正確且長度相同，但內容 SHA-256 與 manifest 不同。
    let mut wrong_hash = fixture();
    wrong_hash.payloads[0].1 = b"HELLO SAVE".to_vec();
    let wrong_hash_bytes = valid_zip(&wrong_hash, CompressionMethod::Stored, false);

    // 內容被竄改造成 CRC32 錯誤。
    let f = fixture();
    let mut bad_crc = valid_zip(&f, CompressionMethod::Stored, false);
    let content = b"hello save";
    let pos = bad_crc.windows(content.len()).position(|w| w == content).expect("找到測試內容");
    bad_crc[pos] ^= 0xff;

    let mut bad_summary = f.manifest_json_value();
    bad_summary["snapshot"]["totalBytes"] = json!(f.manifest.snapshot.total_bytes + 1);
    let bad_summary_bytes = write_zip(
        &serde_json::to_vec(&bad_summary).unwrap(),
        &f.payloads,
        true,
        CompressionMethod::Deflated,
        true,
    );

    for bytes in [wrong_size_bytes, wrong_hash_bytes, bad_crc, bad_summary_bytes] {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.zip");
        assert_clean_failure(dir.path(), &dest, run_reader(&bytes, &dest, &ExportLimits::default()));
    }
}

#[test]
fn rejects_traversal_reserved_paths_and_manifest_layout_mismatch() {
    let mut traversal = fixture();
    traversal.manifest.files[0].file.path = "../escape.sav".into();
    traversal.manifest.files[0].archive_path = "dir-save/../escape.sav".into();
    traversal.manifest.snapshot.total_bytes = traversal.manifest.files.iter().map(|e| e.file.size).sum();

    let mut savehub_dir = fixture();
    savehub_dir.manifest.files[0].file.path = ".savehub/x".into();
    savehub_dir.manifest.files[0].archive_path = "dir-save/.savehub/x".into();

    let mut reserved = fixture();
    reserved.manifest.files[0].file.path = "NUL".into();
    reserved.manifest.files[0].archive_path = "dir-save/NUL".into();

    let mut mixed_target = fixture();
    mixed_target.manifest.files.push(ExportFile {
        archive_path: "dir-con/extra.sav".into(),
        target_key: "con".into(),
        file: FileEntry {
            path: "extra.sav".into(),
            hash: hash_bytes(b"x"),
            size: 1,
            modified_at: Timestamp::UNIX_EPOCH,
        },
    });
    mixed_target.manifest.snapshot.file_count = mixed_target.manifest.files.len() as u64;
    mixed_target.manifest.snapshot.total_bytes = mixed_target.manifest.files.iter().map(|e| e.file.size).sum();

    let cases = [traversal, savehub_dir, reserved, mixed_target];
    for case in cases {
        let bytes = valid_zip(&case, CompressionMethod::Deflated, true);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.zip");
        assert_clean_failure(dir.path(), &dest, run_reader(&bytes, &dest, &ExportLimits::default()));
    }
}

#[test]
fn rejects_truncated_streams_and_enforces_resource_limits() {
    let f = fixture();
    let bytes = valid_zip(&f, CompressionMethod::Deflated, true);

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out.zip");
    assert_clean_failure(dir.path(), &dest, run_reader(&bytes[..bytes.len() - 15], &dest, &ExportLimits::default()));

    struct BrokenReader {
        cursor: Cursor<Vec<u8>>,
    }
    impl Read for BrokenReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.cursor.position() >= 64 {
                return Err(io::Error::new(io::ErrorKind::ConnectionReset, "模擬斷線"));
            }
            self.cursor.read(buf)
        }
    }
    let dir2 = tempfile::tempdir().unwrap();
    let dest2 = dir2.path().join("out.zip");
    let mut broken = BrokenReader { cursor: Cursor::new(bytes.clone()) };
    assert_clean_failure(
        dir2.path(),
        &dest2,
        write_verified_export(&mut broken, &dest2, &ExportLimits::default(), |_| {}),
    );

    let manifest_len = serde_json::to_vec(&f.manifest).unwrap().len() as u64;
    let limits_cases = [
        ExportLimits { max_archive_bytes: 64, ..ExportLimits::default() },
        ExportLimits { max_uncompressed_bytes: 10, ..ExportLimits::default() },
        ExportLimits { max_manifest_bytes: manifest_len - 1, ..ExportLimits::default() },
    ];
    for limits in limits_cases {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.zip");
        assert_clean_failure(dir.path(), &dest, run_reader(&bytes, &dest, &limits));
    }
}

#[test]
fn never_overwrites_existing_or_concurrently_created_destination() {
    let f = fixture();
    let bytes = valid_zip(&f, CompressionMethod::Deflated, false);

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out.zip");
    fs::write(&dest, b"KEEP EXISTING").unwrap();
    let res = run_reader(&bytes, &dest, &ExportLimits::default());
    assert!(matches!(&res, Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::AlreadyExists));
    assert_eq!(fs::read(&dest).unwrap(), b"KEEP EXISTING");
    assert_eq!(dir_names(dir.path()), vec![OsString::from("out.zip")]);

    // 下載開始後、驗證完成前目的地才出現：最後發布仍不可覆寫，且暫存檔要清掉。
    struct RaceReader {
        inner: Cursor<Vec<u8>>,
        dest: PathBuf,
        created: bool,
    }
    impl Read for RaceReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.inner.read(buf)?;
            if n == 0 && !self.created {
                fs::write(&self.dest, b"RACE FILE").unwrap();
                self.created = true;
            }
            Ok(n)
        }
    }
    let dir2 = tempfile::tempdir().unwrap();
    let dest2 = dir2.path().join("out.zip");
    let mut race = RaceReader { inner: Cursor::new(bytes), dest: dest2.clone(), created: false };
    let res = write_verified_export(&mut race, &dest2, &ExportLimits::default(), |_| {});
    assert!(res.is_err());
    assert!(race.created);
    assert_eq!(fs::read(&dest2).unwrap(), b"RACE FILE");
    assert_eq!(dir_names(dir2.path()), vec![OsString::from("out.zip")]);
}

#[cfg(unix)]
#[test]
fn refuses_symlink_destination_without_touching_target() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    let bytes = valid_zip(&f, CompressionMethod::Deflated, false);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.bin");
    fs::write(&target, b"target").unwrap();
    let dest = dir.path().join("out.zip");
    symlink(&target, &dest).unwrap();

    assert!(run_reader(&bytes, &dest, &ExportLimits::default()).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"target");
    assert!(fs::symlink_metadata(&dest).unwrap().file_type().is_symlink());
}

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
    auth: Option<String>,
}

fn spawn_mock(responses: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<RecordedRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut recorded = Vec::new();
        for reply in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or_default().to_string();
            let path = parts.next().unwrap_or_default().to_string();
            let mut auth = None;
            let mut content_length = 0usize;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let trimmed = header.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    break;
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                    if k.trim().eq_ignore_ascii_case("authorization") {
                        auth = Some(v.trim().to_string());
                    }
                }
            }
            if content_length > 0 {
                let mut body = vec![0u8; content_length];
                reader.read_exact(&mut body).unwrap();
            }
            recorded.push(RecordedRequest { method, path, auth });
            stream.write_all(&reply).unwrap();
            stream.flush().unwrap();
        }
        recorded
    });
    (format!("http://{addr}"), handle)
}

fn refresh_reply() -> Vec<u8> {
    http_reply("200 OK", "application/json", br#"{"accessToken":"access-1","refreshToken":"refresh-2","expiresIn":3600}"#)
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

fn close_delimited_reply(body: &[u8]) -> Vec<u8> {
    let mut out = b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/zip\r\n\r\n".to_vec();
    out.extend_from_slice(body);
    out
}

fn chunked_reply(body: &[u8], chunk_size: usize) -> Vec<u8> {
    let mut out = b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/zip\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    for chunk in body.chunks(chunk_size) {
        out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}

fn api_for(url: String) -> Api {
    Api::new(url, Box::new(TestTokens(Mutex::new(Some("refresh-token".into())))))
}

#[test]
fn api_export_streams_chunked_and_close_delimited_responses() {
    let f = fixture();
    let bytes = valid_zip(&f, CompressionMethod::Deflated, true);
    let (url, handle) = spawn_mock(vec![
        refresh_reply(),
        chunked_reply(&bytes, 517),
        close_delimited_reply(&bytes),
    ]);
    let api = api_for(url);
    let dir = tempfile::tempdir().unwrap();
    let dest1 = dir.path().join("chunked.zip");
    let dest2 = dir.path().join("close.zip");

    let mut progress = Vec::new();
    api.export_snapshot_with_progress("s1", &dest1, |done| progress.push(done)).unwrap();
    api.export_snapshot("s2", &dest2).unwrap();

    assert_eq!(fs::read(&dest1).unwrap(), bytes);
    assert_eq!(fs::read(&dest2).unwrap(), bytes);
    assert_eq!(progress.last(), Some(&f.manifest.snapshot.total_bytes));

    let reqs = handle.join().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].path, "/api/v1/auth/refresh");
    assert_eq!(reqs[1].method, "GET");
    assert_eq!(reqs[1].path, "/api/v1/snapshots/s1/export");
    assert_eq!(reqs[1].auth.as_deref(), Some("Bearer access-1"));
    assert_eq!(reqs[2].path, "/api/v1/snapshots/s2/export");
    assert_eq!(dir_names(dir.path()).len(), 2);
}

#[test]
fn api_export_rejects_interrupted_or_cut_streams_and_cleans_temp() {
    let f = fixture();
    let bytes = valid_zip(&f, CompressionMethod::Deflated, true);

    // 無 Content-Length，server 中途關閉連線，只留下半個 ZIP（無中央目錄）。
    let half = &bytes[..bytes.len() / 2];
    let (url, handle) = spawn_mock(vec![refresh_reply(), close_delimited_reply(half)]);
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out.zip");
    assert!(api_for(url).export_snapshot("s1", &dest).is_err());
    handle.join().unwrap();
    assert!(!dest.exists() && dir_names(dir.path()).is_empty());

    // 宣告了 Content-Length 但內容未滿即中斷。
    let mut short_cl = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/zip\r\nContent-Length: {}\r\n\r\n",
        bytes.len()
    )
    .into_bytes();
    short_cl.extend_from_slice(half);
    let (url, handle) = spawn_mock(vec![refresh_reply(), short_cl]);
    let dir2 = tempfile::tempdir().unwrap();
    let dest2 = dir2.path().join("out.zip");
    assert!(api_for(url).export_snapshot("s1", &dest2).is_err());
    handle.join().unwrap();
    assert!(!dest2.exists() && dir_names(dir2.path()).is_empty());
}

#[test]
fn api_export_surfaces_preflight_and_old_server_errors() {
    for (status, code) in [
        ("400 Bad Request", "snapshot_blobs_missing"),
        ("400 Bad Request", "validation_error"),
        ("404 Not Found", "not_found"),
        ("409 Conflict", "snapshot_not_completed"),
        ("503 Service Unavailable", "storage_unavailable"),
    ] {
        let body = json!({ "error": { "code": code, "message": code } }).to_string();
        let (url, handle) = spawn_mock(vec![
            refresh_reply(),
            http_reply(status, "application/json", body.as_bytes()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.zip");
        let err = api_for(url).export_snapshot("s1", &dest).unwrap_err();
        assert_eq!(err.code(), code);
        assert_clean_failure(dir.path(), &dest, Err(err));
        let reqs = handle.join().unwrap();
        assert_eq!(reqs[1].method, "GET");
        assert_eq!(reqs[1].path, "/api/v1/snapshots/s1/export");
    }
}
