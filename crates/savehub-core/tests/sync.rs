//! 對真正的 server 執行同步流程。需設定 `SAVEHUB_TEST_URL`，且 server 開放註冊；見 README。

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use savehub_core::Error;
use savehub_core::backup_location;
use savehub_core::api::{Api, TokenStore};
use savehub_core::backup_restore::{self as restore, Change};
use savehub_core::confirmation::{ApplyStage, ConfirmationDraft, ConfirmedPlan, DraftTarget};
use savehub_core::detection::local_existing_bindings;
use savehub_core::engine::{Engine, FileSource, FirstSyncAction, Source, Status};
use savehub_core::hashing::hash_bytes;
use savehub_core::manifest::{FileEntry, Files};
use savehub_core::scanner::{Cached, HashCache, Kind, Rules, Target, scan};
use savehub_core::store::{Backup, BackupTarget, Pending, Store};
use serde_json::json;
use uuid::Uuid;

#[path = "../../../tests/save-safety/measure.rs"]
mod measurement;

#[derive(Default)]
struct Memory(Mutex<Option<String>>);

impl TokenStore for Memory {
    fn load(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }
    fn save(&self, token: Option<&str>) -> Result<(), String> {
        *self.0.lock().unwrap() = token.map(Into::into);
        Ok(())
    }
}

struct Device {
    dir: tempfile::TempDir,
    engine: Engine,
    game: String,
}

const PASSWORD: &str = "password-for-test";

fn user() -> Option<(String, String)> {
    let Ok(url) = std::env::var("SAVEHUB_TEST_URL") else {
        eprintln!("未設定 SAVEHUB_TEST_URL，略過");
        return None;
    };
    let name = Uuid::new_v4().simple().to_string();
    let body = json!({ "username": name, "password": PASSWORD });
    ureq::post(format!("{url}/api/v1/auth/register"))
        .send_json(body)
        .unwrap();
    Some((url, name))
}

impl Device {
    fn new((url, user): &(String, String), name: &str) -> Device {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("save")).unwrap();
        let engine = open(dir.path());
        engine.login(url, user, PASSWORD, name).unwrap();
        Device {
            dir,
            engine,
            game: String::new(),
        }
    }

    /// 重新啟動：只留下磁碟上的資料，並登入回同一台裝置。
    fn restart(&mut self, (url, user): &(String, String)) {
        self.engine = open(self.dir.path());
        self.engine.login(url, user, PASSWORD, "restarted").unwrap();
    }

    fn pending(&self) -> Option<Pending> {
        self.engine.store.game(&self.game).unwrap().pending
    }

    /// 目前內容的清單，以及以 `base` 上傳它的完整請求。
    fn create_request(&self, base: &str) -> (serde_json::Value, Files) {
        let target = Target {
            id: String::new(),
            key: "save".into(),
            kind: Kind::Directory,
            path: self.path(""),
            rules: Rules::new(&[], &[]).unwrap(),
        };
        let entries = scan(&target, &mut HashCache::new()).unwrap();
        let version = self.engine.api.game(&self.game).unwrap().config_version;
        let request = json!({
            "operationId": Uuid::new_v4().to_string(), "baseSnapshotId": base,
            "configVersion": version, "targets": [{ "key": "save", "entries": entries, "confirmEmpty": false }],
        });
        (request, [("save".to_string(), entries)].into())
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join("save").join(rel)
    }

    fn write(&self, rel: &str, text: &str) {
        fs::create_dir_all(self.path(rel).parent().unwrap()).unwrap();
        fs::write(self.path(rel), text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap()
    }

    fn save_dir(&self) -> String {
        self.dir.path().join("save").to_str().unwrap().into()
    }

    // 舊有跨端案例預期兩端套用完成，測試裝置在收到暫存狀態後明確檢視並確認。
    // 測試無人操作、背景或重啟的情境直接呼叫 engine.sync，不經此方法。
    fn sync(&self) -> Status {
        self.confirm_download(self.engine.sync(&self.game).unwrap())
    }

    fn confirm_download(&self, mut status: Status) -> Status {
        while let Status::Staged { keys } = status {
            let id = self.latest();
            let preview = self.engine.preview(&self.game, &Source::Snapshot { id: id.clone() }).unwrap();
            status = self.engine.choose(&self.game, &keys, true, &id, &preview.token).unwrap();
        }
        status
    }

    fn choose_after_filter_change(&self, use_remote: bool) {
        let keys = vec!["save".to_owned()];
        let latest = self.latest();
        let source = Source::Snapshot { id: latest.clone() };
        let preview = self.engine.preview(&self.game, &source).unwrap();
        for _ in 0..2 {
            assert_eq!(self.sync(), Status::Choose { keys: keys.clone() });
            assert_eq!(self.latest(), latest);
        }
        assert_eq!(
            self.engine.choose(&self.game, &keys, use_remote, &latest, &preview.token).unwrap(),
            Status::Synced
        );
    }

    /// 同步後應詢問是否清空 `keys`，回傳確認用的 token。
    fn confirm_empty(&self, keys: &[&str]) -> String {
        match self.sync() {
            Status::ConfirmEmpty { keys: asked, token } if asked == keys => token,
            other => panic!("應要求確認清空，卻是 {other:?}"),
        }
    }

    fn latest(&self) -> String {
        self.engine.api.game(&self.game).unwrap().latest.unwrap().id
    }

    fn bind(&self) {
        let target = self.engine.api.targets(&self.game).unwrap().remove(0);
        self.engine.bind(&self.game, &target, &self.save_dir()).unwrap();
    }

    fn exclude(&self, patterns: &[&str]) {
        let target = self.engine.api.targets(&self.game).unwrap().remove(0);
        let patterns: Vec<_> = patterns.iter().map(|p| p.to_string()).collect();
        self.engine
            .update_target(&self.game, &target.id, &["**/*".into()], &patterns)
            .unwrap();
    }

    /// 最新版的完整清單，包含被排除的檔案。
    fn remote_paths(&self) -> Vec<String> {
        let files = self.engine.api.snapshot(&self.latest()).unwrap().files();
        let mut paths: Vec<_> = files["save"].iter().map(|e| e.path.clone()).collect();
        paths.sort();
        paths
    }

    /// 使用者已確認的清單規則；每一項是 (key, `dir` 內的資料夾)，資料夾不存在時建立並放一個檔案。
    fn rules(&self, targets: &[(&str, &str)]) -> ConfirmedPlan {
        let targets = targets.iter().map(|(key, dir)| {
            let path = self.dir.path().join(dir);
            if !path.exists() {
                fs::create_dir(&path).unwrap();
                fs::write(path.join("f"), "1").unwrap();
            }
            DraftTarget {
                key: key.to_string(),
                kind: Kind::Directory,
                local_path: path,
                include_patterns: vec!["**/*".into()],
                exclude_patterns: vec![],
                selected: true,
            }
        });
        let draft = ConfirmationDraft {
            catalog_id: "custom".into(),
            catalog_revision: 1,
            game_name: "rules".into(),
            targets: targets.collect(),
        };
        draft
            .confirm(&local_existing_bindings(&self.engine.store).unwrap())
            .unwrap()
    }

    /// 使用者看過目前的內容後開始首次同步。
    fn start(&self) -> Status {
        let seen = self.engine.first_sync(&self.game).unwrap().token;
        self.engine.start_first_sync(&self.game, &seen).unwrap()
    }

    fn latest_keys(&self) -> Vec<String> {
        let files = self.engine.api.snapshot(&self.latest()).unwrap().files();
        files.into_keys().collect()
    }

    fn has_versions(&self) -> bool {
        self.engine.api.game(&self.game).unwrap().latest.is_some()
    }

    fn versions(&self) -> usize {
        self.engine.api.snapshots(&self.game, 1).unwrap()["snapshots"]
            .as_array()
            .unwrap()
            .len()
    }
}

fn open(dir: &Path) -> Engine {
    let store = Store::open(&dir.join("client.db")).unwrap();
    let api = Api::new(String::new(), Box::<Memory>::default());
    Engine::new(store, api, Box::new(|| {})).with_wait(|_| {})
}

/// 轉送到真正的 server，可丟掉指定請求的回應：server 已處理，client 卻沒收到。
struct Lossy {
    url: String,
    /// 路徑以此結尾的 POST 要丟掉回應，先放過前面幾個。
    lose: Arc<Mutex<Option<(usize, &'static str)>>>,
    /// 收到的 POST：路徑與內容。
    posts: Arc<Mutex<Vec<(String, String)>>>,
    /// 為真時，回應中的遊戲都改成最新版缺檔。
    missing: Arc<AtomicBool>,
    /// 收到的 HEAD 次數，也就是檢查 blob 的次數。
    heads: Arc<AtomicUsize>,
    latest_reads: Arc<AtomicUsize>,
    /// 僅記錄 blob 下載要求的位元組範圍及回應是否為 206。
    downloads: Arc<Mutex<Vec<(Option<String>, bool)>>>,
    list_hook: Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>,
    gets: Arc<AtomicUsize>,
    rollback: Arc<AtomicBool>,
    bad_generation: Arc<AtomicBool>,
    legacy_rescue: Arc<AtomicBool>,
    rollback_on_snapshot: Arc<AtomicBool>,
    rollback_on_put: Arc<AtomicBool>,
    puts: Arc<AtomicUsize>,
    advanced_list: Arc<AtomicBool>,
    missing_file: Arc<AtomicBool>,
}

/// 把缺檔旗標改為真。用空格補齊長度，不必改動 Content-Length。
fn flag_missing(reply: &mut [u8]) {
    let (from, to) = (b"\"hasMissingBlobs\":false", b"\"hasMissingBlobs\":true ");
    for start in 0..reply.len().saturating_sub(from.len() - 1) {
        let part = &mut reply[start..start + from.len()];
        if part == from {
            part.copy_from_slice(to);
        }
    }
}

impl Lossy {
    fn new(upstream: &str) -> Lossy {
        let upstream = upstream.strip_prefix("http://").unwrap().to_string();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = Lossy {
            url: format!("http://{}", listener.local_addr().unwrap()),
            lose: Arc::default(),
            posts: Arc::default(),
            missing: Arc::default(),
            heads: Arc::default(),
            latest_reads: Arc::default(),
            downloads: Arc::default(),
            list_hook: Arc::default(),
            gets: Arc::default(),
            rollback: Arc::default(),
            bad_generation: Arc::default(),
            legacy_rescue: Arc::default(),
            rollback_on_snapshot: Arc::default(),
            rollback_on_put: Arc::default(),
            puts: Arc::default(),
            advanced_list: Arc::default(),
            missing_file: Arc::default(),
        };
        let (lose, posts) = (proxy.lose.clone(), proxy.posts.clone());
        let latest_reads = proxy.latest_reads.clone();
        let downloads = proxy.downloads.clone();
        let list_hook = proxy.list_hook.clone();
        let gets = proxy.gets.clone();
        let rollback = proxy.rollback.clone();
        let bad_generation = proxy.bad_generation.clone();
        let legacy_rescue = proxy.legacy_rescue.clone();
        let rollback_on_snapshot = proxy.rollback_on_snapshot.clone();
        let rollback_on_put = proxy.rollback_on_put.clone();
        let puts = proxy.puts.clone();
        let advanced_list = proxy.advanced_list.clone();
        let missing_file = proxy.missing_file.clone();
        let (missing, heads) = (proxy.missing.clone(), proxy.heads.clone());
        thread::spawn(move || {
            for client in listener.incoming() {
                let mut client = client.unwrap();
                let mut reader = BufReader::new(client.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).unwrap() == 0 {
                    continue;
                }
                let mut head = format!("{first}Connection: close\r\n");
                let mut length = 0;
                let mut chunked = false;
                let mut range = None;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if let Some(value) = lower.strip_prefix("range:") {
                        range = Some(value.trim().to_owned());
                    }
                    chunked |= lower.trim() == "transfer-encoding: chunked";
                    if !lower.starts_with("connection:") {
                        head.push_str(&line);
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let mut server = TcpStream::connect(&upstream).unwrap();
                server.write_all(head.as_bytes()).unwrap();
                server.write_all(&body).unwrap();
                // ureq 可能用 chunked 傳空的 complete／fail。漏掉結尾會讓 Go 等待尚未抵達的 body。
                if chunked {
                    let mut end = [0; 5];
                    reader.read_exact(&mut end).unwrap();
                    assert_eq!(&end, b"0\r\n\r\n");
                    server.write_all(&end).unwrap();
                }
                let mut reply = Vec::new();
                server.read_to_end(&mut reply).unwrap();
                if missing.load(Ordering::SeqCst) {
                    flag_missing(&mut reply);
                }
                if first.contains("/games?") && advanced_list.load(Ordering::SeqCst) {
                    let key = br#""latestRevision":2"#;
                    let pos = reply.windows(key.len()).position(|w| w == key).unwrap();
                    reply[pos + key.len() - 1] = b'3';
                }
                // 模擬先讀到原遊戲，查詢或完成快照時才接到還原後的 NAS。
                if first.contains("/snapshots/") && rollback_on_snapshot.swap(false, Ordering::SeqCst) {
                    rollback.store(true, Ordering::SeqCst);
                    let body = r#"{"error":{"code":"snapshot_not_found","message":"missing"}}"#;
                    reply = format!("HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes();
                }
                if first.starts_with("PUT ") && first.contains("/blobs/") {
                    puts.fetch_add(1, Ordering::SeqCst);
                    if rollback_on_put.swap(false, Ordering::SeqCst) {
                        rollback.store(true, Ordering::SeqCst);
                    }
                }
                if legacy_rescue.load(Ordering::SeqCst) {
                    // 舊伺服器不回傳 rescueId。只換鍵名，避免改變內容長度。
                    for pos in 0..reply.len().saturating_sub(10) {
                        if &reply[pos..pos + 10] == br#""rescueId""# {
                            reply[pos + 1] = b'x';
                        }
                    }
                }
                if bad_generation.load(Ordering::SeqCst) {
                    let key = br#""serverGeneration":"#;
                    if let Some(pos) = reply.windows(key.len()).position(|w| w == key) {
                        let start = pos + key.len();
                        reply[start..start+38].fill(b' ');
                        reply[start..start+5].copy_from_slice(b"false");
                    }
                }
                if rollback.load(Ordering::SeqCst) {
                    let key = br#""serverGeneration":""#;
                    if let Some(pos) = reply.windows(key.len()).position(|w| w == key) {
                        let start = pos + key.len();
                        reply[start..start+36].copy_from_slice(b"22222222-2222-4222-8222-222222222222");
                    }
                }
                if missing_file.load(Ordering::SeqCst) && first.contains("/blobs/") {
                    reply = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
                }
                if first.starts_with("GET ") {
                    gets.fetch_add(1, Ordering::SeqCst);
                    if first.contains("/blobs/") {
                        downloads.lock().unwrap().push((range, reply.starts_with(b"HTTP/1.1 206 ")));
                    }
                    if first.contains("/games?") && let Some(hook) = list_hook.lock().unwrap().take() {
                        hook();
                    }
                }
                if first.starts_with("GET ") && first.contains("/latest ") {
                    latest_reads.fetch_add(1, Ordering::SeqCst);
                }
                if first.starts_with("HEAD ") {
                    heads.fetch_add(1, Ordering::SeqCst);
                }
                let mut words = first.split(' ');
                if words.next() == Some("POST") {
                    let path = words.next().unwrap().to_string();
                    let mut lose = lose.lock().unwrap();
                    let hit = lose.filter(|(_, end)| path.ends_with(end));
                    posts.lock().unwrap().push((path, String::from_utf8(body).unwrap()));
                    if let Some((skip, end)) = hit {
                        *lose = skip.checked_sub(1).map(|skip| (skip, end));
                        if lose.is_none() {
                            continue;
                        }
                    }
                }
                let _ = client.write_all(&reply);
            }
        });
        proxy
    }

    fn lose(&self, end: &'static str) {
        self.lose_after(0, end);
    }

    fn lose_after(&self, skip: usize, end: &'static str) {
        *self.lose.lock().unwrap() = Some((skip, end));
    }

    fn posts(&self, end: &str) -> Vec<String> {
        let posts = self.posts.lock().unwrap();
        posts
            .iter()
            .filter(|(path, _)| path.ends_with(end))
            .map(|(_, body)| body.clone())
            .collect()
    }
}

/// 使用 `dir` 內的本機資料，但連不到 server。
fn offline(dir: &Path) -> Engine {
    let store = Store::open(&dir.join("client.db")).unwrap();
    let tokens = Memory(Mutex::new(Some("x".into())));
    let api = Api::new("http://127.0.0.1:9".into(), Box::new(tokens));
    Engine::new(store, api, Box::new(|| {})).with_wait(|_| {})
}

/// 模擬把 `save` 換成 `new` 之後、記錄完成之前當機。替換前的備份 ID 為 crash。
fn crash_after_swap(store: &Store, game: &str, save: &Path, new: &[(&str, &str)]) {
    let target = Target {
        id: String::new(),
        key: "save".into(),
        kind: Kind::Directory,
        path: save.into(),
        rules: Rules::new(&[], &[]).unwrap(),
    };
    let local = scan(&target, &mut HashCache::new()).unwrap();
    let remote = new.iter().map(|(path, text)| FileEntry {
        path: path.to_string(),
        hash: hash_bytes(text.as_bytes()),
        size: text.len() as u64,
        modified_at: Timestamp::now(),
    });
    let remote = remote.collect();
    let backup = Backup {
        id: "crash".into(),
        created_at: Timestamp::now(),
        reason: "download".into(),
        pinned: false,
        targets: vec![BackupTarget {
            key: "save".into(),
            kind: Kind::Directory,
            dir: restore::backup_dir(&target, "crash"),
            entries: local.clone(),
        }],
    };
    let change = [Change { target, local, remote }];
    let staged = restore::stage(&change, &mut |_, entry, to| {
        let (_, text) = new.iter().find(|(path, _)| *path == entry.path).unwrap();
        fs::write(to, text).map_err(|e| Error::Invalid(e.to_string()))
    })
    .unwrap();
    restore::backup(&change, "crash").unwrap();
    store
        .begin_apply(game, Some(&backup), &restore::journal(&staged, "crash"))
        .unwrap();
    restore::swap(&staged).unwrap();
}

#[test]
fn upload_restarts_quiet_period_if_a_second_file_changes() {
    let Some((mut one, two)) = pair() else { return };
    one.write("a", "intermediate");
    let second = one.path("b");
    let elapsed = Arc::new(Mutex::new(Vec::new()));
    let clock = elapsed.clone();
    one.engine = one.engine.with_wait(move |delay| {
        let mut calls = clock.lock().unwrap();
        calls.push(delay.as_secs());
        if calls.len() == 2 {
            fs::write(&second, "final").unwrap();
        }
    });
    assert_eq!(one.sync(), Status::Synced);
    assert!(elapsed.lock().unwrap().starts_with(&[10, 2, 10, 2]));
    assert_eq!(one.versions(), 2);
    assert_eq!(two.sync(), Status::Synced);
    assert_eq!(two.read("b"), "final");
}

#[test]
fn confirmed_download_stops_if_game_writes_during_wait() {
    let Some((one, mut two)) = pair() else { return };
    one.write("a", "updated");
    assert_eq!(one.sync(), Status::Synced);
    let id = one.latest();
    let seen = two.engine.preview(&two.game, &Source::Snapshot { id: id.clone() }).unwrap();
    let file = two.path("a");
    let writes = AtomicBool::new(false);
    two.engine = two.engine.with_wait(move |_| {
        if !writes.swap(true, Ordering::Relaxed) {
            fs::write(&file, "progress").unwrap();
        }
    });
    assert!(matches!(two.engine.choose(&two.game, &["save".into()], true, &id, &seen.token), Err(Error::LocalChanged)));
    assert_eq!(two.read("a"), "progress");
}

#[test]
fn downloads_wait_for_confirmation_and_recheck_after_preview() {
    let Some((one, two)) = pair() else { return };
    let before = two.latest();
    one.write("a", "new-version");
    assert_eq!(one.sync(), Status::Synced);
    let id = one.latest();
    for _ in 0..2 {
        let status = two.engine.sync(&two.game).unwrap();
        assert_eq!(serde_json::to_value(status).unwrap(), json!({"state":"staged", "keys":["save"]}));
        assert_eq!(two.read("a"), "1");
        assert_eq!(two.engine.store.game(&two.game).unwrap().base_id.as_ref(), Some(&before));
        assert_eq!(fs::read(two.path(".savehub/staging/target-save").join(hash_bytes(b"new-version"))).unwrap(), b"new-version");
    }
    let preview = two.engine.preview(&two.game, &Source::Snapshot { id: id.clone() }).unwrap();
    two.write("a", "played");
    assert!(matches!(two.engine.choose(&two.game, &["save".into()], true, &id, &preview.token), Err(Error::LocalChanged)));
    assert_eq!(two.read("a"), "played");
    assert!(matches!(two.engine.sync(&two.game).unwrap(), Status::Conflict { .. }));
}

/// 兩台已同步的裝置，檔案 `a` 的內容為 1。
fn pair() -> Option<(Device, Device)> {
    let user = user()?;
    Some(pair_of(&user, &user))
}

/// 同 `pair`，但第一台經由 `Lossy` 連線。
fn lossy_pair() -> Option<(Device, Device, Lossy, (String, String))> {
    let user = user()?;
    let proxy = Lossy::new(&user.0);
    let through = (proxy.url.clone(), user.1.clone());
    let (one, two) = pair_of(&through, &user);
    Some((one, two, proxy, through))
}

fn pair_of(first: &(String, String), second: &(String, String)) -> (Device, Device) {
    let mut one = Device::new(first, "one");
    one.game = one.engine.api.create_game("game").unwrap().id;
    one.write("a", "1");
    one.engine
        .add_target(&one.game, "save", Kind::Directory, &one.save_dir())
        .unwrap();
    assert_eq!(one.sync(), Status::Synced);
    let mut two = Device::new(second, "two");
    two.game = one.game.clone();
    two.bind();
    assert_eq!(two.sync(), Status::Synced);
    assert_eq!(two.read("a"), "1");
    (one, two)
}

#[test]
fn changes_and_deletions_reach_the_other_device() {
    let Some((one, two)) = pair() else { return };
    one.write("a", "2");
    one.write("sub/空 白.dat", "");
    assert_eq!(one.sync(), Status::Synced);
    assert_eq!(two.sync(), Status::Synced);
    assert_eq!((two.read("a").as_str(), two.read("sub/空 白.dat").as_str()), ("2", ""));
    assert_eq!(
        fs::metadata(one.path("a"))
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap()
            .as_secs(),
        fs::metadata(two.path("a"))
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap()
            .as_secs()
    );
    fs::remove_dir_all(two.path("sub")).unwrap();
    two.sync();
    one.sync();
    assert!(!one.path("sub").exists());
    let before = one.versions();
    assert_eq!((one.sync(), two.sync()), (Status::Synced, Status::Synced));
    assert_eq!(one.versions(), before, "沒有變更時不應產生新版本");
}

#[test]
fn progress_distinguishes_upload_staging_and_confirmed_swap() {
    let Some(user) = user() else { return };
    let (one, two) = pair_of(&user, &user);
    let events = Arc::new(Mutex::new(Vec::new()));
    let engine = Arc::new_cyclic(|weak: &std::sync::Weak<Engine>| {
        let weak = weak.clone();
        let id = one.game.clone();
        let events = events.clone();
        let changed = move || {
            if let Some(status @ Status::Syncing { .. }) = weak.upgrade().unwrap().status(&id) {
                events.lock().unwrap().push(serde_json::to_value(status).unwrap());
            }
        };
        Engine::new(Store::open(&one.dir.path().join("client.db")).unwrap(),
            Api::new(String::new(), Box::<Memory>::default()), Box::new(changed)).with_wait(|_| {})
    });
    engine.login(&user.0, &user.1, PASSWORD, "one").unwrap();
    let seen = |phase, total| events.lock().unwrap().iter().any(|event| {
        event["phase"] == json!(phase) && event["total"] == json!(total)
    });
    let completed = |phase| events.lock().unwrap().iter().any(|event| {
        event["phase"] == json!(phase) && event["done"] == 1 && event["total"] == 1
    });
    let id = &one.game;
    one.write("a", "local");
    assert_eq!(engine.sync(id).unwrap(), Status::Synced);
    assert!(completed("upload"), "最後一項上傳成功後仍停在 0/1");
    assert_eq!(two.sync(), Status::Synced);
    two.write("a", "remote");
    two.write("b", "remote");
    assert_eq!(two.sync(), Status::Synced);
    events.lock().unwrap().clear();
    assert!(matches!(engine.sync_background(id).unwrap(), Status::Staged { .. }));
    assert!(completed("download"), "相同內容只下載一次，完成時應顯示 1/1");
    assert!(!seen("applying", 0));
    assert_eq!(one.read("a"), "local");
    events.lock().unwrap().clear();
    let latest = two.latest();
    let preview = engine.preview(id, &Source::Snapshot { id: latest.clone() }).unwrap();
    engine.choose(id, &["save".into()], true, &latest, &preview.token).unwrap();
    assert!(!seen("download", 1), "核對暫存內容不算網路下載");
    assert!(seen("applying", 0));
    assert_eq!(one.read("a"), "remote");
}

#[test]
fn large_file_is_chunked_and_resumed() {
    let Some(user) = user() else { return };
    let proxy = Lossy::new(&user.0);
    let (one, two) = pair_of(&user, &(proxy.url.clone(), user.1.clone()));
    proxy.downloads.lock().unwrap().clear();
    // 測試 server 的 MAX_UPLOAD_BYTES 應設為 1 MiB
    let data: Vec<u8> = (0..3_500_000u32).map(|i| (i ^ (i >> 7)) as u8).collect();
    fs::write(one.path("big"), &data).unwrap();
    assert_eq!(one.sync(), Status::Synced);
    // 上次下載中斷留下的部分內容
    let hash = savehub_core::hashing::hash_bytes(&data);
    let staging = two.path(".savehub/staging/target-save");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join(hash), &data[..1_234_567]).unwrap();
    let status = measurement::measure("resume", || two.sync());
    assert_eq!(status, Status::Synced);
    assert_eq!(*proxy.downloads.lock().unwrap(), [(Some("bytes=1234567-".into()), true)]);
    assert!(fs::read(two.path("big")).unwrap() == data);
    assert!(!staging.exists());
}

#[test]
fn conflict_keeps_both_and_either_side_can_win() {
    for keep_local in [true, false] {
        let Some((one, two)) = pair() else { return };
        one.write("a", "from one");
        two.write("a", "from two");
        assert_eq!(one.sync(), Status::Synced);
        let Status::Conflict { conflict_id } = two.sync() else {
            panic!("應為衝突")
        };
        assert_eq!(two.read("a"), "from two");
        let view = two.engine.conflict(&conflict_id).unwrap();
        assert_eq!(
            (view.local.device_name.as_str(), view.latest.device_name.as_str()),
            ("two", "one")
        );
        assert_eq!(view.targets["save"].changed.len(), 1);
        assert_eq!(
            two.sync(),
            Status::Conflict {
                conflict_id: conflict_id.clone()
            }
        );
        assert!(
            two.engine
                .resolve(&two.game, &conflict_id, keep_local, &Uuid::new_v4().to_string())
                .is_err()
        );
        let status = two
            .engine
            .resolve(&two.game, &conflict_id, keep_local, &view.latest.id)
            .unwrap();
        assert_eq!(two.confirm_download(status), Status::Synced);
        assert_eq!(one.sync(), Status::Synced);
        let winner = if keep_local { "from two" } else { "from one" };
        assert_eq!((one.read("a").as_str(), two.read("a").as_str()), (winner, winner));
        if !keep_local {
            let backups = two.engine.store.backups(&two.game).unwrap();
            assert_eq!(
                fs::read_to_string(backups[0].targets[0].dir.join("a")).unwrap(),
                "from two"
            );
        }
    }
}

#[test]
fn conflict_resolved_elsewhere_keeps_later_local_changes() {
    let Some((one, two)) = pair() else { return };
    one.write("a", "from one");
    one.sync();
    two.write("a", "from two");
    let Status::Conflict { conflict_id } = two.sync() else {
        panic!("應為衝突")
    };
    two.write("a", "played on");
    let latest = one.latest();
    one.engine.resolve(&one.game, &conflict_id, false, &latest).unwrap();
    // 選遠端之後本機又有新進度：不可覆蓋，也不可直接上傳
    assert!(matches!(two.sync(), Status::Conflict { conflict_id: new } if new != conflict_id));
    assert_eq!(two.read("a"), "played on");
}

#[test]
fn first_link_with_different_content_asks() {
    for use_remote in [true, false] {
        let Some(user) = user() else { return };
        let mut one = Device::new(&user, "one");
        one.game = one.engine.api.create_game("game").unwrap().id;
        one.write("a", "remote");
        one.engine
            .add_target(&one.game, "save", Kind::Directory, &one.save_dir())
            .unwrap();
        one.sync();
        let mut two = Device::new(&user, "two");
        two.game = one.game.clone();
        two.write("a", "mine");
        two.bind();
        let keys = vec!["save".to_string()];
        assert_eq!(two.sync(), Status::Choose { keys: keys.clone() });
        assert_eq!((one.versions(), two.read("a").as_str()), (1, "mine"));
        let latest = two.latest();
        let preview = two
            .engine
            .preview(&two.game, &Source::Snapshot { id: latest.clone() })
            .unwrap();
        two.write("a", "mine!");
        let stale = two.engine.choose(&two.game, &keys, use_remote, &latest, &preview.token);
        assert!(matches!(stale, Err(Error::LocalChanged)));
        let preview = two
            .engine
            .preview(&two.game, &Source::Snapshot { id: latest.clone() })
            .unwrap();
        let status = two
            .engine
            .choose(&two.game, &keys, use_remote, &latest, &preview.token)
            .unwrap();
        assert_eq!(status, Status::Synced);
        one.sync();
        let winner = if use_remote { "remote" } else { "mine!" };
        assert_eq!((one.read("a").as_str(), two.read("a").as_str()), (winner, winner));
    }
}

#[test]
fn history_restore_stays_local_until_changed() {
    let Some((one, two)) = pair() else { return };
    let first = one.latest();
    one.write("a", "2");
    one.sync();
    let source = Source::Snapshot { id: first.clone() };
    let token = one.engine.preview(&one.game, &source).unwrap().token;
    assert_eq!(one.engine.restore(&one.game, &source, &token).unwrap(), Status::Held);
    assert_eq!((one.read("a").as_str(), one.sync()), ("1", Status::Held));
    assert_eq!(one.versions(), 2);

    // 從還原前的備份改回來，內容等於 base，不再是還原狀態
    let backup = one.engine.store.backups(&one.game).unwrap().remove(0);
    let source_backup = Source::Backup { id: backup.id };
    let token = one.engine.preview(&one.game, &source_backup).unwrap().token;
    assert_eq!(
        one.engine.restore(&one.game, &source_backup, &token).unwrap(),
        Status::Synced
    );
    assert_eq!(one.read("a"), "2");

    // 還原後繼續玩，以原本的 base 上傳
    let token = one.engine.preview(&one.game, &source).unwrap().token;
    one.engine.restore(&one.game, &source, &token).unwrap();
    one.write("a", "3");
    assert_eq!((one.sync(), one.versions()), (Status::Synced, 3));

    // 發布歷史版本，兩台都跟進
    let latest = one.latest();
    assert_eq!(one.confirm_download(one.engine.publish(&one.game, &first, &latest).unwrap()), Status::Synced);
    two.sync();
    assert_eq!((one.read("a").as_str(), two.read("a").as_str()), ("1", "1"));
}

fn pick(snapshot: &str, key: &str, path: &str) -> FileSource {
    FileSource {
        snapshot_id: snapshot.into(),
        target_key: key.into(),
        path: path.into(),
    }
}

#[test]
fn one_file_is_restored_without_touching_or_publishing_others() {
    let Some((one, two)) = pair() else { return };
    let cfg = one.dir.path().join("a.cfg");
    fs::write(&cfg, "1").unwrap();
    one.write("sub/b", "1");
    one.engine
        .add_target(&one.game, "config", Kind::File, cfg.to_str().unwrap())
        .unwrap();
    assert_eq!((one.sync(), two.sync()), (Status::Synced, Status::Synced));
    let old = one.latest();
    for path in ["a", "sub/b"] {
        one.write(path, "2");
    }
    fs::write(&cfg, "2").unwrap();
    assert_eq!((one.sync(), two.sync()), (Status::Synced, Status::Synced));
    let versions = one.versions();
    let base = || {
        let rows = one.engine.store.paths(&one.game).unwrap();
        let bases: Vec<_> = rows.into_iter().map(|r| r.base).collect();
        (one.engine.store.game(&one.game).unwrap().base_id, bases)
    };
    let before = base();
    one.write("c", "not uploaded");

    let source = pick(&old, "save", "sub/b");
    let preview = one.engine.preview_file(&one.game, &source).unwrap();
    assert_eq!(preview.targets.len(), 1);
    let diff = &preview.targets["save"];
    assert_eq!((diff.added.len(), diff.changed.len(), diff.removed.len()), (0, 1, 0));
    assert_eq!(diff.changed[0].path, "sub/b");

    // token 只適用於預覽過的檔案與當時的本機內容
    let restore = |source: &FileSource, token: &str| one.engine.restore_file(&one.game, source, token);
    let other = pick(&old, "save", "a");
    assert!(matches!(restore(&other, &preview.token), Err(Error::LocalChanged)));
    let whole = one.engine.preview(&one.game, &Source::Snapshot { id: old.clone() }).unwrap();
    assert!(matches!(restore(&source, &whole.token), Err(Error::LocalChanged)));
    one.write("c", "changed again");
    assert!(matches!(restore(&source, &preview.token), Err(Error::LocalChanged)));
    assert_eq!(one.read("sub/b"), "2");

    let token = one.engine.preview_file(&one.game, &source).unwrap().token;
    assert_eq!(restore(&source, &token).unwrap(), Status::Held);
    let contents = || [one.read("a"), one.read("sub/b"), one.read("c"), fs::read_to_string(&cfg).unwrap()];
    assert_eq!(contents(), ["2", "1", "changed again", "2"]);
    let backup = one.engine.store.backups(&one.game).unwrap().remove(0);
    assert_eq!((backup.reason.as_str(), backup.targets.len()), ("restore", 1));
    assert_eq!(fs::read_to_string(backup.targets[0].dir.join("sub/b")).unwrap(), "2");
    assert_eq!(fs::read_to_string(backup.targets[0].dir.join("c")).unwrap(), "changed again");

    // 檔案目標
    let source = pick(&old, "config", ".");
    let token = one.engine.preview_file(&one.game, &source).unwrap().token;
    assert_eq!(restore(&source, &token).unwrap(), Status::Held);
    assert_eq!(contents(), ["2", "1", "changed again", "1"]);

    // 不自動上傳、不推進 base，也不被遠端新版覆蓋；使用者確認後才以原本的 base 上傳
    two.write("a", "3");
    assert_eq!((two.sync(), one.sync()), (Status::Synced, Status::Held));
    assert_eq!((one.versions(), base()), (versions + 1, before));
    assert_eq!(contents(), ["2", "1", "changed again", "1"]);
    let status = one.engine.upload_held(&one.game).unwrap();
    assert!(matches!(status, Status::Conflict { .. }));
    assert_eq!((two.sync(), two.read("a").as_str()), (Status::Synced, "3"));
}

#[test]
fn one_file_restore_refuses_unsafe_choices_and_ignores_unchanged_files() {
    let Some((one, _two)) = pair() else { return };
    for path in ["log.txt", "dir", "deep/x"] {
        one.write(path, "1");
    }
    assert_eq!(one.sync(), Status::Synced);
    let old = one.latest();
    fs::remove_file(one.path("dir")).unwrap();
    one.write("dir/a", "kept");
    assert_eq!(one.sync(), Status::Synced);
    one.exclude(&["*.txt"]);
    one.write("log.txt", "2");
    for (key, path) in [
        ("save", "log.txt"),
        ("save", "dir"),
        ("save", "A"),
        ("save", "../a"),
        ("save", "."),
        ("none", "a"),
    ] {
        assert!(one.engine.preview_file(&one.game, &pick(&old, key, path)).is_err(), "{path}");
        assert!(one.engine.restore_file(&one.game, &pick(&old, key, path), "").is_err(), "{path}");
    }
    // 另一款遊戲的版本，即使 targetKey 與檔名都相同
    let elsewhere = one.dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("a"), "other").unwrap();
    let other = one.engine.api.create_game("other").unwrap().id;
    one.engine
        .add_target(&other, "save", Kind::Directory, elsewhere.to_str().unwrap())
        .unwrap();
    assert_eq!(one.engine.sync(&other).unwrap(), Status::Synced);
    let foreign = one.engine.api.game(&other).unwrap().latest.unwrap().id;
    assert!(one.engine.preview_file(&one.game, &pick(&foreign, "save", "a")).is_err());
    assert_eq!((one.read("log.txt").as_str(), one.read("dir/a").as_str()), ("2", "kept"));

    // 沒有變動時不會讓其他變更停下來等待確認
    let (source, versions) = (pick(&old, "save", "deep/x"), one.versions());
    one.write("new", "1");
    let preview = one.engine.preview_file(&one.game, &source).unwrap();
    assert!(preview.targets["save"].changed.is_empty() && preview.targets["save"].added.is_empty());
    let status = one.engine.restore_file(&one.game, &source, &preview.token).unwrap();
    assert_eq!((status, one.versions()), (Status::Synced, versions + 1));

    // 已刪除的檔案可以單獨救回
    fs::remove_dir_all(one.path("deep")).unwrap();
    assert_eq!(one.sync(), Status::Synced);
    let token = one.engine.preview_file(&one.game, &source).unwrap().token;
    let status = one.engine.restore_file(&one.game, &source, &token).unwrap();
    assert_eq!((status, one.read("deep/x").as_str()), (Status::Held, "1"));
}

#[cfg(target_os = "linux")]
#[test]
fn one_file_restore_keeps_local_letter_case() {
    let Some((one, _two)) = pair() else { return };
    one.write("Save/x", "1");
    one.write("Save/y", "1");
    assert_eq!(one.sync(), Status::Synced);
    let old = one.latest();
    fs::rename(one.path("Save"), one.path("save")).unwrap();
    fs::remove_file(one.path("save/x")).unwrap();
    fs::remove_file(one.path("a")).unwrap();
    one.write("A", "2");
    assert_eq!(one.sync(), Status::Synced);
    for path in ["Save/x", "a"] {
        let source = pick(&old, "save", path);
        let token = one.engine.preview_file(&one.game, &source).unwrap().token;
        assert_eq!(one.engine.restore_file(&one.game, &source, &token).unwrap(), Status::Held);
    }
    assert!(!one.path("Save").exists() && !one.path("a").exists());
    assert_eq!((one.read("save/x").as_str(), one.read("A").as_str()), ("1", "1"));
}

#[test]
fn one_file_restore_does_not_resume_interrupted_sync() {
    let Some((one, two)) = pair() else { return };
    crash_after_swap(&two.engine.store, &two.game, &two.path(""), &[("a", "2")]);
    two.write("a", "played");
    let paused = Status::Interrupted {
        backup_id: Some("crash".into()),
    };
    assert_eq!(two.engine.recover_confirmed(&two.game).unwrap(), paused);
    let source = pick(&one.latest(), "save", "a");
    assert!(two.engine.preview_file(&two.game, &source).is_err());
    assert!(two.engine.restore_file(&two.game, &source, "").is_err());
    assert_eq!((two.sync(), two.read("a").as_str()), (paused, "played"));
}

#[test]
fn emptying_needs_confirmation_and_missing_folder_is_an_error() {
    let Some((one, two)) = pair() else { return };
    fs::rename(one.path(""), one.dir.path().join("moved")).unwrap();
    assert!(matches!(one.sync(), Status::Error { .. }));
    fs::create_dir(one.path("")).unwrap();
    let token = one.confirm_empty(&["save"]);
    assert_eq!((two.sync(), two.read("a").as_str()), (Status::Synced, "1"));
    assert_eq!(one.engine.sync_confirm_empty(&one.game, &token).unwrap(), Status::Synced);
    two.sync();
    assert!(!two.path("a").exists());
}

#[test]
fn empty_confirmation_does_not_cover_later_changes() {
    let Some((one, two)) = pair() else { return };
    let file = |d: &Device| d.dir.path().join("a.cfg");
    fs::write(file(&one), "cfg").unwrap();
    one.engine
        .add_target(&one.game, "config", Kind::File, file(&one).to_str().unwrap())
        .unwrap();
    assert_eq!(one.sync(), Status::Synced);
    fs::remove_file(one.path("a")).unwrap();
    let seen = one.confirm_empty(&["save"]);
    let confirm = |token: &str| one.engine.sync_confirm_empty(&one.game, token).unwrap();
    let versions = one.versions();

    // 確認視窗開著時，另一個目標也變空
    fs::remove_file(file(&one)).unwrap();
    assert!(matches!(confirm(&seen), Status::ConfirmEmpty { keys, .. } if keys == ["config", "save"]));
    let seen = one.confirm_empty(&["config", "save"]);
    // 遠端版本改變
    two.write("b", "new");
    assert_eq!(two.sync(), Status::Synced);
    assert!(matches!(confirm(&seen), Status::ConfirmEmpty { .. }));
    assert_eq!(one.versions(), versions + 1, "過期的確認不可清空任何目標");
    assert_eq!(two.read("a"), "1");

    // 重新確認後，遠端的新進度仍不可被覆蓋
    let seen = one.confirm_empty(&["config", "save"]);
    assert!(matches!(confirm(&seen), Status::Conflict { .. }));
    assert_eq!((two.sync(), two.read("b").as_str()), (Status::Synced, "new"));
}

#[test]
fn local_change_conflicts_with_files_added_to_an_empty_target() {
    let Some((one, two)) = pair() else { return };
    for d in [&one, &two] {
        fs::create_dir(d.dir.path().join("extra")).unwrap();
    }
    let extra = |d: &Device| d.dir.path().join("extra").to_str().unwrap().to_string();
    one.engine
        .add_target(&one.game, "extra", Kind::Directory, &extra(&one))
        .unwrap();
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    let targets = two.engine.api.targets(&two.game).unwrap();
    let target = targets.iter().find(|t| t.key == "extra").unwrap();
    two.engine.bind(&two.game, target, &extra(&two)).unwrap();
    assert_eq!(two.sync(), Status::Synced);
    two.write("a", "3");
    assert_eq!((two.sync(), one.sync()), (Status::Synced, Status::Synced));

    // 兩邊的 extra 都已同步為空。one 新增檔案，two 改了另一個目標
    fs::write(one.dir.path().join("extra/new"), "remote").unwrap();
    assert_eq!(one.sync(), Status::Synced);
    two.write("a", "4");
    let Status::Conflict { conflict_id } = two.sync() else {
        panic!("應為衝突")
    };
    let latest = two.latest();
    let status = two.engine.resolve(&two.game, &conflict_id, false, &latest).unwrap();
    assert_eq!(two.confirm_download(status), Status::Synced);
    assert_eq!(two.read("a"), "3");
    assert_eq!(fs::read_to_string(two.dir.path().join("extra/new")).unwrap(), "remote");
}

#[test]
fn purged_base_cannot_be_advanced_while_waiting_for_confirmation() {
    let Some((one, _two)) = pair() else { return };
    let gone = Uuid::new_v4().to_string();
    one.engine.store.set_base_id(&one.game, &gone).unwrap();
    one.write("a", "new");
    let latest = one.latest();
    for _ in 0..2 {
        assert!(matches!(one.sync(), Status::Choose { .. }));
        assert_eq!(one.engine.store.game(&one.game).unwrap().base_id.as_deref(), Some(gone.as_str()));
        assert_eq!(one.latest(), latest);
    }
}

#[test]
fn new_exclude_rule_never_deletes_files() {
    let Some((one, two)) = pair() else { return };
    one.write("log.txt", "one");
    one.sync();
    two.sync();
    let target = one.engine.api.targets(&one.game).unwrap().remove(0);
    one.engine
        .update_target(&one.game, &target.id, &["**/*".into()], &["*.txt".into()])
        .unwrap();
    two.write("log.txt", "two");
    one.write("a", "2");
    one.choose_after_filter_change(false);
    two.choose_after_filter_change(true);
    assert_eq!(
        (
            two.read("a").as_str(),
            two.read("log.txt").as_str(),
            one.read("log.txt").as_str()
        ),
        ("2", "two", "one")
    );
    assert_eq!(two.remote_paths(), ["a", "log.txt"], "遠端被排除的檔案也要保留");
}

#[test]
fn rebinding_keeps_remote_files_that_are_all_excluded() {
    for local_first in [true, false] {
        let Some((one, two)) = pair() else { return };
        one.write("log.txt", "one");
        assert_eq!((one.sync(), two.sync()), (Status::Synced, Status::Synced));
        one.exclude(&["*.txt"]);
        fs::remove_file(one.path("a")).unwrap();
        let token = one.confirm_empty(&["save"]);
        assert_eq!(one.engine.sync_confirm_empty(&one.game, &token).unwrap(), Status::Synced);
        assert_eq!(one.remote_paths(), ["log.txt"]);

        let moved = two.dir.path().join("moved");
        fs::create_dir(&moved).unwrap();
        if local_first {
            fs::write(moved.join("b"), "two").unwrap();
        }
        let target = two.engine.api.targets(&two.game).unwrap().remove(0);
        two.engine
            .bind(&two.game, &target, moved.to_str().unwrap())
            .unwrap();
        if local_first {
            // 兩邊都有檔案，不可自行連結
            let (keys, versions) = (vec!["save".to_string()], two.versions());
            assert_eq!(two.sync(), Status::Choose { keys: keys.clone() });
            assert_eq!(two.versions(), versions);
            let latest = two.latest();
            let source = Source::Snapshot { id: latest.clone() };
            let token = two.engine.preview(&two.game, &source).unwrap().token;
            let status = two.engine.choose(&two.game, &keys, false, &latest, &token).unwrap();
            assert_eq!(status, Status::Synced);
        } else {
            assert_eq!(two.sync(), Status::Synced);
            fs::write(moved.join("b"), "two").unwrap();
            assert_eq!(two.sync(), Status::Synced);
        }
        assert_eq!(two.remote_paths(), ["b", "log.txt"]);
        // 之後的一般上傳與放寬規則也不會移除它
        fs::write(moved.join("b"), "more").unwrap();
        assert_eq!(two.sync(), Status::Synced);
        assert_eq!(two.remote_paths(), ["b", "log.txt"]);
        assert_eq!(one.sync(), Status::Synced);
        two.exclude(&[]);
        assert_eq!((two.sync(), one.sync()), (Status::Synced, Status::Synced));
        assert_eq!(fs::read_to_string(moved.join("log.txt")).unwrap(), "one");
        assert_eq!((one.read("log.txt").as_str(), one.read("b").as_str()), ("one", "more"));
    }
}

#[test]
fn excluded_files_in_a_conflict_are_not_taken_as_local_deletions() {
    let Some((one, two)) = pair() else { return };
    one.write("log.txt", "one");
    assert_eq!((one.sync(), two.sync()), (Status::Synced, Status::Synced));
    one.exclude(&["*.txt"]);
    assert_eq!((one.sync(), two.sync()), (Status::Synced, Status::Synced));
    fs::remove_file(two.path("log.txt")).unwrap();
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    two.write("a", "3");
    let Status::Conflict { conflict_id } = two.sync() else {
        panic!("應為衝突")
    };
    one.exclude(&[]);
    let latest = two.latest();
    let status = two.engine.resolve(&two.game, &conflict_id, true, &latest).unwrap();
    assert_eq!(two.confirm_download(status), Status::Synced);
    assert_eq!((two.read("a").as_str(), two.read("log.txt").as_str()), ("3", "one"));
    assert_eq!(two.remote_paths(), ["a", "log.txt"]);
}

#[test]
fn file_skipped_by_an_old_rule_is_downloaded_not_deleted() {
    let Some(user) = user() else { return };
    let mut one = Device::new(&user, "one");
    one.game = one.engine.api.create_game("game").unwrap().id;
    one.write("a", "1");
    one.write("log.txt", "one");
    one.engine
        .add_target(&one.game, "save", Kind::Directory, &one.save_dir())
        .unwrap();
    assert_eq!(one.sync(), Status::Synced);
    one.exclude(&["*.txt"]);
    let mut two = Device::new(&user, "two");
    two.game = one.game.clone();
    two.bind();
    assert_eq!(two.sync(), Status::Synced);
    assert!(!two.path("log.txt").exists());
    one.exclude(&[]);
    assert_eq!((two.sync(), one.sync()), (Status::Synced, Status::Synced));
    assert_eq!((one.read("log.txt").as_str(), two.read("log.txt").as_str()), ("one", "one"));
}

#[test]
fn file_dropped_while_excluded_is_not_deleted_without_asking() {
    let Some((one, two)) = pair() else { return };
    one.write("log.txt", "one");
    assert_eq!((one.sync(), two.sync()), (Status::Synced, Status::Synced));
    // two 離線期間：不保留被排除檔案的 client 上傳了不含 log.txt 的版本，再放寬
    one.exclude(&["*.txt"]);
    one.write("a", "2");
    let target = Target {
        id: String::new(),
        key: "save".into(),
        kind: Kind::Directory,
        path: one.path(""),
        rules: Rules::new(&[], &["*.txt".into()]).unwrap(),
    };
    let entries = scan(&target, &mut HashCache::new()).unwrap();
    let game = one.engine.api.game(&one.game).unwrap();
    let body = json!({
        "operationId": Uuid::new_v4().to_string(), "baseSnapshotId": game.latest.unwrap().id,
        "configVersion": game.config_version, "targets": [{ "key": "save", "entries": entries }],
    });
    let created = one.engine.api.create_snapshot(&one.game, body).unwrap();
    one.engine
        .api
        .upload(&entries[0].hash, &one.path("a"), 1, created.max_upload_bytes)
        .unwrap();
    one.engine.api.complete(&created.snapshot_id).unwrap();
    assert_eq!(one.sync(), Status::Synced);
    one.exclude(&[]);
    let keys = vec!["save".to_string()];
    assert_eq!(two.sync(), Status::Choose { keys: keys.clone() });
    assert_eq!((two.read("a").as_str(), two.read("log.txt").as_str()), ("1", "one"));
    let latest = two.latest();
    let source = Source::Snapshot { id: latest.clone() };
    let preview = two.engine.preview(&two.game, &source).unwrap();
    assert_eq!(preview.targets["save"].removed[0].path, "log.txt");
    let status = two
        .engine
        .choose(&two.game, &keys, true, &latest, &preview.token)
        .unwrap();
    assert_eq!(status, Status::Synced);
    assert!(!two.path("log.txt").exists());

    // one 的檔案還在，重新納入同步；之後沒有設定變更，刪除照常同步
    assert_eq!((one.sync(), two.sync()), (Status::Synced, Status::Synced));
    assert_eq!(two.read("log.txt"), "one");
    fs::remove_file(one.path("log.txt")).unwrap();
    assert_eq!((one.sync(), two.sync()), (Status::Synced, Status::Synced));
    assert!(!two.path("log.txt").exists());
}

#[test]
fn restoring_after_a_rule_is_relaxed_needs_a_new_preview() {
    let Some((one, _two)) = pair() else { return };
    let source = Source::Snapshot { id: one.latest() };
    one.exclude(&["*.txt"]);
    one.write("log.txt", "one");
    one.write("a", "2");
    one.choose_after_filter_change(false);
    let newest = Source::Snapshot { id: one.latest() };
    let token = one.engine.preview(&one.game, &source).unwrap().token;
    assert_eq!(one.engine.restore(&one.game, &source, &token).unwrap(), Status::Held);
    let token = one.engine.preview(&one.game, &newest).unwrap().token;

    // 放寬規則不是新進度，還原的舊版本不可因此自動上傳
    one.exclude(&[]);
    assert_eq!((one.sync(), one.versions()), (Status::Held, 2));
    assert!(matches!(
        one.engine.restore(&one.game, &newest, &token),
        Err(Error::LocalChanged)
    ));
    assert_eq!(one.read("log.txt"), "one");
    let preview = one.engine.preview(&one.game, &newest).unwrap();
    assert_eq!(preview.targets["save"].removed[0].path, "log.txt");
    assert_eq!(
        one.engine.restore(&one.game, &newest, &preview.token).unwrap(),
        Status::Synced
    );
    assert!(!one.path("log.txt").exists());
    let backup = one.engine.store.backups(&one.game).unwrap().remove(0);
    assert_eq!(fs::read_to_string(backup.targets[0].dir.join("log.txt")).unwrap(), "one");
}

#[test]
fn old_database_gains_new_columns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("client.db");
    drop(Store::open(&path).unwrap());
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "INSERT INTO games (id) VALUES ('g'); ALTER TABLE games DROP COLUMN config_version;
            ALTER TABLE games DROP COLUMN publishing; ALTER TABLE games DROP COLUMN awaiting_start",
        )
        .unwrap();
    let store = Store::open(&path).unwrap();
    assert!(!store.game("g").unwrap().awaiting_start, "既有遊戲不可因升級而停止同步");
    assert_eq!(store.game("g").unwrap().config_version, None);
    store.set_config_version("g", 2).unwrap();
    assert_eq!(store.game("g").unwrap().config_version, Some(2));
    store.set_publishing("g", Some(("old", "latest"))).unwrap();
    assert!(store.game("g").unwrap().publishing.is_some());
}

#[test]
fn file_target_uses_a_different_name_on_each_device() {
    let Some((one, two)) = pair() else { return };
    let file = |d: &Device, name: &str| d.dir.path().join(name).to_str().unwrap().to_string();
    fs::write(file(&one, "one.cfg"), "cfg").unwrap();
    one.engine
        .add_target(&one.game, "config", Kind::File, &file(&one, "one.cfg"))
        .unwrap();
    one.sync();
    assert!(
        one.engine
            .add_target(&one.game, "again", Kind::File, &file(&one, "save/a"))
            .is_err(),
        "重疊"
    );
    let target = two
        .engine
        .api
        .targets(&two.game)
        .unwrap()
        .into_iter()
        .find(|t| t.key == "config")
        .unwrap();
    two.engine.bind(&two.game, &target, &file(&two, "two.cfg")).unwrap();
    two.sync();
    assert_eq!(fs::read_to_string(file(&two, "two.cfg")).unwrap(), "cfg");
}

#[test]
fn shared_offline_replay() {
    let cases: serde_json::Value = serde_json::from_str(include_str!("../../../tests/save-safety/sync.json")).unwrap();
    for case in cases["replay"].as_array().unwrap() {
        let Some((mut one, two, proxy, user)) = lossy_pair() else {
            return;
        };
        let base = one.latest();
        one.write("a", case["local"].as_str().unwrap());
        let lost = match case["lost"].as_str().unwrap() {
            "/complete" => "/complete",
            "/snapshots" => "/snapshots",
            other => panic!("{other}"),
        };
        proxy.lose(lost);
        assert!(matches!(one.sync(), Status::Offline { .. }));
        let row = one.engine.store.game(&one.game).unwrap();
        assert_eq!(row.base_id, Some(base));
        assert!(row.pending.is_some());
        if let Some(text) = case["remote"].as_str() {
            if lost == "/complete" {
                assert_eq!(two.sync(), Status::Synced);
                assert_eq!(two.read("a"), case["local"].as_str().unwrap());
            }
            two.write("a", text);
            assert_eq!(two.sync(), Status::Synced);
        }
        let latest = one.latest();
        let sent = proxy.posts(lost);
        let paths = || proxy.posts.lock().unwrap().iter()
            .filter(|(path, _)| path.ends_with(lost)).map(|(path, _)| path.clone()).collect::<Vec<_>>();
        let before = paths();
        let after = case["after"].as_str().unwrap();
        one.write("a", after);
        one.restart(&user);
        let actual = match one.sync() {
            Status::Conflict { .. } => {
                assert_eq!(one.latest(), latest);
                "conflict"
            }
            Status::Synced => {
                assert_eq!(one.versions(), 3);
                assert_eq!(two.sync(), Status::Synced);
                assert_eq!(two.read("a"), after);
                "upload"
            }
            status => panic!("{status:?}"),
        };
        assert_eq!(case["expect"], actual);
        assert_eq!(proxy.posts(lost)[sent.len()], *sent.last().unwrap());
        assert_eq!(paths()[before.len()], *before.last().unwrap());
        assert_eq!(one.pending(), None);
        assert_eq!(one.read("a"), after);
    }
}

#[test]
fn missing_snapshot_after_nas_switch_keeps_pending_complete() {
    let Some((mut one, _, proxy, user)) = lossy_pair() else { return };
    let base = one.latest();
    one.write("a", "mine");
    proxy.lose("/complete");
    assert!(matches!(one.sync(), Status::Offline { .. }));
    let pending = one.pending().unwrap();
    proxy.rollback_on_snapshot.store(true, Ordering::SeqCst);
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
    assert!(proxy.posts("/fail").is_empty());
    assert_eq!(one.pending().as_ref(), Some(&pending));
    let sent = proxy.posts("/complete");
    proxy.rollback.store(false, Ordering::SeqCst);
    one.restart(&user);
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
    assert_eq!(proxy.posts("/complete"), sent);
    assert_eq!(one.pending(), Some(pending));
    assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base));
}

#[test]
fn missing_snapshot_after_nas_switch_keeps_pending_publish() {
    let Some((mut one, _, proxy, user)) = lossy_pair() else { return };
    let source = one.latest();
    one.write("a", "mine");
    assert_eq!(one.sync(), Status::Synced);
    let base = one.latest();
    proxy.lose("/publish");
    assert!(one.engine.publish(&one.game, &source, &base).is_err());
    let sent = proxy.posts("/publish");
    proxy.rollback_on_snapshot.store(true, Ordering::SeqCst);
    assert!(matches!(one.engine.publish(&one.game, &source, &base), Err(Error::HistoryChanged)));
    proxy.rollback.store(false, Ordering::SeqCst);
    one.restart(&user);
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
    assert_eq!(proxy.posts("/publish"), sent);
    assert!(one.engine.publish_unsettled(&one.game, &source));
    assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base));
}

#[test]
fn soft_deleted_game_keeps_unanswered_upload_until_restored() {
    for lost in ["/complete", "/snapshots"] {
        let Some((one, two, proxy, _)) = lossy_pair() else { return };
        one.write("a", "2");
        proxy.lose(lost);
        assert!(matches!(one.sync(), Status::Offline { .. }));
        let before = one.pending().unwrap();
        two.engine.api.delete_game(&two.game).unwrap();
        assert!(matches!(one.sync(), Status::Error { .. }));
        assert_eq!(one.pending(), Some(before), "{lost}");
        two.engine.api.restore_game(&two.game).unwrap();
        one.write("a", "3");
        assert_eq!(one.sync(), Status::Synced);
        assert!(one.pending().is_none());
        assert_eq!(two.sync(), Status::Synced);
        assert_eq!(two.read("a"), "3");
    }
}

#[test]
fn lost_complete_response_is_not_a_conflict() {
    let Some((mut one, _two, proxy, user)) = lossy_pair() else {
        return;
    };
    one.write("a", "2");
    proxy.lose("/complete");
    assert!(matches!(one.sync(), Status::Offline { .. }));
    assert!(matches!(one.pending(), Some(Pending::Complete { .. })));
    one.write("a", "3");
    one.restart(&user);
    assert_eq!((one.sync(), one.versions()), (Status::Synced, 3));
    assert_eq!(one.pending(), None);
}

#[test]
fn only_manual_repair_rechecks_blobs_that_stayed_missing() {
    let Some((one, _two, proxy, _user)) = lossy_pair() else {
        return;
    };
    let heads = || proxy.heads.load(Ordering::SeqCst);
    let missing = |on: bool| proxy.missing.store(on, Ordering::SeqCst);
    let repair = || one.engine.sync_repair(&one.game).unwrap();

    missing(true);
    let before = heads();
    assert!(matches!(one.sync(), Status::MissingBlobs { .. }));
    let first = heads();
    assert!(first > before);
    // 背景同步不重發 HEAD；手動每次都要重新檢查，即使背景剛留下快取
    assert!(matches!(one.sync(), Status::MissingBlobs { .. }));
    assert_eq!(heads(), first);
    assert!(matches!(repair(), Status::MissingBlobs { .. }));
    let manual = heads();
    assert!(manual > first);
    assert!(matches!(one.sync(), Status::MissingBlobs { .. }));
    assert_eq!((heads(), one.versions()), (manual, 1));
    missing(false);
    assert_eq!(repair(), Status::Synced);

    // 只還原到本機的內容不可因手動補傳而上傳
    let source = Source::Snapshot { id: one.latest() };
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    let token = one.engine.preview(&one.game, &source).unwrap().token;
    assert_eq!(one.engine.restore(&one.game, &source, &token).unwrap(), Status::Held);
    missing(true);
    let held = heads();
    assert_eq!(repair(), Status::Held);
    assert_eq!((heads(), one.versions()), (held, 2));
}

#[test]
fn lost_create_response_is_resent_as_is_and_keeps_newer_remote() {
    let Some((mut one, two, proxy, user)) = lossy_pair() else {
        return;
    };
    one.write("a", "from one");
    proxy.lose("/snapshots");
    assert!(matches!(one.sync(), Status::Offline { .. }));
    two.write("a", "from two");
    assert_eq!(two.sync(), Status::Synced);
    let latest = two.latest();

    // 檔案又改變也必須先原樣重送；尚未完成的那一筆由目前內容取代，base 不變
    one.write("a", "played on");
    one.restart(&user);
    assert!(matches!(one.sync(), Status::Conflict { .. }));
    let sent = proxy.posts("/snapshots");
    let sent = &sent[sent.len() - 3..];
    assert_eq!(sent[0], sent[1]);
    let field = |body: &str, key: &str| serde_json::from_str::<serde_json::Value>(body).unwrap()[key].clone();
    assert_ne!(field(&sent[1], "operationId"), field(&sent[2], "operationId"));
    assert_eq!(field(&sent[1], "baseSnapshotId"), field(&sent[2], "baseSnapshotId"));
    assert_eq!((two.latest(), one.read("a").as_str()), (latest, "played on"));
}

/// 兩台各自改成相同內容，one 的建立請求得到「與最新版相同」但沒收到回應，之後 two 又有新進度。
fn unanswered_unchanged_create() -> Option<(Device, Device)> {
    let (one, two) = pair()?;
    let base = one.latest();
    two.write("a", "2");
    assert_eq!(two.sync(), Status::Synced);
    one.write("a", "2");
    let (request, files) = one.create_request(&base);
    let created = one.engine.api.create_snapshot(&one.game, request.clone()).unwrap();
    assert_eq!((created.status.as_str(), created.snapshot_id), ("completed", two.latest()));
    one.engine
        .store
        .set_pending(&one.game, Some(&Pending::Create { request, files }))
        .unwrap();
    two.write("a", "3");
    assert_eq!(two.sync(), Status::Synced);
    Some((one, two))
}

#[test]
fn lost_unchanged_response_is_not_a_conflict() {
    let Some((one, _two)) = unanswered_unchanged_create() else {
        return;
    };
    assert_eq!((one.sync(), one.versions()), (Status::Synced, 3));
    assert_eq!((one.read("a").as_str(), one.pending()), ("3", None));
}

#[test]
fn lost_unchanged_response_does_not_link_a_new_path() {
    let Some((one, _two)) = unanswered_unchanged_create() else {
        return;
    };
    let moved = one.dir.path().join("moved");
    fs::create_dir(&moved).unwrap();
    fs::write(moved.join("a"), "other").unwrap();
    let target = one.engine.api.targets(&one.game).unwrap().remove(0);
    one.engine.bind(&one.game, &target, moved.to_str().unwrap()).unwrap();
    assert_eq!(one.pending(), None);
    assert!(one.engine.store.paths(&one.game).unwrap()[0].base.is_none());
    assert_eq!(one.sync(), Status::Choose { keys: vec!["save".into()] });
    assert_eq!(one.versions(), 3);
    assert_eq!(fs::read_to_string(moved.join("a")).unwrap(), "other");
}

#[test]
fn retried_publish_keeps_the_latest_seen_the_first_time() {
    let Some((mut one, two, proxy, user)) = lossy_pair() else {
        return;
    };
    let first = one.latest();
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    let latest = one.latest();
    proxy.lose("/publish");
    assert!(matches!(
        one.engine.publish(&one.game, &first, &latest),
        Err(Error::Network(_))
    ));
    two.engine.api.delete_game(&two.game).unwrap();
    assert!(one.engine.publish(&one.game, &first, &latest).is_err());
    assert!(one.engine.publish_unsettled(&one.game, &first));
    two.engine.api.restore_game(&two.game).unwrap();
    assert_eq!((two.sync(), two.read("a").as_str()), (Status::Synced, "1"));
    two.write("a", "newer");
    assert_eq!(two.sync(), Status::Synced);
    let newest = two.latest();

    // 同步不會自行重送；使用者以為失敗而再按一次時，得到原結果而不是蓋掉新進度
    one.restart(&user);
    assert_eq!((one.sync(), proxy.posts("/publish").len()), (Status::Synced, 1));
    assert_eq!(one.engine.publish(&one.game, &first, &newest).unwrap(), Status::Synced);
    assert_eq!((one.latest(), one.versions()), (newest.clone(), 4));
    assert_eq!(one.read("a"), "newer");
    let sent = proxy.posts("/publish");
    assert_eq!((sent.len(), &sent[0]), (2, &sent[1]));
    let publishing = |d: &Device| d.engine.store.game(&d.game).unwrap().publishing;
    assert_eq!(publishing(&one), None);

    // 第一次從未送達、最新版又已改變：拒絕後由使用者重新核對，才會以新的最新版發布
    two.engine
        .store
        .set_publishing(&two.game, Some((first.as_str(), latest.as_str())))
        .unwrap();
    let refused = two.engine.publish(&two.game, &first, &newest).unwrap_err();
    assert_eq!((refused.code(), two.latest()), ("latest_changed", newest.clone()));
    assert_eq!(publishing(&two), None);
    assert_eq!(two.confirm_download(two.engine.publish(&two.game, &first, &newest).unwrap()), Status::Synced);
    assert_eq!((two.versions(), two.read("a").as_str()), (5, "1"));
}

#[test]
fn versions_of_another_game_are_refused_before_anything_is_written() {
    let Some((one, _two)) = pair() else { return };
    let latest = one.latest();
    let other = one.engine.api.create_game("other").unwrap().id;
    let dir = one.dir.path().join("other");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("a"), "other").unwrap();
    one.engine
        .add_target(&other, "save", Kind::Directory, dir.to_str().unwrap())
        .unwrap();
    assert_eq!(one.engine.sync(&other).unwrap(), Status::Synced);
    let latest_of_other = || one.engine.api.game(&other).unwrap().latest.unwrap().id;
    let foreign = latest_of_other();

    let mine = Source::Snapshot { id: latest.clone() };
    let token = one.engine.preview(&one.game, &mine).unwrap().token;
    let source = Source::Snapshot { id: foreign.clone() };
    let keys = ["save".to_string()];
    let refused = [
        one.engine.preview(&one.game, &source).unwrap_err(),
        one.engine.restore(&one.game, &source, &token).unwrap_err(),
        one.engine.choose(&one.game, &keys, true, &foreign, &token).unwrap_err(),
        one.engine.publish(&one.game, &foreign, &latest).unwrap_err(),
    ];
    for e in refused {
        assert!(e.to_string().contains("不屬於這款遊戲"), "{e}");
    }
    let row = one.engine.store.game(&one.game).unwrap();
    assert_eq!((row.base_id, row.held, row.publishing), (Some(latest.clone()), None, None));
    assert!(one.engine.store.backups(&one.game).unwrap().is_empty());
    assert_eq!((one.read("a").as_str(), one.latest(), latest_of_other()), ("1", latest, foreign));
}

#[test]
fn archived_game_pauses_sync_but_can_be_restored_locally() {
    let Some((one, two)) = pair() else { return };
    let first = one.latest();
    one.write("a", "2");
    assert_eq!((one.sync(), two.sync()), (Status::Synced, Status::Synced));
    one.write("a", "3");
    assert_eq!(one.sync(), Status::Synced);
    let latest = one.latest();
    let archived = |pending| Status::Archived { pending };
    assert_eq!(one.engine.set_archived(&one.game, true).unwrap(), Some(archived(false)));

    // 不下載、不上傳，本機變更留在原處
    assert_eq!((two.sync(), two.read("a").as_str()), (archived(false), "2"));
    one.write("b", "local");
    assert_eq!((one.sync(), one.latest()), (archived(true), latest.clone()));
    let refused = one.engine.publish(&one.game, &first, &latest).unwrap_err();
    assert_eq!(refused.code(), "game_archived");
    assert_eq!(one.engine.store.game(&one.game).unwrap().publishing, None);
    assert_eq!(one.engine.status(&one.game), Some(archived(true)));

    // 明確還原到本機照常，但不可先決定上傳
    let source = Source::Snapshot { id: first };
    let token = two.engine.preview(&two.game, &source).unwrap().token;
    assert_eq!(two.engine.restore(&two.game, &source, &token).unwrap(), archived(true));
    assert_eq!(two.read("a"), "1");
    assert_eq!(two.engine.upload_held(&two.game).unwrap_err().code(), "game_archived");
    let token = two.engine.preview(&two.game, &source).unwrap().token;
    let keys = ["save".to_string()];
    let refused = two.engine.choose(&two.game, &keys, true, &latest, &token).unwrap_err();
    assert_eq!((refused.code(), two.read("a").as_str()), ("game_archived", "1"));

    assert_eq!(one.engine.set_archived(&one.game, false).unwrap(), Some(Status::Synced));
    assert_eq!(one.remote_paths(), ["a", "b"]);
    assert_eq!((two.sync(), two.read("a").as_str()), (Status::Held, "1"));
    assert_eq!(one.versions(), 4);
}

#[test]
fn unarchiving_with_auto_sync_off_does_not_sync() {
    let Some((one, two)) = pair() else { return };
    one.engine.store.set_options(&one.game, false, 10).unwrap();
    one.write("a", "local");
    let archived = Some(Status::Archived { pending: true });
    assert_eq!(one.engine.set_archived(&one.game, true).unwrap(), archived);
    assert_eq!(one.engine.set_archived(&one.game, false).unwrap(), None);
    assert_eq!((one.engine.status(&one.game), one.versions()), (None, 1));

    // 由其他裝置解封時，輪詢得知後只清除封存狀態
    one.engine.set_archived(&one.game, true).unwrap();
    two.engine.set_archived(&two.game, false).unwrap();
    assert_eq!(one.engine.status(&one.game), archived);
    one.engine.clear_archived_status(&one.game);
    assert_eq!((one.engine.status(&one.game), one.versions()), (None, 1));
    assert_eq!((one.sync(), one.versions()), (Status::Synced, 2));
    one.engine.clear_archived_status(&one.game);
    assert_eq!(one.engine.status(&one.game), Some(Status::Synced));
}

#[test]
fn restoring_an_outdated_base_while_archived_is_not_replaced_after_unarchiving() {
    let Some((one, two)) = pair() else { return };
    let base = two.latest();
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    one.engine.api.archive_game(&one.game).unwrap();

    // two 還沒下載新版，還原的內容剛好等於它的 base，看起來像沒有變更
    two.write("a", "played");
    let source = Source::Snapshot { id: base };
    let token = two.engine.preview(&two.game, &source).unwrap().token;
    let status = two.engine.restore(&two.game, &source, &token).unwrap();
    assert!(matches!(status, Status::Archived { .. }));
    two.engine.api.unarchive_game(&two.game).unwrap();
    assert_eq!((two.sync(), two.read("a").as_str()), (Status::Held, "1"));
}

#[test]
fn uploads_lost_before_archiving_are_settled_after_unarchiving() {
    let ids = |proxy: &Lossy| -> Vec<serde_json::Value> {
        let sent = proxy.posts("/snapshots");
        let id = |body: &String| serde_json::from_str::<serde_json::Value>(body).unwrap()["operationId"].clone();
        sent.iter().map(id).collect()
    };
    // 建立的回應遺失：封存使它失敗。完成的回應遺失：封存前已成為最新版
    for end in ["/snapshots", "/complete"] {
        let Some((one, two, proxy, _)) = lossy_pair() else {
            return;
        };
        one.write("a", "stale");
        proxy.lose(end);
        assert!(matches!(one.sync(), Status::Offline { .. }));
        let lost = ids(&proxy).pop().unwrap();
        two.engine.set_archived(&two.game, true).unwrap();

        // 封存期間不重送，也不可換路徑而讓舊位置的內容成為新位置的 base
        let sent = proxy.posts(end).len();
        assert_eq!(one.sync(), Status::Archived { pending: true });
        let target = one.engine.api.targets(&one.game).unwrap().remove(0);
        assert!(one.engine.bind(&one.game, &target, &one.save_dir()).is_err());
        assert_eq!(proxy.posts(end).len(), sent);
        assert!(one.pending().is_some());

        one.write("a", "played on");
        two.engine.set_archived(&two.game, false).unwrap();
        assert_eq!((one.sync(), one.pending()), (Status::Synced, None), "{end}");
        assert_ne!(ids(&proxy).pop().unwrap(), lost, "{end}");
        assert_eq!((two.sync(), two.read("a").as_str()), (Status::Synced, "played on"), "{end}");
    }
}

#[test]
fn restore_while_archived_is_not_uploaded_by_an_earlier_lost_upload() {
    let Some((one, _two, proxy, _)) = lossy_pair() else {
        return;
    };
    let first = one.latest();
    one.write("a", "2");
    proxy.lose("/complete");
    assert!(matches!(one.sync(), Status::Offline { .. }));
    one.engine.api.archive_game(&one.game).unwrap();

    // 還原成目前的 base；解封後才得知 base 其實已推進到遺失的那一版
    let source = Source::Snapshot { id: first };
    let token = one.engine.preview(&one.game, &source).unwrap().token;
    let status = one.engine.restore(&one.game, &source, &token).unwrap();
    assert!(matches!(status, Status::Archived { .. }));
    assert!(one.pending().is_some());
    assert_eq!(one.engine.set_archived(&one.game, false).unwrap(), Some(Status::Held));
    assert_eq!((one.pending(), one.versions(), one.read("a").as_str()), (None, 2, "1"));
}

#[test]
fn publish_refused_while_archived_keeps_an_earlier_unanswered_one() {
    let Some((one, two, proxy, _)) = lossy_pair() else {
        return;
    };
    let first = one.latest();
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    let latest = one.latest();
    proxy.lose("/publish");
    assert!(one.engine.publish(&one.game, &first, &latest).is_err());
    two.engine.set_archived(&two.game, true).unwrap();
    let published = two.latest();
    let before = proxy.posts("/publish");
    let refused = one.engine.publish(&one.game, &first, &published).unwrap_err();
    assert_eq!(refused.code(), "game_archived");
    assert_eq!(proxy.posts("/publish").len(), before.len(), "已知封存不能送出重試");
    let kept = one.engine.store.game(&one.game).unwrap().publishing;
    assert_eq!(kept, Some((first.clone(), latest)));

    two.engine.set_archived(&two.game, false).unwrap();
    assert_eq!(one.confirm_download(one.engine.publish(&one.game, &first, &published).unwrap()), Status::Synced);
    assert_eq!((one.latest(), one.read("a").as_str()), (published, "1"));
}

/// 最新版缺少所有 blob，收到第一段後改變遊戲狀態。
fn repair_server(
    save: &Path,
    entries: &[FileEntry],
    after_first_put: fn(&mut serde_json::Value),
) -> (String, Arc<Mutex<usize>>) {
    let now = Timestamp::now();
    let mut latest = json!({
        "id": "s", "deviceId": "d", "deviceName": "one", "status": "completed", "pinned": false,
        "fileCount": entries.len(), "totalBytes": 0, "createdAt": now, "completedAt": now,
    });
    let game = json!({
        "id": "g", "name": "game", "configVersion": 1, "latest": latest,
        "serverGeneration": "55555555-5555-4555-8555-555555555555", "latestRevision": 1,
        "openConflictCount": 0, "hasMissingBlobs": true,
    });
    let files = entries.iter().map(|e| {
        let mut file = serde_json::to_value(e).unwrap();
        file["targetKey"] = json!("save");
        file
    });
    latest["manifest"] = json!({ "entries": files.collect::<Vec<_>>() });
    latest["gameId"] = json!("g");
    latest["targetKeys"] = json!(["save"]);
    let targets = json!({ "syncTargets": [{
        "id": "t", "key": "save", "kind": "directory", "includePatterns": [], "excludePatterns": [],
        "bindings": [{ "deviceId": "d", "localPathHint": save, "linked": true }],
    }] });

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let uploads = Arc::new(Mutex::new(0));
    let count = uploads.clone();
    thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = client.unwrap();
            let mut reader = BufReader::new(client.try_clone().unwrap());
            let mut first = String::new();
            if reader.read_line(&mut first).unwrap() == 0 {
                continue;
            }
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if line.trim().is_empty() {
                    break;
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            let mut uploads = count.lock().unwrap();
            let route = first.rsplit_once(' ').unwrap().0.replace("/api/v1", "");
            let (status, body) = match route.as_str() {
                "POST /auth/refresh" => (
                    "200 OK",
                    json!({ "accessToken": "a", "refreshToken": "r", "expiresIn": 3600 }).to_string(),
                ),
                "GET /games/g" => {
                    let mut game = game.clone();
                    if *uploads > 0 {
                        after_first_put(&mut game);
                    }
                    ("200 OK", game.to_string())
                }
                "GET /games/g/sync-targets" => ("200 OK", targets.to_string()),
                "GET /snapshots/s" => ("200 OK", latest.to_string()),
                put if put.starts_with("PUT /blobs/") => {
                    *uploads += 1;
                    if *uploads == 1 && length == 1 << 20 {
                        ("202 Accepted", String::new())
                    } else {
                        ("204 No Content", String::new())
                    }
                }
                _ => ("404 Not Found", String::new()),
            };
            // 204 不可帶 Content-Length
            let length = match status {
                "204 No Content" => String::new(),
                "202 Accepted" => format!("Upload-Offset: {length}\r\nContent-Length: 0\r\n"),
                _ => format!("Content-Length: {}\r\n", body.len()),
            };
            let head = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\n{length}\r\n");
            let _ = client.write_all((head + &body).as_bytes());
        }
    });
    (url, uploads)
}

fn interrupted_repair(files: &[&[u8]], after_first_put: fn(&mut serde_json::Value)) -> Status {
    let dir = tempfile::tempdir().unwrap();
    let save = dir.path().join("save");
    fs::create_dir(&save).unwrap();
    for (i, data) in files.iter().enumerate() {
        fs::write(save.join(i.to_string()), data).unwrap();
    }
    let target = Target {
        id: "t".into(),
        key: "save".into(),
        kind: Kind::Directory,
        path: save.clone(),
        rules: Rules::new(&[], &[]).unwrap(),
    };
    let entries = scan(&target, &mut HashCache::new()).unwrap();
    let (url, uploads) = repair_server(&save, &entries, after_first_put);

    let store = Store::open(&dir.path().join("client.db")).unwrap();
    store.set_setting("device_id", "d").unwrap();
    store.set_path("g", "t", save.to_str().unwrap(), "{}").unwrap();
    let config = json!({
        "id": "t", "key": "save", "kind": "directory", "includePatterns": [], "excludePatterns": [],
    });
    store.set_target("t", &config.to_string(), Some(&entries)).unwrap();
    store.set_base_id("g", "s").unwrap();
    store.set_config_version("g", 1).unwrap();
    let tokens = Memory(Mutex::new(Some("x".into())));
    let engine = Engine::new(store, Api::new(url, Box::new(tokens)), Box::new(|| {})).with_wait(|_| {});
    let status = engine.sync("g").unwrap();
    assert_eq!(*uploads.lock().unwrap(), 1);
    assert_eq!(engine.store.game("g").unwrap().base_id.as_deref(), Some("s"));
    assert_eq!(scan(&target, &mut HashCache::new()).unwrap(), entries);
    status
}

#[test]
fn repairing_missing_blobs_stops_once_archived() {
    let status = interrupted_repair(&[b"a", b"b", b"c"], |game| game["archivedAt"] = json!(Timestamp::now()));
    assert_eq!(status, Status::Archived { pending: false });
}

#[test]
fn repairing_missing_blobs_does_not_report_success_for_a_different_generation() {
    let status = interrupted_repair(&[b"a"], |game| {
        game["serverGeneration"] = json!("22222222-2222-4222-8222-222222222222");
        game["hasMissingBlobs"] = json!(false);
    });
    assert_eq!(status, Status::HistoryChanged);
}

#[test]
fn repairing_missing_blobs_stops_between_chunks_if_archived() {
    let status = interrupted_repair(&[&vec![42; (1 << 20) + 1]], |game| game["archivedAt"] = json!(Timestamp::now()));
    assert_eq!(status, Status::Archived { pending: false });
}

#[test]
fn repairing_missing_blobs_stops_between_chunks_if_generation_changes() {
    let status = interrupted_repair(&[&vec![42; (1 << 20) + 1]], |game| {
        game["serverGeneration"] = json!("22222222-2222-4222-8222-222222222222");
    });
    assert_eq!(status, Status::HistoryChanged);
}

#[test]
fn repairing_missing_blobs_stops_between_chunks_if_latest_changes() {
    let status = interrupted_repair(&[&vec![42; (1 << 20) + 1]], |game| {
        game["latestRevision"] = json!(2);
        game["latest"]["id"] = json!("new");
    });
    assert!(matches!(status, Status::Error { .. }));
}

#[test]
fn exports_cannot_land_in_any_synced_location() {
    let dir = tempfile::tempdir().unwrap();
    let engine = offline(dir.path());
    let (save, cfg) = (dir.path().join("save"), dir.path().join("a.cfg"));
    fs::create_dir_all(save.join("sub")).unwrap();
    fs::create_dir(dir.path().join("save2")).unwrap();
    engine.store.set_path("one", "1", save.to_str().unwrap(), "{}").unwrap();
    engine.store.set_path("two", "2", cfg.to_str().unwrap(), "{}").unwrap();
    let refused = |to: &Path| {
        let result = engine.export_snapshot("s", to);
        assert!(matches!(result, Err(Error::Invalid(_))), "{}", to.display());
    };
    refused(&save.join("out.zip"));
    refused(&save.join("sub/out.zip"));
    refused(&dir.path().join("save2/../save/out.zip"));
    refused(&cfg);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&save, dir.path().join("link")).unwrap();
        refused(&dir.path().join("link/out.zip"));
    }
    // 名稱開頭相同的鄰近資料夾不受影響，照常連線匯出
    let outside = engine.export_snapshot("s", &dir.path().join("save2/out.zip"));
    assert!(matches!(outside, Err(Error::Network(_))));
}

#[test]
fn unanswered_operations_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let engine = offline(dir.path());
    let publish = |expected| engine.publish("game", "old", expected);
    // 還沒確認版本屬於這款遊戲，沒有送出發布，不留下記錄
    assert!(matches!(publish("latest"), Err(Error::Network(_))));
    assert_eq!(engine.store.game("game").unwrap().publishing, None);
    assert!(!engine.publish_unsettled("game", "old"));
    // 已送出而結果不明的發布，保留第一次的最新版
    engine.store.set_publishing("game", Some(("old", "latest"))).unwrap();
    assert!(matches!(publish("newer"), Err(Error::Network(_))));
    assert!(engine.publish_unsettled("game", "old") && !engine.publish_unsettled("game", "other"));
    drop(engine);
    let store = offline(dir.path()).store;
    let publishing = store.game("game").unwrap().publishing;
    assert_eq!(publishing, Some(("old".into(), "latest".into())));

    let entry = FileEntry {
        path: "a".into(),
        hash: hash_bytes(b"1"),
        size: 1,
        modified_at: Timestamp::now(),
    };
    let create = Pending::Create {
        request: json!({ "operationId": "id", "baseSnapshotId": null, "targets": [{ "entries": [&entry] }] }),
        files: [("save".to_string(), vec![entry])].into(),
    };
    store.set_pending("game", Some(&create)).unwrap();
    // 還連不上時繼續保留
    let engine = offline(dir.path());
    assert!(matches!(engine.sync("game").unwrap(), Status::Offline { .. }));
    // 沒有執行的操作必須回報失敗，不可看起來像已封存或已選擇上傳
    for skipped in [engine.set_archived("game", true), engine.upload_held("game").map(Some)] {
        assert!(matches!(skipped, Err(Error::Network(_))));
    }
    assert!(matches!(engine.status("game"), Some(Status::Offline { .. })));
    // 封存期間還原到本機完成時也一樣
    let held = Files::new();
    store.finish_restore("game", Some(&held)).unwrap();
    let row = store.game("game").unwrap();
    assert_eq!((row.pending, row.held), (Some(create), Some(held)));

    // 較早的版本只記錄等待完成的上傳
    rusqlite::Connection::open(dir.path().join("client.db"))
        .unwrap()
        .execute("UPDATE games SET pending = ?", [r#"{"snapshot_id":"s","files":{}}"#])
        .unwrap();
    let complete = Pending::Complete {
        snapshot_id: "s".into(),
        files: Files::new(),
    };
    assert_eq!(store.game("game").unwrap().pending, Some(complete));
}

#[test]
fn crash_during_swap_is_rolled_back_before_sync() {
    let Some((one, two)) = pair() else { return };
    let target = Target {
        id: String::new(),
        key: "save".into(),
        kind: Kind::Directory,
        path: one.path(""),
        rules: Rules::new(&[], &[]).unwrap(),
    };
    one.write("b", "keep");
    one.sync();
    let local = scan(&target, &mut HashCache::new()).unwrap();
    let mut remote = local.clone();
    remote[0].hash = savehub_core::hashing::hash_bytes(b"half");
    remote[0].size = 4;
    remote.pop();
    let change = [Change { target, local, remote }];
    let staged = restore::stage(&change, &mut |_, _, to| {
        fs::write(to, "half").map_err(|e| Error::Invalid(e.to_string()))
    })
    .unwrap();
    restore::backup(&change, "crash").unwrap();
    one.engine
        .store
        .begin_apply(&one.game, None, &restore::journal(&staged, "crash"))
        .unwrap();
    restore::swap(&staged).unwrap();
    assert_eq!(one.read("a"), "half");
    for _ in 0..2 {
        assert_eq!(one.engine.status(&one.game), Some(Status::RecoveryRequired));
        assert_eq!(one.engine.sync(&one.game).unwrap(), Status::RecoveryRequired);
        assert_eq!(one.read("a"), "half", "未確認關閉遊戲，不得自動復原");
        assert!(one.engine.store.game(&one.game).unwrap().journal.is_some());
    }
    assert_eq!((one.engine.recover_confirmed(&one.game).unwrap(), one.versions()), (Status::Synced, 2));
    assert_eq!((one.read("a").as_str(), one.read("b").as_str()), ("1", "keep"));
    two.sync();
    assert_eq!(two.read("a"), "1");
}

#[test]
fn recovery_requires_original_binding_before_touching_files() {
    let dir = tempfile::tempdir().unwrap();
    let engine = offline(dir.path());
    let save = dir.path().join("save");
    fs::create_dir(&save).unwrap();
    fs::write(save.join("a"), "original").unwrap();
    engine.store.set_path("game", "moved", "another", "{}").unwrap();
    crash_after_swap(&engine.store, "game", &save, &[("a", "new")]);
    assert!(engine.recover_confirmed("game").is_err());
    assert_eq!(fs::read_to_string(save.join("a")).unwrap(), "new");
    assert!(engine.store.game("game").unwrap().journal.is_some());
}

#[test]
fn changes_during_an_interrupted_swap_pause_sync() {
    for changed in [None, Some("a"), Some("same"), Some("created")] {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        fs::create_dir(&save).unwrap();
        for file in ["a", "b", "same"] {
            fs::write(save.join(file), file).unwrap();
        }
        let engine = offline(dir.path());
        let target = json!({
            "id": "target", "key": "save", "kind": "directory", "includePatterns": [], "excludePatterns": [],
        });
        engine
            .store
            .set_path("game", "target", save.to_str().unwrap(), &target.to_string())
            .unwrap();
        crash_after_swap(&engine.store, "game", &save, &[("a", "new"), ("c", "new"), ("same", "same")]);
        let Some(changed) = changed else {
            assert_eq!(offline(dir.path()).status("game"), Some(Status::RecoveryRequired));
            assert!(matches!(engine.recover_confirmed("game").unwrap(), Status::Offline { .. }));
            assert_eq!(fs::read_to_string(save.join("a")).unwrap(), "a");
            assert!(save.join("b").exists() && !save.join("c").exists());
            continue;
        };
        fs::write(save.join(changed), "played").unwrap();
        let paused = Status::Interrupted {
            backup_id: Some("crash".into()),
        };
        assert_eq!(engine.recover_confirmed("game").unwrap(), paused, "{changed}");
        assert_eq!(fs::read_to_string(save.join(changed)).unwrap(), "played");
        // 重新啟動、檔案再變動都不會解除，也不再更動檔案
        fs::remove_file(save.join("b")).unwrap();
        fs::write(save.join("a"), "played on").unwrap();
        assert_eq!(offline(dir.path()).sync("game").unwrap(), paused, "{changed}");
        assert!(!save.join("b").exists());
    }
}

#[test]
fn interrupted_content_is_uploaded_only_after_the_user_decides() {
    for keep in [true, false] {
        let Some((one, two)) = pair() else { return };
        one.write("a", "2");
        one.write("b", "2");
        assert_eq!(one.sync(), Status::Synced);
        crash_after_swap(&two.engine.store, &two.game, &two.path(""), &[("a", "2"), ("b", "2")]);
        two.write("a", "played");
        let paused = Status::Interrupted {
            backup_id: Some("crash".into()),
        };
        assert_eq!((two.engine.recover_confirmed(&two.game).unwrap(), one.versions()), (paused.clone(), 2));
        let source = Source::Backup { id: "crash".into() };
        let token = two.engine.preview(&two.game, &source).unwrap().token;
        let latest = two.latest();
        assert!(
            two.engine
                .choose(&two.game, &["save".into()], false, &latest, &token)
                .is_err()
        );
        if keep {
            two.write("a", "played on");
            assert!(matches!(
                two.engine.keep_interrupted(&two.game, &token),
                Err(Error::LocalChanged)
            ));
            assert_eq!(two.sync(), paused);
            let token = two.engine.preview(&two.game, &source).unwrap().token;
            let status = two.engine.keep_interrupted(&two.game, &token).unwrap();
            assert!(matches!(status, Status::Conflict { .. }));
            assert_eq!(two.read("a"), "played on");
        } else {
            // 刻意還原舊基準也須保留。改回最新版是另一次明確的選擇。
            assert_eq!(two.engine.restore(&two.game, &source, &token).unwrap(), Status::Held);
            assert_eq!(two.read("a"), "1");
            let id = two.latest();
            let preview = two.engine.preview(&two.game, &Source::Snapshot { id: id.clone() }).unwrap();
            assert_eq!(two.engine.choose(&two.game, &["save".into()], true, &id, &preview.token).unwrap(), Status::Synced);
            assert_eq!((two.read("a").as_str(), two.read("b").as_str()), ("2", "2"));
            assert_eq!(one.versions(), 2);
        }
    }
}

#[test]
fn old_journal_without_any_other_version_can_be_resolved() {
    let Some(user) = user() else { return };
    let mut one = Device::new(&user, "one");
    one.game = one.engine.api.create_game("game").unwrap().id;
    one.write("a", "1");
    one.engine
        .add_target(&one.game, "save", Kind::Directory, &one.save_dir())
        .unwrap();
    let store = &one.engine.store;
    crash_after_swap(store, &one.game, &one.path(""), &[("a", "2")]);
    // 舊版 journal 沒有替換前的清單與備份 ID，無法確認內容是否混合
    let mut old = serde_json::to_value(store.game(&one.game).unwrap().journal).unwrap();
    old.as_object_mut().unwrap().remove("backup_id");
    old["targets"][0].as_object_mut().unwrap().remove("before");
    let old = serde_json::from_value(old).unwrap();
    store.set_journal(&one.game, Some(&old)).unwrap();
    assert_eq!(one.engine.recover_confirmed(&one.game).unwrap(), Status::Interrupted { backup_id: None });
    assert!(one.engine.api.game(&one.game).unwrap().latest.is_none());
    let preview = one.engine.preview_current(&one.game).unwrap();
    assert_eq!(preview.targets["save"].added[0].path, "a");
    let status = one.engine.keep_interrupted(&one.game, &preview.token).unwrap();
    assert_eq!((status, one.versions()), (Status::Synced, 1));
    assert_eq!(one.read("a"), "1");
}

#[test]
fn replacing_and_recovering_forget_cached_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("client.db")).unwrap();
    let path = dir.path().to_str().unwrap();
    store.set_path("game", "mine", path, "{}").unwrap();
    store.set_path("other", "theirs", path, "{}").unwrap();
    let cached = Cached {
        size: 1,
        modified_ns: 1,
        hash: "old".into(),
    };
    let cache: HashCache = [("a".to_string(), cached)].into();
    store.set_cache("theirs", &cache).unwrap();
    store.set_cache("mine", &cache).unwrap();
    store.begin_apply("game", None, &restore::journal(&[], "id")).unwrap();
    assert!(store.cache("mine").unwrap().is_empty());
    store.set_cache("mine", &cache).unwrap();
    store.set_journal("game", None).unwrap();
    assert!(store.cache("mine").unwrap().is_empty());
    assert_eq!(store.cache("theirs").unwrap(), cache);
}

#[test]
fn download_with_same_size_and_time_is_not_rolled_back() {
    let Some((one, two)) = pair() else { return };
    let time = SystemTime::now() - Duration::from_secs(1000);
    let write = |text: &str| {
        one.write("a", text);
        let file = fs::File::options().write(true).open(one.path("a")).unwrap();
        file.set_modified(time).unwrap();
        let target = one.engine.api.targets(&one.game).unwrap().remove(0);
        one.engine.store.set_cache(&target.id, &HashCache::new()).unwrap();
        assert_eq!(one.sync(), Status::Synced);
    };
    write("2");
    // 第二次同步確保內容 2 已進入快取
    assert_eq!((two.sync(), two.sync()), (Status::Synced, Status::Synced));
    write("3");
    let versions = one.versions();
    assert_eq!((two.sync(), two.sync(), one.sync()), (Status::Synced, Status::Synced, Status::Synced));
    assert_eq!((one.read("a").as_str(), two.read("a").as_str()), ("3", "3"));
    assert_eq!(one.versions(), versions);
}

#[test]
fn offline_changes_wait_and_backups_are_pruned() {
    let Some((one, two)) = pair() else { return };
    two.engine.store.set_options(&two.game, true, 2).unwrap();
    for i in 0..4 {
        one.write("a", &format!("v{i}"));
        one.sync();
        assert_eq!(two.sync(), Status::Synced);
    }
    let backups = two.engine.store.backups(&two.game).unwrap();
    assert_eq!(backups.len(), 2);
    assert_eq!(fs::read_dir(two.path(".savehub/backups")).unwrap().count(), 2);

    let offline = offline(two.dir.path());
    assert_eq!(offline.sync(&two.game).unwrap(), Status::Offline { pending: false });
    two.write("a", "offline");
    assert_eq!(offline.sync(&two.game).unwrap(), Status::Offline { pending: true });
    assert_eq!(two.sync(), Status::Synced);
    one.sync();
    assert_eq!(one.read("a"), "offline");
}

#[test]
fn changed_target_path_is_not_trusted_from_server() {
    let Some((one, _two)) = pair() else { return };
    let target = one.engine.api.targets(&one.game).unwrap().remove(0);
    let elsewhere = one.dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    one.engine
        .api
        .bind(&target.id, elsewhere.to_str().unwrap(), Some(true))
        .unwrap();
    assert!(matches!(one.sync(), Status::Error { .. }));
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn applied_rules_never_sync_until_the_user_starts() {
    let Some(user) = user() else { return };
    let mut one = Device::new(&user, "one");
    one.write("a", "1");
    let plan = one.rules(&[("save", "save"), ("config", "config")]);
    // 套用途中輪詢與即時通知不停觸發同步
    let done = AtomicBool::new(false);
    let report = thread::scope(|s| {
        s.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                for game in one.engine.api.games().unwrap() {
                    let status = one.engine.sync(&game.id).unwrap();
                    assert!(matches!(status, Status::NoTargets | Status::AwaitingStart), "{status:?}");
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        let report = plan.apply(&one.engine, None);
        done.store(true, Ordering::Relaxed);
        report.unwrap()
    });
    one.game = report.game_id;
    assert_eq!((one.sync(), one.has_versions()), (Status::AwaitingStart, false));
    one.restart(&user);
    assert_eq!((one.sync(), one.has_versions()), (Status::AwaitingStart, false), "重新啟動");

    let seen = one.engine.first_sync(&one.game).unwrap();
    assert!(seen.targets.iter().all(|t| t.action == FirstSyncAction::Upload && t.files == 1));
    assert_eq!((one.sync(), one.has_versions()), (Status::AwaitingStart, false), "預覽不等於同意");
    one.write("a", "2");
    assert!(one.engine.start_first_sync(&one.game, &seen.token).is_err(), "內容已不是使用者看到的那份");
    assert_eq!((one.sync(), one.has_versions()), (Status::AwaitingStart, false));

    assert_eq!((one.start(), one.versions()), (Status::Synced, 1));
    assert_eq!(one.latest_keys(), ["config", "save"], "第一版就包含所有目標");
    one.write("a", "3");
    assert_eq!((one.sync(), one.versions()), (Status::Synced, 2), "開始後照常同步");
}

#[test]
fn rules_added_to_an_existing_game_pause_it_and_keep_its_settings() {
    let Some((one, two, proxy, _)) = lossy_pair() else {
        return;
    };
    one.engine.store.set_options(&one.game, false, 7).unwrap();
    // 沒有建立或綁定任何目標時，既有遊戲不受影響
    let duplicate = one.rules(&[("save", "config")]);
    assert!(duplicate.apply(&one.engine, Some(&one.game)).is_err());
    let lost = one.rules(&[("lost", "config")]);
    proxy.lose("/sync-targets");
    assert!(lost.apply(&one.engine, Some(&one.game)).is_err());
    assert_eq!(one.sync(), Status::Synced);

    let plan = one.rules(&[("config", "config")]);
    plan.apply(&one.engine, Some(&one.game)).unwrap();
    one.write("a", "2");
    assert_eq!((one.sync(), one.versions()), (Status::AwaitingStart, 1), "既有目標也要等");
    assert_eq!(two.sync(), Status::Synced, "不影響其他裝置");

    let seen = one.engine.first_sync(&one.game).unwrap();
    assert_eq!(seen.unbound, ["lost"]);
    assert!(seen.targets.iter().all(|t| t.action == FirstSyncAction::Upload));
    assert_eq!((one.start(), one.versions()), (Status::Synced, 2));
    assert_eq!(one.latest_keys(), ["config", "save"]);
    let row = one.engine.store.game(&one.game).unwrap();
    assert_eq!((row.auto_sync, row.backup_keep), (false, 7), "不改動使用者的設定");
    assert_eq!((two.sync(), two.read("a").as_str()), (Status::Synced, "2"));
}

#[test]
fn partly_applied_rules_keep_waiting_after_failure() {
    let Some((url, name)) = user() else { return };
    let proxy = Lossy::new(&url);
    let user = (proxy.url.clone(), name);
    let mut one = Device::new(&user, "one");
    one.write("a", "1");
    let plan = one.rules(&[("save", "save"), ("config", "config")]);
    proxy.lose_after(1, "/sync-targets");
    let error = plan.apply(&one.engine, None).unwrap_err();
    assert_eq!((error.stage, error.applied.len()), (ApplyStage::CreateTarget, 1));
    one.game = error.game_id.unwrap();
    assert_eq!((one.sync(), one.has_versions()), (Status::AwaitingStart, false), "不可只上傳部分目標");
    one.restart(&user);
    assert_eq!((one.sync(), one.has_versions()), (Status::AwaitingStart, false));

    // 手動補上剩下的位置仍可使用，但不等於同意開始
    let targets = one.engine.api.targets(&one.game).unwrap();
    let config = targets.iter().find(|t| t.key == "config").unwrap();
    let path = one.dir.path().join("config");
    one.engine.bind(&one.game, config, path.to_str().unwrap()).unwrap();
    assert_eq!((one.sync(), one.has_versions()), (Status::AwaitingStart, false));
    assert_eq!((one.start(), one.versions()), (Status::Synced, 1));
    assert_eq!(one.latest_keys(), ["config", "save"]);
}

#[test]
fn first_sync_token_works_across_restart_and_cannot_be_replayed() {
    let Some(user) = user() else { return };
    let mut one = Device::new(&user, "one");
    one.write("a", "1");
    let report = one.rules(&[("save", "save")]).apply(&one.engine, None).unwrap();
    one.game = report.game_id;

    let seen = one.engine.first_sync(&one.game).unwrap();
    assert!(!seen.held);
    // 模擬另一個 CLI 程序重新啟動後，憑原本印出的 token 開始首次同步
    one.restart(&user);
    assert_eq!(
        one.engine.start_first_sync(&one.game, &seen.token).unwrap(),
        Status::Synced
    );
    assert_eq!(one.versions(), 1);
    // 已解除等待的遊戲不可再用舊 token 重放
    assert!(one.engine.start_first_sync(&one.game, &seen.token).is_err());
}

#[test]
fn waiting_game_restored_locally_recovers_through_held_without_deadlock() {
    let Some((one, _two)) = pair() else { return };
    let v1 = one.latest();
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    assert_eq!(one.versions(), 2);

    one.rules(&[("config", "config")])
        .apply(&one.engine, Some(&one.game))
        .unwrap();
    assert_eq!(one.sync(), Status::AwaitingStart);

    // 等待期間還原舊版本到本機：保留 held 且不可繞過等待開始
    let source = Source::Snapshot { id: v1 };
    let preview = one.engine.preview(&one.game, &source).unwrap();
    assert_eq!(
        one.engine.restore(&one.game, &source, &preview.token).unwrap(),
        Status::AwaitingStart
    );
    assert!(one.engine.upload_held(&one.game).is_err());
    assert!(one.engine.store.game(&one.game).unwrap().held.is_some());
    assert!(
        one.engine
            .choose(&one.game, &["save".into()], true, &one.latest(), &preview.token)
            .is_err()
    );

    // 預覽誠實標示 held 且不傳輸；解除等待後進入 Held，再由使用者選擇上傳為最新版
    let seen = one.engine.first_sync(&one.game).unwrap();
    assert!(seen.held);
    assert!(seen.targets.iter().all(|t| t.action == FirstSyncAction::None));
    assert_eq!(
        one.engine.start_first_sync(&one.game, &seen.token).unwrap(),
        Status::Held
    );
    assert_eq!(one.versions(), 2);
    assert_eq!(one.engine.upload_held(&one.game).unwrap(), Status::Synced);
    assert_eq!(one.versions(), 3);
    assert_eq!(one.latest_keys(), ["config", "save"]);
}

#[test]
fn archived_existing_game_refuses_apply_and_archive_takes_precedence_over_awaiting_start() {
    let Some((one, _two)) = pair() else { return };
    let plan = one.rules(&[("config", "config")]);
    assert!(matches!(
        one.engine.set_archived(&one.game, true).unwrap(),
        Some(Status::Archived { .. })
    ));
    let err = plan.apply(&one.engine, Some(&one.game)).unwrap_err();
    assert_eq!(err.stage, ApplyStage::Validate);
    assert!(err.created_target_ids.is_empty());
    assert!(!one.engine.store.game(&one.game).unwrap().awaiting_start);

    one.engine.set_archived(&one.game, false).unwrap();
    plan.apply(&one.engine, Some(&one.game)).unwrap();
    assert_eq!(one.sync(), Status::AwaitingStart);

    // 等待期間封存必須回報並維持 Archived，不可被 AwaitingStart 蓋掉；解封後仍繼續等待
    assert!(matches!(
        one.engine.set_archived(&one.game, true).unwrap(),
        Some(Status::Archived { .. })
    ));
    assert!(matches!(one.engine.status(&one.game), Some(Status::Archived { .. })));
    assert!(one.engine.first_sync(&one.game).is_err());
    assert_eq!(
        one.engine.set_archived(&one.game, false).unwrap(),
        Some(Status::AwaitingStart)
    );
    assert_eq!(one.versions(), 1);
}

#[test]
fn first_sync_reports_conflict_when_existing_target_is_behind_and_new_target_uploads() {
    let Some((one, two)) = pair() else { return };
    two.write("a", "2");
    assert_eq!(two.sync(), Status::Synced);

    one.rules(&[("config", "config")])
        .apply(&one.engine, Some(&one.game))
        .unwrap();
    let seen = one.engine.first_sync(&one.game).unwrap();
    assert!(!seen.held);
    assert!(
        seen.targets.iter().all(|t| t.action == FirstSyncAction::Conflict),
        "既有目標落後且新目標要上傳時應明確標示 Conflict：{:?}",
        seen.targets
    );
    assert!(matches!(
        one.engine.start_first_sync(&one.game, &seen.token).unwrap(),
        Status::Conflict { .. }
    ));
}

#[test]
fn switching_account_cannot_discard_recovery_after_bindings_are_lost() {
    let (Some((one, _two)), Some((url, other))) = (pair(), user()) else {
        return;
    };
    let store = &one.engine.store;
    store.game("detached").unwrap();
    let journal = restore::Journal { targets: vec![], backup_id: "original".into(), paused: None };
    store.set_journal("detached", Some(&journal)).unwrap();
    assert!(one.engine.login(&url, &other, PASSWORD, "one").is_err());
    assert_eq!(store.game("detached").unwrap().journal.unwrap().backup_id, "original");
    assert!(!store.all_paths().unwrap().is_empty());
}

#[test]
fn switching_account_forgets_bindings_but_not_files() {
    let (Some((one, _two)), Some((url, other))) = (pair(), user()) else {
        return;
    };
    one.engine.login(&url, &other, PASSWORD, "one").unwrap();
    assert!(one.engine.store.all_paths().unwrap().is_empty());
    assert_eq!(one.read("a"), "1");
    let game = one.engine.api.create_game("other").unwrap().id;
    one.engine
        .add_target(&game, "save", Kind::Directory, &one.save_dir())
        .unwrap();
    assert_eq!(one.engine.sync(&game).unwrap(), Status::Synced);
}

#[test]
fn game_can_be_renamed_without_changing_bindings_or_status() {
    let Some((one, two)) = pair() else { return };
    let before = one.engine.api.game(&one.game).unwrap();
    let paths: Vec<_> = one
        .engine
        .store
        .all_paths()
        .unwrap()
        .into_iter()
        .map(|(id, row)| (id, row.target_id, row.path))
        .collect();
    let renamed = one.engine.api.update_game(&one.game, "  新的名稱  ").unwrap();
    assert_eq!(renamed.id, before.id);
    assert_eq!(renamed.name, "新的名稱");
    assert_eq!(renamed.config_version, before.config_version);
    assert_eq!(renamed.deleted_at, before.deleted_at);
    assert_eq!(renamed.archived_at, before.archived_at);
    let after: Vec<_> = one
        .engine
        .store
        .all_paths()
        .unwrap()
        .into_iter()
        .map(|(id, row)| (id, row.target_id, row.path))
        .collect();
    assert_eq!(after, paths);
    assert_eq!(one.engine.api.game(&one.game).unwrap().name, "新的名稱");
    assert_eq!(two.engine.api.game(&two.game).unwrap().name, "新的名稱");

    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    assert_eq!(two.sync(), Status::Synced);
    assert_eq!(two.read("a"), "2");
}

#[test]
fn deleted_game_can_be_restored_and_frees_its_path() {
    let Some((one, two)) = pair() else { return };
    one.engine.api.delete_game(&one.game).unwrap();
    assert!(one.engine.api.games().unwrap().is_empty());
    let deleted = one.engine.api.deleted_games().unwrap();
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0].id, one.game);
    assert!(deleted[0].deleted_at.is_some());
    assert!(one.engine.api.games().unwrap().iter().all(|game| game.deleted_at.is_none()));

    // 救回後沿用原本的綁定
    one.engine.api.restore_game(&one.game).unwrap();
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    assert_eq!(two.sync(), Status::Synced);
    assert_eq!(two.read("a"), "2");

    // 在另一台刪除後，這台的同一個位置可以給新遊戲使用
    let game = one.engine.api.create_game("new").unwrap().id;
    let add = || one.engine.add_target(&game, "save", Kind::Directory, &one.save_dir());
    assert!(add().is_err());
    two.engine.api.delete_game(&two.game).unwrap();
    add().unwrap();
    assert_eq!(one.engine.sync(&game).unwrap(), Status::Synced);
    assert_eq!(one.read("a"), "2");
}

#[test]
fn password_change_and_device_removal_log_out_the_other_device() {
    let Some(user) = user() else { return };
    let (one, two) = (Device::new(&user, "one"), Device::new(&user, "two"));
    let new = "another-password";
    let wrong = one.engine.api.change_password("wrong-password", new).unwrap_err();
    assert_eq!(wrong.code(), "invalid_credentials");
    one.engine.api.change_password(PASSWORD, new).unwrap();
    assert!(matches!(two.engine.api.games(), Err(Error::LoggedOut)));
    one.engine.api.games().unwrap();

    two.engine.login(&user.0, &user.1, new, "two").unwrap();
    let devices = one.engine.api.devices().unwrap();
    assert_eq!(devices["devices"].as_array().unwrap().len(), 2);
    let id = two.engine.store.setting("device_id").unwrap().unwrap();
    one.engine.api.revoke_device(&id).unwrap();
    assert!(matches!(two.engine.api.games(), Err(Error::LoggedOut)));
    assert_eq!(one.engine.api.storage().unwrap()["status"], "ok");
}

#[test]
fn restart_with_an_active_local_session_blocks_upload_and_restore() {
    let Some(user) = user() else { return };
    let (mut one, _two) = pair_of(&user, &user);
    let id = one.latest();
    one.engine.store.set_setting(&format!("play:{}", one.game), &json!({
        "sessionId": Uuid::new_v4().to_string(), "baseId": id, "sourceId": id,
        "revision": null, "startedAt": Timestamp::now()
    }).to_string()).unwrap();
    one.write("a", "playing");
    one.restart(&user);
    let status = one.engine.sync(&one.game).unwrap();
    assert_eq!(one.versions(), 1);
    assert_eq!(serde_json::to_value(status).unwrap()["state"], "playing");
    let source = Source::Snapshot { id };
    let preview = one.engine.preview(&one.game, &source).unwrap();
    assert!(one.engine.restore(&one.game, &source, &preview.token).is_err());
    assert_eq!(one.read("a"), "playing");
}

#[test]
fn restoring_outdated_base_always_holds_with_auto_sync_disabled() {
    let Some((one, two)) = pair() else { return };
    let source = Source::Snapshot { id: two.latest() };
    two.engine.store.set_options(&two.game, false, 5).unwrap();
    one.write("a", "new");
    assert_eq!(one.sync(), Status::Synced);
    two.write("a", "played");
    let preview = two.engine.preview(&two.game, &source).unwrap();
    assert_eq!(two.engine.restore(&two.game, &source, &preview.token).unwrap(), Status::Held);
    assert_eq!(two.engine.sync(&two.game).unwrap(), Status::Held);
    assert_eq!(two.read("a"), "1");
}

#[test]
fn play_session_survives_restart_and_allows_other_devices_to_publish() {
    let Some(user) = user() else { return };
    let (mut one, two) = pair_of(&user, &user);
    let base = one.latest();
    let preview = one.engine.preview_play(&one.game).unwrap();
    let playing = one.engine.start_play(&one.game, &preview.token, false).unwrap();
    assert_eq!(playing.base_id.as_ref(), Some(&base));
    assert!(playing.revision.is_some());
    one.write("a", "playing");
    one.restart(&user);
    assert!(one.engine.playing(&one.game).unwrap().is_some());
    assert!(matches!(one.engine.sync(&one.game).unwrap(), Status::Playing { .. }));
    let source = Source::Snapshot { id: base.clone() };
    let seen = one.engine.preview(&one.game, &source).unwrap();
    assert!(one.engine.restore(&one.game, &source, &seen.token).is_err());
    assert_eq!(one.versions(), 1);
    let other = two.engine.preview_play(&two.game).unwrap();
    assert!(other.occupant.is_some());
    assert!(two.engine.start_play(&two.game, &other.token, false).is_err());
    two.engine.start_play(&two.game, &other.token, true).unwrap();
    two.write("a", "elsewhere");
    assert_eq!(two.engine.end_play(&two.game).unwrap(), Status::Synced);
    assert_eq!(one.versions(), 2);
    one.engine.renew_play(&one.game).unwrap();
    assert!(one.engine.playing(&one.game).unwrap().is_some());
    assert_eq!(one.engine.store.game(&one.game).unwrap().base_id.as_ref(), Some(&base));
    assert_eq!(one.read("a"), "playing");
    assert!(matches!(one.engine.end_play(&one.game).unwrap(), Status::Conflict { .. }));
    assert_eq!(two.read("a"), "elsewhere");
    assert_eq!(one.read("a"), "playing");
}

#[test]
fn offline_play_does_not_advance_the_base() {
    let Some(user) = user() else { return };
    let (mut one, two) = pair_of(&user, &user);
    let base = one.latest();
    one.engine = offline(one.dir.path());
    let before = one.engine.preview_play(&one.game).unwrap();
    assert!(before.offline);
    one.engine.start_play(&one.game, &before.token, false).unwrap();
    one.write("a", "mine");
    two.write("a", "theirs");
    assert_eq!(two.sync(), Status::Synced);
    one.restart(&user);
    assert!(matches!(one.engine.sync(&one.game).unwrap(), Status::Playing { .. }));
    assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base));
    assert!(matches!(one.engine.end_play(&one.game).unwrap(), Status::Conflict { .. }));
}

#[test]
fn server_rollback_does_not_publish_or_accept_the_old_timeline() {
    let Some((one, two)) = pair() else { return };
    let id = one.latest();
    let history = json!({"generation": Uuid::new_v4().to_string(), "revision": 50, "latest": id});
    let key = format!("history:{}", one.game);
    one.engine.store.set_setting(&key, &history.to_string()).unwrap();
    one.write("a", "mine");
    for _ in 0..2 {
        let status = one.engine.sync(&one.game).unwrap();
        assert_eq!(one.versions(), 1);
        assert_eq!(serde_json::to_value(status).unwrap()["state"], "historyChanged");
        assert_eq!(one.engine.store.setting(&key).unwrap().as_deref(), Some(history.to_string().as_str()));
        assert_eq!(one.read("a"), "mine");
        assert_eq!(two.read("a"), "1");
    }
}

#[test]
fn fixed_local_progress_is_backed_up_instead_of_uploaded() {
    let Some((one, two)) = pair() else { return };
    one.engine.store.set_setting(&format!("fixed:{}", one.game), "true").unwrap();
    one.write("a", "offline");
    let status = one.engine.sync(&one.game).unwrap();
    assert_eq!(one.versions(), 1);
    assert_eq!(status, Status::Held);
    assert_eq!(one.read("a"), "offline");
    assert_eq!(two.read("a"), "1");
    let backups = one.engine.store.backups(&one.game).unwrap();
    assert_eq!(fs::read_to_string(backups[0].targets[0].dir.join("a")).unwrap(), "offline");
}

#[test]
fn changed_generation_keeps_the_original_request_without_replaying_it() {
    let Some((one, _two, proxy, _)) = lossy_pair() else { return };
    one.write("a", "mine");
    proxy.lose("/snapshots");
    assert!(matches!(one.sync(), Status::Offline { .. }));
    let request = one.pending().unwrap();
    let before = proxy.posts("/snapshots");
    let key = format!("history:{}", one.game);
    let original = one.engine.store.setting(&key).unwrap().unwrap();
    let history = json!({"generation":Uuid::new_v4().to_string(), "revision":1, "latest":one.latest()});
    one.engine.store.set_setting(&key, &history.to_string()).unwrap();
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
    assert_eq!(one.pending(), Some(request));
    assert_eq!(proxy.posts("/snapshots"), before);
    // 恢復連線到舊 NAS 也不能自動解鎖曾經分岔的請求。
    one.engine.store.set_setting(&key, &original).unwrap();
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
    assert_eq!(proxy.posts("/snapshots"), before);
    let plan = one.engine.preview_history(&one.game).unwrap();
    assert_eq!(one.engine.choose_history(&one.game, &plan.token, false).unwrap(), Status::Synced);
    assert_eq!(one.versions(), 2);
}

#[test]
fn confirmed_swap_rearms_the_warning_after_a_verified_full_backup() {
    let Some((one, two)) = pair() else { return };
    let disk = tempfile::tempdir().unwrap();
    let root = backup_location::folder_for(disk.path());
    let offline = disk.path().join("unplugged");
    backup_location::set_root(&two.engine.store, &root).unwrap();
    let game = &two.game;
    two.engine.set_deferred(game, true).unwrap();
    fs::rename(&root, &offline).unwrap();
    two.write("a", "local progress");
    assert!(two.engine.sync_background(game).is_err());
    assert!(two.engine.take_backup_reminder(game).unwrap());

    one.write("a", "remote progress");
    assert_eq!(one.sync(), Status::Synced);
    fs::rename(&offline, &root).unwrap();
    two.engine.set_deferred(game, false).unwrap();
    assert!(two.engine.progress_backup_failed(game).unwrap(), "解除暫停不代表備份成功");
    let id = one.latest();
    let preview = two.engine.preview(game, &Source::Snapshot { id: id.clone() }).unwrap();
    two.engine.choose(game, &["save".into()], true, &id, &preview.token).unwrap();
    let copy = two.engine.store.backups(game).unwrap().remove(0);
    backup_location::verify(&copy).unwrap();
    assert_eq!(fs::read(copy.targets[0].dir.join("a")).unwrap(), b"local progress");
    assert!(!two.engine.progress_backup_failed(game).unwrap());

    two.engine.set_deferred(game, true).unwrap();
    fs::rename(&root, &offline).unwrap();
    two.write("a", "new progress");
    assert!(two.engine.sync_background(game).is_err());
    assert!(two.engine.take_backup_reminder(game).unwrap());
}

#[test]
fn external_backups_are_used_for_downloads_and_block_on_disconnect() {
    let Some((one, two)) = pair() else { return };
    let disk = tempfile::tempdir().unwrap();
    let root = backup_location::folder_for(disk.path());
    backup_location::set_root(&two.engine.store, &root).unwrap();
    one.write("a", "two");
    assert_eq!(one.sync(), Status::Synced);
    assert_eq!(two.sync(), Status::Synced);
    let backup = two.engine.store.backups(&two.game).unwrap().remove(0);
    assert!(backup.targets[0].dir.starts_with(&root));
    backup_location::verify(&backup).unwrap();
    fs::rename(&root, disk.path().join("unplugged")).unwrap();
    one.write("a", "three");
    assert_eq!(one.sync(), Status::Synced);
    let id = one.latest();
    let preview = two.engine.preview(&two.game, &Source::Snapshot { id: id.clone() }).unwrap();
    assert!(two.engine.choose(&two.game, &["save".into()], true, &id, &preview.token).is_err());
    assert_eq!(two.read("a"), "two");
    assert!(!root.exists());
}

#[test]
fn generation_changed_while_waiting_stops_upload_and_swap() {
    for upload in [true, false] {
        let Some((mut one, two, proxy, _)) = lossy_pair() else { return };
        let rollback = proxy.rollback.clone();
        one.engine = one.engine.with_wait(move |_| rollback.store(true, Ordering::SeqCst));
        if upload {
            one.write("a", "mine");
            assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
            assert_eq!(two.versions(), 1);
        } else {
            two.write("a", "theirs");
            assert_eq!(two.sync(), Status::Synced);
            let id = two.latest();
            let seen = one.engine.preview(&one.game, &Source::Snapshot { id: id.clone() }).unwrap();
            assert!(one.engine.choose(&one.game, &["save".into()], true, &id, &seen.token).is_err());
            assert_eq!(one.read("a"), "1");
        }
    }
}

#[test]
fn completed_snapshot_with_missing_blob_is_not_a_recoverable_copy() {
    let Some((one, two, proxy, _)) = lossy_pair() else { return };
    for value in ["v2", "v3"] {
        two.write("a", value);
        assert_eq!(two.sync(), Status::Synced);
        assert_eq!(one.sync(), Status::Synced);
    }
    one.engine.store.set_options(&one.game, true, 1).unwrap();
    let candidates = || savehub_core::backup_location::expired(&one.engine.store, &one.engine.api, &one.game).unwrap();
    assert_eq!(candidates().len(), 1);
    proxy.missing_file.store(true, Ordering::SeqCst);
    assert!(candidates().is_empty());
}

#[test]
fn backups_follow_the_configured_location_and_stop_downloads_when_offline() {
    let Some((one, two)) = pair() else { return };
    let (root, away) = (two.dir.path().join("disk"), two.dir.path().join("unplugged"));
    backup_location::set_root(&two.engine.store, &root).unwrap();
    one.write("a", "v2");
    one.sync();
    assert_eq!(two.sync(), Status::Synced);
    let backup = two.engine.store.backups(&two.game).unwrap().remove(0);
    assert_eq!(backup.targets[0].dir, root.join(&backup.id).join("target-save"));
    assert!(!two.path(".savehub/backups").exists());

    // 磁碟離線：不下載、不換檔，但仍可上傳
    fs::rename(&root, &away).unwrap();
    one.write("a", "v3");
    one.sync();
    assert!(matches!(two.engine.sync(&two.game).unwrap(), Status::Error { .. }));
    assert_eq!(two.read("a"), "v2");
    assert!(!two.path(".savehub/staging/target-save").exists(), "應在下載前停止");
    fs::rename(&away, &root).unwrap();
    assert_eq!(two.sync(), Status::Synced);
    assert_eq!(two.read("a"), "v3");
    fs::rename(&root, &away).unwrap();
    two.write("a", "v4");
    assert_eq!(two.sync(), Status::Synced);
    fs::rename(&away, &root).unwrap();

    let source = Source::Backup { id: backup.id };
    let token = two.engine.preview(&two.game, &source).unwrap().token;
    two.engine.restore(&two.game, &source, &token).unwrap();
    assert_eq!(two.read("a"), "1");
    let inner = root.join("inner");
    fs::create_dir(&inner).unwrap();
    let added = two.engine.add_target(&two.game, "other", Kind::Directory, inner.to_str().unwrap());
    assert!(added.is_err(), "同步目標不可放進備份位置");
}

#[test]
fn unsynced_progress_outlives_the_backup_limit() {
    let Some((one, _two)) = pair() else { return };
    one.engine.store.set_options(&one.game, true, 1).unwrap();
    let first = Source::Snapshot { id: one.latest() };
    one.write("a", "only here");
    let restore = || {
        let token = one.engine.preview(&one.game, &first).unwrap().token;
        one.engine.restore(&one.game, &first, &token).unwrap();
    };
    restore();
    let unique = one.engine.store.backups(&one.game).unwrap().remove(0);
    for text in ["x", "y"] {
        one.write("a", text);
        restore();
    }
    let kept = one.engine.store.backups(&one.game).unwrap();
    assert!(kept.iter().any(|b| b.id == unique.id));
    assert_eq!(fs::read_to_string(unique.targets[0].dir.join("a")).unwrap(), "only here");
}

#[test]
fn history_choice_never_silently_clears_remote_or_discards_unresolved_request() {
    let Some((one, _two, proxy, _)) = lossy_pair() else { return };
    one.write("a", "mine");
    proxy.lose("/snapshots");
    assert!(matches!(one.sync(), Status::Offline { .. }));
    let request = one.pending();
    fs::remove_file(one.path("a")).unwrap();
    let key = format!("history:{}", one.game);
    let marker = json!({"generation":Uuid::new_v4().to_string(), "revision":1, "latest":one.latest()});
    one.engine.store.set_setting(&key, &marker.to_string()).unwrap();
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
    let plan = one.engine.preview_history(&one.game).unwrap();
    let Status::ConfirmEmpty { token, .. } = one.engine.choose_history(&one.game, &plan.token, false).unwrap() else {
        panic!("清空遠端前應要求另行確認")
    };
    assert_eq!(one.versions(), 1);
    assert_eq!(one.pending(), request);
    assert_eq!(one.engine.sync_confirm_empty(&one.game, &token).unwrap(), Status::Synced);
    assert_eq!(one.versions(), 2);
}

#[test]
fn temporary_write_during_scan_does_not_release_restored_progress() {
    let Some((mut one, _two)) = pair() else { return };
    let source = Source::Snapshot { id: one.latest() };
    one.write("a", "latest");
    assert_eq!(one.sync(), Status::Synced);
    let seen = one.engine.preview(&one.game, &source).unwrap();
    assert_eq!(one.engine.restore(&one.game, &source, &seen.token).unwrap(), Status::Held);
    one.write("temp", "writing");
    let temp = one.path("temp");
    one.engine = one.engine.with_wait(move |_| { let _ = fs::remove_file(&temp); });
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::Held);
    assert_eq!(one.versions(), 2);
    assert_eq!(one.read("a"), "1");
}

#[test]
fn deferred_choice_survives_restart_without_replaying_pending_uploads() {
    let Some((mut one, _two, proxy, through)) = lossy_pair() else { return };
    one.write("a", "unconfirmed");
    proxy.lose("/snapshots");
    assert!(matches!(one.sync(), Status::Offline { .. }));
    let pending = one.pending().unwrap();
    let before = proxy.posts("/snapshots");
    one.engine.set_deferred(&one.game, true).unwrap();
    one.restart(&through);
    one.write("a", "later");
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::Held);
    assert_eq!(one.engine.sync_repair(&one.game).unwrap(), Status::Held);
    assert_eq!(one.pending(), Some(pending));
    assert_eq!(proxy.posts("/snapshots"), before);
    assert_eq!(one.read("a"), "later");
    assert!(!one.engine.store.backups(&one.game).unwrap().is_empty());
}

#[test]
fn deferred_choice_requires_fresh_comparison_and_keeps_remote_changes_staged() {
    let Some((one, two)) = pair() else { return };
    let key = format!("deferred:{}", one.game);
    one.engine.set_deferred(&one.game, true).unwrap();
    two.write("a", "remote");
    assert_eq!(two.sync(), Status::Synced);
    let base = one.engine.store.game(&one.game).unwrap().base_id;
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::Held);
    let id = two.latest();
    let compare = || one.engine.preview(&one.game, &Source::Snapshot { id: id.clone() }).unwrap();
    let stale = compare();
    one.write("a", "local");
    let select = |seen: &str| one.engine.choose(&one.game, &["save".into()], true, &id, seen);
    assert!(select(&stale.token).is_err());
    assert_eq!(one.engine.store.setting(&key).unwrap().as_deref(), Some("true"));
    assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, base);
    assert_eq!(one.read("a"), "local");
    assert_eq!(select(&compare().token).unwrap(), Status::Synced);
    assert_eq!(one.read("a"), "remote");
    assert_eq!(one.engine.store.setting(&key).unwrap().as_deref(), Some("false"));
}

#[test]
fn library_activity_counts_manual_play_only_and_keeps_last_success_after_restart() {
    let Some(user) = user() else { return };
    let (mut one, two) = pair_of(&user, &user);
    let time = |d: &Device, key: &str| d.engine.store.setting(&format!("{key}:{}", d.game)).unwrap();
    let compared = time(&one, "last-compared");
    assert_eq!(one.engine.store.library_counts(&one.game).unwrap(), (1, 0));
    assert!(compared.is_some());
    let plan = one.engine.preview_play(&one.game).unwrap();
    assert_eq!(time(&one, "last-played"), None);
    let session = one.engine.start_play(&one.game, &plan.token, false).unwrap();
    one.restart(&user);
    assert!(matches!(one.engine.sync(&one.game).unwrap(), Status::Playing { .. }));
    assert_eq!(time(&one, "last-compared"), compared);
    assert_eq!(time(&one, "last-played"), Some(session.started_at.to_string()));
    assert_eq!(time(&two, "last-played"), None);
    one.engine.end_play(&one.game).unwrap();
    assert_eq!(time(&one, "last-played"), Some(session.started_at.to_string()));
}

#[test]
fn resolving_a_conflict_does_not_resume_deferred_downloads_before_confirmation() {
    let Some((one, two)) = pair() else { return };
    one.write("a", "from one");
    two.write("a", "from two");
    assert_eq!(one.sync(), Status::Synced);
    let Status::Conflict { conflict_id } = two.sync() else { panic!("應為衝突") };
    let id = one.latest();
    let base = two.engine.store.game(&two.game).unwrap().base_id;
    two.engine.set_deferred(&two.game, true).unwrap();
    one.engine.set_deferred(&one.game, true).unwrap();
    two.engine.resolve(&two.game, &conflict_id, false, &id).unwrap();
    assert!(two.engine.deferred(&two.game).unwrap());
    assert_eq!(two.engine.sync(&two.game).unwrap(), Status::Held);
    assert_eq!(two.read("a"), "from two");
    assert_eq!(two.engine.store.game(&two.game).unwrap().base_id, base);
    let preview = two.engine.preview(&two.game, &Source::Snapshot { id: id.clone() }).unwrap();
    two.engine.choose(&two.game, &["save".into()], true, &id, &preview.token).unwrap();
    assert_eq!(two.read("a"), "from one");
    assert!(!two.engine.deferred(&two.game).unwrap());
    assert!(one.engine.deferred(&one.game).unwrap());
}

#[test]
#[ignore = "隔離 API 遊玩續租量測，包含實際的 10 秒和 2 秒穩定性等待"]
fn play_backup_workload() {
    let (mut one, two) = pair().expect("須設定 SAVEHUB_TEST_URL");
    let base = one.latest();
    let preview = one.engine.preview_play(&one.game).unwrap();
    let active = one.engine.start_play(&one.game, &preview.token, false).unwrap();
    assert!(active.revision.is_some());
    let slot = one.path("a");
    let write = |value| fs::write(&slot, vec![value; 1024 * 1024]).unwrap();
    let writing = Arc::new(AtomicBool::new(false));
    let change = writing.clone();
    let path = slot.clone();
    one.engine = one.engine.with_wait(move |delay| {
        if change.swap(false, Ordering::SeqCst) {
            fs::write(&path, vec![3; 1024 * 1024]).unwrap();
        }
        thread::sleep(delay);
    });
    let renew = || one.engine.renew_play(&one.game);
    write(1);
    measurement::measure("first play backup", renew).unwrap();
    measurement::measure("unchanged play backup", renew).unwrap();
    write(2);
    writing.store(true, Ordering::SeqCst);
    assert!(matches!(measurement::measure("game still writing", renew), Err(Error::LocalChanged)));
    assert_eq!(one.engine.store.backups(&one.game).unwrap().len(), 1);
    measurement::measure("next stable play backup", renew).unwrap();
    let copies = one.engine.store.backups(&one.game).unwrap();
    assert_eq!(copies.len(), 2);
    for (copy, value) in copies.iter().zip([3, 1]) {
        backup_location::verify(copy).unwrap();
        assert!(fs::read(copy.targets[0].dir.join("a")).unwrap() == vec![value; 1024 * 1024]);
    }
    assert!(fs::read(slot).unwrap() == vec![3; 1024 * 1024]);
    assert!(one.engine.playing(&one.game).unwrap().is_some());
    assert_eq!(two.latest(), base);
    assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base));
}

#[test]
fn play_backup_retention_does_not_fetch_or_rely_on_the_nas() {
    let Some((one, _two)) = pair() else { return };
    one.engine.store.set_options(&one.game, true, 1).unwrap();
    let preview = one.engine.preview_play(&one.game).unwrap();
    one.engine.start_play(&one.game, &preview.token, false).unwrap();
    one.engine.renew_play(&one.game).unwrap();
    let first = one.engine.store.backups(&one.game).unwrap().remove(0);
    one.write("a", "during play");
    one.engine.renew_play(&one.game).unwrap();
    let backups = one.engine.store.backups(&one.game).unwrap();
    assert!(backups.iter().any(|b| b.id == first.id), "遊玩中只依本機副本輪替，不應連 NAS 下載驗證");
    assert_eq!(one.read("a"), "during play");
}

/// 走真正的 API 與 blob 串流，測試裝置只略過存檔穩定性等待。
#[test]
fn background_limit_paces_upload_and_staging_without_replacing_the_save() {
    let Some((one, two)) = pair() else { return };
    for device in [&one, &two] {
        device.engine.store.set_setting("background_kib", "128").unwrap();
    }
    let payload = Uuid::new_v4().simple().to_string().repeat(8192);
    one.write("a", &payload);
    let start = std::time::Instant::now();
    assert_eq!(one.engine.sync_background(&one.game).unwrap(), Status::Synced);
    let upload = start.elapsed();
    let start = std::time::Instant::now();
    assert!(matches!(two.engine.sync_background(&two.game).unwrap(), Status::Staged { .. }));
    let download = start.elapsed();
    eprintln!("256 KiB at 128 KiB/s: upload {upload:?}, staging {download:?}");
    assert!(upload >= Duration::from_secs(2));
    assert!(download >= Duration::from_secs(2));
    assert_eq!(two.read("a"), "1");
    let staged = two.path(".savehub/staging/target-save").join(hash_bytes(payload.as_bytes()));
    assert_eq!(fs::read_to_string(staged).unwrap(), payload);
}

#[test]
fn stale_preview_cannot_replace_a_rebound_directory_with_identical_content() {
    let Some((one, two)) = pair() else { return };
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    let latest = one.latest();
    let source = Source::Snapshot { id: latest.clone() };
    let preview = two.engine.preview(&two.game, &source).unwrap();
    let moved = two.dir.path().join("moved");
    fs::create_dir(&moved).unwrap();
    fs::write(moved.join("a"), "1").unwrap();
    let target = two.engine.api.targets(&two.game).unwrap().remove(0);
    two.engine.bind(&two.game, &target, moved.to_str().unwrap()).unwrap();
    let result = two.engine.choose(&two.game, &["save".into()], true, &latest, &preview.token);
    assert_eq!(fs::read_to_string(moved.join("a")).unwrap(), "1");
    assert!(matches!(result, Err(Error::LocalChanged)));
    assert!(matches!(two.engine.restore(&two.game, &source, &preview.token), Err(Error::LocalChanged)));
    assert_eq!(two.read("a"), "1");
}

#[test]
fn stale_preview_does_not_restore_an_unseen_remote_file_after_rules_change() {
    let Some((one, two)) = pair() else { return };
    one.write("hidden.txt", "remote");
    assert_eq!(one.sync(), Status::Synced);
    let source = Source::Snapshot { id: one.latest() };
    one.exclude(&["*.txt"]);
    let preview = two.engine.preview(&two.game, &source).unwrap();
    assert!(preview.targets["save"].added.is_empty());
    one.exclude(&[]);
    let result = two.engine.restore(&two.game, &source, &preview.token);
    assert!(!two.path("hidden.txt").exists());
    assert!(matches!(result, Err(Error::LocalChanged)));
}

#[test]
fn stale_preview_cannot_approve_a_new_empty_target() {
    let Some((one, _)) = pair() else { return };
    let before = one.engine.preview_current(&one.game).unwrap();
    let empty = one.dir.path().join("empty");
    fs::create_dir(&empty).unwrap();
    one.engine.add_target(&one.game, "other", Kind::Directory, empty.to_str().unwrap()).unwrap();
    let after = one.engine.preview_current(&one.game).unwrap();
    assert_ne!(before.token, after.token);
}

#[test]
fn stale_preview_cannot_be_reused_for_a_different_snapshot() {
    let Some((one, _)) = pair() else { return };
    let first = Source::Snapshot { id: one.latest() };
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    let second = Source::Snapshot { id: one.latest() };
    let seen = one.engine.preview(&one.game, &second).unwrap();
    let result = one.engine.restore(&one.game, &first, &seen.token);
    assert_eq!(one.read("a"), "2");
    assert!(matches!(result, Err(Error::LocalChanged)));
}

#[test]
fn archived_generation_change_stays_blocked_after_switching_back() {
    let Some((one, two, proxy, _)) = lossy_pair() else { return };
    let first = one.latest();
    one.write("a", "2");
    assert_eq!(one.sync(), Status::Synced);
    let latest = one.latest();
    proxy.lose("/publish");
    assert!(one.engine.publish(&one.game, &first, &latest).is_err());
    let before = proxy.posts("/publish");
    let key = format!("history:{}", one.game);
    let original = one.engine.store.setting(&key).unwrap().unwrap();
    let changed = json!({"generation":Uuid::new_v4().to_string(), "revision":1, "latest":latest});
    one.engine.store.set_setting(&key, &changed.to_string()).unwrap();
    two.engine.set_archived(&two.game, true).unwrap();
    assert!(matches!(one.sync(), Status::Archived { .. }));
    assert!(one.engine.publish(&one.game, &first, &latest).is_err());
    assert_eq!(proxy.posts("/publish").len(), before.len());
    one.engine.store.set_setting(&key, &original).unwrap();
    two.engine.set_archived(&two.game, false).unwrap();
    assert_eq!(one.sync(), Status::HistoryChanged);
    assert_eq!(one.engine.store.game(&one.game).unwrap().publishing, Some((first, latest)));
    assert_eq!(one.read("a"), "2");
}

#[test]
fn archived_conflict_is_rejected_before_sending_a_resolution() {
    let Some((one, two, proxy, _)) = lossy_pair() else { return };
    one.write("a", "one");
    two.write("a", "two");
    assert_eq!(one.sync(), Status::Synced);
    let Status::Conflict { conflict_id } = two.sync() else { panic!("應為衝突") };
    let latest = one.latest();
    two.engine.set_archived(&two.game, true).unwrap();
    assert_eq!(one.engine.resolve(&one.game, &conflict_id, false, &latest).unwrap_err().code(), "game_archived");
    assert!(proxy.posts("/resolve").is_empty());
}

#[test]
fn comparing_backups_only_reads_latest_once_and_never_replays_or_advances() {
    let Some((one, _, proxy, _)) = lossy_pair() else { return };
    one.engine.set_deferred(&one.game, true).unwrap();
    for text in ["1", "2", "3"] {
        one.write("a", text);
        assert_eq!(one.engine.sync(&one.game).unwrap(), Status::Held);
    }
    let backups = one.engine.store.backups(&one.game).unwrap();
    assert_eq!(backups.len(), 3);
    fs::write(backups[0].targets[0].dir.join("a"), "x").unwrap();
    let base = one.engine.store.game(&one.game).unwrap().base_id.unwrap();
    let (request, files) = one.create_request(&base);
    let pending = Pending::Create { request, files };
    one.engine.store.set_pending(&one.game, Some(&pending)).unwrap();
    let posts = proxy.posts("/snapshots");
    let reads = proxy.latest_reads.load(Ordering::SeqCst);
    let comparison = one.engine.compare_backups(&one.game).unwrap();
    assert_eq!(comparison[&backups[0].id], None);
    assert_eq!(comparison[&backups[1].id], Some(false));
    assert_eq!(comparison[&backups[2].id], Some(true));
    assert_eq!(proxy.latest_reads.load(Ordering::SeqCst), reads + 1);
    assert_eq!(one.pending(), Some(pending));
    assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base));
    assert_eq!(proxy.posts("/snapshots"), posts);
    assert!(one.engine.deferred(&one.game).unwrap());
    assert_eq!(one.read("a"), "3");
    assert_eq!(one.engine.store.backups(&one.game).unwrap().len(), 3);
}

#[test]
fn comparing_backups_while_playing_makes_no_remote_request() {
    let Some((one, _, proxy, _)) = lossy_pair() else { return };
    let plan = one.engine.preview_play(&one.game).unwrap();
    one.engine.start_play(&one.game, &plan.token, false).unwrap();
    let reads = proxy.latest_reads.load(Ordering::SeqCst);
    assert!(one.engine.compare_backups(&one.game).is_err());
    assert_eq!(proxy.latest_reads.load(Ordering::SeqCst), reads);
}

#[test]
fn polling_archived_game_keeps_an_unanswered_request_blocked_after_switching_back() {
    let Some((mut one, two, proxy, user)) = lossy_pair() else { return };
    one.write("a", "mine");
    proxy.lose("/snapshots");
    assert!(matches!(one.sync(), Status::Offline { .. }));
    let pending = one.pending().unwrap();
    let posts = proxy.posts("/snapshots");
    two.engine.set_archived(&two.game, true).unwrap();
    proxy.rollback.store(true, Ordering::SeqCst);
    let gets = proxy.gets.load(Ordering::SeqCst);
    assert!(one.engine.poll_games().unwrap()[0].is_archived());
    assert_eq!(proxy.gets.load(Ordering::SeqCst), gets + 1);
    proxy.rollback.store(false, Ordering::SeqCst);
    two.engine.set_archived(&two.game, false).unwrap();
    one.restart(&user);
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
    assert_eq!(proxy.posts("/snapshots"), posts);
    assert_eq!(one.pending(), Some(pending));
    assert_eq!(one.read("a"), "mine");
    let plan = one.engine.preview_history(&one.game).unwrap();
    assert_eq!(one.engine.choose_history(&one.game, &plan.token, false).unwrap(), Status::Synced);
}

#[test]
fn polling_revision_rollback_stays_blocked_even_after_the_revision_recovers() {
    let Some((one, _)) = pair() else { return };
    let key = format!("history:{}", one.game);
    let original = one.engine.store.setting(&key).unwrap().unwrap();
    let mut marker: serde_json::Value = serde_json::from_str(&original).unwrap();
    marker["revision"] = json!(2);
    one.engine.store.set_setting(&key, &marker.to_string()).unwrap();
    one.engine.poll_games().unwrap();
    one.engine.store.set_setting(&key, &original).unwrap();
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
}

fn poll_while_revision_advances(rollback: bool, expected: Status) {
    let Some((one, _, proxy, _)) = lossy_pair() else { return };
    let key = format!("history:{}", one.game);
    let original = one.engine.store.setting(&key).unwrap().unwrap();
    let mut advanced: serde_json::Value = serde_json::from_str(&original).unwrap();
    advanced["revision"] = json!(2);
    let store = Store::open(&one.dir.path().join("client.db")).unwrap();
    let new = advanced.to_string();
    let update_key = key.clone();
    *proxy.list_hook.lock().unwrap() = Some(Box::new(move || {
        store.set_setting(&update_key, &new).unwrap();
    }));
    proxy.rollback.store(rollback, Ordering::SeqCst);
    one.engine.poll_games().unwrap();
    proxy.rollback.store(false, Ordering::SeqCst);
    assert_eq!(one.engine.store.setting(&key).unwrap().unwrap(), advanced.to_string());
    one.engine.store.set_setting(&key, &original).unwrap();
    assert_eq!(one.engine.sync(&one.game).unwrap(), expected);
}

#[test]
fn polling_a_slow_list_does_not_flag_a_revision_advanced_while_waiting() {
    poll_while_revision_advances(false, Status::Synced);
}

#[test]
fn polling_a_different_generation_is_still_unsafe_if_revision_advanced_while_waiting() {
    poll_while_revision_advances(true, Status::HistoryChanged);
}

#[test]
fn protected_path_survives_remote_deletion_while_playing() {
    let Some((one, two)) = pair() else { return };
    let preview = one.engine.preview_play(&one.game).unwrap();
    one.engine.start_play(&one.game, &preview.token, false).unwrap();
    two.engine.api.delete_game(&two.game).unwrap();
    let other = one.engine.api.create_game("other").unwrap().id;
    one.write("a", "unsaved");
    assert!(one.engine.add_target(&other, "save", Kind::Directory, &one.save_dir()).is_err());
    assert_eq!(one.engine.store.paths(&one.game).unwrap().len(), 1);
    one.engine.renew_play(&one.game).unwrap();
    assert_eq!(one.engine.store.backups(&one.game).unwrap().len(), 1);
    assert_eq!(one.read("a"), "unsaved");
}

#[test]
fn protected_path_survives_remote_deletion_while_waiting_for_recovery_choice() {
    let Some((one, two)) = pair() else { return };
    let journal = restore::Journal {
        targets: vec![],
        backup_id: "original".into(),
        paused: Some("original".into()),
    };
    one.engine.store.set_journal(&one.game, Some(&journal)).unwrap();
    two.engine.api.delete_game(&two.game).unwrap();
    let other = one.engine.api.create_game("other").unwrap().id;
    assert!(one.engine.add_target(&other, "save", Kind::Directory, &one.save_dir()).is_err());
    assert_eq!(one.engine.store.paths(&one.game).unwrap().len(), 1);
    assert!(one.engine.store.game(&one.game).unwrap().journal.is_some());
}

#[cfg(unix)]
#[test]
fn alias_path_cannot_be_bound_to_a_second_game() {
    let Some((one, _)) = pair() else { return };
    let other = one.engine.api.create_game("other").unwrap().id;
    let alias = one.dir.path().join("alias");
    std::os::unix::fs::symlink(one.dir.path(), &alias).unwrap();
    let save = alias.join("save");
    for (kind, path) in [(Kind::Directory, save.clone()), (Kind::File, save.join("missing"))] {
        assert!(one.engine.add_target(&other, "second", kind, path.to_str().unwrap()).is_err());
    }
    assert!(one.engine.api.targets(&other).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn alias_path_from_an_older_binding_must_not_be_restored_during_play() {
    let Some((one, _)) = pair() else { return };
    let alias = one.dir.path().join("alias");
    std::os::unix::fs::symlink(one.dir.path(), &alias).unwrap();
    let preview = one.engine.preview_play(&one.game).unwrap();
    one.engine.start_play(&one.game, &preview.token, false).unwrap();
    let path = alias.join("save");
    let target = json!({
        "id": "target", "key": "save", "kind": "directory", "includePatterns": [], "excludePatterns": [],
    });
    one.engine.store.set_path("other", "target", path.to_str().unwrap(), &target.to_string()).unwrap();
    crash_after_swap(&one.engine.store, "other", &path, &[("a", "playing")]);
    assert!(one.engine.recover_confirmed("other").is_err());
    assert_eq!(one.read("a"), "playing");
    assert!(one.engine.store.game("other").unwrap().journal.is_some());
}

#[cfg(unix)]
#[test]
fn alias_path_switched_after_binding_must_not_upload_another_games_progress() {
    let Some((one, _)) = pair() else { return };
    let other = one.engine.api.create_game("other").unwrap().id;
    let alias = one.dir.path().join("alias");
    let save = alias.join("save");
    fs::create_dir_all(&save).unwrap();
    fs::write(save.join("a"), "other").unwrap();
    one.engine.add_target(&other, "second", Kind::Directory, save.to_str().unwrap()).unwrap();
    assert_eq!(one.engine.sync(&other).unwrap(), Status::Synced);
    let old = one.engine.api.game(&other).unwrap().latest.unwrap().id;
    let preview = one.engine.preview_play(&one.game).unwrap();
    one.engine.start_play(&one.game, &preview.token, false).unwrap();
    fs::rename(&alias, one.dir.path().join("previous")).unwrap();
    std::os::unix::fs::symlink(one.dir.path(), &alias).unwrap();
    one.write("a", "private progress");
    let status = one.engine.sync_background(&other).unwrap();
    assert_eq!(one.engine.api.game(&other).unwrap().latest.unwrap().id, old);
    assert!(matches!(status, Status::Error { .. }));
    assert_eq!(one.read("a"), "private progress");
    one.engine.set_deferred(&other, true).unwrap();
    let held = one.engine.sync_background(&other);
    assert!(one.engine.store.backups(&other).unwrap().is_empty());
    assert!(held.is_err());
    assert!(one.engine.preview_play(&other).is_err());
}

#[test]
fn polling_remembers_the_highest_revision_without_advancing_the_base() {
    for same_revision in [false, true] {
        let Some((mut one, two, proxy, user)) = lossy_pair() else { return };
        let base = one.latest();
        one.write("a", "unsent");
        proxy.lose("/snapshots");
        assert!(matches!(one.sync(), Status::Offline { .. }));
        let pending = one.pending().unwrap();
        let posts = proxy.posts("/snapshots");
        two.write("a", "other");
        assert_eq!(two.sync(), Status::Synced);
        proxy.advanced_list.store(true, Ordering::SeqCst);
        one.engine.poll_games().unwrap();
        assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base.clone()));
        assert_ne!(one.engine.status(&one.game), Some(Status::HistoryChanged));
        one.restart(&user);
        proxy.advanced_list.store(false, Ordering::SeqCst);
        if same_revision {
            two.write("a", "different version at revision 3");
            assert_eq!(two.sync(), Status::Synced);
        }
        one.engine.poll_games().unwrap();
        assert_eq!(one.engine.status(&one.game), Some(Status::HistoryChanged));
        assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
        assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base));
        assert_eq!(one.pending(), Some(pending));
        assert_eq!(proxy.posts("/snapshots"), posts);
    }
}

#[test]
fn polling_alarm_during_stability_wait_stops_the_in_flight_write() {
    for upload in [true, false] {
        let Some((mut one, two)) = pair() else { return };
        let store = Store::open(&one.dir.path().join("client.db")).unwrap();
        let key = format!("review-history:{}", one.game);
        let base = one.latest();
        // 模擬輪詢從另一個請求看到 NAS 回退。寫入前重查時連回原伺服器。
        one.engine = one.engine.with_wait(move |_| store.set_setting(&key, "true").unwrap());
        if upload {
            one.write("a", "mine");
            let status = one.engine.sync(&one.game).unwrap();
            assert_eq!(two.latest(), base);
            assert_eq!(status, Status::HistoryChanged);
            assert_eq!(one.read("a"), "mine");
        } else {
            two.write("a", "theirs");
            assert_eq!(two.sync(), Status::Synced);
            let id = two.latest();
            let seen = one.engine.preview(&one.game, &Source::Snapshot { id: id.clone() }).unwrap();
            let result = one.engine.choose(&one.game, &["save".into()], true, &id, &seen.token);
            assert_eq!(one.read("a"), "1");
            assert!(result.is_err() || result.unwrap() == Status::HistoryChanged);
        }
        assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base));
    }
}

#[test]
fn ordinary_upload_stops_between_chunks_if_generation_changes() {
    let Some((one, _, proxy, _)) = lossy_pair() else { return };
    let base = one.latest();
    let before = proxy.puts.load(Ordering::SeqCst);
    let completed = proxy.posts("/complete");
    // 超過整合測試的單段上限，使用每輪不同的內容以免伺服器去重。
    let data = one.game.repeat((1 << 20) / one.game.len() + 1);
    one.write("a", &data);
    proxy.rollback_on_put.store(true, Ordering::SeqCst);
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
    assert_eq!(proxy.puts.load(Ordering::SeqCst), before + 1);
    assert_eq!(proxy.posts("/complete"), completed);
    assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base));
    assert_eq!(one.read("a"), data);
}

#[test]
fn local_play_actions_after_remote_deletion_never_contact_the_server() {
    let Some((mut one, two, proxy, user)) = lossy_pair() else { return };
    let base = one.latest();
    let preview = one.engine.preview_play(&one.game).unwrap();
    one.engine.start_play(&one.game, &preview.token, false).unwrap();
    two.engine.api.delete_game(&two.game).unwrap();
    let posts = proxy.posts("");
    let reads = proxy.gets.load(Ordering::SeqCst);
    one.write("a", "in progress");
    one.engine.backup_play_local(&one.game).unwrap();
    assert!(one.engine.playing(&one.game).unwrap().is_some());
    one.write("a", "last save");
    one.engine.end_play_local(&one.game).unwrap();
    assert!(one.engine.playing(&one.game).unwrap().is_none());
    assert_eq!(one.engine.store.backups(&one.game).unwrap().len(), 2);
    assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base));
    assert_eq!(one.read("a"), "last save");
    assert!(one.engine.end_play_local(&one.game).is_err());
    assert!(one.engine.backup_play_local(&one.game).is_err());
    assert_eq!(proxy.posts(""), posts);
    assert_eq!(proxy.gets.load(Ordering::SeqCst), reads);
    two.engine.api.restore_game(&two.game).unwrap();
    one.restart(&user);
    assert!(one.engine.deferred(&one.game).unwrap());
    assert_eq!(one.engine.sync_background(&one.game).unwrap(), Status::Held);
    assert_eq!(one.latest(), two.latest());
    assert_eq!(one.versions(), 1);
    assert_eq!(one.read("a"), "last save");
}

#[test]
fn nas_history_seen_in_play_preview_stays_blocked_when_original_returns() {
    let Some((one, _, proxy, _)) = lossy_pair() else { return };
    let sent = proxy.posts("/snapshots");
    proxy.rollback.store(true, Ordering::SeqCst);
    let plan = one.engine.preview_play(&one.game).unwrap();
    one.engine.start_play(&one.game, &plan.token, false).unwrap();
    one.write("a", "unsent");
    proxy.rollback.store(false, Ordering::SeqCst);
    assert_eq!(one.engine.end_play(&one.game).unwrap(), Status::HistoryChanged);
    assert_eq!(proxy.posts("/snapshots"), sent);
    assert_eq!(one.read("a"), "unsent");
}

#[test]
fn nas_history_invalid_type_in_poll_blocks_replay_after_restart() {
    let Some((mut one, _, proxy, user)) = lossy_pair() else { return };
    one.write("a", "unsent");
    proxy.lose("/snapshots");
    assert!(matches!(one.sync(), Status::Offline { .. }));
    let pending = one.pending().unwrap();
    let sent = proxy.posts("/snapshots");
    proxy.bad_generation.store(true, Ordering::SeqCst);
    let _ = one.engine.poll_games();
    proxy.bad_generation.store(false, Ordering::SeqCst);
    one.restart(&user);
    assert_eq!(one.engine.sync(&one.game).unwrap(), Status::HistoryChanged);
    assert_eq!(one.pending(), Some(pending));
    assert_eq!(proxy.posts("/snapshots"), sent);
}

#[cfg(unix)]
#[test]
fn alias_switch_during_confirmation_does_not_install_into_an_unbound_folder() {
    for during_wait in [false, true] {
        let Some((one, mut two)) = pair() else { return };
        let latest = one.latest();
        let alias = two.dir.path().join("alias");
        let new = two.dir.path().join("other");
        fs::create_dir_all(new.join("save")).unwrap();
        fs::remove_file(two.path("a")).unwrap();
        std::os::unix::fs::symlink(two.dir.path(), &alias).unwrap();
        let target = two.engine.api.targets(&two.game).unwrap().remove(0);
        two.engine.bind(&two.game, &target, alias.join("save").to_str().unwrap()).unwrap();
        let path = new.join("save/a");
        let redirect = move || {
            fs::remove_file(&alias).unwrap();
            std::os::unix::fs::symlink(&new, &alias).unwrap();
        };
        let result = if during_wait {
            let source = Source::Snapshot { id: latest.clone() };
            let preview = two.engine.preview(&two.game, &source).unwrap();
            two.engine = two.engine.with_wait(move |_| redirect());
            two.engine.choose(&two.game, &["save".into()], true, &latest, &preview.token)
        } else {
            let preview = two.engine.preview_history(&two.game).unwrap();
            redirect();
            two.engine.choose_history(&two.game, &preview.token, true)
        };
        assert!(!path.exists(), "未綁定的目錄被替換，during_wait={during_wait}");
        assert!(matches!(result, Err(Error::LocalChanged)), "{result:?}");
    }
}

#[test]
fn held_upload_preview_requires_online_recheck_and_keeps_the_original_base() {
    let Some((one, two)) = pair() else { return };
    let original = one.latest();
    one.write("a", "base");
    assert_eq!(one.sync(), Status::Synced);
    let base = one.latest();
    assert_eq!(two.sync(), Status::Synced);
    let source = Source::Snapshot { id: original };
    let preview = one.engine.preview(&one.game, &source).unwrap();
    assert_eq!(one.engine.restore(&one.game, &source, &preview.token).unwrap(), Status::Held);
    let plan = one.engine.preview_held(&one.game).unwrap();
    assert_eq!(plan.latest_id.as_ref(), Some(&base));
    assert_eq!(plan.targets["save"].changed.len(), 1);
    let disconnected = offline(one.dir.path());
    assert!(disconnected.preview_held(&one.game).is_err());
    assert!(disconnected.confirm_held_upload(&one.game, &plan.token).is_err());
    assert!(one.engine.store.game(&one.game).unwrap().held.is_some());
    one.write("a", "changed");
    assert!(one.engine.confirm_held_upload(&one.game, &plan.token).is_err());
    assert!(one.engine.store.game(&one.game).unwrap().held.is_some());
    one.write("a", "1");
    two.write("a", "remote");
    assert_eq!(two.sync(), Status::Synced);
    assert!(one.engine.confirm_held_upload(&one.game, &plan.token).is_err());
    assert!(one.engine.store.game(&one.game).unwrap().held.is_some());
    let again = one.engine.preview_held(&one.game).unwrap();
    let confirmed = one.engine.confirm_held_upload(&one.game, &again.token).unwrap();
    assert!(matches!(confirmed, Status::Conflict { .. }), "{confirmed:?}");
    assert_eq!(one.read("a"), "1");
    assert_eq!(two.read("a"), "remote");
    assert_eq!(one.engine.store.game(&one.game).unwrap().base_id, Some(base));
}

#[test]
fn transfer_cancel_stops_before_completion_or_swap_and_does_not_pause_the_next_run() {
    use savehub_core::engine::SyncPhase;

    let Some(user) = user() else { return };
    let (one, two) = pair_of(&user, &user);
    let id = &one.game;
    let stop = Arc::new(AtomicBool::new(true));
    let engine = Arc::new_cyclic(|weak: &std::sync::Weak<Engine>| {
        let weak = weak.clone();
        let id = one.game.clone();
        let stop = stop.clone();
        let mut previous = None;
        let changed = Mutex::new(move || {
            let engine = weak.upgrade().unwrap();
            let Some(Status::Syncing { phase, done, total }) = engine.status(&id) else { return };
            if phase == SyncPhase::Applying {
                assert!(engine.transfer_id(&id).is_none());
            }
            if !matches!(phase, SyncPhase::Upload | SyncPhase::Download) || total == 0 || done != total {
                return;
            }
            let current = engine.transfer_id(&id).unwrap();
            if let Some(old) = previous.as_deref() {
                assert!(!engine.cancel_transfer(&id, old));
            }
            if stop.swap(false, Ordering::SeqCst) {
                assert!(engine.cancel_transfer(&id, &current));
            }
            previous = Some(current);
        });
        Engine::new(Store::open(&one.dir.path().join("client.db")).unwrap(),
            Api::new(String::new(), Box::<Memory>::default()), Box::new(move || changed.lock().unwrap()()))
            .with_wait(|_| {})
    });
    engine.login(&user.0, &user.1, PASSWORD, "one").unwrap();
    let base = two.latest();
    one.write("a", "offline progress");
    assert!(matches!(engine.sync_background(id), Err(Error::Cancelled)));
    assert_eq!(two.latest(), base);
    assert_eq!(one.read("a"), "offline progress");
    assert!(one.pending().is_none());
    assert!(!engine.deferred(id).unwrap());
    assert!(engine.transfer_id(id).is_none());
    assert_eq!(engine.sync_background(id).unwrap(), Status::Synced);
    assert_eq!(two.sync(), Status::Synced);
    two.write("a", "another device");
    assert_eq!(two.sync(), Status::Synced);
    let latest = two.latest();
    let preview = engine.preview(id, &Source::Snapshot { id: latest.clone() }).unwrap();
    stop.store(true, Ordering::SeqCst);
    let apply = || engine.choose(id, &["save".into()], true, &latest, &preview.token);
    assert!(matches!(apply(), Err(Error::Cancelled)));
    assert_eq!(one.read("a"), "offline progress");
    assert!(engine.store.game(id).unwrap().journal.is_none());
    assert!(!engine.deferred(id).unwrap());
    assert_eq!(apply().unwrap(), Status::Synced);
    assert_eq!(one.read("a"), "another device");
}

#[test]
fn reviewed_cancellation_keeps_deferred_and_releases_history_progress() {
    use savehub_core::engine::SyncPhase;
    let Some(user) = user() else { return };
    let (one, two) = pair_of(&user, &user);
    let engine = Arc::new_cyclic(|weak: &std::sync::Weak<Engine>| {
        let weak = weak.clone();
        let id = one.game.clone();
        let changed = move || {
            let engine = weak.upgrade().unwrap();
            if let Some(Status::Syncing { phase: SyncPhase::Upload | SyncPhase::Download, .. }) = engine.status(&id)
                && let Some(transfer) = engine.transfer_id(&id)
            {
                assert!(engine.cancel_transfer(&id, &transfer));
            }
        };
        Engine::new(Store::open(&one.dir.path().join("client.db")).unwrap(),
            Api::new(String::new(), Box::<Memory>::default()), Box::new(changed)).with_wait(|_| {})
    });
    engine.login(&user.0, &user.1, PASSWORD, "one").unwrap();
    let id = &one.game;
    one.write("a", "new-local");
    let latest = two.latest();
    engine.set_deferred(id, true).unwrap();
    let preview = engine.preview(id, &Source::Snapshot { id: latest.clone() }).unwrap();
    assert!(matches!(engine.choose(id, &["save".into()], false, &latest, &preview.token), Err(Error::Cancelled)));
    assert!(engine.deferred(id).unwrap());
    assert_eq!(engine.sync_background(id).unwrap(), Status::Held);
    assert_eq!(two.latest(), latest);
    engine.store.set_setting(&format!("review-history:{id}"), "true").unwrap();
    for remote in [true, false] {
        let preview = engine.preview_history(id).unwrap();
        assert!(matches!(engine.choose_history(id, &preview.token, remote), Err(Error::Cancelled)));
        assert_eq!(engine.status(id), Some(Status::HistoryChanged));
        assert!(engine.deferred(id).unwrap());
        assert_eq!(one.read("a"), "new-local");
        assert_eq!(two.latest(), latest);
    }
}

#[test]
fn remote_deletion_before_the_next_poll_also_pauses_a_normal_play_end() {
    let Some((one, two)) = pair() else { return };
    let plan = one.engine.preview_play(&one.game).unwrap();
    one.engine.start_play(&one.game, &plan.token, false).unwrap();
    one.write("a", "newest");
    two.engine.api.delete_game(&two.game).unwrap();
    assert_eq!(one.engine.end_play(&one.game).unwrap(), Status::Held);
    assert!(one.engine.deferred(&one.game).unwrap());
    two.engine.api.restore_game(&two.game).unwrap();
    assert_eq!(one.engine.sync_background(&one.game).unwrap(), Status::Held);
    assert_eq!(two.versions(), 1);
    assert_eq!(one.read("a"), "newest");
}

#[test]
fn rescue_during_play_is_detected_even_if_deletion_was_never_observed() {
    for offline_end in [false, true] {
        let Some(user) = user() else { return };
        let (mut one, two) = pair_of(&user, &user);
        let before = one.latest();
        let id = one.game.clone();
        let preview = one.engine.preview_play(&id).unwrap();
        one.engine.start_play(&id, &preview.token, false).unwrap();
        one.write("a", "private progress");
        if offline_end {
            one.engine = offline(one.dir.path());
            one.engine.end_play(&id).unwrap();
        }
        two.engine.api.delete_game(&id).unwrap();
        two.engine.api.restore_game(&id).unwrap();
        one.restart(&user);
        // 新清單不能把遊玩開始時或離線結束留下的紀錄蓋掉。
        one.engine.poll_games().unwrap();
        if !offline_end {
            one.engine.end_play(&id).unwrap();
        }
        assert_eq!(one.engine.sync_background(&id).unwrap(), Status::Held);
        assert!(one.engine.deferred(&id).unwrap());
        one.restart(&user);
        assert_eq!(one.engine.sync(&id).unwrap(), Status::Held);
        assert_eq!(one.read("a"), "private progress");
        assert_eq!(one.latest(), before);
        assert_eq!(one.engine.store.game(&id).unwrap().base_id, Some(before.clone()));
        let review = one.engine.review_resume(&id, None).unwrap().unwrap();
        assert!(one.engine.review_resume(&id, Some(&review.token)).unwrap().is_none());
        assert_eq!(one.sync(), Status::Synced);
        assert_ne!(one.latest(), before);
    }
}

#[test]
fn legacy_rescue_marker_missing_at_offline_end_keeps_progress_paused() {
    let Some((mut one, _, proxy, user)) = lossy_pair() else { return };
    proxy.legacy_rescue.store(true, Ordering::SeqCst);
    let before = one.latest();
    let id = one.game.clone();
    let plan = one.engine.preview_play(&id).unwrap();
    one.engine.start_play(&id, &plan.token, false).unwrap();
    one.write("a", "offline");
    one.engine = offline(one.dir.path());
    one.engine.end_play(&id).unwrap();
    assert!(one.engine.deferred(&id).unwrap());
    one.restart(&user);
    assert_eq!(one.engine.sync_background(&id).unwrap(), Status::Held);
    assert_eq!(one.latest(), before);
    assert_eq!(one.read("a"), "offline");
}

#[test]
fn offline_rescue_check_survives_repeated_play_and_explicit_resume_works_once() {
    for poll in [false, true] {
        let Some(user) = user() else { return };
        let (mut one, two) = pair_of(&user, &user);
        let id = one.game.clone();
        let before = one.latest();
        for value in ["offline", "played again"] {
            one.engine = offline(one.dir.path());
            let preview = one.engine.preview_play(&id).unwrap();
            one.engine.start_play(&id, &preview.token, false).unwrap();
            one.write("a", value);
            assert!(matches!(one.engine.end_play(&id).unwrap(), Status::Offline { .. }));
            if value == "offline" {
                two.engine.api.delete_game(&id).unwrap();
                two.engine.api.restore_game(&id).unwrap();
            }
        }
        one.restart(&user);
        if poll {
            one.engine.poll_games().unwrap();
            assert!(one.engine.deferred(&id).unwrap());
        }
        assert_eq!(one.engine.sync_background(&id).unwrap(), Status::Held);
        assert!(one.engine.deferred(&id).unwrap());
        assert_eq!(one.latest(), before);
        assert_eq!(one.read("a"), "played again");
        // Windows 使用者已明確選擇「恢復同步」，不應再次被同一次救回攔下。
        one.engine.set_deferred(&id, false).unwrap();
        assert_eq!(one.sync(), Status::Synced);
        assert_ne!(one.latest(), before);
    }
}

#[test]
fn rescue_invalidates_an_earlier_resume_token_even_with_identical_content() {
    let Some((one, two)) = pair() else { return };
    let id = &one.game;
    one.engine.set_deferred(id, true).unwrap();
    let seen = one.engine.review_resume(id, None).unwrap().unwrap();
    two.engine.api.delete_game(id).unwrap();
    two.engine.api.restore_game(id).unwrap();
    assert!(one.engine.review_resume(id, Some(&seen.token)).unwrap().is_some());
    assert!(one.engine.deferred(id).unwrap());
}

fn unseen_rescue(held: bool) -> Option<(Device, String)> {
    let user = user()?;
    let (mut one, two) = pair_of(&user, &user);
    let id = one.game.clone();
    one.write("a", "unsent");
    if held {
        one.engine.set_fixed(&id, true).unwrap();
        one.engine.set_fixed(&id, false).unwrap();
    }
    let plan = one.engine.preview_play(&id).unwrap();
    one.engine.start_play(&id, &plan.token, false).unwrap();
    one.engine = offline(one.dir.path());
    one.engine.end_play(&id).unwrap();
    two.engine.api.delete_game(&id).unwrap();
    two.engine.api.restore_game(&id).unwrap();
    one.restart(&user);
    Some((one, id))
}

#[test]
fn rescue_found_while_previewing_held_upload_blocks_the_action() {
    let Some((one, id)) = unseen_rescue(true) else { return };
    assert!(one.engine.preview_held(&id).is_err());
    assert!(one.engine.deferred(&id).unwrap());
    assert!(one.engine.store.game(&id).unwrap().held.is_some());
    assert_eq!(one.read("a"), "unsent");
}

#[test]
fn rescue_discovered_during_choice_cannot_install_a_stale_preview() {
    let Some((one, id)) = unseen_rescue(false) else { return };
    let latest = one.latest();
    let source = Source::Snapshot { id: latest.clone() };
    let seen = one.engine.preview(&id, &source).unwrap();
    let choose = |token: &str| one.engine.choose(&id, &["save".into()], true, &latest, token);
    assert!(choose(&seen.token).is_err());
    assert_eq!(one.read("a"), "unsent");
    assert!(one.engine.deferred(&id).unwrap());
    assert!(choose(&seen.token).is_err());
    let fresh = one.engine.preview(&id, &source).unwrap();
    assert_ne!(fresh.token, seen.token);
    assert_eq!(choose(&fresh.token).unwrap(), Status::Synced);
    assert_eq!(one.read("a"), "1");
}

#[test]
fn rescue_discovered_by_history_review_does_not_pause_again_after_selection() {
    let Some((one, id)) = unseen_rescue(false) else { return };
    one.engine.store.set_setting(&format!("review-history:{id}"), "true").unwrap();
    let seen = one.engine.preview_history(&id).unwrap();
    assert!(one.engine.deferred(&id).unwrap());
    assert_eq!(one.read("a"), "unsent");
    assert_eq!(one.engine.choose_history(&id, &seen.token, true).unwrap(), Status::Synced);
    assert!(!one.engine.deferred(&id).unwrap());
}

#[test]
fn rescue_list_received_after_an_unrelated_play_start_does_not_pause_it() {
    let Some((one, _, proxy, _)) = lossy_pair() else { return };
    let store = Store::open(&one.dir.path().join("client.db")).unwrap();
    let id = one.game.clone();
    *proxy.list_hook.lock().unwrap() = Some(Box::new(move || {
        let play = json!({"sessionId":Uuid::new_v4().to_string(), "startedAt":Timestamp::now(),
            "rescueId":Uuid::new_v4().to_string()});
        store.set_setting(&format!("play:{id}"), &play.to_string()).unwrap();
    }));
    one.engine.poll_games().unwrap();
    assert!(one.engine.playing(&one.game).unwrap().is_some());
    assert!(!one.engine.deferred(&one.game).unwrap());
}
