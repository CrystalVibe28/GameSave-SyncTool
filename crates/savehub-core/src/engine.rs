//! 一款遊戲的同步流程，見 plan/02-communication/sync-flows.md。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{Api, Game, Snapshot, Summary, SyncTarget, normalize_server};
use crate::backup_location;
use crate::backup_restore::{self as restore, Change};
use crate::hashing::hash_bytes;
use crate::manifest::{Diff, FileEntry, Files, align_dirs, diff, fold, same, token};
use crate::scanner::{HashCache, Kind, Rules, Target, scan};
use crate::store::{Backup, PathRow, Pending, Store};
use crate::sync_planner::{Plan, State, plan};
use crate::versioning::ExportManifest;
use crate::{Error, Result};

mod history;
pub use history::HistoryPreview;
mod play;
pub use play::{PlayPreview, PlaySession};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncPhase {
    Checking,
    Upload,
    Download,
    Applying,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Status {
    /// 尚未在本裝置設定任何路徑。
    NoTargets,
    /// 套用過清單規則，等使用者以 `start_first_sync` 明確開始；在那之前整款遊戲不上傳也不下載。
    AwaitingStart,
    Synced,
    #[serde(rename_all = "camelCase")]
    Syncing {
        phase: SyncPhase,
        done: usize,
        total: usize,
    },
    /// 無法連線；`pending` 表示有變更等待上傳。
    Offline {
        pending: bool,
    },
    /// 目前是只還原到本機的內容。檔案改變後才上傳；還原後同步設定改變過時，
    /// 只新增檔案不算改變，因為無法與規則放寬後才納入的既有檔案區分。
    Held,
    HistoryChanged,
    RecoveryRequired,
    #[serde(rename_all = "camelCase")]
    Playing { local_only: bool },
    /// 替換存檔中斷，回復後仍有中斷期間的變更，內容可能新舊混合。使用者選擇前不同步。
    /// `backup_id` 是替換前的備份；當時沒有檔案時為 None。
    #[serde(rename_all = "camelCase")]
    Interrupted {
        backup_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Conflict {
        conflict_id: String,
    },
    /// 暫存已驗證。必須由使用者關閉遊戲並確認後再呼叫 choose。
    Staged {
        keys: Vec<String>,
    },
    Choose {
        keys: Vec<String>,
    },
    /// `token` 代表使用者看到的這次清空；內容或遠端版本改變後就不能再用來確認。
    ConfirmEmpty {
        keys: Vec<String>,
        token: String,
    },
    Error {
        message: String,
    },
    /// 伺服器最新版仍有遺失的 blob，且這台裝置無法全部補齊。
    MissingBlobs {
        message: String,
    },
    /// 遊戲已封存：不上傳、下載、發布或補傳，解封後重新掃描。`pending` 表示本機有還沒同步的內容。
    Archived {
        pending: bool,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Source {
    Snapshot { id: String },
    Backup { id: String },
}

/// 歷史版本中的一個檔案；`path` 是該版本清單中的路徑，檔案目標固定為 `.`。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSource {
    pub snapshot_id: String,
    pub target_key: String,
    pub path: String,
}

#[derive(Debug, Serialize)]
pub struct Preview {
    /// 本機內容與綁定的摘要。選版和整版還原另附來源摘要，執行時兩者都要核對。
    pub token: String,
    pub targets: BTreeMap<String, Diff>,
}

/// 開始首次同步前給使用者看的內容。取得它不會改變任何狀態，也不代表同意開始。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirstSync {
    /// 代表使用者看到的位置、本機內容、同步狀態與遠端版本；任何一項改變後就不能再用來開始。
    pub token: String,
    pub targets: Vec<FirstSyncTarget>,
    /// 這台裝置還沒設定位置的目標，不包含在這次同步。
    pub unbound: Vec<String>,
    /// 目前是本機還原保留狀態（Held）；開始後只解除等待、不會立即傳輸，將進入 `Status::Held` 由使用者決定。
    pub held: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirstSyncTarget {
    pub key: String,
    pub path: PathBuf,
    pub files: usize,
    pub bytes: u64,
    pub action: FirstSyncAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FirstSyncAction {
    /// 兩邊已經相同、都沒有檔案，或因本機還原保留（Held）而不傳輸。
    None,
    Upload,
    Download,
    /// 開始後還要由使用者比較並選擇，選擇前不傳輸也不覆蓋任何一邊。
    Choose,
    /// 本機目標為空而遠端有檔案，開始後會先請使用者確認是否清空，確認前不會覆蓋遠端。
    ConfirmEmpty,
    /// 兩邊都有新進度，開始後會先上傳本機內容建立衝突版本，再由使用者比較選擇（不覆蓋遠端最新版）。
    Conflict,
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
    directory: PathBuf,
    /// 包含目標 ID、種類及未編譯的篩選規則，不含其他裝置的綁定。
    config: String,
    base: Option<Vec<FileEntry>>,
    linked: bool,
}

// 檔案內容相同不代表使用者同意替換另一個位置。即使目標沒有檔案也必須列入。
fn local_preview_token(id: &str, bound: &[Bound], files: &Files) -> String {
    let bindings: BTreeMap<_, _> = bound.iter().map(|b| {
        let path = &b.target.path;
        (&b.target.id, (path, &b.directory, &b.config, b.linked))
    }).collect();
    hash_bytes(json!([id, bindings, token(files)]).to_string().as_bytes())
}

fn version_token(local: &str, source: &Source, files: &Files, rescue: Option<String>) -> String {
    let selected = json!([source, rescue, files.keys().collect::<Vec<_>>(), token(files)]);
    format!("{local}:{}", hash_bytes(selected.to_string().as_bytes()))
}

fn retry_busy<T>(wait: impl Fn(std::time::Duration), mut read: impl FnMut() -> Result<T>) -> Result<T> {
    let mut delays = [15, 30, 60, 120].into_iter();
    loop {
        match read() {
            Err(Error::Io { source, path }) if source.kind() == std::io::ErrorKind::WouldBlock
                || source.kind() == std::io::ErrorKind::ResourceBusy
                || (cfg!(windows) && matches!(source.raw_os_error(), Some(32 | 33))) =>
            {
                let Some(seconds) = delays.next() else {
                    return Err(Error::Invalid(format!("「{}」持續被占用，請關閉遊戲後重試", path.display())));
                };
                wait(std::time::Duration::from_secs(seconds));
            }
            result => return result,
        }
    }
}

fn download_changes(bound: &[Bound], keys: &[String], remote: &Files, local: &Files) -> Vec<Change> {
    bound.iter().filter(|b| keys.contains(&b.target.key)).filter_map(|b| {
        Some(Change {
            target: b.target.clone(),
            local: local[&b.target.key].clone(),
            remote: covered(&b.target, remote)?,
        })
    }).collect()
}

struct TransferState {
    id: String,
    cancelled: bool,
}

// 同款遊戲的操作由遊戲鎖序列化。只有資料傳輸階段開放取消，提交和換檔不在此範圍。
struct Transfer<'a> {
    engine: &'a Engine,
    game: &'a str,
}

impl Transfer<'_> {
    // 與取消共用同一把鎖。關閉後才到達的取消請求不可影響換檔或下次操作。
    fn finish(self) -> Result<()> {
        let state = lock(&self.engine.transfers).remove(self.game);
        if state.is_some_and(|s| s.cancelled) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
}

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        lock(&self.engine.transfers).remove(self.game);
    }
}

pub struct Engine {
    pub store: Store,
    pub api: Api,
    /// 會改動存檔或同步設定的操作持有讀鎖；`pause` 以寫鎖確認沒有操作並擋下新的。
    gate: RwLock<()>,
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    statuses: Mutex<HashMap<String, Status>>,
    transfers: Mutex<HashMap<String, TransferState>>,
    /// 已嘗試但無法補齊的 (latest id, local token, config version)，避免每次完整掃描都重發全部 HEAD。
    repair_misses: Mutex<HashMap<String, (String, String, i64)>>,
    changed: Box<dyn Fn() + Send + Sync>,
    wait: Box<dyn Fn(std::time::Duration) + Send + Sync>,
}

/// 套用清單規則期間持有的執行鎖，與 `Engine::pause()` 協調，避免更新重啟中斷多目標建立。
pub(crate) struct ApplySession<'a> {
    engine: &'a Engine,
    _running: RwLockReadGuard<'a, ()>,
}

/// 已依序取得執行鎖與每遊戲互斥鎖的套用操作視窗；內部方法絕不再重入 `running()` 或 `game_lock()`。
pub(crate) struct LockedGame<'a> {
    engine: &'a Engine,
    game_id: &'a str,
    _guard: MutexGuard<'a, ()>,
}

impl<'a> ApplySession<'a> {
    pub(crate) fn with_game<T>(&self, game_id: &str, f: impl FnOnce(&LockedGame<'_>) -> T) -> T {
        let game_lock = self.engine.game_lock(game_id);
        let guard = lock(&game_lock);
        f(&LockedGame {
            engine: self.engine,
            game_id,
            _guard: guard,
        })
    }
}

impl LockedGame<'_> {
    /// 檢查既有遊戲目前是否可以套用清單規則。先驗證本機狀態，避免明顯不可套用時仍發出網路請求。
    pub(crate) fn check_existing_for_apply(&self) -> Result<()> {
        self.engine.require_stopped(self.game_id)?;
        let row = self.engine.store.game(self.game_id)?;
        if row.conflict_id.is_some() {
            return Err(Error::Invalid("既有遊戲有未解決衝突，請先處理後再套用規則".into()));
        }
        if row.journal.is_some() {
            return Err(Error::Invalid("既有遊戲有待復原的中斷狀態，請先處理後再套用規則".into()));
        }
        if row.held.is_some() {
            return Err(Error::Invalid(
                "既有遊戲目前保留著本機還原版本（Held），請先決定上傳或改回最新版後再套用規則".into(),
            ));
        }
        self.engine.finish_pending(self.game_id)?;
        let row = self.engine.store.game(self.game_id)?;
        if row.pending.is_some() {
            return Err(Error::Invalid(
                "遊戲已封存，且上次上傳的結果還沒確認。請先解除封存並同步，再套用規則".into(),
            ));
        }
        if row.conflict_id.is_some() {
            return Err(Error::Invalid("既有遊戲有未解決衝突，請先處理後再套用規則".into()));
        }
        let game = self.engine.api.game(self.game_id)?;
        if game.is_archived() {
            return Err(archived_error());
        }
        if self.engine.has_device_open_conflict(&game)? {
            return Err(Error::Invalid("既有遊戲有未解決衝突，請先處理後再套用規則".into()));
        }
        Ok(())
    }

    pub(crate) fn set_awaiting_start(&self) -> Result<()> {
        self.engine.store.set_awaiting_start(self.game_id, true)
    }

    pub(crate) fn bind_awaiting_start(&self, target: &SyncTarget, path: &str) -> Result<()> {
        self.engine.store.set_awaiting_start(self.game_id, true)?;
        self.engine.bind_locked(self.game_id, target, path)
    }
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

/// Server 明確拒絕，操作沒有生效。代理的錯誤頁（`http_*`）不能證明這點；413 除外，請求過大時不會送達。
fn rejected(e: &Error) -> bool {
    matches!(e, Error::Api { status, code, .. }
        if (400..500).contains(status)
            && ![401, 408, 429].contains(status)
            && (*status == 413 || !code.starts_with("http_"))
            && !paused(e))
}

/// 遊戲已封存。只是暫停，不代表先前結果不明的請求沒有生效，因此不算 `rejected`。
fn paused(e: &Error) -> bool {
    e.code() == "game_archived"
}

/// 與 server 拒絕寫入封存遊戲時相同，呼叫端只需處理一種。
fn archived_error() -> Error {
    Error::Api {
        status: 409,
        code: "game_archived".into(),
        message: "遊戲已封存，請先解除封存".into(),
        conflict_id: None,
    }
}

/// 解開相對路徑與連結並忽略大小寫後的位置，供判斷是否在另一個位置之內。檔案不存在時以所在目錄為準。
fn located(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.into());
    let real = fs::canonicalize(&path).ok().or_else(|| {
        let dir = fs::canonicalize(path.parent()?).ok()?;
        Some(dir.join(path.file_name()?))
    });
    PathBuf::from(fold(&real.unwrap_or(path).to_string_lossy()))
}

// 保留原路徑的巢狀檢查，也要攔截透過父目錄連結或 .. 指向同一存檔的位置。
fn paths_overlap(a: &Path, b: &Path) -> bool {
    let nested = |a: PathBuf, b: PathBuf| a.starts_with(&b) || b.starts_with(&a);
    let folded = |p: &Path| PathBuf::from(fold(&p.to_string_lossy()));
    nested(folded(a), folded(b)) || nested(located(a), located(b))
}

/// 版本 ID 由呼叫端指定，寫入本機或伺服器前必須先確認它屬於這款遊戲。
fn owned(game_id: &str, snapshot: Snapshot) -> Result<Snapshot> {
    if snapshot.game_id != game_id {
        return Err(Error::Invalid("這個版本不屬於這款遊戲".into()));
    }
    Ok(snapshot)
}

fn covered(target: &Target, files: &Files) -> Option<Vec<FileEntry>> {
    files.get(&target.key).map(|e| target.covered(e))
}

fn states(bound: &[Bound], local: &Files, remote: &Files) -> Vec<State> {
    bound
        .iter()
        .map(|b| State {
            key: b.target.key.clone(),
            local: local[&b.target.key].clone(),
            base: b.base.as_deref().map(|e| b.target.covered(e)),
            remote: covered(&b.target, remote),
            remote_exists: remote.get(&b.target.key).is_some_and(|r| !r.is_empty()),
            linked: b.linked,
        })
        .collect()
}

/// 改過篩選規則或無從確認基準時，取代和移除都要先選邊。
/// 只知道設定版號變動時，仍防止把錯過排除期間的檔案誤刪。
#[derive(Clone, Copy)]
struct Comparison {
    settled: bool,
    known_rules: bool,
}

fn decide(states: &[State], comparison: Comparison) -> Plan {
    let action = plan(states);
    if comparison.settled {
        return action;
    }
    let mut unsure = vec![];
    for s in states {
        let Some(remote) = &s.remote else { continue };
        let changes = match &action {
            Plan::Download(keys) if keys.contains(&s.key) => diff(&s.local, remote),
            Plan::Upload => diff(remote, &s.local),
            Plan::ConfirmEmpty(keys) if !keys.contains(&s.key) => diff(remote, &s.local),
            _ => continue,
        };
        if (!comparison.known_rules && !changes.changed.is_empty()) || !changes.removed.is_empty() {
            unsure.push(s.key.clone());
        }
    }
    if unsure.is_empty() { action } else { Plan::Choose(unsure) }
}

/// 本機是否仍停留在還原後的保留狀態（`Status::Held`），`step` 與 `first_sync` 共用同一判斷。
fn is_held(bound: &[Bound], local: &Files, remote: &Files, held: &Files, settled: bool) -> bool {
    let unchanged = bound.iter().all(|b| {
        covered(&b.target, held).is_none_or(|h| {
            let d = diff(&h, &local[&b.target.key]);
            // 放寬規則會讓原有的檔案看起來像新增，不代表使用者有新進度
            // shortcut: 此時真正新增的檔案也不會自動上傳，需要時改為記錄還原當下的規則
            d.changed.is_empty() && d.removed.is_empty() && (d.added.is_empty() || !settled)
        })
    });
    let is_latest = bound
        .iter()
        .all(|b| covered(&b.target, remote).is_some_and(|r| same(&r, &local[&b.target.key])));
    unchanged && !is_latest
}

/// 開始同步後每個目標會發生的事，與 `states` 同順序。
fn first_actions(states: &[State], comparison: Comparison) -> Vec<FirstSyncAction> {
    let is_first_link = |s: &State| s.remote_exists && (!s.linked || s.base.is_none());
    let plans: Vec<_> = states.iter().map(|s| decide(std::slice::from_ref(s), comparison)).collect();
    // 任一目標有本機變更（上傳、衝突或本機清空）時，既有目標的遠端新版不會直接下載，整款遊戲會成為衝突
    let local_changed = plans
        .iter()
        .any(|p| matches!(p, Plan::Upload | Plan::Conflict | Plan::ConfirmEmpty(_)));
    let remote_newer = states
        .iter()
        .zip(&plans)
        .any(|(s, p)| !is_first_link(s) && matches!(p, Plan::Download(_)));
    let conflict = plans.contains(&Plan::Conflict) || (remote_newer && local_changed);
    states
        .iter()
        .zip(&plans)
        .map(|(s, p)| match p {
            Plan::UpToDate | Plan::Adopt(_) => FirstSyncAction::None,
            Plan::Choose(_) => FirstSyncAction::Choose,
            Plan::ConfirmEmpty(_) => FirstSyncAction::ConfirmEmpty,
            Plan::Conflict => FirstSyncAction::Conflict,
            Plan::Upload if conflict => FirstSyncAction::Conflict,
            Plan::Upload => FirstSyncAction::Upload,
            // 首次連結取回空位置的內容不受其他目標的本機變更或衝突影響
            Plan::Download(_) if is_first_link(s) || !local_changed => FirstSyncAction::Download,
            Plan::Download(_) => FirstSyncAction::Conflict,
        })
        .collect()
}

#[derive(PartialEq)]
enum RunMode {
    Sync,
    Repair,
    Choose,
    Resolve,
    Recover,
}

impl Engine {
    /// `changed` 在任何狀態改變時呼叫，供 UI 重新整理。
    pub fn new(store: Store, api: Api, changed: Box<dyn Fn() + Send + Sync>) -> Engine {
        Engine {
            store,
            api,
            gate: RwLock::default(),
            locks: Mutex::default(),
            statuses: Mutex::default(),
            transfers: Mutex::default(),
            repair_misses: Mutex::default(),
            changed,
            wait: Box::new(std::thread::sleep),
        }
    }

    /// 注入排程時鐘，讓整合測試能在等待期間模擬遊戲寫入。
    #[doc(hidden)]
    pub fn with_wait(mut self, wait: impl Fn(std::time::Duration) + Send + Sync + 'static) -> Self {
        self.wait = Box::new(wait);
        self
    }

    pub fn status(&self, game_id: &str) -> Option<Status> {
        let status = lock(&self.statuses).get(game_id).cloned();
        if matches!(status, Some(Status::Syncing { .. })) {
            return status;
        }
        if self.needs_recovery(game_id).unwrap_or(false) {
            return Some(Status::RecoveryRequired);
        }
        if let Ok(Some(session)) = self.playing(game_id) {
            return Some(Status::Playing {
                local_only: session.revision.is_none() || matches!(status, Some(Status::Playing { local_only: true })),
            });
        }
        if self.fixed(game_id).unwrap_or(false) { return Some(Status::Held); }
        // 替換中斷存在本機資料庫，重新啟動後或自動同步關閉時也不能被等待開始蓋掉
        if let Ok(Some(interrupted)) = self.interrupted(game_id) {
            return Some(interrupted);
        }
        if self.history_blocked(game_id).unwrap_or(false) { return Some(Status::HistoryChanged); }
        if matches!(status, Some(Status::Archived { .. } | Status::Conflict { .. })) {
            return status;
        }
        if let Ok(row) = self.store.game(game_id)
            && let Some(conflict_id) = row.conflict_id
        {
            return Some(Status::Conflict { conflict_id });
        }
        if self.deferred(game_id).unwrap_or(false) {
            return Some(Status::Held);
        }
        // 重新啟動後或自動同步關閉時不會先跑一輪同步，仍要讓使用者看到等待開始
        if self.awaiting_start(game_id).unwrap_or(false) {
            return Some(Status::AwaitingStart);
        }
        status
    }

    /// 有位置可以同步，但使用者還沒明確開始首次同步。
    fn awaiting_start(&self, game_id: &str) -> Result<bool> {
        Ok(self.store.game(game_id)?.awaiting_start && !self.store.paths(game_id)?.is_empty())
    }

    /// 只記錄問題類別，錯誤原文和存檔路徑不交給系統通知。重啟後也只提醒一次。
    pub fn reminder(&self, id: &str, status: &Status) -> Result<Option<&'static str>> {
        self.next_reminder(id, status, Timestamp::now())
    }

    fn next_reminder(&self, id: &str, status: &Status, now: Timestamp) -> Result<Option<&'static str>> {
        let kind = match status {
            Status::RecoveryRequired | Status::Interrupted { .. } => "recovery",
            Status::HistoryChanged => "history",
            Status::Conflict { .. } => "conflict",
            Status::ConfirmEmpty { .. } | Status::Choose { .. } => "choice",
            Status::Staged { .. } => "staged",
            Status::MissingBlobs { .. } => "missing",
            Status::Error { .. } => "error",
            Status::Offline { .. } => {
                let first = format!("first-offline:{id}");
                let since = self.store.setting(&format!("last-compared:{id}"))?.or(self.store.setting(&first)?);
                let Some(since) = since else {
                    self.store.set_setting(&first, &now.to_string())?;
                    return Ok(None);
                };
                let since = since.parse::<Timestamp>().map_err(|_| Error::Invalid("上次比對時間無效".into()))?;
                if now.as_millisecond() - since.as_millisecond() <= 86_400_000 {
                    return Ok(None);
                }
                "overdue"
            }
            Status::Syncing { .. } | Status::Playing { .. } | Status::Held => return Ok(None),
            _ => "",
        };
        let key = format!("reminder:{id}");
        let value = match status {
            Status::Conflict { conflict_id } => format!("{kind}:{conflict_id}"),
            _ => kind.to_owned(),
        };
        if self.store.setting(&key)?.unwrap_or_default() == value {
            return Ok(None);
        }
        self.store.set_setting(&key, &value)?;
        Ok((!kind.is_empty()).then_some(kind))
    }

    pub fn clear_statuses(&self) {
        lock(&self.statuses).clear();
        // 帳號或登入狀態改變時，上一個身分對補傳結果的快取不可沿用
        lock(&self.repair_misses).clear();
        (self.changed)();
    }

    fn begin_transfer<'a>(&'a self, game: &'a str) -> Transfer<'a> {
        let state = TransferState { id: Uuid::new_v4().to_string(), cancelled: false };
        lock(&self.transfers).insert(game.into(), state);
        Transfer { engine: self, game }
    }

    pub fn transfer_id(&self, game: &str) -> Option<String> {
        lock(&self.transfers).get(game).filter(|s| !s.cancelled).map(|s| s.id.clone())
    }

    pub fn cancel_transfer(&self, game: &str, id: &str) -> bool {
        let mut transfers = lock(&self.transfers);
        let Some(state) = transfers.get_mut(game).filter(|s| s.id == id && !s.cancelled) else {
            return false;
        };
        state.cancelled = true;
        true
    }

    fn check_transfer(&self, game: &str) -> Result<()> {
        if lock(&self.transfers).get(game).is_some_and(|s| s.cancelled) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn set_status(&self, game_id: &str, status: Status) {
        lock(&self.statuses).insert(game_id.into(), status);
        (self.changed)();
    }

    /// 沒有任何操作進行中時暫停引擎，直到放開回傳值；期間新的操作會等待。有操作進行中時回傳 None。
    /// 供即將結束程序的呼叫端使用，避免在替換存檔途中被中斷。
    pub fn pause(&self) -> Option<RwLockWriteGuard<'_, ()>> {
        match self.gate.try_write() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// 只供程式結束時在工作執行緒呼叫。等待已開始的操作完成，阻擋後續換檔。
    pub fn wait_for_shutdown(&self) -> RwLockWriteGuard<'_, ()> {
        self.gate.write().unwrap_or_else(|e| e.into_inner())
    }

    /// 不可巢狀呼叫，且必須先於 `game_lock` 取得。
    fn running(&self) -> RwLockReadGuard<'_, ()> {
        self.gate.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn begin_apply(&self) -> ApplySession<'_> {
        ApplySession {
            engine: self,
            _running: self.running(),
        }
    }

    /// 同一款遊戲的操作一次只做一個；上傳途中改變綁定會被 server 誤標為已連結。
    fn game_lock(&self, game_id: &str) -> Arc<Mutex<()>> {
        lock(&self.locks).entry(game_id.into()).or_default().clone()
    }

    /// 執行一個操作後接著同步。操作失敗時回傳錯誤；同步的錯誤只反映在狀態上。
    fn run(
        &self,
        game_id: &str,
        confirm_empty: Option<&str>,
        mode: RunMode,
        action: impl FnOnce() -> Result<()>,
    ) -> Result<Status> {
        let force_repair = mode == RunMode::Repair;
        let _running = self.running();
        let game_lock = self.game_lock(game_id);
        let _guard = lock(&game_lock);
        if self.needs_recovery(game_id)? {
            return Ok(Status::RecoveryRequired);
        }
        if let Some(session) = self.playing(game_id)? {
            return Ok(Status::Playing { local_only: session.revision.is_none() });
        }
        // 在線上核對遊玩期間有無救回，必須早於第一次重送或任何寫入。
        if self.pending_rescue(game_id)?.is_some()
            && (!self.deferred(game_id)? || matches!(mode, RunMode::Choose | RunMode::Resolve))
        {
            match self.checked_game(game_id) {
                Ok(_) => {}
                Err(e) if e.code() == "game_not_found" => {
                    self.store.set_setting(&format!("deferred:{game_id}"), "true")?;
                }
                Err(Error::Network(_)) => return Ok(Status::Offline {
                    pending: self.has_local_changes(game_id).unwrap_or(true),
                }),
                Err(Error::HistoryChanged) => return Ok(Status::HistoryChanged),
                Err(e) => return Err(e),
            }
            // 本次操作開始後才發現救回，不能沿用確認視窗中的選擇。
            if self.deferred(game_id)? && matches!(mode, RunMode::Choose | RunMode::Resolve) {
                return Ok(Status::Held);
            }
        }
        let deferred = self.deferred(game_id)?;
        let fixed = self.fixed(game_id)?;
        if deferred && !fixed && matches!(mode, RunMode::Sync | RunMode::Repair | RunMode::Recover)
            && let Some(interrupted) = self.interrupted(game_id)?
        {
            if mode != RunMode::Recover {
                return Ok(interrupted);
            }
            // 只處理中斷的換檔。保留暫停，不重送舊請求或啟動後續同步。
            action()?;
            self.set_status(game_id, Status::Held);
            return Ok(Status::Held);
        }
        if fixed || (deferred && matches!(mode, RunMode::Sync | RunMode::Repair | RunMode::Recover)) {
            self.backup_progress(game_id)?;
            return Ok(Status::Held);
        }
        // 手動 force 必須在同一把遊戲鎖之後才生效，避免背景同步搶先重填快取。
        apply_repair_force(&mut lock(&self.repair_misses), game_id, force_repair);
        let before = self.status(game_id);
        self.set_status(game_id, Status::Syncing { phase: SyncPhase::Checking, done: 0, total: 0 });
        let ready = self.finish_pending(game_id);
        let result = match ready {
            Err(e) => Err(e),
            Ok(()) => {
                if let Err(e) = action() {
                    // 操作本身失敗時由呼叫端顯示錯誤，同步狀態不變；除非替換到一半而需要使用者處理
                    let archived = paused(&e).then(|| self.archived_status(game_id));
                    let status = self.interrupted(game_id).ok().flatten().or(archived).or(before);
                    self.set_status(game_id, status.unwrap_or(Status::Error { message: e.to_string() }));
                    return Err(e);
                }
                if deferred && mode == RunMode::Resolve && self.deferred(game_id)? {
                    // 解決伺服器上的衝突不代表已確認套用到這台裝置。
                    self.set_status(game_id, Status::Held);
                    return Ok(Status::Held);
                }
                // 選本機版時到這裡才開始上傳。傳輸尚可取消或程式中斷時保留原暫停。
                let result = self.sync_locked(game_id, confirm_empty, force_repair);
                if deferred && mode == RunMode::Choose && !matches!(result, Err(Error::Cancelled)) {
                    self.store.set_setting(&format!("deferred:{game_id}"), "false")?;
                }
                result
            }
        };
        if matches!(result, Err(Error::Cancelled)) {
            lock(&self.statuses).remove(game_id);
            (self.changed)();
            return Err(Error::Cancelled);
        }
        let status = result.unwrap_or_else(|e| match e {
            Error::HistoryChanged => Status::HistoryChanged,
            Error::Network(_) => Status::Offline {
                pending: self.has_local_changes(game_id).unwrap_or(false),
            },
            e => Status::Error { message: e.to_string() },
        });
        if matches!(status, Status::Synced | Status::Staged { .. } | Status::Choose { .. } | Status::ConfirmEmpty { .. }) {
            // 備份與暫停都不算成功比對。顯示時間的寫入失敗不改變已完成的同步結果。
            let _ = self.store.set_setting(&format!("last-compared:{game_id}"), &Timestamp::now().to_string());
            if status == Status::Synced {
                let _ = self.reminder(game_id, &status);
            }
        }
        self.set_status(game_id, status.clone());
        Ok(status)
    }

    /// 執行使用者指定的操作後接著同步。上次的結果無法先確認時不會執行，必須回傳錯誤，否則呼叫端會以為已完成。
    fn act(&self, game_id: &str, action: impl FnOnce() -> Result<()>) -> Result<Status> {
        self.act_with_mode(game_id, RunMode::Sync, action)
    }

    fn act_with_mode(&self, game_id: &str, mode: RunMode, action: impl FnOnce() -> Result<()>) -> Result<Status> {
        let mut ran = false;
        let status = self.run(game_id, None, mode, || {
            ran = true;
            action()
        })?;
        match status {
            Status::Offline { .. } if !ran => {
                Err(Error::Network("上次上傳的結果還沒確認，這項操作沒有執行".into()))
            }
            Status::RecoveryRequired if !ran => Err(Error::Invalid("請先關閉遊戲並確認復原".into())),
            Status::Interrupted { .. } if !ran => Err(Error::Invalid("請先處理中斷後的存檔".into())),
            Status::HistoryChanged if !ran => Err(Error::HistoryChanged),
            Status::Held if !ran && self.deferred(game_id)? => Err(Error::Invalid("已選擇稍後決定，請重新比對選版或恢復同步".into())),
            Status::Held if !ran => Err(Error::Invalid("請先解除固定本機版本".into())),
            Status::Playing { .. } if !ran => Err(Error::Invalid("遊玩保護中，請先關閉遊戲並結束遊玩".into())),
            Status::Error { message } if !ran => Err(Error::Invalid(message)),
            status => Ok(status),
        }
    }

    pub fn sync(&self, game_id: &str) -> Result<Status> {
        self.run(game_id, None, RunMode::Sync, || Ok(()))
    }

    /// 只供逐款執行的背景排程呼叫。每款遊戲開始前讀取這台裝置的上下載合計上限。
    pub fn sync_background(&self, game_id: &str) -> Result<Status> {
        let kib = self.store.setting("background_kib")?.unwrap_or_default();
        let kib = if kib.is_empty() {
            0
        } else {
            kib.parse::<u32>().map_err(|_| Error::Invalid("背景限速設定無效".into()))?
        };
        crate::bandwidth::background(kib, || self.sync(game_id))
    }

    /// 使用者明確要求重新檢查缺檔。force 在取得同一遊戲鎖後才生效，並傳到
    /// `skip_cached_repair`；背景同步維持 false。後續判斷仍走 held、排除規則與 UpToDate 保護。
    pub fn sync_repair(&self, game_id: &str) -> Result<Status> {
        self.run(game_id, None, RunMode::Repair, || Ok(()))
    }

    /// 使用者確認要清空遠端目標。`seen` 是 `ConfirmEmpty` 的 token，已過期時會重新詢問。
    pub fn sync_confirm_empty(&self, game_id: &str, seen: &str) -> Result<Status> {
        if let Some(token) = seen.strip_prefix("held-") {
            return self.confirm_held(game_id, token, true);
        }
        if let Some(token) = seen.strip_prefix("history-") {
            return self.confirm_history(game_id, token, false, true);
        }
        self.run(game_id, Some(seen), RunMode::Sync, || Ok(()))
    }

    /// 把只還原到本機的內容當成新變更上傳。
    pub fn upload_held(&self, game_id: &str) -> Result<Status> {
        self.act(game_id, || {
            if self.awaiting_start(game_id)? {
                return Err(Error::Invalid(
                    "這款遊戲正在等待開始首次同步，請先確認並開始首次同步後再上傳還原版本".into(),
                ));
            }
            // 離線時仍記住這個選擇
            if self.api.game(game_id).is_ok_and(|g| g.is_archived()) {
                return Err(archived_error());
            }
            self.store.set_held(game_id, None)
        })
    }

    /// 封存或解除封存。等進行中的同步結束才送出，封存前也先確認上次結果不明的上傳；解封後接著重新掃描同步。
    /// 關閉自動同步的遊戲只解封，不代替使用者同步，此時回傳 None。
    pub fn set_archived(&self, game_id: &str, archived: bool) -> Result<Option<Status>> {
        if !archived && (!self.store.game(game_id)?.auto_sync || self.deferred(game_id)?) {
            let _running = self.running();
            let game_lock = self.game_lock(game_id);
            let _guard = lock(&game_lock);
            let paused = self.deferred(game_id)?;
            if paused {
                self.require_stopped(game_id)?;
                self.require_recovered(game_id)?;
            }
            self.api.unarchive_game(game_id)?;
            self.clear_archived_status(game_id);
            return Ok(paused.then_some(Status::Held));
        }
        if archived {
            let _running = self.running();
            let game_lock = self.game_lock(game_id);
            let _guard = lock(&game_lock);
            self.require_stopped(game_id)?;
            self.require_recovered(game_id)?;
            self.finish_pending(game_id)?;
            self.api.archive_game(game_id)?;
            lock(&self.repair_misses).remove(game_id);
            let status = self
                .interrupted(game_id)?
                .unwrap_or_else(|| self.archived_status(game_id));
            self.set_status(game_id, status.clone());
            return Ok(Some(status));
        }
        let status = self.act(game_id, || self.api.unarchive_game(game_id).map(|_| ()))?;
        Ok(Some(status))
    }

    /// 得知遊戲已解封但還沒重新同步時，清除過期的封存狀態；其他狀態不受影響。
    pub fn clear_archived_status(&self, game_id: &str) {
        let cleared = {
            let mut statuses = lock(&self.statuses);
            let archived = matches!(statuses.get(game_id), Some(Status::Archived { .. }));
            archived && statuses.remove(game_id).is_some()
        };
        if cleared {
            (self.changed)();
        }
    }

    fn archived_status(&self, game_id: &str) -> Status {
        Status::Archived {
            pending: self.has_local_changes(game_id).unwrap_or(false),
        }
    }

    fn needs_recovery(&self, id: &str) -> Result<bool> {
        Ok(self.store.game(id)?.journal.is_some_and(|j| !j.targets.is_empty()))
    }

    fn require_recovered(&self, id: &str) -> Result<()> {
        if self.needs_recovery(id)? {
            return Err(Error::Invalid("請先關閉遊戲並確認復原".into()));
        }
        Ok(())
    }

    /// 使用者確認已關閉遊戲，復原後再同步。遇到額外寫入仍保持暫停。
    pub fn recover_confirmed(&self, game_id: &str) -> Result<Status> {
        {
            let _running = self.running();
            let game_lock = self.game_lock(game_id);
            let _guard = lock(&game_lock);
            self.require_stopped(game_id)?;
            if !self.needs_recovery(game_id)? {
                return Err(Error::Invalid("復原狀態已變更，請重新檢查".into()));
            }
            self.recover(game_id)?;
        }
        self.sync(game_id)
    }

    /// 上次替換存檔中斷時先回復，否則半新半舊的內容會被當成本機變更上傳。
    /// 回復會保留中斷期間的其他變更，此時內容仍可能新舊混合，因此暫停到使用者選擇為止。
    fn recover(&self, game_id: &str) -> Result<()> {
        let journal = self.store.game(game_id)?.journal;
        let Some(mut journal) = journal.filter(|j| !j.targets.is_empty()) else {
            return Ok(());
        };
        // 先核對所有路徑，不能回寫已不再屬於這款遊戲的目錄，也不能丟掉復原依據。
        let rows = self.store.paths(game_id)?;
        let targets = journal.targets.iter().map(|t| {
            let row = rows.iter().find(|r| r.path == t.root)
                .ok_or_else(|| Error::Invalid("復原位置已變更，請確認原存檔位置".into()))?;
            local_target(row, &serde_json::from_str(&row.target)?)
        }).collect::<Result<Vec<_>>>()?;
        self.require_separate_paths(targets.iter())?;
        restore::recover(&journal)?;
        let mut mixed = false;
        for (t, target) in std::mem::take(&mut journal.targets).into_iter().zip(targets) {
            // 快取可能是替換途中的內容，不可使用
            let now = scan(&target, &mut HashCache::new())?;
            mixed |= !same(&now, &target.covered(&t.before));
        }
        if mixed && journal.paused.is_none() {
            journal.paused = Some(journal.backup_id.clone());
        }
        self.store
            .set_journal(game_id, journal.paused.is_some().then_some(&journal))
    }

    /// 中斷後的內容仍在等待使用者選擇時的狀態。
    fn interrupted(&self, game_id: &str) -> Result<Option<Status>> {
        let Some(id) = self.store.game(game_id)?.journal.and_then(|j| j.paused) else {
            return Ok(None);
        };
        let saved = self.store.backups(game_id)?.iter().any(|b| b.id == id);
        Ok(Some(Status::Interrupted {
            backup_id: saved.then_some(id),
        }))
    }

    /// 使用者確認以中斷後的目前內容繼續同步。要改用其他內容時使用 `restore`。
    pub fn keep_interrupted(&self, game_id: &str, seen: &str) -> Result<Status> {
        self.act_with_mode(game_id, RunMode::Recover, || {
            self.confirmed(game_id, seen, None)?;
            self.store.set_journal(game_id, None)
        })
    }

    /// 登入並記住帳號。換成另一個帳號時清除先前的綁定，備份檔案保留。
    pub fn login(&self, server: &str, username: &str, password: &str, device_name: &str) -> Result<()> {
        // 帳號切換與換檔互斥，不可丟失原帳號的復原紀錄。
        let _exclusive = self.gate.write().unwrap_or_else(|e| e.into_inner());
        let installation = match self.store.setting("installation_id")? {
            Some(id) => id,
            None => {
                let id = Uuid::new_v4().to_string();
                self.store.set_setting("installation_id", &id)?;
                id
            }
        };
        let server = normalize_server(server)?;
        let account = format!("{username}@{server}");
        if self.store.setting("account")?.is_some_and(|old| old != account) {
            if self.store.has_journal()? {
                return Err(Error::Invalid("切換帳號前請先處理中斷的復原".into()));
            }
            for (game_id, _) in self.store.all_paths()? {
                self.require_stopped(&game_id)?;
            }
        }
        let device = self
            .api
            .login(&server, username, password, &installation, device_name)?;
        if self.store.setting("account")?.is_some_and(|old| old != account) {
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
        // 快取只供離線狀態提示。決策和使用者確認不可漏掉同大小、同修改時間的改寫。
        retry_busy(&self.wait, || {
            bound.iter().map(|b| {
                let files = scan(&b.target, &mut HashCache::new())?;
                if b.target.real_directory()? != b.directory {
                    return Err(Error::LocalChanged);
                }
                Ok((b.target.key.clone(), files))
            }).collect()
        })
    }

    fn verify_stable(&self, bound: &[Bound], expected: &Files) -> Result<()> {
        // 任一目標有變動就放棄本次決策。自動同步會重新比較並從十秒開始，
        // 使用者已確認的動作則交還介面重新預覽，不能把同意套用到新內容。
        for seconds in [10, 2] {
            (self.wait)(std::time::Duration::from_secs(seconds));
            if &self.scan_all(bound)? != expected {
                return Err(Error::LocalChanged);
            }
        }
        Ok(())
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
            let local = local_target(row, &target)?;
            let previous: SyncTarget = serde_json::from_str(&row.target)?;
            if previous.include_patterns != target.include_patterns || previous.exclude_patterns != target.exclude_patterns {
                // 預覽也會更新目標快取。先持久保存尚未確認的狀態，否則下次會看不出規則曾改過。
                self.store.forget_config_version(game_id)?;
            }
            // 被排除的檔案不再追蹤；之後放寬規則時當成新檔案，不會誤認為任何一邊刪除了它
            let base = row.base.as_deref().map(|b| local.covered(b));
            let config = serde_json::to_string(&config)?;
            self.store.set_target(&target.id, &config, base.as_deref())?;
            out.push(Bound {
                directory: local.real_directory()?,
                target: local,
                config,
                base,
                linked: binding.linked,
            });
        }
        self.require_separate_paths(out.iter().map(|b| &b.target))?;
        Ok(out)
    }

    fn comparison(
        &self,
        row: &crate::store::GameRow,
        latest: Option<&str>,
        settled: bool,
        states: &[State],
    ) -> Result<Comparison> {
        // 只有可能直接取代或移除時才需查證舊基準。正常淘汰與 NAS 回退是不同情況。
        if let (Some(base), Some(id)) = (row.base_id.as_deref(), latest)
            && base != id
            && matches!(plan(states), Plan::Download(_) | Plan::Upload | Plan::ConfirmEmpty(_))
        {
            match self.api.snapshot(base) {
                Err(e) if e.code() == "snapshot_not_found" => {
                    return Ok(Comparison { settled: false, known_rules: false });
                }
                Err(e) => return Err(e),
                Ok(_) => {}
            }
        }
        Ok(Comparison { settled, known_rules: row.config_version.is_some() })
    }

    fn sync_locked(&self, game_id: &str, confirm_empty: Option<&str>, force_repair: bool) -> Result<Status> {
        // 每一輪只做一個動作再重新判斷；檔案或遠端持續變動時留給下次
        for _ in 0..8 {
            match self.step(game_id, confirm_empty, force_repair) {
                Ok(Some(status)) => return Ok(status),
                Ok(None) | Err(Error::LocalChanged) => {}
                // 同步途中被封存：重新讀取遊戲後停在封存狀態
                Err(e) if e.code() == "config_outdated" || paused(&e) => {}
                Err(e) => return Err(e),
            }
        }
        Err(Error::Invalid("檔案持續變動，稍後會再試".into()))
    }

    /// 上次的上傳沒有收到回應時，先原樣重送以確認結果。否則自己的上傳會被當成別人的變更而衝突；
    /// 換路徑之後才確認，還會把舊位置的內容記成新位置的 base。
    ///
    /// 封存期間無法確認，保留到解封後。封存會讓未完成的上傳失敗，屆時不採用它，改以新的 `operationId` 重新掃描上傳。
    fn finish_pending(&self, game_id: &str) -> Result<()> {
        let Some(pending) = self.store.game(game_id)?.pending else {
            return Ok(());
        };
        if self.deferred(game_id)? {
            return Err(Error::Invalid("請先恢復同步以確認先前的上傳結果".into()));
        }
        if self.checked_game(game_id)?.is_archived() {
            return Ok(());
        }
        let result = match pending {
            Pending::Create { request, files } => self.resend_create(game_id, request, &files),
            Pending::Complete { snapshot_id, files } => self.complete(game_id, &snapshot_id, &files),
        };
        match result {
            // 那次上傳沒有生效，已不再保存；接著依目前狀態重新判斷。剛好在這時封存則仍保留
            Err(e) if paused(&e) || (rejected(&e) && self.store.game(game_id)?.pending.is_none()) => Ok(()),
            result => result,
        }
    }

    // 遊戲可能在查詢後才被軟刪除，這時 complete 也會回 snapshot_not_found。
    // 只有能再次確認遊戲仍可存取時，404 才代表個別請求已失效。
    fn confirm_live_on_missing(&self, game_id: &str, error: &Error) -> Result<()> {
        if matches!(error, Error::Api { status: 404, .. }) {
            let game = self.checked_game(game_id)?;
            if game.id != game_id || game.deleted_at.is_some() || game.is_archived() {
                return Err(Error::Invalid("遊戲目前不可用，已保留待確認操作".into()));
            }
        }
        Ok(())
    }

    /// 被拒絕的上傳不再重送；結果不明時保留到下次確認。
    fn drop_rejected<T>(&self, game_id: &str, result: Result<T>) -> Result<T> {
        if let Err(e) = &result && rejected(e) {
            self.confirm_live_on_missing(game_id, e)?;
            self.store.set_pending(game_id, None)?;
        }
        result
    }

    fn resend_create(&self, game_id: &str, request: Value, files: &Files) -> Result<()> {
        let created = self.drop_rejected(game_id, self.api.create_snapshot(game_id, request))?;
        if created.status == "completed" {
            return self.uploaded(game_id, &created.snapshot_id, files);
        }
        // 還沒成為最新版。檔案可能已改變，清空的確認也可能過期，因此放棄它，從不變的 base 重新掃描上傳
        let _ = self.api.fail(&created.snapshot_id);
        self.store.set_pending(game_id, None)
    }

    /// 上傳已成立：以當時的本機內容作為 base，並清除 pending。封存期間還原的內容仍等待使用者決定。
    fn uploaded(&self, game_id: &str, snapshot_id: &str, files: &Files) -> Result<()> {
        let held = self.store.game(game_id)?.held;
        self.store
            .finish(game_id, &self.bases(game_id, files)?, Some(snapshot_id), held.as_ref())
    }

    fn complete(&self, game_id: &str, snapshot_id: &str, files: &Files) -> Result<()> {
        match self.api.complete(snapshot_id) {
            Ok(()) => self.uploaded(game_id, snapshot_id, files),
            Err(Error::Api {
                code,
                conflict_id: Some(id),
                ..
            }) if code == "snapshot_conflict" => {
                self.store.set_conflict(game_id, Some(&id))?;
                self.store.set_pending(game_id, None)
            }
            // 已失敗、已清除或缺少 blob：放棄這次；缺檔不可靜默重試，否則會反覆建立同樣失敗的版本
            Err(e) if rejected(&e) => {
                self.confirm_live_on_missing(game_id, &e)?;
                let _ = self.api.fail(snapshot_id);
                self.store.set_pending(game_id, None)?;
                if e.code() == "snapshot_blobs_missing" {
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
    fn step(&self, game_id: &str, confirm_empty: Option<&str>, force_repair: bool) -> Result<Option<Status>> {
        // 上一輪可能替換到一半才失敗，不可拿途中的內容來判斷
        if self.needs_recovery(game_id)? { return Ok(Some(Status::RecoveryRequired)); }
        if let Some(status) = self.interrupted(game_id)? {
            return Ok(Some(status));
        }
        // 每一輪都檢查：套用清單規則時設下的旗標也要擋住已經開始的同步
        if self.awaiting_start(game_id)? {
            return Ok(Some(Status::AwaitingStart));
        }
        let game = self.checked_game(game_id)?;
        if game.is_archived() {
            // 封存期間可能又遺失檔案，解封後要重新嘗試補傳
            lock(&self.repair_misses).remove(game_id);
            return Ok(Some(self.archived_status(game_id)));
        }
        if self.store.game(game_id)?.pending.is_some() {
            // 剛解封，封存期間保留的上傳還沒確認
            self.finish_pending(game_id)?;
            return Ok(None);
        }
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
        let settled = row.config_version == Some(game.config_version);
        // base 只含當時規則涵蓋的檔案，規則改變後或尚未連結時不能代替最新版
        let from_base =
            settled && row.base_id.as_deref() == latest && bound.iter().all(|b| b.linked && b.base.is_some());
        let remote: Files = match latest {
            None => Files::new(),
            Some(_) if from_base => bound
                .iter()
                .map(|b| (b.target.key.clone(), b.base.clone().unwrap_or_default()))
                .collect(),
            Some(id) => self.api.snapshot(id)?.files(),
        };

        if let Some(held) = &row.held {
            if is_held(&bound, &local, &remote, held, settled) {
                return Ok(Some(Status::Held));
            }
            // 存檔短暫消失或多出寫入中的檔案，不能當作解除還原保護的證據。
            self.verify_stable(&bound, &local)?;
            self.store.set_held(game_id, None)?;
        }

        let states = states(&bound, &local, &remote);
        let comparison = self.comparison(&row, latest, settled, &states)?;
        let action = decide(&states, comparison);
        if !settled
            && !matches!(action, Plan::Choose(_))
            && states.iter().all(|s| match (&s.base, &s.remote) {
                (Some(base), Some(remote)) => same(base, remote),
                (None, Some(_)) => false,
                (_, None) => true,
            })
        {
            self.store.set_config_version(game_id, game.config_version)?;
        }
        if let Plan::ConfirmEmpty(keys) = &action {
            let now = json!([latest, game.config_version, keys, local_preview_token(game_id, &bound, &local)]).to_string();
            let now = hash_bytes(now.as_bytes());
            if confirm_empty != Some(now.as_str()) {
                return Ok(Some(Status::ConfirmEmpty {
                    keys: keys.clone(),
                    token: now,
                }));
            }
        }

        // 遠端版本較新但本裝置的目標都沒變：依據的內容相同，可以推進 base
        if !matches!(action, Plan::Choose(_) | Plan::Download(_))
            && let Some(id) = latest
            && row.base_id.as_deref() != Some(id)
            && advances(&bound, &remote, &HashSet::new())
        {
            self.store.set_base_id(game_id, id)?;
            row.base_id = Some(id.into());
        }

        match action {
            Plan::UpToDate if game.has_missing_blobs => {
                self.repair_missing(&game, &bound, &local, force_repair).map(Some)
            }
            Plan::UpToDate => Ok(Some(Status::Synced)),
            Plan::Choose(keys) => Ok(Some(Status::Choose { keys })),
            Plan::Adopt(keys) => {
                self.take(game_id, &bound, &keys, &remote, latest, None)?;
                Ok(None)
            }
            Plan::Download(keys) => {
                let changes = download_changes(&bound, &keys, &remote, &local);
                self.require_separate_paths(changes.iter().map(|change| &change.target))?;
                let backup_root = backup_location::required(&self.store, &changes)?;
                self.stage_changes(game_id, &changes, backup_root.as_deref(), true, &mut |_, entry, to| {
                    self.api.download_checked(entry, to, || self.check_transfer(game_id))
                })?;
                Ok(Some(Status::Staged { keys }))
            }
            Plan::Upload | Plan::Conflict | Plan::ConfirmEmpty(_) => {
                let remote_changed = states.iter().any(|s| {
                    let base = s.base.as_deref().unwrap_or_default();
                    s.remote
                        .as_deref()
                        .is_some_and(|r| !same(r, base) && !same(r, &s.local))
                });
                // 兩邊都改過時只能建立衝突。base 若等於最新版，server 會直接接受而蓋掉遠端變更
                let base = row.base_id.filter(|id| !remote_changed || Some(id.as_str()) != latest);
                // 上傳需要遠端的完整清單，base 不含被排除的檔案
                let remote = match latest {
                    Some(id) if from_base => self.api.snapshot(id)?.files(),
                    _ => remote,
                };
                self.upload(&game, &bound, &local, &remote, base, None)?;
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
        let mut files = detail.local_snapshot.files();
        // 衝突版本也帶有上傳時被排除的遠端檔案，它們不是本機內容。之後改過設定就分不出是哪些，
        // 只保留本機仍有的檔案，否則會誤認為本機刪除了它們
        let settled = row.config_version == Some(game.config_version);
        for b in bound {
            let Some(entries) = files.get_mut(&b.target.key) else {
                continue;
            };
            let here: HashSet<_> = self.scan(&b.target)?.iter().map(|e| fold(&e.path)).collect();
            entries.retain(|e| b.target.covers(e) && (settled || here.contains(&fold(&e.path))));
        }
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
        local: Option<(&Files, history::Expected)>,
    ) -> Result<()> {
        let chosen: Vec<_> = bound.iter().filter(|b| keys.contains(&b.target.key)).collect();
        let bases: Vec<_> = chosen
            .iter()
            .filter_map(|b| Some((b.target.id.clone(), covered(&b.target, remote)?)))
            .collect();
        let taken = chosen.iter().map(|b| b.target.key.as_str()).collect();
        let base_id = latest.filter(|_| advances(bound, remote, &taken));
        match local {
            None => self.store.finish(game_id, &bases, base_id, None)?,
            Some((local, expected)) => {
                self.verify_stable(bound, local)?;
                let changes = download_changes(bound, keys, remote, local);
                self.apply(game_id, changes, "download", Some(&expected), true, &mut |_, e, to| self.api.download_checked(e, to, || self.check_transfer(game_id)))?;
                self.store.finish(game_id, &bases, base_id, None)?;
                self.prune(game_id)?;
            }
        }
        for b in chosen.iter().filter(|b| !b.linked) {
            self.link(&b.target)?;
        }
        Ok(())
    }

    fn stage_changes(
        &self,
        game_id: &str,
        changes: &[Change],
        backup_root: Option<&Path>,
        from_server: bool,
        fetch: &mut dyn FnMut(&Target, &FileEntry, &Path) -> Result<()>,
    ) -> Result<Vec<restore::Staged>> {
        // stage_into 只為每個目標中相同的內容呼叫一次 fetch。
        let total = changes.iter().map(|change| {
            let d = diff(&change.local, &change.remote);
            d.added.iter().chain(&d.changed).map(|e| &e.hash).collect::<HashSet<_>>().len()
        }).sum();
        let mut done = 0;
        let mut downloaded = false;
        let transfer = self.begin_transfer(game_id);
        let staged = restore::stage_into(changes, backup_root, &mut |target, entry, to| {
            // 已完整下載的暫存仍要驗證，與本機備份還原都不算網路傳輸。
            let cached = entry.size > 0 && fs::metadata(to).is_ok_and(|m| m.len() == entry.size);
            let phase = if from_server && !cached { SyncPhase::Download } else { SyncPhase::Checking };
            self.set_status(game_id, Status::Syncing { phase, done, total });
            self.check_transfer(game_id)?;
            fetch(target, entry, to)?;
            downloaded |= phase == SyncPhase::Download;
            done += 1;
            Ok(())
        })?;
        if downloaded {
            self.set_status(game_id, Status::Syncing { phase: SyncPhase::Download, done, total });
        }
        transfer.finish()?;
        Ok(staged)
    }

    /// 暫存、確認本機未變、備份、替換。成功後呼叫端必須以 `finish` 清除 journal。
    fn apply(
        &self,
        game_id: &str,
        changes: Vec<Change>,
        reason: &str,
        expected: Option<&history::Expected>,
        from_server: bool,
        fetch: &mut dyn FnMut(&Target, &FileEntry, &Path) -> Result<()>,
    ) -> Result<()> {
        self.require_separate_paths(changes.iter().map(|change| &change.target))?;
        let backup_root = backup_location::required(&self.store, &changes)?;
        let staged = self.stage_changes(game_id, &changes, backup_root.as_deref(), from_server, fetch)?;
        // 下載可能很久，期間封存就不再覆寫本機。Server 封存時仍允許下載，只有這裡擋得住
        if let Some(expected) = expected {
            self.recheck(game_id, expected, false)?;
        }
        for c in &changes {
            if !same(&scan(&c.target, &mut HashCache::new())?, &c.local) {
                return Err(Error::LocalChanged);
            }
        }
        if changes.iter().all(|c| same(&c.local, &c.remote)) {
            return Ok(());
        }
        let backup = match backup_location::create(&self.store, game_id, reason, &changes) {
            Ok(backup) => backup,
            Err(e) => {
                self.store.clear_cache(game_id)?;
                return Err(e);
            }
        };
        if let Some(expected) = expected
            && let Err(error) = self.recheck(game_id, expected, false)
        {
            let _ = backup_location::discard(&backup);
            return Err(error);
        }
        if let Err(error) = self.require_separate_paths(changes.iter().map(|change| &change.target)) {
            let _ = backup_location::discard(&backup);
            return Err(error);
        }
        let has_files = changes.iter().any(|c| !c.local.is_empty());
        let mut journal = restore::journal_into(&staged, &backup);
        // 這次若也失敗，回復後仍是使用者還沒處理的內容
        journal.track_progress();
        journal.paused = self.store.game(game_id)?.journal.and_then(|j| j.paused);
        self.store
            .begin_apply(game_id, has_files.then_some(&backup), &journal)?;
        self.set_status(game_id, Status::Syncing { phase: SyncPhase::Applying, done: 0, total: 0 });
        if let Err(e) = restore::swap_recorded(&staged, &mut journal, |next| {
            self.store.set_journal(game_id, Some(next))
        }) {
            self.recover(game_id)?;
            // 完全回復時這份備份沒有用處；反覆重試不應擠掉較早的備份
            if changes
                .iter()
                .all(|c| scan(&c.target, &mut HashCache::new()).is_ok_and(|now| same(&now, &c.local)))
            {
                backup_location::delete(&self.store, &backup)?;
            }
            return Err(e);
        }
        // 選版可能直接結束暫停。只有換檔前的副本涵蓋所有綁定且驗證成功，才解除備份警告。
        if has_files && self.progress_backup_failed(game_id).unwrap_or(false)
            && let Ok(paths) = self.store.paths(game_id)
            && paths.len() == changes.len()
            && paths.iter().all(|p| changes.iter().any(|c| c.target.id == p.target_id && c.target.path == p.path))
            && backup_location::verify(&backup).is_ok()
        {
            self.mark_progress_failure(game_id, false);
        }
        Ok(())
    }

    fn prune(&self, game_id: &str) -> Result<()> {
        backup_location::prune(&self.store, Some(&self.api), game_id)
    }

    /// 呼叫端必須已確認清空。其餘的空目標一律帶 `confirmEmpty`：遠端在 base 之後新增的檔案
    /// 只會讓這次上傳成為衝突而不會被清除，不帶的話 server 會先拒絕，衝突就無法建立。
    ///
    /// Server 把沒列出的檔案當成刪除，因此原樣帶上 `remote` 中被排除的檔案，使排除只停止同步而不清除遠端內容。
    fn upload(
        &self,
        game: &Game,
        bound: &[Bound],
        local: &Files,
        remote: &Files,
        base_id: Option<String>,
        selected: Option<history::Expected>,
    ) -> Result<()> {
        let choosing = selected.is_some();
        let expected = match selected {
            Some(expected) => expected,
            None => self.expected(game)?,
        };
        self.verify_stable(bound, local)?;
        self.require_separate_paths(bound.iter().map(|b| &b.target))?;
        self.recheck(&game.id, &expected, false)?;
        let mut full = local.clone();
        for b in bound {
            let theirs = remote.get(&b.target.key).into_iter().flatten();
            let entries = full.entry(b.target.key.clone()).or_default();
            entries.extend(theirs.filter(|e| !b.target.covers(e)).cloned());
            align_dirs(entries);
        }
        let targets: Vec<_> = full
            .iter()
            .map(|(key, entries)| json!({ "key": key, "entries": entries, "confirmEmpty": entries.is_empty() }))
            .collect();
        let request = json!({
            "operationId": Uuid::new_v4().to_string(),
            "baseSnapshotId": base_id,
            "configVersion": game.config_version,
            "targets": targets,
        });
        let pending = Pending::Create {
            request: request.clone(),
            files: local.clone(),
        };
        if choosing {
            self.store.preserve_requests(&game.id, true)?;
        }
        self.store.set_pending(&game.id, Some(&pending))?;
        let result = self.api.create_snapshot(&game.id, request);
        if result.as_ref().is_err_and(paused) {
            // 第一次送出就被拒絕，確定沒有生效；解封後重新掃描，不重送這一筆
            self.store.set_pending(&game.id, None)?;
        }
        let created = self.drop_rejected(&game.id, result)?;
        if created.status == "completed" {
            return self.uploaded(&game.id, &created.snapshot_id, local);
        }
        // 已收到回應且還沒完成；上傳中斷時會重新掃描，不需要重送這一筆
        self.store.set_pending(&game.id, None)?;
        let mut missing = created.missing_blob_hashes;
        let total = missing.len();
        let transfer = self.begin_transfer(&game.id);
        for b in bound {
            for entry in &local[&b.target.key] {
                if !missing.remove(&entry.hash) {
                    continue;
                }
                self.set_status(
                    &game.id,
                    Status::Syncing {
                        phase: SyncPhase::Upload,
                        done: total - missing.len() - 1,
                        total,
                    },
                );
                let path = b.target.resolve(&entry.path);
                if let Err(e) = self
                    .api
                    .upload_checked(&entry.hash, &path, entry.size, created.max_upload_bytes, || {
                        self.check_transfer(&game.id)?;
                        self.recheck(&game.id, &expected, true)?;
                        self.check_transfer(&game.id)
                    })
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
        if total > 0 {
            self.set_status(&game.id, Status::Syncing { phase: SyncPhase::Upload, done: total, total });
        }
        self.check_transfer(&game.id)?;
        match self.scan_all(bound) {
            Ok(now) if &now == local => {}
            changed => {
                let _ = self.api.fail(&created.snapshot_id);
                return Err(changed.err().unwrap_or(Error::LocalChanged));
            }
        }
        self.recheck(&game.id, &expected, true)?;
        transfer.finish()?;
        let pending = Pending::Complete {
            snapshot_id: created.snapshot_id.clone(),
            files: local.clone(),
        };
        self.store.set_pending(&game.id, Some(&pending))?;
        self.complete(&game.id, &created.snapshot_id, local)
    }

    /// 最新版缺 blob、但本機與遠端沒有一般變更時的安全補傳。
    /// 一律直接按 hash 補傳 blob（不建立或 complete snapshot），因此多台裝置同時補傳不會假衝突，
    /// 也不改動本機 base、pending 或遠端 manifest。
    fn repair_missing(&self, game: &Game, bound: &[Bound], local: &Files, force: bool) -> Result<Status> {
        let Some(latest_id) = game.latest.as_ref().map(|s| s.id.as_str()) else {
            return Ok(Status::Synced);
        };
        let attempt = (latest_id.to_string(), token(local), game.config_version);
        // 同一版本、設定與本機內容已試過仍缺檔時不重發整批 HEAD；旗標變 false 由輪詢直接帶來 Synced。
        // 手動 force 即使背景已重填快取也不可略過；背景呼叫維持 force=false。
        let cached = lock(&self.repair_misses);
        if skip_cached_repair(cached.get(&game.id), &attempt, force) {
            return Ok(Status::MissingBlobs {
                message: missing_message(false),
            });
        }
        drop(cached);

        // 以這個 latest id 的 manifest 為準，只挑已綁定、符合篩選且同 hash/size 的本機檔案
        let remote = self.api.snapshot(latest_id)?.files();
        let sources = by_hash_sources(bound, local, &remote);
        let total = sources.len();
        if total > 0 {
            self.verify_stable(bound, local)?;
        }
        // 直接補傳 blob 不帶遊戲 ID，伺服器無法代為檢查。每段都要對照原先比對的版本。
        let expected = self.expected(game)?;
        let check_game = || self.recheck(&game.id, &expected, false);
        let mut in_progress = false;
        let mut done = 0;
        let transfer = self.begin_transfer(&game.id);
        for (hash, (target, entry)) in sources {
            self.set_status(&game.id, Status::Syncing { phase: SyncPhase::Upload, done, total });
            let path = target.resolve(&entry.path);
            if let Err(e) = self.api.upload_checked(hash, &path, entry.size, REPAIR_CHUNK, || {
                self.check_transfer(&game.id)?;
                check_game()?;
                self.check_transfer(&game.id)
            }) {
                // 另一台裝置正在補同一個 blob 不算同步失敗；不進錯誤退避，交給最後的旗標重讀判斷
                if e.code() == "upload_in_progress" {
                    in_progress = true;
                    continue;
                }
                if matches!(e, Error::LocalChanged) {
                    self.store.set_cache(&target.id, &HashMap::new())?;
                }
                return Err(e);
            }
            done += 1;
        }
        if done > 0 {
            self.set_status(&game.id, Status::Syncing { phase: SyncPhase::Upload, done, total });
        }

        transfer.finish()?;
        let fresh = check_game()?;
        if !fresh.has_missing_blobs {
            lock(&self.repair_misses).remove(&game.id);
            return Ok(Status::Synced);
        }
        if !in_progress {
            lock(&self.repair_misses).insert(game.id.clone(), attempt);
        }
        Ok(Status::MissingBlobs { message: missing_message(in_progress) })
    }

    /// 掃描目前內容，並確認仍是使用者在畫面上看到的那份。
    fn confirmed(&self, game_id: &str, seen: &str, source: Option<(&Source, &Files)>) -> Result<(Vec<Bound>, Files)> {
        let bound = self.bound(game_id)?;
        let local = self.scan_all(&bound)?;
        let current = local_preview_token(game_id, &bound, &local);
        let matches = match source {
            Some((source, files)) => version_token(&current, source, files, self.known_rescue(game_id)?) == seen,
            // 保留中斷後的本機內容時，畫面可能同時列出與舊副本的差異，但不會套用該副本。
            None => seen.split_once(':').map_or(seen, |(local, _)| local) == current,
        };
        if !matches {
            return Err(Error::LocalChanged);
        }
        Ok((bound, local))
    }

    fn source_files(&self, game_id: &str, source: &Source) -> Result<(Files, Option<Backup>)> {
        match source {
            Source::Snapshot { id } => Ok((owned(game_id, self.api.snapshot(id)?)?.files(), None)),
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
        let (files, _) = self.source_files(game_id, source)?;
        let bound = self.bound(game_id)?;
        let local = self.scan_all(&bound)?;
        let targets = bound
            .iter()
            .filter_map(|b| {
                let key = &b.target.key;
                Some((key.clone(), diff(&local[key], &covered(&b.target, &files)?)))
            })
            .collect();
        Ok(Preview {
            token: version_token(&local_preview_token(game_id, &bound, &local), source, &files, self.known_rescue(game_id)?),
            targets,
        })
    }

    /// 列出目前的本機內容（全部視為新增）。沒有備份也沒有遠端版本可比較時，供 `keep_interrupted` 確認。
    pub fn preview_current(&self, game_id: &str) -> Result<Preview> {
        let game_lock = self.game_lock(game_id);
        let _guard = lock(&game_lock);
        let bound = self.bound(game_id)?;
        let local = self.scan_all(&bound)?;
        Ok(Preview {
            token: local_preview_token(game_id, &bound, &local),
            targets: local.iter().map(|(key, files)| (key.clone(), diff(&[], files))).collect(),
        })
    }

    /// 檢查伺服器上是否有本裝置尚未解決的衝突（唯讀，不改寫本機資料庫）。
    fn has_device_open_conflict(&self, game: &Game) -> Result<bool> {
        if game.open_conflict_count == 0 {
            return Ok(false);
        }
        let device = self.device_id()?;
        Ok(self
            .api
            .open_conflicts(&game.id)?
            .into_iter()
            .any(|c| c.device_id == device))
    }

    /// 列出開始首次同步後每個位置會發生的事，供使用者決定是否開始。不改變任何狀態。
    pub fn first_sync(&self, game_id: &str) -> Result<FirstSync> {
        let _running = self.running();
        let game_lock = self.game_lock(game_id);
        let _guard = lock(&game_lock);
        self.first_sync_locked(game_id)
    }

    fn first_sync_locked(&self, game_id: &str) -> Result<FirstSync> {
        let row = self.store.game(game_id)?;
        if row.journal.is_some() {
            return Err(Error::Invalid("請先處理中斷後尚未復原的存檔".into()));
        }
        if row.conflict_id.is_some() {
            return Err(Error::Invalid("請先解決版本衝突後再開始首次同步".into()));
        }
        let game = self.api.game(game_id)?;
        if game.is_archived() {
            return Err(archived_error());
        }
        if self.has_device_open_conflict(&game)? {
            return Err(Error::Invalid("請先解決版本衝突後再開始首次同步".into()));
        }
        let bound = self.bound(game_id)?;
        if bound.is_empty() {
            return Err(Error::Invalid("請先設定存檔位置".into()));
        }
        let local = self.scan_all(&bound)?;
        let latest = game.latest.as_ref().map(|s| s.id.as_str());
        let remote = match latest {
            None => Files::new(),
            Some(id) => self.api.snapshot(id)?.files(),
        };
        let row = self.store.game(game_id)?;
        let settled = row.config_version == Some(game.config_version);
        let held = row
            .held
            .as_ref()
            .is_some_and(|h| is_held(&bound, &local, &remote, h, settled));
        let actions = if held {
            vec![FirstSyncAction::None; bound.len()]
        } else {
            let states = states(&bound, &local, &remote);
            first_actions(&states, self.comparison(&row, latest, settled, &states)?)
        };
        let mut target_meta: Vec<_> = bound
            .iter()
            .zip(&actions)
            .map(|(b, action)| {
                let base_files: Files = b
                    .base
                    .as_ref()
                    .map(|entries| [(b.target.key.clone(), b.target.covered(entries))].into())
                    .unwrap_or_default();
                (
                    b.target.key.as_str(),
                    b.target.path.to_string_lossy().into_owned(),
                    b.linked,
                    b.base.is_some(),
                    token(&base_files),
                    *action,
                )
            })
            .collect();
        target_meta.sort_by(|a, b| a.0.cmp(b.0));
        let mut unbound: Vec<String> = self
            .api
            .targets(game_id)?
            .into_iter()
            .map(|t| t.key)
            .filter(|key| !local.contains_key(key))
            .collect();
        unbound.sort();
        let seen = json!([
            "first-sync-v2",
            latest,
            game.config_version,
            settled,
            held,
            row.base_id,
            target_meta,
            unbound,
            token(&local),
        ])
        .to_string();
        let targets = bound.iter().zip(actions).map(|(b, action)| {
            let entries = &local[&b.target.key];
            FirstSyncTarget {
                key: b.target.key.clone(),
                path: b.target.path.clone(),
                files: entries.len(),
                bytes: entries.iter().map(|e| e.size).sum(),
                action,
            }
        });
        Ok(FirstSync {
            token: hash_bytes(seen.as_bytes()),
            targets: targets.collect(),
            unbound,
            held,
        })
    }

    /// 使用者明確同意開始首次同步，接著同步一次。`seen` 是使用者看到的 `first_sync` token。
    ///
    /// 這是解除 `AwaitingStart` 的唯一方法。不改動自動同步設定：關閉時只同步這一次。
    /// 兩邊內容不同的位置仍會停在 `Choose`，由使用者選擇後才傳輸；若處於本機還原保留狀態則進入 `Held`。
    pub fn start_first_sync(&self, game_id: &str, seen: &str) -> Result<Status> {
        self.act(game_id, || {
            if !self.awaiting_start(game_id)? {
                return Err(Error::Invalid("這款遊戲目前沒有等待開始首次同步".into()));
            }
            if self.first_sync_locked(game_id)?.token != seen {
                return Err(Error::Invalid(
                    "存檔、同步位置或伺服器版本剛有變動，請重新確認後再開始".into(),
                ));
            }
            self.store.set_awaiting_start(game_id, false)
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
        self.act_with_mode(game_id, RunMode::Choose, || {
            if self.interrupted(game_id)?.is_some() {
                return Err(Error::Invalid("請先選擇中斷後要使用的存檔".into()));
            }
            if self.awaiting_start(game_id)? {
                return Err(Error::Invalid(
                    "這款遊戲正在等待開始首次同步，請先確認並開始首次同步".into(),
                ));
            }
            if self.api.game(game_id)?.is_archived() {
                return Err(archived_error());
            }
            let snapshot = owned(game_id, self.api.snapshot(snapshot_id)?)?;
            let source = Source::Snapshot { id: snapshot_id.into() };
            let remote = snapshot.files();
            let (bound, local) = self.confirmed(game_id, seen, Some((&source, &remote)))?;
            let game = self.checked_game(game_id)?;
            if game.latest.as_ref().map(|s| s.id.as_str()) != Some(snapshot_id) {
                return Err(Error::Invalid("遠端版本已變更，請重新比對".into()));
            }
            let confirmed_all = states(&bound, &local, &remote).iter().all(|s| {
                keys.contains(&s.key) || s.local.is_empty() || s.remote.as_ref().is_none_or(|r| same(&s.local, r))
            });
            self.take(game_id, &bound, keys, &remote, Some(snapshot_id), use_remote.then_some((&local, self.expected(&game)?)))?;
            if confirmed_all {
                self.store.set_config_version(game_id, game.config_version)?;
            }
            Ok(())
        })
    }

    /// 只還原到本機，不改動 base。封存的遊戲也可以還原，解封後仍等待使用者決定是否上傳。
    pub fn restore(&self, game_id: &str, source: &Source, seen: &str) -> Result<Status> {
        self.act_with_mode(game_id, RunMode::Recover, || {
            let (files, backup) = self.source_files(game_id, source)?;
            let (bound, mut local) = self.confirmed(game_id, seen, Some((source, &files)))?;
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
            // 沒有換掉的目標可能仍是新舊混合的內容，不能就此恢復同步
            if let Some(paused) = self.store.game(game_id)?.journal.and_then(|j| j.paused)
                && changes.len() < bound.len()
                && backup.as_ref().is_none_or(|b| b.id != paused)
            {
                return Err(Error::Invalid(
                    "這個版本沒有包含所有存檔位置，無法取代中斷後的存檔".into(),
                ));
            }
            let after: Vec<_> = changes
                .iter()
                .map(|c| (c.target.key.clone(), c.remote.clone()))
                .collect();
            self.verify_stable(&bound, &local)?;
            self.apply(game_id, changes, "restore", None, backup.is_none(), &mut |target, entry, to| match &backup {
                None => self.api.download_checked(entry, to, || self.check_transfer(game_id)),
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
            self.hold(game_id, &bound, &local)
        })
    }

    /// 記錄只還原到本機之後的內容，不改動 base。內容與 base 相同時不需要等待使用者上傳；
    /// 但封存期間還有未確認的上傳，或 base 已不是最新版時，解封後會被換掉，一律等待。
    fn hold(&self, game_id: &str, bound: &[Bound], local: &Files) -> Result<()> {
        let row = self.store.game(game_id)?;
        let at_base = bound.iter().all(|b| {
            b.base
                .as_deref()
                .is_some_and(|base| same(&b.target.covered(base), &local[&b.target.key]))
        });
        // 檔案已經換掉，查詢失敗不可中止記錄；寧可多等使用者決定一次
        let settled = row.pending.is_none()
            && self
                .api
                .game(game_id)
                .is_ok_and(|g| g.latest.map(|s| s.id) == row.base_id);
        self.store
            .finish_restore(game_id, (!(settled && at_base)).then_some(local))?;
        self.prune(game_id)
    }

    /// 只換掉 `source` 這個檔案的變動。連同目前的綁定、本機內容，以及代表這次選擇與本機內容的 token 一起回傳。
    fn pick(&self, game_id: &str, source: &FileSource) -> Result<(Vec<Bound>, Files, Change, String)> {
        let refuse = |why: &str| Error::Invalid(format!("無法還原「{}」：{why}", source.path));
        // 只換一個檔案解決不了新舊混合的內容，也不可藉此恢復同步
        if self.interrupted(game_id)?.is_some() {
            return Err(refuse("請先選擇中斷後要使用的存檔"));
        }
        let bound = self.bound(game_id)?;
        let local = self.scan_all(&bound)?;
        let target = bound.iter().map(|b| &b.target).find(|t| t.key == source.target_key);
        let target = target.ok_or_else(|| refuse("這台裝置沒有設定它的位置"))?.clone();
        let snapshot = self.api.snapshot(&source.snapshot_id)?;
        if snapshot.game_id != game_id {
            return Err(refuse("這個版本不屬於這款遊戲"));
        }
        let files = snapshot.files().remove(&target.key).unwrap_or_default();
        let entry = files.into_iter().find(|e| e.path == source.path);
        let entry = entry.ok_or_else(|| refuse("這個版本沒有這個檔案"))?;
        if !target.covers(&entry) {
            return Err(refuse("它已被過濾規則排除"));
        }
        let seen = json!([source.snapshot_id, target.key, target.path, entry, local_preview_token(game_id, &bound, &local)]).to_string();
        let mine = local[&target.key].clone();
        let mut after = mine.clone();
        // 採用本機的大小寫，才不會改名或多出只差大小寫的目錄
        match after.iter().position(|e| fold(&e.path) == fold(&entry.path)) {
            Some(i) => {
                after[i] = FileEntry {
                    path: mine[i].path.clone(),
                    ..entry
                }
            }
            None => after.push(entry),
        }
        align_dirs(&mut after);
        // 需要移除其他檔案才放得下時（檔案與目錄同名）在此拒絕
        target.check(&after)?;
        let change = Change {
            target,
            local: mine,
            remote: after,
        };
        Ok((bound, local, change, hash_bytes(seen.as_bytes())))
    }

    /// 預覽只還原一個檔案的變動；已與本機相同時沒有任何變動。
    pub fn preview_file(&self, game_id: &str, source: &FileSource) -> Result<Preview> {
        let game_lock = self.game_lock(game_id);
        let _guard = lock(&game_lock);
        let (_, _, change, token) = self.pick(game_id, source)?;
        let diff = diff(&change.local, &change.remote);
        Ok(Preview {
            token,
            targets: [(change.target.key, diff)].into(),
        })
    }

    /// 只把一個檔案還原到本機，不改動 base 與其他檔案。`seen` 是同一個 `source` 的 `preview_file` token。
    ///
    /// 之後與還原整個版本相同：所有目前的內容（包含其他尚未上傳的變更）等到檔案再次改變，
    /// 或使用者以 `upload_held` 確認後才上傳，也不會被遠端新版覆蓋。
    pub fn restore_file(&self, game_id: &str, source: &FileSource, seen: &str) -> Result<Status> {
        self.act(game_id, || {
            let (bound, mut local, change, token) = self.pick(game_id, source)?;
            if token != seen {
                return Err(Error::LocalChanged);
            }
            // 沒有還原任何內容，不可讓其他尚未上傳的變更停下來等待
            if same(&change.local, &change.remote) {
                return Ok(());
            }
            self.verify_stable(&bound, &local)?;
            local.insert(change.target.key.clone(), change.remote.clone());
            self.apply(game_id, vec![change], "restore", None, true, &mut |_, entry, to| {
                self.api.download_checked(entry, to, || self.check_transfer(game_id))
            })?;
            self.hold(game_id, &bound, &local)
        })
    }

    /// 結果不明時記住第一次的 `expected_latest`，使用者再次發布同一版本時沿用：那次已成功就得到原結果，
    /// 沒成功而最新版已改變就被拒絕，不會蓋掉之後的新進度。使用者看到的是失敗，因此不自行重送。
    pub fn publish(&self, game_id: &str, snapshot_id: &str, expected_latest: &str) -> Result<Status> {
        self.act(game_id, || {
            self.require_active_history(game_id)?;
            let (expected, retried) = match self.store.game(game_id)?.publishing {
                Some((id, expected)) if id == snapshot_id => (expected, true),
                _ => (expected_latest.into(), false),
            };
            if let Err(e) = self.api.snapshot(snapshot_id).and_then(|s| owned(game_id, s)) {
                // 來源版本已不存在，重送也只會被拒絕，不必再等待先前的結果
                if retried && rejected(&e) {
                    self.confirm_live_on_missing(game_id, &e)?;
                    self.store.set_publishing(game_id, None)?;
                }
                return Err(e);
            }
            self.require_active_history(game_id)?;
            self.store.set_publishing(game_id, Some((snapshot_id, expected.as_str())))?;
            let result = self.api.publish(snapshot_id, &expected);
            // 封存時的拒絕只說明這一次沒有生效，先前結果不明的那次仍要保留
            let settled = match &result {
                Ok(()) => true,
                Err(e) => rejected(e) || (paused(e) && !retried),
            };
            if settled {
                if let Err(e) = &result {
                    self.confirm_live_on_missing(game_id, e)?;
                }
                self.store.set_publishing(game_id, None)?;
            }
            result
        })
    }

    /// `publish` 失敗後，這個版本是否仍可能已經發布（這次或先前送出而結果不明）。介面不可把它顯示成確定失敗。
    pub fn publish_unsettled(&self, game_id: &str, snapshot_id: &str) -> bool {
        self.store
            .game(game_id)
            .map_or(true, |g| g.publishing.is_some_and(|(id, _)| id == snapshot_id))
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
        self.act_with_mode(game_id, RunMode::Resolve, || {
            self.require_active_history(game_id)?;
            let submitted = owned(game_id, self.api.conflict(conflict_id)?.local_snapshot)?;
            let mine = submitted.summary.device_id == self.device_id()?;
            self.require_active_history(game_id)?;
            self.api.resolve(conflict_id, resolution, expected_latest)?;
            if mine && self.deferred(game_id)? {
                if keep_local {
                    self.store.set_setting(&format!("deferred:{game_id}"), "false")?;
                } else {
                    self.store.set_conflict(game_id, None)?;
                }
            }
            Ok(())
        })
    }

    /// 匯出並驗證整個版本。拒絕寫入任何遊戲的存檔位置，否則 ZIP 會被當成存檔上傳。
    pub fn export_snapshot(&self, snapshot_id: &str, to: &Path) -> Result<ExportManifest> {
        // 匯出途中結束程序會留下暫存檔
        let _running = self.running();
        let dest = located(to);
        if self.store.all_paths()?.iter().any(|(_, row)| dest.starts_with(located(&row.path))) {
            return Err(Error::Invalid(
                "不能匯出到同步中的存檔位置，否則會被當成存檔上傳。請選擇其他資料夾".into(),
            ));
        }
        self.api.export_snapshot(snapshot_id, to)
    }

    /// 核對只讀一次最新清單，不經過同步、待確認請求或基準更新。
    pub fn compare_backups(&self, game_id: &str) -> Result<BTreeMap<String, Option<bool>>> {
        let _running = self.running();
        let game_lock = self.game_lock(game_id);
        let _guard = lock(&game_lock);
        self.require_stopped(game_id)?;
        let latest = self.api.call(ureq::http::Method::GET, &format!("/games/{game_id}/latest"), None)?;
        let files = owned(game_id, latest)?.comparison_files()?;
        Ok(self.store.backups(game_id)?.into_iter().map(|backup| {
            let result = backup_location::compare_latest(game_id, &backup, &files);
            (backup.id, result)
        }).collect())
    }

    /// 變更目標或路徑，不接著同步；首次同步可能很久，由呼叫端安排。上傳結果未確認或衝突未解決時不可進行，否則會套用到錯的路徑。
    fn configure(&self, game_id: &str, action: impl FnOnce() -> Result<()>) -> Result<()> {
        let _running = self.running();
        let game_lock = self.game_lock(game_id);
        let _guard = lock(&game_lock);
        self.require_stopped(game_id)?;
        self.require_recovered(game_id)?;
        self.finish_pending(game_id)?;
        let row = self.store.game(game_id)?;
        if row.pending.is_some() {
            return Err(Error::Invalid(
                "遊戲已封存，且上次上傳的結果還沒確認。請先解除封存並同步，再變更同步設定".into(),
            ));
        }
        if row.conflict_id.is_some() {
            return Err(Error::Invalid("請先解決衝突，再變更同步設定".into()));
        }
        action()
    }

    // 舊版可能已綁定同一目錄的不同名稱，連結也可能在綁定後才更改。
    fn require_separate_paths<'a>(&self, targets: impl Iterator<Item = &'a Target>) -> Result<()> {
        let rows = self.store.all_paths()?;
        for target in targets {
            if backup_location::overlaps(&self.store, &target.path)? {
                return Err(Error::Invalid("存檔位置與本機備份目錄重疊，請先確認綁定位置".into()));
            }
            if rows.iter().any(|(_, row)| row.target_id != target.id && paths_overlap(&target.path, &row.path)) {
                return Err(Error::Invalid("存檔位置與另一個同步目標重疊，請先確認綁定位置".into()));
            }
        }
        Ok(())
    }

    fn check_path(&self, game_id: &str, target_id: &str, kind: Kind, path: &str) -> Result<()> {
        let bad = |why: &str| Err(Error::Invalid(format!("無法使用 {path}：{why}")));
        let new = PathBuf::from(path);
        if backup_location::overlaps(&self.store, &new)? {
            return bad("存檔位置不可與本機備份目錄重疊");
        }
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
        for (other, row) in self.store.all_paths()? {
            if row.target_id == target_id || !paths_overlap(&new, &row.path) {
                continue;
            }
            // 另一款遊戲可能正在開始遊玩或建立復原紀錄。已持有本款遊戲鎖，不可互等。
            let other_lock = self.game_lock(&other);
            let _guard = if other == game_id {
                None
            } else {
                let Ok(guard) = other_lock.try_lock() else {
                    return bad("另一款遊戲正在使用這個存檔位置");
                };
                Some(guard)
            };
            if !self.abandoned(&other, &row.target_id)? {
                return bad("與另一個同步目標重疊");
            }
            self.store.remove_path(&row.target_id)?;
        }
        Ok(())
    }

    /// 遊戲或目標已從 server 刪除，本機留下的綁定不可再占用位置。
    /// 本機遊玩、換檔中斷或仍在等待復原選擇時，都需要保留原位置。
    fn abandoned(&self, game_id: &str, target_id: &str) -> Result<bool> {
        if self.playing(game_id)?.is_some() || self.store.game(game_id)?.journal.is_some() {
            return Ok(false);
        }
        match self.api.targets(game_id) {
            Ok(targets) => Ok(targets.iter().all(|t| t.id != target_id)),
            Err(e) if e.code() == "game_not_found" => Ok(true),
            Err(e) => Err(e),
        }
    }

    pub fn bind(&self, game_id: &str, target: &SyncTarget, path: &str) -> Result<()> {
        self.configure(game_id, || self.bind_locked(game_id, target, path))
    }

    fn bind_locked(&self, game_id: &str, target: &SyncTarget, path: &str) -> Result<()> {
        self.check_path(game_id, &target.id, target.kind, path)?;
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
            self.check_path(game_id, "", kind, path)?;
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
        .all(|b| match (&b.base, covered(&b.target, remote)) {
            (Some(base), Some(remote)) => same(base, &remote),
            _ => true,
        })
}

/// 按 hash 直接補傳時使用的單段大小；server 的 maxUploadBytes 下限為 1 MiB。
const REPAIR_CHUNK: u64 = 1 << 20;

/// 補傳來源的身份與範圍：本機已核對的綁定路徑、目前篩選規則允許，且路徑、hash、size 都與遠端清單相同。
/// 被排除、未綁定或本機已改新進度的路徑一律不碰；回傳路徑也是本機 `local` 的實際相對路徑。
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
                out.entry(r.hash.as_str()).or_insert((&b.target, *l));
            }
        }
    }
    out
}

/// 手動補傳的 force 只在呼叫端已持有該遊戲鎖之後套用。
fn apply_repair_force(cache: &mut HashMap<String, (String, String, i64)>, game_id: &str, force: bool) {
    if force {
        cache.remove(game_id);
    }
}

/// 背景同步在同一版本、設定與本機內容已確認無法補齊時略過整批 HEAD。
/// 使用者明確要求重新檢查時必須重試。
fn skip_cached_repair(cached: Option<&(String, String, i64)>, attempt: &(String, String, i64), force: bool) -> bool {
    !force && cached.is_some_and(|prev| prev == attempt)
}

fn missing_message(in_progress: bool) -> String {
    if in_progress {
        "其他裝置正在補傳部分缺少的檔案，目前伺服器仍顯示缺檔。本次未建立任何版本；旗標清除後輪詢會自動回到已同步，也可稍後手動重新檢查。".into()
    } else {
        "伺服器最新版仍有這台裝置無法補齊的遺失檔案（可能在未綁定或已從遊戲移除的目標、已排除的路徑，或本機內容不同）。已補上本機持有且與遠端相同 hash 的部分；請在持有完整檔案且已綁定路徑的裝置同步，或從備份還原。不會自動反覆重試。".into()
    }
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
            directory: PathBuf::from("/tmp").join(key),
            config: String::new(),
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
    fn busy_files_have_a_bounded_backoff() {
        let waits = Mutex::new(Vec::new());
        let result: Result<()> = retry_busy(|d| waits.lock().unwrap().push(d.as_secs()), || {
            Err(Error::io("slot")(std::io::ErrorKind::WouldBlock.into()))
        });
        assert!(result.is_err());
        assert_eq!(*waits.lock().unwrap(), [15, 30, 60, 120]);
    }

    #[test]
    fn confirming_empty_cannot_authorize_another_replacement() {
        let states: Vec<_> = [("cleared", vec![]), ("edited", vec![file("a", "2")])]
            .into_iter()
            .map(|(key, local)| State {
                key: key.to_owned(), local, base: Some(vec![file("a", "1")]),
                remote: Some(vec![file("a", "1")]), remote_exists: true, linked: true,
            }).collect();
        let unknown = Comparison { settled: false, known_rules: false };
        assert_eq!(decide(&states, unknown), Plan::Choose(vec!["edited".into()]));
    }

    #[test]
    fn shared_sync_decisions() {
        let cases: Value = serde_json::from_str(include_str!("../../../tests/save-safety/sync.json")).unwrap();
        for case in cases["compare"].as_array().unwrap() {
            let excludes: Vec<_> = case["exclude"].as_str().into_iter().collect();
            let mut b = bound("save", &excludes);
            b.linked = case["linked"].as_bool().unwrap_or(true);
            let entries = |v: &Value| {
                v.as_object()
                    .unwrap()
                    .iter()
                    .map(|(path, text)| crate::manifest::entry(path, text.as_str().unwrap()))
                    .collect::<Vec<_>>()
            };
            if !case["base"].is_null() {
                b.base = Some(entries(&case["base"]));
            }
            let local = [("save".into(), b.target.covered(&entries(&case["local"])))].into();
            let remote = [("save".into(), entries(&case["remote"]))].into();
            let settled = case["configChanged"] != true;
            let decision = decide(&states(&[b], &local, &remote), Comparison { settled, known_rules: settled });
            let actual = match decision {
                Plan::UpToDate => "synced",
                Plan::Adopt(_) => "adopt",
                Plan::Upload => "upload",
                Plan::Download(_) => "download",
                Plan::Choose(_) => "choose",
                Plan::ConfirmEmpty(_) => "confirmEmpty",
                Plan::Conflict => "conflict",
            };
            assert_eq!(case["expect"], actual, "{}", case["name"]);
        }
    }

    struct NoToken;

    impl crate::api::TokenStore for NoToken {
        fn load(&self) -> Option<String> {
            None
        }
        fn save(&self, _: Option<&str>) -> std::result::Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn pause_refuses_running_operations_and_holds_back_new_ones() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("client.db")).unwrap();
        let engine = Engine::new(store, Api::new(String::new(), Box::new(NoToken)), Box::new(|| {}));

        let running = engine.running();
        assert!(engine.pause().is_none(), "操作進行中不可暫停");
        std::thread::scope(|scope| {
            let quit = scope.spawn(|| {
                let _guard = engine.wait_for_shutdown();
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!quit.is_finished(), "結束程式必須等待換檔完成");
            drop(running);
        });

        engine.store.set_options("manual", false, 5).unwrap();
        let paused = engine.pause().expect("沒有操作時可以暫停");
        std::thread::scope(|s| {
            let sync = s.spawn(|| engine.sync("game"));
            let unarchive = s.spawn(|| engine.set_archived("manual", false));
            let export = s.spawn(|| engine.export_snapshot("s1", &dir.path().join("s1.zip")));
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!(engine.status("game"), None, "暫停期間不可開始同步");
            assert!(!unarchive.is_finished(), "暫停期間不可解封");
            assert!(!export.is_finished(), "暫停期間不可匯出");
            drop(paused);
            sync.join().unwrap().unwrap();
            assert!(unarchive.join().unwrap().is_err(), "沒有登入時不可回報已解封");
            assert!(export.join().unwrap().is_err());
        });
        assert!(engine.status("game").is_some(), "放開後要繼續同步");
    }

    /// 沒有登入也連不到 server，任何需要連線的操作都會失敗。
    fn offline_engine(dir: &Path) -> Engine {
        let store = Store::open(&dir.join("client.db")).unwrap();
        Engine::new(store, Api::new("http://127.0.0.1:9".into(), Box::new(NoToken)), Box::new(|| {}))
    }

    #[cfg(unix)]
    #[test]
    fn existing_binding_must_not_be_redirected_into_the_backup_root() {
        let dir = tempfile::tempdir().unwrap();
        let engine = offline_engine(dir.path());
        let vault = dir.path().join("vault");
        backup_location::set_root(&engine.store, &vault).unwrap();
        let alias = dir.path().join("alias");
        fs::create_dir_all(alias.join("slot")).unwrap();
        let target = crate::scanner::test_target(Kind::Directory, &alias.join("slot"), &[]);
        engine.require_separate_paths([&target].into_iter()).unwrap();
        fs::rename(&alias, dir.path().join("original")).unwrap();
        fs::create_dir(vault.join("slot")).unwrap();
        std::os::unix::fs::symlink(&vault, alias).unwrap();
        assert!(engine.require_separate_paths([&target].into_iter()).is_err());
    }

    #[test]
    fn renewal_skips_a_busy_game_that_is_not_being_played() {
        let dir = tempfile::tempdir().unwrap();
        let engine = offline_engine(dir.path());
        let busy = engine.game_lock("uploading");
        let guard = lock(&busy);
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| sent.send(engine.renew_play("uploading")).unwrap());
            let result = received.recv_timeout(std::time::Duration::from_secs(2));
            drop(guard);
            result.expect("未遊玩的遊戲不應阻擋下一款遊戲續期").unwrap();
        });
    }

    #[test]
    fn waiting_game_does_nothing_until_the_user_starts_even_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let engine = offline_engine(dir.path());
        engine.store.set_awaiting_start("game", true).unwrap();
        assert_eq!(engine.status("game"), None, "還沒有任何位置時沒有可以開始的同步");
        let target = json!({ "id": "t", "key": "save", "kind": "directory",
            "includePatterns": ["**/*"], "excludePatterns": [], "bindings": [] });
        let path = dir.path().to_str().unwrap();
        engine.store.set_path("game", "t", path, &target.to_string()).unwrap();
        let held_files: Files = [("save".into(), vec![file("a", "h1")])].into();
        engine.store.set_held("game", Some(&held_files)).unwrap();
        // 重新啟動
        drop(engine);
        let engine = offline_engine(dir.path());
        assert_eq!(engine.status("game"), Some(Status::AwaitingStart), "不必先同步就能看到");
        // 輪詢、即時通知與檔案變動都只呼叫 `sync`；設定自動同步也不等於同意開始
        engine.store.set_options("game", true, 5).unwrap();
        assert_eq!(engine.sync("game").unwrap(), Status::AwaitingStart, "連 server 都不必問");
        // 等待開始時 upload_held 與 choose 都不可繞過或清除 held 保護
        assert!(engine.upload_held("game").is_err());
        assert!(engine.store.game("game").unwrap().held.is_some(), "不可靜默清除 held 保護");
        assert!(engine.choose("game", &["save".into()], true, "snap-1", "tok").is_err());
        // 讀不到 server 就無法讓使用者確認內容，因此不能開始
        assert!(engine.first_sync("game").is_err());
        assert!(engine.start_first_sync("game", "stale").is_err());
        assert!(engine.store.game("game").unwrap().awaiting_start, "失敗不可解除等待");
        assert_eq!(engine.status("game"), Some(Status::AwaitingStart));
    }

    #[test]
    fn backup_failures_survive_restart_without_replacing_play_or_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("unavailable");
        let engine = offline_engine(dir.path());
        let target = json!({"id":"t", "key":"save", "kind":"directory", "includePatterns":[], "excludePatterns":[]});
        engine.store.set_path("g", "t", save.to_str().unwrap(), &target.to_string()).unwrap();
        let conflict = Status::Conflict { conflict_id: "original".into() };
        assert_eq!(engine.reminder("g", &conflict).unwrap(), Some("conflict"));
        engine.set_deferred("g", true).unwrap();
        assert!(engine.sync_background("g").is_err());
        assert_eq!(engine.status("g"), Some(Status::Held));
        assert!(engine.progress_backup_failed("g").unwrap());
        drop(engine);

        let engine = offline_engine(dir.path());
        assert!(!engine.take_backup_reminder("other").unwrap());
        std::thread::scope(|scope| {
            let background = scope.spawn(|| engine.take_backup_reminder("g").unwrap());
            let renewal = engine.take_backup_reminder("g").unwrap();
            assert_ne!(background.join().unwrap(), renewal, "兩個排程只能提醒一次");
        });
        assert!(engine.sync_background("g").is_err());
        assert!(!engine.take_backup_reminder("g").unwrap());
        engine.store.set_setting("play:g", &json!({
            "sessionId":"s1", "startedAt":"2026-01-01T00:00:00Z"
        }).to_string()).unwrap();
        assert!(engine.renew_play("g").is_err());
        assert!(!engine.take_backup_reminder("g").unwrap());
        std::fs::create_dir(&save).unwrap();
        engine.renew_play("g").unwrap();
        assert!(!engine.progress_backup_failed("g").unwrap());
        std::fs::remove_dir(&save).unwrap();
        assert!(engine.renew_play("g").is_err());
        assert!(engine.take_backup_reminder("g").unwrap());
        assert!(engine.progress_backup_failed("g").unwrap());
        assert_eq!(engine.status("g"), Some(Status::Playing { local_only: true }));
        assert_eq!(engine.reminder("g", &conflict).unwrap(), None);
    }

    #[test]
    fn offline_backup_retry_rechecks_protection_without_starting_sync() {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("unavailable");
        let engine = offline_engine(dir.path()).with_wait(|_| {});
        let target = json!({"id":"t", "key":"save", "kind":"directory", "includePatterns":[], "excludePatterns":[]});
        engine.store.set_path("g", "t", save.to_str().unwrap(), &target.to_string()).unwrap();
        engine.set_deferred("g", true).unwrap();
        assert!(engine.sync_background("g").is_err());
        assert!(engine.retry_progress_backup("g").is_err());
        std::fs::create_dir(&save).unwrap();
        std::fs::write(save.join("slot"), "local").unwrap();
        engine.set_deferred("g", false).unwrap();
        assert!(!engine.retry_progress_backup("g").unwrap());
        engine.set_fixed("g", true).unwrap();
        engine.store.set_setting("play:g", &json!({
            "sessionId":"s1", "startedAt":"2026-01-01T00:00:00Z"
        }).to_string()).unwrap();
        assert!(!engine.retry_progress_backup("g").unwrap());
        engine.store.set_setting("play:g", "null").unwrap();
        assert!(engine.store.backups("g").unwrap().is_empty());
        assert!(engine.retry_progress_backup("g").unwrap());
        assert!(!engine.retry_progress_backup("g").unwrap());
        assert_eq!(engine.store.backups("g").unwrap().len(), 1);
        assert!(engine.fixed("g").unwrap());
        assert!(engine.store.game("g").unwrap().base_id.is_none());
    }

    #[test]
    fn reminders_survive_restart_and_rearm_after_success() {
        let dir = tempfile::tempdir().unwrap();
        let engine = offline_engine(dir.path());
        let now = Timestamp::now();
        let offline = Status::Offline { pending: false };
        engine.store.set_setting("last-compared:g", &now.to_string()).unwrap();
        let after = |seconds| Timestamp::from_second(now.as_second() + seconds).unwrap();
        assert!(engine.next_reminder("g", &offline, after(86399)).unwrap().is_none());
        assert!(engine.next_reminder("g", &offline, after(86400)).unwrap().is_none());
        assert_eq!(engine.next_reminder("g", &offline, after(86401)).unwrap(), Some("overdue"));
        drop(engine);
        let engine = offline_engine(dir.path());
        assert_eq!(engine.next_reminder("g", &offline, after(90000)).unwrap(), None);
        assert_eq!(engine.next_reminder("g", &Status::Synced, after(90000)).unwrap(), None);
        let conflict = Status::Conflict { conflict_id: "original".into() };
        assert_eq!(engine.next_reminder("g", &conflict, now).unwrap(), Some("conflict"));
        assert_eq!(engine.next_reminder("g", &conflict, now).unwrap(), None);
        assert_eq!(engine.next_reminder("g", &Status::Synced, now).unwrap(), None);
        assert_eq!(engine.next_reminder("g", &conflict, now).unwrap(), Some("conflict"));
        assert_eq!(engine.next_reminder("other", &Status::RecoveryRequired, now).unwrap(), Some("recovery"));
    }

    #[test]
    fn status_prioritizes_persisted_interrupted_and_conflict_over_awaiting_start() {
        let dir = tempfile::tempdir().unwrap();
        let engine = offline_engine(dir.path());
        let target = json!({ "id": "t", "key": "save", "kind": "directory",
            "includePatterns": ["**/*"], "excludePatterns": [], "bindings": [] });
        engine
            .store
            .set_path("game", "t", dir.path().to_str().unwrap(), &target.to_string())
            .unwrap();
        engine.store.set_awaiting_start("game", true).unwrap();
        engine.store.set_conflict("game", Some("c-1")).unwrap();
        drop(engine);

        let engine = offline_engine(dir.path());
        assert_eq!(
            engine.status("game"),
            Some(Status::Conflict {
                conflict_id: "c-1".into()
            }),
            "重啟後未解決衝突不可被等待開始蓋掉"
        );

        let journal = restore::Journal {
            backup_id: "b-1".into(),
            paused: Some("b-1".into()),
            targets: vec![],
        };
        engine.store.set_journal("game", Some(&journal)).unwrap();
        drop(engine);

        let engine = offline_engine(dir.path());
        assert_eq!(
            engine.status("game"),
            Some(Status::Interrupted { backup_id: None }),
            "重啟後替換中斷必須優先於衝突與等待開始"
        );
    }

    #[test]
    fn start_first_sync_rejects_game_not_awaiting_start() {
        let dir = tempfile::tempdir().unwrap();
        let engine = offline_engine(dir.path());
        assert!(engine.start_first_sync("game", "any-token").is_err());
    }

    #[test]
    fn first_sync_actions_match_what_the_engine_will_do() {
        use FirstSyncAction::{Choose, ConfirmEmpty, Conflict, Download, None as Same, Upload};
        let state_linked = |local: &str, base: Option<&str>, remote: Option<&str>, linked: bool| {
            let files = |hash: &str| if hash.is_empty() { vec![] } else { vec![file("a", hash)] };
            State {
                key: "save".into(),
                local: files(local),
                base: base.map(files),
                remote: remote.map(files),
                remote_exists: remote.is_some_and(|r| !r.is_empty()),
                linked,
            }
        };
        let state = |local: &str, base: Option<&str>, remote: Option<&str>| state_linked(local, base, remote, base.is_some());
        let fresh = |local, remote| state(local, None, remote);
        for (states, want) in [
            (vec![fresh("1", None), fresh("", None)], vec![Upload, Same]),
            (vec![fresh("", Some("1")), fresh("1", Some("1"))], vec![Download, Same]),
            (vec![fresh("2", Some("1")), fresh("1", None)], vec![Choose, Upload]),
            // 既有目標已同步，只有新目標要上傳
            (vec![state("1", Some("1"), Some("1")), fresh("1", None)], vec![Same, Upload]),
            // 既有目標有遠端新版時，與新目標的上傳會成為衝突（先上傳本機建立衝突版本）
            (vec![state("1", Some("1"), Some("2")), fresh("1", None)], vec![Conflict, Conflict]),
            (vec![state("2", Some("1"), Some("3")), fresh("", Some("1"))], vec![Conflict, Download]),
            // 既有目標清空與另一目標遠端新版並存：遠端新版不會先下載
            (
                vec![state("1", Some("1"), Some("2")), state("", Some("1"), Some("1"))],
                vec![Conflict, ConfirmEmpty],
            ),
            // 單目標本機清空但遠端有檔案
            (vec![state("", Some("1"), Some("1"))], vec![ConfirmEmpty]),
            // 重登入成新裝置（!linked 但有 base）且本機空位置走首次連結下載，不受新目標上傳影響
            (
                vec![state_linked("", Some("1"), Some("2"), false), fresh("1", None)],
                vec![Download, Upload],
            ),
        ] {
            assert_eq!(first_actions(&states, Comparison { settled: true, known_rules: true }), want);
        }
    }

    #[test]
    fn manual_repair_waits_for_pause_before_forcing_and_releases_the_gate() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("client.db")).unwrap();
        let engine = Engine::new(store, Api::new(String::new(), Box::new(NoToken)), Box::new(|| {}));
        lock(&engine.repair_misses).insert("game".into(), ("latest".into(), "token".into(), 1));

        let paused = engine.pause().expect("沒有操作時可以暫停");
        std::thread::scope(|s| {
            let repair = s.spawn(|| engine.sync_repair("game"));
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!(engine.status("game"), None, "暫停期間不可開始手動補傳");
            assert!(lock(&engine.repair_misses).contains_key("game"), "暫停期間 force 不可生效");
            drop(paused);
            repair.join().unwrap().unwrap();
        });
        assert!(engine.status("game").is_some(), "放開後要繼續補傳");
        assert!(!lock(&engine.repair_misses).contains_key("game"));
        assert!(engine.pause().is_some(), "補傳結束後要能再次暫停");
    }

    #[test]
    fn archived_refusal_does_not_settle_unanswered_requests() {
        assert!(paused(&archived_error()));
        assert!(!rejected(&archived_error()));
        let failed = Error::Api {
            status: 409,
            code: "snapshot_already_failed".into(),
            message: String::new(),
            conflict_id: None,
        };
        assert!(rejected(&failed) && !paused(&failed));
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

        let sources = by_hash_sources(&bound, &local, &remote);
        assert_eq!(sources.len(), 1);
        assert!(sources.contains_key("h1"), "只可補傳綁定、未排除且與遠端同 hash 的內容");

        // 本機同名檔案已有新進度（hash 不同）時也不可拿來補遠端該路徑的舊 hash
        let changed_local: Files = [("save".into(), vec![file("a.sav", "new-hash")])].into();
        assert!(by_hash_sources(&bound, &changed_local, &remote).is_empty());
    }

    #[test]
    fn two_local_sources_can_heal_shared_missing_hashes_without_snapshots() {
        // 模擬甲、乙兩台裝置同時以相同內容補同一批遺失 hash：按 hash 上傳只增補集合，不需建立或完成版本
        let bound_a = vec![bound("save", &["logs/**"])];
        let bound_b = vec![bound("save", &["logs/**"])];
        let local_a: Files = [("save".into(), vec![file("a.sav", "h1"), file("b.sav", "h2")])].into();
        let local_b: Files = [("save".into(), vec![file("b.sav", "h2"), file("a.sav", "h1")])].into();
        let remote: Files = [("save".into(), vec![file("a.sav", "h1"), file("b.sav", "h2")])].into();
        let mut missing: HashSet<&str> = ["h1", "h2"].into();

        for (bound, local) in [(&bound_a, &local_a), (&bound_b, &local_b)] {
            let sources = by_hash_sources(bound, local, &remote);
            for hash in sources.keys() {
                missing.remove(hash);
            }
        }
        assert!(missing.is_empty(), "兩台裝置補完後所有遺失 hash 都補齊且不需改動 snapshot");
    }

    #[test]
    fn background_repair_skips_identical_cached_miss_but_manual_retry_does_not() {
        let attempt = ("latest".to_string(), "token".to_string(), 3);
        assert!(skip_cached_repair(Some(&attempt), &attempt, false));
        assert!(!skip_cached_repair(Some(&attempt), &attempt, true));
        let changed = ("latest".to_string(), "other".to_string(), 3);
        assert!(!skip_cached_repair(Some(&attempt), &changed, false));
    }

    #[test]
    fn manual_force_still_retries_after_background_refills_cache() {
        let attempt = ("latest".to_string(), "token".to_string(), 3);
        let mut cache = HashMap::from([("g".to_string(), attempt.clone())]);
        // 若手動在取鎖前清快取，背景可在手動取得遊戲鎖前重填。
        cache.insert("g".into(), attempt.clone());
        assert!(skip_cached_repair(cache.get("g"), &attempt, false), "背景必須維持防重試");
        assert!(
            !skip_cached_repair(cache.get("g"), &attempt, true),
            "手動 force 即使快取仍在也不可略過"
        );
        apply_repair_force(&mut cache, "g", true);
        assert!(cache.get("g").is_none());
        cache.insert("g".into(), attempt.clone());
        assert!(!skip_cached_repair(cache.get("g"), &attempt, true));
    }
}
