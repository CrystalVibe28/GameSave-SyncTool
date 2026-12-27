//! 對真正的 server 執行同步流程。需設定 `SAVEHUB_TEST_URL`，且 server 開放註冊；見 README。

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use savehub_core::Error;
use savehub_core::api::{Api, TokenStore};
use savehub_core::backup_restore::{self as restore, Change};
use savehub_core::engine::{Engine, Source, Status};
use savehub_core::scanner::{Cached, HashCache, Kind, Rules, Target, scan};
use savehub_core::store::{Pending, Store};
use serde_json::json;
use uuid::Uuid;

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
        let store = Store::open(&dir.path().join("client.db")).unwrap();
        let api = Api::new(String::new(), Box::<Memory>::default());
        let engine = Engine::new(store, api, Box::new(|| {}));
        engine.login(url, user, PASSWORD, name).unwrap();
        Device {
            dir,
            engine,
            game: String::new(),
        }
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

    fn sync(&self) -> Status {
        self.engine.sync(&self.game).unwrap()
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

    fn versions(&self) -> usize {
        self.engine.api.snapshots(&self.game, 1).unwrap()["snapshots"]
            .as_array()
            .unwrap()
            .len()
    }
}

/// 兩台已同步的裝置，檔案 `a` 的內容為 1。
fn pair() -> Option<(Device, Device)> {
    let user = user()?;
    let mut one = Device::new(&user, "one");
    one.game = one.engine.api.create_game("game").unwrap().id;
    one.write("a", "1");
    one.engine
        .add_target(&one.game, "save", Kind::Directory, &one.save_dir())
        .unwrap();
    assert_eq!(one.sync(), Status::Synced);
    let mut two = Device::new(&user, "two");
    two.game = one.game.clone();
    two.bind();
    assert_eq!(two.sync(), Status::Synced);
    assert_eq!(two.read("a"), "1");
    Some((one, two))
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
fn large_file_is_chunked_and_resumed() {
    let Some((one, two)) = pair() else { return };
    // 測試 server 的 MAX_UPLOAD_BYTES 應設為 1 MiB
    let data: Vec<u8> = (0..3_500_000u32).map(|i| (i ^ (i >> 7)) as u8).collect();
    fs::write(one.path("big"), &data).unwrap();
    assert_eq!(one.sync(), Status::Synced);
    // 上次下載中斷留下的部分內容
    let hash = savehub_core::hashing::hash_bytes(&data);
    let staging = two.path(".savehub/staging/target-save");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join(hash), &data[..1_234_567]).unwrap();
    assert_eq!(two.sync(), Status::Synced);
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
        assert_eq!(status, Status::Synced);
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
    assert_eq!(one.engine.publish(&one.game, &first, &latest).unwrap(), Status::Synced);
    two.sync();
    assert_eq!((one.read("a").as_str(), two.read("a").as_str()), ("1", "1"));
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
    assert_eq!(status, Status::Synced);
    assert_eq!(two.read("a"), "3");
    assert_eq!(fs::read_to_string(two.dir.path().join("extra/new")).unwrap(), "remote");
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
    one.sync();
    assert_eq!(two.sync(), Status::Synced);
    assert_eq!(
        (
            two.read("a").as_str(),
            two.read("log.txt").as_str(),
            one.read("log.txt").as_str()
        ),
        ("2", "two", "one")
    );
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
fn lost_complete_response_is_not_a_conflict() {
    let Some((one, _two)) = pair() else { return };
    let target = Target {
        id: String::new(),
        key: "save".into(),
        kind: Kind::Directory,
        path: one.path(""),
        rules: Rules::new(&[], &[]).unwrap(),
    };
    one.write("a", "2");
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
    let files = [("save".to_string(), entries)].into();
    one.engine
        .store
        .set_pending(
            &one.game,
            Some(&Pending {
                snapshot_id: created.snapshot_id.clone(),
                files,
            }),
        )
        .unwrap();
    one.engine.api.complete(&created.snapshot_id).unwrap();
    one.write("a", "3");
    assert_eq!((one.sync(), one.versions()), (Status::Synced, 3));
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
    assert_eq!((one.sync(), one.versions()), (Status::Synced, 2));
    assert_eq!((one.read("a").as_str(), one.read("b").as_str()), ("1", "keep"));
    two.sync();
    assert_eq!(two.read("a"), "1");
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
    store.clear_journal("game").unwrap();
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

    // 同一份本機資料，換成連不到的 server
    let store = Store::open(&two.dir.path().join("client.db")).unwrap();
    let tokens = Memory(Mutex::new(Some("x".into())));
    let offline = Engine::new(
        store,
        Api::new("http://127.0.0.1:9".into(), Box::new(tokens)),
        Box::new(|| {}),
    );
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
fn deleted_game_can_be_restored_and_frees_its_path() {
    let Some((one, two)) = pair() else { return };
    one.engine.api.delete_game(&one.game).unwrap();
    assert!(one.engine.api.games().unwrap().is_empty());
    assert_eq!(one.engine.api.deleted_games().unwrap()[0].id, one.game);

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
