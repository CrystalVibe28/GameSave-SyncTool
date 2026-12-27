//! 一款遊戲的同步流程，見 plan/02-communication/sync-flows.md。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::api::{Api, Game, Summary, SyncTarget, normalize_server};
use crate::backup_restore::{self as restore, Change};
use crate::manifest::{Diff, FileEntry, Files, diff, same, token};
use crate::scanner::{Kind, Rules, Target, scan};
use crate::store::{Backup, BackupTarget, PathRow, Pending, Store};
use crate::sync_planner::{Plan, State, plan};
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Status {
    /// 尚未在本裝置設定任何路徑。
    NoTargets,
    Synced,
    #[serde(rename_all = "camelCase")]
    Syncing {
        done: usize,
        total: usize,
    },
    /// 無法連線；`pending` 表示有變更等待上傳。
    Offline {
        pending: bool,
    },
    /// 目前是只還原到本機的內容。
    Held,
    #[serde(rename_all = "camelCase")]
    Conflict {
        conflict_id: String,
    },
    Choose {
        keys: Vec<String>,
    },
    ConfirmEmpty {
        keys: Vec<String>,
    },
    Error {
        message: String,
    },
    /// 伺服器最新版仍有遺失的 blob，且這台裝置無法全部補齊。
    MissingBlobs {
        message: String,
    },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Source {
    Snapshot { id: String },
    Backup { id: String },
}

#[derive(Debug, Serialize)]
pub struct Preview {
    /// 使用者看到的本機內容；執行時不同就拒絕。
    pub token: String,
    pub targets: BTreeMap<String, Diff>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictView {
    pub id: String,
    pub local: Summary,
    pub latest: Summary,
    /// 由最新版換成衝突版本的差異。
    pub targets: BTreeMap<String, Diff>,
}

/// 本裝置已綁定的目標，以及它在 server 的連結狀態。
struct Bound {
    target: Target,
    base: Option<Vec<FileEntry>>,
    linked: bool,
}

pub struct Engine {
    pub store: Store,
    pub api: Api,
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    statuses: Mutex<HashMap<String, Status>>,
    changed: Box<dyn Fn() + Send + Sync>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn local_target(row: &PathRow, target: &SyncTarget) -> Result<Target> {
    Ok(Target {
        id: target.id.clone(),
        key: target.key.clone(),
        kind: target.kind,
        path: row.path.clone(),
        rules: Rules::new(&target.include_patterns, &target.exclude_patterns)?,
    })
}

fn covered(target: &Target, files: &Files) -> Option<Vec<FileEntry>> {
    files.get(&target.key).map(|e| target.covered(e))
}

impl Engine {
    /// `changed` 在任何狀態改變時呼叫，供 UI 重新整理。
    pub fn new(store: Store, api: Api, changed: Box<dyn Fn() + Send + Sync>) -> Engine {
        Engine {
            store,
            api,
            locks: Mutex::default(),
            statuses: Mutex::default(),
            changed,
        }
    }

    pub fn status(&self, game_id: &str) -> Option<Status> {
        lock(&self.statuses).get(game_id).cloned()
    }

    pub fn clear_statuses(&self) {
        lock(&self.statuses).clear();
        (self.changed)();
    }

    fn set_status(&self, game_id: &str, status: Status) {
        lock(&self.statuses).insert(game_id.into(), status);
        (self.changed)();
    }

    /// 同一款遊戲的操作一次只做一個；上傳途中改變綁定會被 server 誤標為已連結。
    fn game_lock(&self, game_id: &str) -> Arc<Mutex<()>> {
        lock(&self.locks).entry(game_id.into()).or_default().clone()
    }

    /// 執行一個操作後接著同步。操作失敗時回傳錯誤；同步的錯誤只反映在狀態上。
    fn run(&self, game_id: &str, confirm_empty: bool, action: impl FnOnce() -> Result<()>) -> Result<Status> {
        let game_lock = self.game_lock(game_id);
        let _guard = lock(&game_lock);
        let before = self.status(game_id);
        self.set_status(game_id, Status::Syncing { done: 0, total: 0 });
        let ready = self.recover(game_id).and_then(|()| self.finish_pending(game_id));
        let result = match ready {
            Err(e) => Err(e),
            Ok(()) => {
                if let Err(e) = action() {
                    // 操作本身失敗時由呼叫端顯示錯誤，同步狀態不變
                    self.set_status(game_id, before.unwrap_or(Status::Error { message: e.to_string() }));
                    return Err(e);
                }
                self.sync_locked(game_id, confirm_empty)
            }
        };
        let status = result.unwrap_or_else(|e| match e {
            Error::Network(_) => Status::Offline {
                pending: self.has_local_changes(game_id).unwrap_or(false),
            },
            e => Status::Error { message: e.to_string() },
        });
        self.set_status(game_id, status.clone());
        Ok(status)
    }

    pub fn sync(&self, game_id: &str) -> Result<Status> {
        self.run(game_id, false, || Ok(()))
    }

    /// 使用者確認要清空遠端目標。
    pub fn sync_confirm_empty(&self, game_id: &str) -> Result<Status> {
        self.run(game_id, true, || Ok(()))
    }

    /// 把只還原到本機的內容當成新變更上傳。
    pub fn upload_held(&self, game_id: &str) -> Result<Status> {
        self.run(game_id, false, || self.store.set_held(game_id, None))
    }

    /// 上次替換存檔中斷時先回復，否則半新半舊的內容會被當成本機變更上傳。
    fn recover(&self, game_id: &str) -> Result<()> {
        if let Some(journal) = self.store.game(game_id)?.journal {
            restore::recover(&journal)?;
            self.store.clear_journal(game_id)?;
        }
        Ok(())
    }

    /// 登入並記住帳號。換成另一個帳號時清除先前的綁定，備份檔案保留。
    pub fn login(&self, server: &str, username: &str, password: &str, device_name: &str) -> Result<()> {
        let installation = match self.store.setting("installation_id")? {
            Some(id) => id,
            None => {
                let id = Uuid::new_v4().to_string();
                self.store.set_setting("installation_id", &id)?;
                id
            }
        };
        let server = normalize_server(server)?;
        let device = self
            .api
            .login(&server, username, password, &installation, device_name)?;
        let account = format!("{username}@{server}");
        if self.store.setting("account")?.is_some_and(|old| old != account) {
            for (game_id, _) in self.store.all_paths()? {
                self.recover(&game_id)?;
            }
            self.store.forget_games()?;
        }
        for (key, value) in [
            ("account", account.as_str()),
            ("server", &server),
            ("username", username),
            ("device_id", &device),
            ("device_name", device_name),
        ] {
            self.store.set_setting(key, value)?;
        }
        self.clear_statuses();
        Ok(())
    }

    fn device_id(&self) -> Result<String> {
        self.store.setting("device_id")?.ok_or(Error::LoggedOut)
    }

    fn scan(&self, target: &Target) -> Result<Vec<FileEntry>> {
        let old = self.store.cache(&target.id)?;
        let mut cache = old.clone();
        let entries = scan(target, &mut cache)?;
        if cache != old {
            self.store.set_cache(&target.id, &cache)?;
        }
        Ok(entries)
    }

    fn scan_all(&self, bound: &[Bound]) -> Result<Files> {
        bound
            .iter()
            .map(|b| Ok((b.target.key.clone(), self.scan(&b.target)?)))
            .collect()
    }

    /// 離線時以最後一次取得的目標設定判斷是否有變更待上傳。
    fn has_local_changes(&self, game_id: &str) -> Result<bool> {
        for row in self.store.paths(game_id)? {
            let target = local_target(&row, &serde_json::from_str(&row.target)?)?;
            let base = target.covered(row.base.as_deref().unwrap_or_default());
            if !same(&self.scan(&target)?, &base) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 取得兩邊一致的綁定。Server 要求一次提交所有已綁定的目標，因此不一致時不能同步。
    fn bound(&self, game_id: &str) -> Result<Vec<Bound>> {
        let device = self.device_id()?;
        let rows = self.store.paths(game_id)?;
        let mut out = Vec::new();
        for target in self.api.targets(game_id)? {
            let Some(binding) = target.bindings.iter().find(|b| b.device_id == device) else {
                continue;
            };
            // 路徑只信任本機記錄，否則 server 能指定任意寫入位置
            let row = rows
                .iter()
                .find(|r| r.target_id == target.id && r.path.to_str() == Some(&binding.local_path_hint))
                .ok_or_else(|| Error::Invalid(format!("請重新選擇「{}」的路徑", target.key)))?;
            let config = SyncTarget {
                bindings: vec![],
                ..target.clone()
            };
            self.store.set_target(&target.id, &serde_json::to_string(&config)?)?;
            out.push(Bound {
                target: local_target(row, &target)?,
                base: row.base.clone(),
                linked: binding.linked,
            });
        }
        Ok(out)
    }

    fn sync_locked(&self, game_id: &str, confirm_empty: bool) -> Result<Status> {
        // 每一輪只做一個動作再重新判斷；檔案或遠端持續變動時留給下次
        for _ in 0..8 {
            match self.step(game_id, confirm_empty) {
                Ok(Some(status)) => return Ok(status),
                Ok(None) | Err(Error::LocalChanged) => {}
                Err(e) if e.code() == "config_outdated" => {}
                Err(e) => return Err(e),
            }
        }
        Err(Error::Invalid("檔案持續變動，稍後會再試".into()))
    }

    /// 上次的 complete 沒有收到回應時，先確認結果；否則自己的上傳會被當成別人的變更而衝突。
    fn finish_pending(&self, game_id: &str) -> Result<()> {
        let Some(pending) = self.store.game(game_id)?.pending else {
            return Ok(());
        };
        self.complete(game_id, &pending)
    }

    fn complete(&self, game_id: &str, pending: &Pending) -> Result<()> {
        match self.api.complete(&pending.snapshot_id) {
            Ok(()) => {
                let bases = self.bases(game_id, &pending.files)?;
                self.store.finish(game_id, &bases, Some(&pending.snapshot_id), None)
            }
            Err(Error::Api {
                code,
                conflict_id: Some(id),
                ..
            }) if code == "snapshot_conflict" => {
                self.store.set_conflict(game_id, Some(&id))?;
                self.store.set_pending(game_id, None)
            }
            // 已失敗、已清除或缺少 blob：放棄這次；缺檔不可靜默重試，否則會反覆建立同樣失敗的版本
            Err(Error::Api { status, code, .. }) if (400..500).contains(&status) && ![401, 408, 429].contains(&status) => {
                let _ = self.api.fail(&pending.snapshot_id);
                self.store.set_pending(game_id, None)?;
                if code == "snapshot_blobs_missing" {
                    return Err(Error::Invalid(
                        "伺服器仍缺少部分檔案，請讓持有這些檔案且已綁定路徑的裝置同步或補傳".into(),
                    ));
                }
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// 把以 key 分組的內容對應到本機的目標 ID。
    fn bases(&self, game_id: &str, files: &Files) -> Result<Vec<(String, Vec<FileEntry>)>> {
        let mut out = Vec::new();
        for row in self.store.paths(game_id)? {
            let target: SyncTarget = serde_json::from_str(&row.target)?;
            if let Some(entries) = files.get(&target.key) {
                out.push((row.target_id, entries.clone()));
            }
        }
        Ok(out)
    }

    /// 執行一個動作。回傳 None 表示需要重新判斷。
    fn step(&self, game_id: &str, confirm_empty: bool) -> Result<Option<Status>> {
        let game = self.api.game(game_id)?;
        let bound = self.bound(game_id)?;
        if bound.is_empty() {
            return Ok(Some(Status::NoTargets));
        }
        let had_conflict = self.store.game(game_id)?.conflict_id.is_some();
        if let Some(conflict_id) = self.open_conflict(&game, &bound)? {
            return Ok(Some(Status::Conflict { conflict_id }));
        }
        if had_conflict {
            // 解決衝突會更新 base，必須重新讀取
            return Ok(None);
        }
        let mut row = self.store.game(game_id)?;
        let local = self.scan_all(&bound)?;
        let latest = game.latest.as_ref().map(|s| s.id.as_str());
        let remote: Files = match latest {
            None => Files::new(),
            Some(id) if row.base_id.as_deref() == Some(id) && bound.iter().all(|b| b.base.is_some()) => bound
                .iter()
                .map(|b| (b.target.key.clone(), b.base.clone().unwrap_or_default()))
                .collect(),
            Some(id) => self.api.snapshot(id)?.files(),
        };

        if let Some(held) = &row.held {
            let unchanged = bound
                .iter()
                .all(|b| covered(&b.target, held).is_none_or(|h| same(&h, &local[&b.target.key])));
            let is_latest = bound
                .iter()
                .all(|b| covered(&b.target, &remote).is_some_and(|r| same(&r, &local[&b.target.key])));
            if unchanged && !is_latest {
                return Ok(Some(Status::Held));
            }
            self.store.set_held(game_id, None)?;
        }

        let states: Vec<_> = bound
            .iter()
            .map(|b| State {
                key: b.target.key.clone(),
                local: local[&b.target.key].clone(),
                base: b.base.as_deref().map(|e| b.target.covered(e)),
                remote: covered(&b.target, &remote),
                linked: b.linked,
            })
            .collect();
        let mut action = plan(&states);
        if confirm_empty && matches!(action, Plan::ConfirmEmpty(_)) {
            let remote_changed = states.iter().any(|s| {
                let base = s.base.as_deref().unwrap_or_default();
                s.remote
                    .as_deref()
                    .is_some_and(|r| !same(r, base) && !same(r, &s.local))
            });
            action = if remote_changed { Plan::Conflict } else { Plan::Upload };
        }

        // 遠端版本較新但本裝置的目標都沒變：依據的內容相同，可以推進 base
        if let Some(id) = latest
            && row.base_id.as_deref() != Some(id)
            && advances(&bound, &remote, &HashSet::new())
        {
            self.store.set_base_id(game_id, id)?;
            row.base_id = Some(id.into());
        }

        match action {
            Plan::UpToDate if game.has_missing_blobs => self.repair_missing(&game, &bound, &local, row.base_id),
            Plan::UpToDate => Ok(Some(Status::Synced)),
            Plan::Choose(keys) => Ok(Some(Status::Choose { keys })),
            Plan::ConfirmEmpty(keys) => Ok(Some(Status::ConfirmEmpty { keys })),
            Plan::Adopt(keys) => {
                self.take(game_id, &bound, &keys, &remote, latest, None)?;
                Ok(None)
            }
            Plan::Download(keys) => {
                self.take(game_id, &bound, &keys, &remote, latest, Some(&local))?;
                Ok(None)
            }
            Plan::Upload => {
                self.upload(&game, &bound, &local, row.base_id, confirm_empty)?;
                Ok(None)
            }
            Plan::Conflict => {
                // base 若等於最新版，server 會直接接受而蓋掉遠端變更
                let base = row.base_id.filter(|id| Some(id.as_str()) != latest);
                self.upload(&game, &bound, &local, base, confirm_empty)?;
                Ok(None)
            }
        }
    }

    /// 處理本裝置在這款遊戲的衝突，回傳仍未解決的衝突 ID。
    fn open_conflict(&self, game: &Game, bound: &[Bound]) -> Result<Option<String>> {
        let row = self.store.game(&game.id)?;
        let id = match row.conflict_id {
            Some(id) => id,
            None if game.open_conflict_count == 0 => return Ok(None),
            None => {
                let device = self.device_id()?;
                let mine = self
                    .api
                    .open_conflicts(&game.id)?
                    .into_iter()
                    .find(|c| c.device_id == device);
                let Some(conflict) = mine else { return Ok(None) };
                self.store.set_conflict(&game.id, Some(&conflict.id))?;
                conflict.id
            }
        };
        let detail = match self.api.conflict(&id) {
            Ok(detail) => detail,
            Err(Error::Api { status: 404, .. }) => {
                self.store.set_conflict(&game.id, None)?;
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if detail.conflict.status == "open" {
            return Ok(Some(id));
        }
        // 使用者已就這份內容做出選擇，因此以它作為 base：
        // 選本機時它就是結果；選遠端時本機沒再改過就會下載，改過則重新比對。
        let files = detail.local_snapshot.files();
        for b in bound.iter().filter(|b| !b.linked && files.contains_key(&b.target.key)) {
            self.link(&b.target)?;
        }
        let kept_local = detail.conflict.resolution.as_deref() == Some("keep_local");
        let base_id = detail.conflict.result_snapshot_id.filter(|_| kept_local);
        self.store.finish(
            &game.id,
            &self.bases(&game.id, &files)?,
            base_id.as_deref(),
            row.held.as_ref(),
        )?;
        self.store.set_conflict(&game.id, None)?;
        Ok(None)
    }

    fn link(&self, target: &Target) -> Result<()> {
        self.api.bind(&target.id, &target.path.to_string_lossy(), Some(true))
    }

    /// 讓指定目標以遠端內容為準。`local` 為 None 表示內容已相同，只需記錄。
    fn take(
        &self,
        game_id: &str,
        bound: &[Bound],
        keys: &[String],
        remote: &Files,
        latest: Option<&str>,
        local: Option<&Files>,
    ) -> Result<()> {
        let chosen: Vec<_> = bound.iter().filter(|b| keys.contains(&b.target.key)).collect();
        let bases: Vec<_> = chosen
            .iter()
            .filter_map(|b| Some((b.target.id.clone(), remote.get(&b.target.key)?.clone())))
            .collect();
        let taken = chosen.iter().map(|b| b.target.key.as_str()).collect();
        let base_id = latest.filter(|_| advances(bound, remote, &taken));
        match local {
            None => self.store.finish(game_id, &bases, base_id, None)?,
            Some(local) => {
                let changes = chosen
                    .iter()
                    .filter_map(|b| {
                        Some(Change {
                            target: b.target.clone(),
                            local: local[&b.target.key].clone(),
                            remote: covered(&b.target, remote)?,
                        })
                    })
                    .collect();
                self.apply(game_id, changes, "download", &mut |_, e, to| self.api.download(e, to))?;
                self.store.finish(game_id, &bases, base_id, None)?;
                self.prune(game_id)?;
            }
        }
        for b in chosen.iter().filter(|b| !b.linked) {
            self.link(&b.target)?;
        }
        Ok(())
    }

    /// 暫存、確認本機未變、備份、替換。成功後呼叫端必須以 `finish` 清除 journal。
    fn apply(
        &self,
        game_id: &str,
        changes: Vec<Change>,
        reason: &str,
        fetch: &mut dyn FnMut(&Target, &FileEntry, &Path) -> Result<()>,
    ) -> Result<()> {
        let total = changes
            .iter()
            .map(|c| {
                let d = diff(&c.local, &c.remote);
                d.added.len() + d.changed.len()
            })
            .sum();
        let mut done = 0;
        let staged = restore::stage(&changes, &mut |target, entry, to| {
            self.set_status(game_id, Status::Syncing { done, total });
            done += 1;
            fetch(target, entry, to)
        })?;
        for c in &changes {
            if !same(&self.scan(&c.target)?, &c.local) {
                return Err(Error::LocalChanged);
            }
        }
        if changes.iter().all(|c| same(&c.local, &c.remote)) {
            return Ok(());
        }
        let id = Uuid::new_v4().to_string();
        let targets: Vec<_> = changes
            .iter()
            .map(|c| BackupTarget {
                key: c.target.key.clone(),
                kind: c.target.kind,
                dir: restore::backup_dir(&c.target, &id),
                entries: c.local.clone(),
            })
            .collect();
        let backup = Backup {
            id,
            created_at: Timestamp::now(),
            reason: reason.into(),
            pinned: false,
            targets,
        };
        if let Err(e) = restore::backup(&changes, &backup.id) {
            let _ = remove_backup_files(&backup);
            return Err(e);
        }
        let has_files = changes.iter().any(|c| !c.local.is_empty());
        self.store.begin_apply(
            game_id,
            has_files.then_some(&backup),
            &restore::journal(&staged, &backup.id),
        )?;
        if let Err(e) = restore::swap(&staged) {
            self.recover(game_id)?;
            // 完全回復時這份備份沒有用處；反覆重試不應擠掉較早的備份
            if changes
                .iter()
                .all(|c| self.scan(&c.target).is_ok_and(|now| same(&now, &c.local)))
            {
                self.delete_backup(&backup)?;
            }
            return Err(e);
        }
        Ok(())
    }

    fn delete_backup(&self, backup: &Backup) -> Result<()> {
        remove_backup_files(backup)?;
        self.store.delete_backup(&backup.id)
    }

    /// 只保留最近幾份未釘選的備份。刪不掉的留到下次，不影響同步。
    fn prune(&self, game_id: &str) -> Result<()> {
        let keep = self.store.game(game_id)?.backup_keep as usize;
        for backup in self.store.backups(game_id)?.iter().filter(|b| !b.pinned).skip(keep) {
            let _ = self.delete_backup(backup);
        }
        Ok(())
    }

    fn upload(
        &self,
        game: &Game,
        bound: &[Bound],
        local: &Files,
        base_id: Option<String>,
        confirm_empty: bool,
    ) -> Result<()> {
        let targets: Vec<_> = local
            .iter()
            .map(|(key, entries)| json!({ "key": key, "entries": entries, "confirmEmpty": confirm_empty && entries.is_empty() }))
            .collect();
        let created = self.api.create_snapshot(
            &game.id,
            json!({
                "operationId": Uuid::new_v4().to_string(),
                "baseSnapshotId": base_id,
                "configVersion": game.config_version,
                "targets": targets,
            }),
        )?;
        if created.status == "completed" {
            return self.store.finish(
                &game.id,
                &self.bases(&game.id, local)?,
                Some(&created.snapshot_id),
                None,
            );
        }
        let mut missing = created.missing_blob_hashes;
        let total = missing.len();
        for b in bound {
            for entry in &local[&b.target.key] {
                if !missing.remove(&entry.hash) {
                    continue;
                }
                self.set_status(
                    &game.id,
                    Status::Syncing {
                        done: total - missing.len() - 1,
                        total,
                    },
                );
                let path = b.target.resolve(&entry.path);
                if let Err(e) = self
                    .api
                    .upload(&entry.hash, &path, entry.size, created.max_upload_bytes)
                {
                    if matches!(e, Error::LocalChanged) {
                        let _ = self.api.fail(&created.snapshot_id);
                        // 大小與時間都沒變但內容變了，快取不可再用
                        self.store.set_cache(&b.target.id, &HashMap::new())?;
                    }
                    return Err(e);
                }
            }
        }
        if !missing.is_empty() {
            let _ = self.api.fail(&created.snapshot_id);
            return Err(Error::Invalid(format!(
                "伺服器仍缺少 {} 個這台裝置沒有的檔案，無法完成此版本；請讓持有這些檔案的裝置補傳",
                missing.len()
            )));
        }
        let pending = Pending {
            snapshot_id: created.snapshot_id,
            files: local.clone(),
        };
        self.store.set_pending(&game.id, Some(&pending))?;
        self.complete(&game.id, &pending)
    }

    /// 最新版缺 blob、但本機與遠端沒有一般變更時的安全補傳。
    /// 回傳 None 表示完成一個修復版本，呼叫端應重新判斷；無法補齊時直接回傳明確狀態，不重試。
    fn repair_missing(
        &self,
        game: &Game,
        bound: &[Bound],
        local: &Files,
        base_id: Option<String>,
    ) -> Result<Option<Status>> {
        let Some(latest_id) = game.latest.as_ref().map(|s| s.id.as_str()) else {
            return Ok(Some(Status::Synced));
        };
        let remote = self.api.snapshot(latest_id)?.files();
        if !exact_remote(local, &remote, bound) {
            // 提交的 local 會漏掉遠端被目前規則排除的項目；若建立並 complete 會把它們從最新版移除。
            // 改用按 hash 的 blob 補傳（不重寫任何 manifest、不動本機檔案），再重新讀取旗標。
            let sources = by_hash_sources(bound, local, &remote);
            let total = sources.len();
            for (done, (hash, (target, entry))) in sources.into_iter().enumerate() {
                self.set_status(&game.id, Status::Syncing { done, total });
                if let Err(e) = self.api.upload(hash, &target.resolve(&entry.path), entry.size, REPAIR_CHUNK) {
                    if matches!(e, Error::LocalChanged) {
                        self.store.set_cache(&target.id, &HashMap::new())?;
                    }
                    return Err(e);
                }
            }
            let fresh = self.api.game(&game.id)?;
            return Ok(Some(missing_status(
                &fresh,
                "這台裝置已補傳本機有相同內容的缺檔，但伺服器最新版仍缺少其他檔案（可能在未綁定或已排除的路徑，或本機內容不同）。請在持有完整檔案且已綁定路徑的裝置同步；不會自動反覆重試。",
            )));
        }

        let targets: Vec<_> = local
            .iter()
            .map(|(key, entries)| json!({ "key": key, "entries": entries, "confirmEmpty": false }))
            .collect();
        let created = self.api.create_snapshot(
            &game.id,
            json!({
                "operationId": Uuid::new_v4().to_string(),
                "baseSnapshotId": base_id,
                "configVersion": game.config_version,
                "targets": targets,
            }),
        )?;
        match created.status.as_str() {
            // 200 completed：遺失 blob 只在這台裝置未提交的目標中；不可 complete 或重試
            "completed" => {
                let fresh = self.api.game(&game.id)?;
                Ok(Some(missing_status(
                    &fresh,
                    "遺失的檔案位於這台裝置未綁定的目標（或已從遊戲移除的目標），這台裝置無法補傳。請在持有這些檔案且已綁定路徑的裝置同步。",
                )))
            }
            "pending" => {
                let sources = local_sources(bound, local);
                let hashes: Vec<_> = created.missing_blob_hashes.iter().cloned().collect();
                let total = hashes.len();
                let mut unavailable = false;
                let mut uploaded = 0usize;
                for hash in hashes {
                    let Some((target, entry)) = sources.get(hash.as_str()).copied() else {
                        unavailable = true;
                        continue;
                    };
                    self.set_status(
                        &game.id,
                        Status::Syncing {
                            done: uploaded,
                            total,
                        },
                    );
                    if let Err(e) = self
                        .api
                        .upload(&hash, &target.resolve(&entry.path), entry.size, created.max_upload_bytes)
                    {
                        let _ = self.api.fail(&created.snapshot_id);
                        if matches!(e, Error::LocalChanged) {
                            self.store.set_cache(&target.id, &HashMap::new())?;
                        }
                        return Err(e);
                    }
                    uploaded += 1;
                }
                if unavailable {
                    // 未上傳完的修復 snapshot 絕不 complete，避免產生殘缺版本或背景 finish_pending 誤完成
                    let _ = self.api.fail(&created.snapshot_id);
                    let fresh = self.api.game(&game.id)?;
                    return Ok(Some(missing_status(
                        &fresh,
                        "這台裝置找不到部分遺失檔案的相同本機內容，已放棄修復版本。請確認本機路徑綁定與篩選設定，或讓持有完整檔案的裝置同步。",
                    )));
                }
                let pending = Pending {
                    snapshot_id: created.snapshot_id,
                    files: local.clone(),
                };
                self.store.set_pending(&game.id, Some(&pending))?;
                self.complete(&game.id, &pending)?;
                Ok(None)
            }
            status => Err(Error::Invalid(format!("補傳檢查回傳未預期的版本狀態：{status}"))),
        }
    }

    /// 掃描目前內容，並確認仍是使用者在畫面上看到的那份。
    fn confirmed(&self, game_id: &str, seen: &str) -> Result<(Vec<Bound>, Files)> {
        let bound = self.bound(game_id)?;
        let local = self.scan_all(&bound)?;
        if token(&local) != seen {
            return Err(Error::LocalChanged);
        }
        Ok((bound, local))
    }

    fn source_files(&self, game_id: &str, source: &Source) -> Result<(Files, Option<Backup>)> {
        match source {
            Source::Snapshot { id } => Ok((self.api.snapshot(id)?.files(), None)),
            Source::Backup { id } => {
                let backup = self.store.backups(game_id)?.into_iter().find(|b| b.id == *id);
                let backup = backup.ok_or_else(|| Error::Invalid("備份已不存在".into()))?;
                let files = backup
                    .targets
                    .iter()
                    .map(|t| (t.key.clone(), t.entries.clone()))
                    .collect();
                Ok((files, Some(backup)))
            }
        }
    }

    /// 套用 `source` 後本機會有的變動。
    pub fn preview(&self, game_id: &str, source: &Source) -> Result<Preview> {
        let game_lock = self.game_lock(game_id);
        let _guard = lock(&game_lock);
        let bound = self.bound(game_id)?;
        let local = self.scan_all(&bound)?;
        let (files, _) = self.source_files(game_id, source)?;
        let targets = bound
            .iter()
            .filter_map(|b| {
                let key = &b.target.key;
                Some((key.clone(), diff(&local[key], &covered(&b.target, &files)?)))
            })
            .collect();
        Ok(Preview {
            token: token(&local),
            targets,
        })
    }

    /// 首次連結的選擇，或放棄本機內容改回指定的遠端版本。
    pub fn choose(
        &self,
        game_id: &str,
        keys: &[String],
        use_remote: bool,
        snapshot_id: &str,
        seen: &str,
    ) -> Result<Status> {
        self.run(game_id, false, || {
            let (bound, local) = self.confirmed(game_id, seen)?;
            let snapshot = self.api.snapshot(snapshot_id)?;
            let local = use_remote.then_some(&local);
            self.take(game_id, &bound, keys, &snapshot.files(), Some(snapshot_id), local)
        })
    }

    /// 只還原到本機，不改動 base。
    pub fn restore(&self, game_id: &str, source: &Source, seen: &str) -> Result<Status> {
        self.run(game_id, false, || {
            let (bound, mut local) = self.confirmed(game_id, seen)?;
            let (files, backup) = self.source_files(game_id, source)?;
            let changes: Vec<_> = bound
                .iter()
                .filter_map(|b| {
                    let remote = covered(&b.target, &files)?;
                    Some(Change {
                        target: b.target.clone(),
                        local: local[&b.target.key].clone(),
                        remote,
                    })
                })
                .collect();
            let after: Vec<_> = changes
                .iter()
                .map(|c| (c.target.key.clone(), c.remote.clone()))
                .collect();
            self.apply(game_id, changes, "restore", &mut |target, entry, to| match &backup {
                None => self.api.download(entry, to),
                Some(backup) => {
                    let saved = backup
                        .targets
                        .iter()
                        .find(|t| t.key == target.key && t.kind == target.kind);
                    let saved = saved.ok_or_else(|| Error::Invalid("備份與目標的類型不同".into()))?;
                    restore::copy_verified(&restore::backup_file(&saved.dir, &entry.path), to, entry)
                }
            })?;
            local.extend(after);
            let at_base = bound.iter().all(|b| {
                b.base
                    .as_deref()
                    .is_some_and(|base| same(&b.target.covered(base), &local[&b.target.key]))
            });
            self.store.finish(game_id, &[], None, (!at_base).then_some(&local))?;
            self.prune(game_id)
        })
    }

    pub fn publish(&self, game_id: &str, snapshot_id: &str, expected_latest: &str) -> Result<Status> {
        self.run(game_id, false, || self.api.publish(snapshot_id, expected_latest))
    }

    pub fn conflict(&self, id: &str) -> Result<ConflictView> {
        let detail = self.api.conflict(id)?;
        let latest = detail.latest_snapshot.files();
        let targets = detail
            .local_snapshot
            .files()
            .into_iter()
            .map(|(key, files)| {
                let d = diff(latest.get(&key).map(Vec::as_slice).unwrap_or_default(), &files);
                (key, d)
            })
            .collect();
        Ok(ConflictView {
            id: detail.conflict.id,
            local: detail.local_snapshot.summary,
            latest: detail.latest_snapshot.summary,
            targets,
        })
    }

    pub fn resolve(&self, game_id: &str, conflict_id: &str, keep_local: bool, expected_latest: &str) -> Result<Status> {
        let resolution = if keep_local { "keep_local" } else { "keep_remote" };
        self.run(game_id, false, || {
            self.api.resolve(conflict_id, resolution, expected_latest)
        })
    }

    /// 變更目標或路徑，不接著同步；首次同步可能很久，由呼叫端安排。上傳結果未確認或衝突未解決時不可進行，否則會套用到錯的路徑。
    fn configure(&self, game_id: &str, action: impl FnOnce() -> Result<()>) -> Result<()> {
        let game_lock = self.game_lock(game_id);
        let _guard = lock(&game_lock);
        self.recover(game_id)?;
        self.finish_pending(game_id)?;
        if self.store.game(game_id)?.conflict_id.is_some() {
            return Err(Error::Invalid("請先解決衝突，再變更同步設定".into()));
        }
        action()
    }

    fn check_path(&self, target_id: &str, kind: Kind, path: &str) -> Result<()> {
        let bad = |why: &str| Err(Error::Invalid(format!("無法使用 {path}：{why}")));
        let new = PathBuf::from(path);
        if !new.is_absolute() || new.parent().is_none() {
            return bad("請選擇磁碟中的資料夾或檔案");
        }
        let expected = match kind {
            Kind::Directory => new.is_dir(),
            Kind::File => !new.is_dir() && new.parent().is_some_and(Path::is_dir),
        };
        if !expected {
            return bad("位置不存在或類型不符");
        }
        let folded = |p: &Path| PathBuf::from(crate::manifest::fold(&p.to_string_lossy()));
        let new = folded(&new);
        for (other, row) in self.store.all_paths()? {
            let old = folded(&row.path);
            if row.target_id == target_id || !(new.starts_with(&old) || old.starts_with(&new)) {
                continue;
            }
            if !self.abandoned(&other, &row.target_id)? {
                return bad("與另一個同步目標重疊");
            }
            self.store.remove_path(&row.target_id)?;
        }
        Ok(())
    }

    /// 遊戲或目標已從 server 刪除，本機留下的綁定不可再占用位置。
    /// 替換到一半的存檔除外，它的 journal 還需要這個位置才能回復。
    fn abandoned(&self, game_id: &str, target_id: &str) -> Result<bool> {
        let gone = match self.api.targets(game_id) {
            Ok(targets) => targets.iter().all(|t| t.id != target_id),
            Err(e) if e.code() == "game_not_found" => true,
            Err(e) => return Err(e),
        };
        Ok(gone && self.store.game(game_id)?.journal.is_none())
    }

    pub fn bind(&self, game_id: &str, target: &SyncTarget, path: &str) -> Result<()> {
        self.configure(game_id, || self.bind_locked(game_id, target, path))
    }

    fn bind_locked(&self, game_id: &str, target: &SyncTarget, path: &str) -> Result<()> {
        self.check_path(&target.id, target.kind, path)?;
        // 先更新 server；中斷時兩邊路徑不同，會要求重新選擇而不會誤同步
        self.api.bind(&target.id, path, None)?;
        let config = SyncTarget {
            bindings: vec![],
            ..target.clone()
        };
        self.store
            .set_path(game_id, &target.id, path, &serde_json::to_string(&config)?)
    }

    pub fn add_target(&self, game_id: &str, key: &str, kind: Kind, path: &str) -> Result<()> {
        self.configure(game_id, || {
            self.check_path("", kind, path)?;
            let target = self.api.create_target(game_id, key, kind)?;
            self.bind_locked(game_id, &target, path)
        })
    }

    pub fn update_target(&self, game_id: &str, target_id: &str, include: &[String], exclude: &[String]) -> Result<()> {
        Rules::new(include, exclude)?;
        self.configure(game_id, || {
            self.api.update_target(target_id, include, exclude).map(|_| ())
        })
    }

    pub fn unbind(&self, game_id: &str, target_id: &str) -> Result<()> {
        self.configure(game_id, || {
            self.api.unbind(target_id)?;
            self.store.remove_path(target_id)
        })
    }

    pub fn delete_target(&self, game_id: &str, target_id: &str) -> Result<()> {
        self.configure(game_id, || {
            self.api.delete_target(target_id)?;
            self.store.remove_path(target_id)
        })
    }

    /// 需要監看的位置。
    pub fn watch_paths(&self) -> Result<Vec<(String, PathBuf, Kind)>> {
        let rows = self.store.all_paths()?;
        rows.into_iter()
            .map(|(game_id, row)| {
                let target: SyncTarget = serde_json::from_str(&row.target)?;
                Ok((game_id, row.path, target.kind))
            })
            .collect()
    }
}

/// 採用 `taken` 之後，其餘目標的 base 是否也都與這個遠端版本相同。
/// 沒有 base 的目標另由首次連結處理，不影響。
fn advances(bound: &[Bound], remote: &Files, taken: &HashSet<&str>) -> bool {
    bound
        .iter()
        .filter(|b| !taken.contains(b.target.key.as_str()))
        .all(|b| match (&b.base, remote.get(&b.target.key)) {
            (Some(base), Some(remote)) => same(base, remote),
            _ => true,
        })
}

/// 按 hash 直接補傳時使用的單段大小；server 的 maxUploadBytes 下限為 1 MiB。
const REPAIR_CHUNK: u64 = 1 << 20;

/// 與 server checkTargets 的內容比較一致：只看完整路徑與 hash，且提交清單不可漏掉遠端的排除項目。
fn exact_remote(local: &Files, remote: &Files, bound: &[Bound]) -> bool {
    bound.iter().all(|b| {
        let ours = local.get(&b.target.key).map(Vec::as_slice).unwrap_or_default();
        let theirs = remote.get(&b.target.key).map(Vec::as_slice).unwrap_or_default();
        let by_path: HashMap<&str, &str> = theirs.iter().map(|e| (e.path.as_str(), e.hash.as_str())).collect();
        by_path.len() == theirs.len()
            && ours.len() == theirs.len()
            && ours
                .iter()
                .all(|e| by_path.get(e.path.as_str()).is_some_and(|hash| *hash == e.hash.as_str()))
    })
}

fn local_sources<'a>(bound: &'a [Bound], local: &'a Files) -> HashMap<&'a str, (&'a Target, &'a FileEntry)> {
    let mut out = HashMap::new();
    for b in bound {
        if let Some(entries) = local.get(&b.target.key) {
            for entry in entries {
                out.entry(entry.hash.as_str()).or_insert((&b.target, entry));
            }
        }
    }
    out
}

/// 只用已綁定且符合目前規則、並且與遠端相同 hash 的本機檔案；被排除或本機已改進度的路徑不碰。
fn by_hash_sources<'a>(
    bound: &'a [Bound],
    local: &'a Files,
    remote: &'a Files,
) -> HashMap<&'a str, (&'a Target, &'a FileEntry)> {
    let mut out = HashMap::new();
    for b in bound {
        let (Some(local_entries), Some(remote_entries)) = (local.get(&b.target.key), remote.get(&b.target.key)) else {
            continue;
        };
        let local_by_path: HashMap<&str, &FileEntry> = local_entries.iter().map(|e| (e.path.as_str(), e)).collect();
        for r in remote_entries {
            if (b.target.kind == Kind::File || b.target.rules.allows(&r.path))
                && let Some(l) = local_by_path.get(r.path.as_str())
                && l.hash == r.hash
                && l.size == r.size
            {
                out.entry(r.hash.as_str()).or_insert((&b.target, l));
            }
        }
    }
    out
}

fn missing_status(fresh: &Game, message: &str) -> Status {
    if fresh.has_missing_blobs {
        Status::MissingBlobs { message: message.into() }
    } else {
        Status::Synced
    }
}

fn remove_backup_files(backup: &Backup) -> Result<()> {
    for target in &backup.targets {
        // dir 是 backups/<備份 ID>/target-<key>
        let Some(dir) = target.dir.parent().filter(|d| d.ends_with(&backup.id)) else {
            continue;
        };
        match fs::remove_dir_all(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::io(dir)(e)),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, hash: &str) -> FileEntry {
        FileEntry {
            path: path.into(),
            hash: hash.into(),
            size: 4,
            modified_at: Timestamp::constant(1_700_000_000, 0),
        }
    }

    fn bound(key: &str, exclude: &[&str]) -> Bound {
        let rules = Rules::new(&["**/*".into()], &exclude.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
        Bound {
            target: Target {
                id: format!("id-{key}"),
                key: key.into(),
                kind: Kind::Directory,
                path: PathBuf::from("/tmp").join(key),
                rules,
            },
            base: None,
            linked: true,
        }
    }

    #[test]
    fn repair_sources_protect_excluded_unbound_and_local_progress() {
        let bound = vec![bound("save", &["logs/**"])];
        // 遠端含本機目前規則排除的 logs/debug.txt，local 掃描不會包含它
        let local: Files = [("save".into(), vec![file("a.sav", "h1"), file("local.sav", "local-hash")])].into();
        let remote: Files = [(
            "save".into(),
            vec![file("a.sav", "h1"), file("logs/debug.txt", "h2")],
        ), ("config".into(), vec![file(".", "h3")])]
            .into();

        assert!(!exact_remote(&local, &remote, &bound), "含排除的遠端項目時不可當成精確一致");
        let sources = by_hash_sources(&bound, &local, &remote);
        assert_eq!(sources.len(), 1);
        assert!(sources.contains_key("h1"), "只可補傳綁定、未排除且與遠端同 hash 的內容");

        let exact_local: Files = [("save".into(), vec![file("a.sav", "h1")])].into();
        let exact_remote_files: Files = [("save".into(), vec![file("a.sav", "h1")])].into();
        assert!(exact_remote(&exact_local, &exact_remote_files, &bound));
        let local_map = local_sources(&bound, &local);
        assert_eq!(local_map.len(), 2, "補傳來源只取 local 中已掃描且涵蓋的項目");
    }
}
