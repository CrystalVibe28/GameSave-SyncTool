//! 自動同步排程：檔案變動後等待靜止，另外定期輪詢 server 與完整掃描。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::event::{EventKind, ModifyKind};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use savehub_core::api::{Game, SyncTarget};
use savehub_core::engine::{Engine, Status};
use savehub_core::events::{
    ConnectionState, DEFAULT_CONNECTED_POLL_INTERVAL, DEFAULT_MAX_PENDING_EVENTS, EventConfig, EventNotice,
    EventReceiver, EventSubscriber, ReloadPlan,
};
use savehub_core::manifest::fold;
use savehub_core::scanner::{Kind, Rules};
use savehub_core::{APP_DIR, Error};

/// 遊戲常連續寫入多個檔案，靜止這麼久才視為存檔完成。
const DEBOUNCE: Duration = Duration::from_secs(10);
/// 零星寫入持續不斷時，最長延後這麼久就必須嘗試同步，避免無限 debounce。
const MAX_WAIT: Duration = Duration::from_secs(60);
/// 超過 MAX_WAIT 的強制觸發仍需至少這麼久的寫入靜止，避免讀取正在寫一半的檔案。
const MIN_QUIET: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_secs(60);
/// 監看可能漏掉事件（網路磁碟、緩衝區溢位），定期完整掃描補上。
const FULL_SCAN: Duration = Duration::from_secs(600);
const RETRY: [Duration; 4] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
    Duration::from_secs(3600),
];

pub enum Message {
    Changed(PathBuf),
    /// watcher 回報錯誤（例如緩衝區溢位或監看失效），需要重建並補掃描。
    WatchError(String),
    /// 發生移除或改名的路徑；若包含監看根目錄本身，舊監看可能已被系統／後端解除，須強制 unwatch 後重掛。
    PathsRemovedOrRenamed(Vec<PathBuf>),
    /// 同步設定已變更，儘快同步這款遊戲。
    Due(String),
    /// 使用者改了設定或登入狀態，立即重新輪詢。
    Refresh,
    /// 登入成功；先前停止的即時通知可以重新連線一次。
    LoggedIn,
    /// 手動同步或相關操作已完成，更新排程狀態，避免剛遇到配額上限又自動重試。
    Synced(ManualSync),
}

pub struct ManualSync {
    pub game_id: String,
    pub started_at: Instant,
    pub outcome: Outcome,
    /// 本次操作是否主動解除封存，用於對齊輪詢後預期改變的封存旗標。
    pub unarchived: bool,
}

/// 最近一次輪詢的結果與檔案監看狀態。
#[derive(Default)]
pub struct Remote {
    pub games: Vec<Game>,
    /// 只供遊玩中的本機操作。不得加入輪詢標記、同步排程或續租清單。
    pub missing: Vec<Game>,
    pub error: Option<String>,
    pub watcher_error: Option<String>,
    /// 各遊戲的歷史版本或同步目標收到變更提示的次數，畫面據此重讀正在顯示的內容。
    pub revisions: HashMap<String, u64>,
}

/// 即時通知（ADR-019）只用來提早輪詢；重連、退避與換 token 由 core 的背景執行緒處理。
#[derive(Default)]
struct Realtime {
    connection: Option<(EventSubscriber, EventReceiver)>,
}

impl Realtime {
    fn state(&self) -> Option<ConnectionState> {
        self.connection.as_ref().map(|(subscriber, _)| subscriber.state())
    }

    /// `allowed` 在程式啟動與每次登入時各給一次連線機會，用掉後清除。
    fn connect(&mut self, engine: &Arc<Engine>, allowed: &mut bool) {
        if !*allowed {
            return;
        }
        let state = self.state();
        if can_start(state.as_ref()) {
            // 先等舊連線的執行緒結束並釋放每裝置唯一的名額
            self.connection = None;
            self.connection = EventSubscriber::start_for_engine(engine.clone(), EventConfig::default()).ok();
            *allowed = false;
        } else if state.is_some_and(|s| s.is_connected()) {
            *allowed = false;
        }
    }

    /// 取出已過合併窗口的提示；沒有時為空。
    fn hints(&self) -> ReloadPlan {
        let mut hints = ReloadPlan::default();
        if let Some((_, receiver)) = &self.connection {
            while let Some(notice) = receiver.try_recv() {
                if let EventNotice::Reload(plan) = notice {
                    hints.merge(plan, DEFAULT_MAX_PENDING_EVENTS);
                }
            }
        }
        hints
    }
}

/// 進行中的連線會自行跟上新的 token，不需重建；登出、被取代（4409）或舊版 server 才會停止。
fn can_start(state: Option<&ConnectionState>) -> bool {
    state.is_none_or(ConnectionState::is_stopped)
}

/// 只有即時通知與上次輪詢都正常時才放寬輪詢。
fn poll_interval(realtime: Option<&ConnectionState>, online: bool) -> Duration {
    match realtime {
        Some(state) if online => state.recommended_poll_interval(POLL, DEFAULT_CONNECTED_POLL_INTERVAL),
        _ => POLL,
    }
}

/// 缺檔與封存也放進標記：最新版 id 不變，但開始或停止缺檔、封存或解封時都要重新觸發檢查。
/// 封存的遊戲仍會呼叫 `sync`，由 core 停在封存狀態，不會傳輸任何檔案。
type Marker = (Option<String>, i64, i64, bool, bool);

struct Dirty {
    first: Instant,
    last: Instant,
}

impl Dirty {
    fn due(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last) >= DEBOUNCE
            || (now.saturating_duration_since(self.first) >= MAX_WAIT
                && now.saturating_duration_since(self.last) >= MIN_QUIET)
    }
}

struct Last {
    marker: Marker,
    at: Instant,
    failures: usize,
    writing: bool,
    /// 配額超額後暫停自動重試，直到本機存檔或遠端標記／設定有實質變更，或使用者手動同步。
    quota_paused: bool,
    next_retry: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    failed: bool,
    writing: bool,
    quota_paused: bool,
}

fn marker(game: &Game) -> Marker {
    (
        game.latest.as_ref().map(|s| s.id.clone()),
        game.config_version,
        game.open_conflict_count,
        game.has_missing_blobs,
        game.is_archived(),
    )
}

fn is_quota_exceeded_message(message: &str) -> bool {
    message.contains("quota_exceeded")
}

pub fn is_quota_exceeded_error(err: &Error) -> bool {
    err.code() == "quota_exceeded" || is_quota_exceeded_message(&err.to_string())
}

fn is_unsettled(message: &str) -> bool {
    // 對應 core 的「檔案持續變動，稍後會再試」與 Error::LocalChanged 訊息
    message.contains("檔案持續變動") || message.contains("本機檔案剛被修改")
}

pub fn classify(result: &savehub_core::Result<Status>) -> Outcome {
    match result {
        Ok(Status::Error { message }) if is_quota_exceeded_message(message) => Outcome {
            failed: false,
            writing: false,
            quota_paused: true,
        },
        Err(err) if is_quota_exceeded_error(err) => Outcome {
            failed: false,
            writing: false,
            quota_paused: true,
        },
        Ok(Status::Offline { .. }) | Err(Error::Network(_)) => Outcome {
            failed: true,
            writing: false,
            quota_paused: false,
        },
        Ok(Status::Error { message }) if is_unsettled(message) => Outcome {
            failed: true,
            writing: true,
            quota_paused: false,
        },
        Err(Error::LocalChanged) => Outcome {
            failed: true,
            writing: true,
            quota_paused: false,
        },
        Ok(Status::AwaitingStart) | Err(Error::Cancelled) => Outcome {
            failed: false,
            writing: false,
            quota_paused: false,
        },
        Ok(Status::Error { .. }) | Err(_) => Outcome {
            failed: true,
            writing: false,
            quota_paused: false,
        },
        Ok(_) => Outcome {
            failed: false,
            writing: false,
            quota_paused: false,
        },
    }
}

/// 只有從手動模式重新開啟自動同步時，才需要立即排入同步；原本就開啟自動同步時更改備份份數或保留設定不應重試配額暫停。
pub fn should_enqueue_due_on_options_change(was_auto_sync: bool, auto_sync: bool) -> bool {
    !was_auto_sync && auto_sync
}

fn retry_delay(failures: usize, writing: bool) -> Duration {
    if writing {
        DEBOUNCE
    } else {
        RETRY[(failures.max(1) - 1).min(RETRY.len() - 1)]
    }
}

fn due_game(dirty: Option<&Dirty>, last: Option<&Last>, online: bool, current: &Marker, now: Instant) -> bool {
    if let Some(d) = dirty {
        return d.due(now);
    }
    let Some(l) = last else {
        return true;
    };
    if l.quota_paused {
        // 配額超額不走退避重試，也不因定期完整掃描再試；只等本機變動或遠端標記改變
        return online && l.marker != *current;
    }
    if l.failures > 0 || l.writing {
        return online && now >= l.next_retry;
    }
    online && (l.marker != *current || now.saturating_duration_since(l.at) >= FULL_SCAN)
}

fn run_due(
    engine: &Engine,
    game: &Game,
    dirty: &mut HashMap<String, Dirty>,
    last: &mut HashMap<String, Last>,
    online: bool,
    now: Instant,
) -> Option<savehub_core::Result<Status>> {
    let id = &game.id;
    if due_game(dirty.get(id), last.get(id), online, &marker(game), now) {
        // 先清除，同步期間的新變動才會再觸發一次
        dirty.remove(id);
        return Some(engine.sync_background(id));
    }
    // NAS 離線時，備份磁碟仍可能重新接上。只補做本機備份，且不更新遠端比對時間或標記。
    if !online
        && !dirty.contains_key(id)
        && let Some(l) = last.get_mut(id)
        && !l.quota_paused
        && !l.writing
        && l.failures > 0
        && now >= l.next_retry
        && engine.progress_backup_failed(id).unwrap_or(false)
    {
        let result = engine.retry_progress_backup(id);
        let writing = matches!(result, Err(Error::LocalChanged));
        match result {
            Ok(true) => l.failures = 0,
            Ok(false) => {} // 取得鎖時保護狀態已改變，不改成執行同步
            Err(_) if writing => {} // 沿用短等待，但不標成 dirty，以免啟動一般同步
            Err(_) => l.failures += 1,
        }
        l.next_retry = now.max(Instant::now()) + retry_delay(l.failures, writing);
    }
    None
}

fn record_outcome(
    last: &mut HashMap<String, Last>,
    dirty: &mut HashMap<String, Dirty>,
    game_id: &str,
    marker: Marker,
    outcome: &Outcome,
    at: Instant,
) {
    let prev_failures = last.get(game_id).map_or(0, |l| l.failures);
    let failures = if outcome.writing {
        // 檔案仍在寫入不算累積失敗，不升級到一小時退避
        prev_failures
    } else if outcome.failed {
        prev_failures + 1
    } else {
        0
    };
    if outcome.writing {
        // 重新排入短 debounce，寫入穩定後就能儘快完成同步
        dirty.insert(game_id.to_string(), Dirty { first: at, last: at });
    }
    last.insert(
        game_id.to_string(),
        Last {
            marker,
            at,
            failures,
            writing: outcome.writing,
            quota_paused: outcome.quota_paused,
            next_retry: at + retry_delay(failures, outcome.writing),
        },
    );
}

fn markers_by_id(games: &[Game]) -> HashMap<String, Marker> {
    games.iter().map(|g| (g.id.clone(), marker(g))).collect()
}

fn apply_manual_syncs(
    manuals: Vec<ManualSync>,
    prev_markers: &HashMap<String, Marker>,
    post_markers: &HashMap<String, Marker>,
    last: &mut HashMap<String, Last>,
    dirty: &mut HashMap<String, Dirty>,
    at: Instant,
) {
    for manual in manuals {
        if dirty
            .get(&manual.game_id)
            .is_some_and(|d| d.last <= manual.started_at)
        {
            dirty.remove(&manual.game_id);
        }
        let recorded_marker = if manual.outcome.quota_paused {
            // 配額超額沒有改動遠端版本；若操作期間其他裝置更新了遠端，保留原本標記讓下一輪重評
            match prev_markers.get(&manual.game_id).cloned() {
                Some(mut expected) => {
                    if manual.unarchived {
                        expected.4 = false;
                    }
                    Some(expected)
                }
                None => post_markers.get(&manual.game_id).cloned(),
            }
        } else {
            post_markers
                .get(&manual.game_id)
                .cloned()
                .or_else(|| prev_markers.get(&manual.game_id).cloned())
        };
        if let Some(m) = recorded_marker {
            record_outcome(last, dirty, &manual.game_id, m, &manual.outcome, at);
        }
    }
}

/// 遊玩續期與暫停同步時的本機備份可能直接回傳錯誤，沒有新的同步狀態。
pub(crate) fn notify_reminders(
    engine: &Engine,
    id: &str,
    status: Option<&Status>,
    mut notify: impl FnMut(&'static str),
) {
    if engine.take_backup_reminder(id).unwrap_or(false) {
        notify("backup");
    }
    if let Some(status) = status
        && let Ok(Some(reason)) = engine.reminder(id, status)
    {
        notify(reason);
    }
}

pub fn run(
    engine: Arc<Engine>,
    remote: Arc<Mutex<Remote>>,
    changed: impl Fn(),
    notify_attention: impl Fn(&Game, &str),
    sender: Sender<Message>,
    messages: Receiver<Message>,
) {
    let mut watcher = create_watcher(&sender).ok();
    let mut watched_roots: BTreeMap<PathBuf, RecursiveMode> = BTreeMap::new();
    let mut watched: Vec<(String, PathBuf, Kind)> = engine.watch_paths().unwrap_or_default();
    let mut filters = watch_filters(&engine);
    let mut dirty: HashMap<String, Dirty> = HashMap::new();
    let mut last: HashMap<String, Last> = HashMap::new();
    let mut next_poll = Instant::now();
    // 監看的重掛與重建不隨輪詢放寬，外接碟接回後仍能在一分鐘內恢復
    let mut next_watch = Instant::now();
    let mut realtime = Realtime::default();
    let mut connect_allowed = true;
    let mut rebuild_requested = false;
    let mut next_rebuild = Instant::now();
    loop {
        let mut removed_or_renamed: Vec<PathBuf> = Vec::new();
        let mut manual_syncs: Vec<ManualSync> = Vec::new();
        let mut message = messages.recv_timeout(Duration::from_secs(1));
        loop {
            match message {
                Ok(Message::Changed(path)) => {
                    if let Some(game_id) = filtered_owner(&watched, &filters, &path) {
                        let now = Instant::now();
                        dirty
                            .entry(game_id.to_string())
                            .and_modify(|d| d.last = now)
                            .or_insert(Dirty { first: now, last: now });
                    }
                }
                Ok(Message::PathsRemovedOrRenamed(paths)) => removed_or_renamed.extend(paths),
                Ok(Message::WatchError(err)) => {
                    // 只記下需要重建，實際重建受限於 next_rebuild，避免錯誤風暴導致每秒重建與輪詢
                    rebuild_requested = true;
                    let mut r = remote.lock().unwrap_or_else(|e| e.into_inner());
                    if r.watcher_error.is_none() {
                        r.watcher_error = Some(format!("檔案監看異常（{err}），將自動重建並補掃描"));
                        drop(r);
                        changed();
                    }
                }
                Ok(Message::Due(game_id)) => {
                    manual_syncs.retain(|m| m.game_id != game_id);
                    last.remove(&game_id);
                    next_poll = Instant::now();
                }
                Ok(Message::Refresh) => next_poll = Instant::now(),
                Ok(Message::LoggedIn) => {
                    manual_syncs.clear();
                    last.clear();
                    dirty.clear();
                    connect_allowed = true;
                    next_poll = Instant::now();
                }
                Ok(Message::Synced(manual)) => {
                    manual_syncs.push(manual);
                    next_poll = Instant::now();
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
            message = messages.recv_timeout(Duration::ZERO);
        }
        realtime.connect(&engine, &mut connect_allowed);
        let hints = realtime.hints();
        let connection = realtime.state();
        let now = Instant::now();
        if !hints.is_empty() {
            next_poll = now;
        } else if !connection.as_ref().is_some_and(ConnectionState::is_connected) {
            // 斷線時不等放寬後的輪詢
            next_poll = next_poll.min(now + POLL);
        }
        let mut roots_reconcile = false;
        if !removed_or_renamed.is_empty() {
            // 目錄在兩次輪詢間被刪除又重建時，root.exists() 會恢復 true；收到根目錄本身的移除或改名事件必須先卸載舊監看
            let matched = matching_roots(&watched, &removed_or_renamed);
            if !matched.is_empty() {
                roots_reconcile = true;
                if let Some(w) = &mut watcher {
                    for root in matched {
                        // 公開 unwatch 會同步等到後端移除監看（Windows UnwatchAck）後才回傳，避免與隨後的 watch 競態
                        let _ = w.unwatch(&root);
                        watched_roots.remove(&root);
                    }
                }
            }
        }
        let do_poll = now >= next_poll;
        let do_rebuild = should_rebuild(rebuild_requested, watcher.is_some(), now, next_rebuild);
        if do_poll || do_rebuild || roots_reconcile || now >= next_watch {
            next_watch = now + POLL;
            let wanted = engine.watch_paths().unwrap_or_default();
            if do_rebuild {
                watcher = create_watcher(&sender).ok();
                watched_roots.clear();
                rebuild_requested = false;
                next_rebuild = now + POLL;
            }
            let (reattached, mut watcher_error) = match &mut watcher {
                Some(w) => {
                    let report = watch(w, &mut watched_roots, &wanted);
                    let err = report
                        .error
                        .map(|err| format!("部分存檔位置暫時無法即時監看，將以定期掃描補上：{err}"));
                    (report.added, err)
                }
                None => (
                    Vec::new(),
                    Some("無法啟動檔案監看，將以每分鐘輪詢與定期掃描同步，並持續重試".into()),
                ),
            };
            if !do_rebuild && rebuild_requested && watcher_error.is_none() {
                // 尚未到退避時間重建前，先保留錯誤提示避免輪詢時閃爍消失
                watcher_error = Some("檔案監看回報異常，將於下一次監看重整時重建並補掃描".into());
            }
            watched = wanted;
            filters = watch_filters(&engine);

            let mut manual_markers = None;
            if do_poll {
                let (was_online, prev_markers) = {
                    let r = remote.lock().unwrap_or_else(|e| e.into_inner());
                    let markers = if manual_syncs.is_empty() {
                        HashMap::new()
                    } else {
                        markers_by_id(&r.games)
                    };
                    (r.error.is_none(), markers)
                };
                poll(&engine, &remote);
                let (online, post_markers) = {
                    let mut r = remote.lock().unwrap_or_else(|e| e.into_inner());
                    note_hints(&mut r, &hints);
                    let markers = if manual_syncs.is_empty() {
                        HashMap::new()
                    } else {
                        markers_by_id(&r.games)
                    };
                    (r.error.is_none(), markers)
                };
                next_poll = now + poll_interval(connection.as_ref(), online);
                clear_backoff_on_reconnect(was_online, online, &mut last);
                if !manual_syncs.is_empty() {
                    manual_markers = Some((prev_markers, post_markers));
                }
            }
            if do_rebuild {
                // 完整重建只清除無失敗且未因配額暫停的基準以補掃描，保留一般失敗退避與配額暫停（B2）
                clear_clean_after_rebuild(&mut last);
            } else if !reattached.is_empty() {
                // 根目錄重新掛上（如外接碟接回）：相關遊戲立即到期同步，補上重掛前已存在的新存檔
                for game_id in games_for_roots(&watched, &reattached) {
                    last.remove(&game_id);
                }
            }
            if let Some((prev_markers, post_markers)) = manual_markers {
                apply_manual_syncs(
                    manual_syncs,
                    &prev_markers,
                    &post_markers,
                    &mut last,
                    &mut dirty,
                    Instant::now(),
                );
            }
            {
                let mut r = remote.lock().unwrap_or_else(|e| e.into_inner());
                r.watcher_error = watcher_error.clone();
            }
            changed();
        }
        let (games, online) = {
            let remote = remote.lock().unwrap_or_else(|e| e.into_inner());
            (remote.games.clone(), remote.error.is_none())
        };
        for game in games {
            if !engine.store.game(&game.id).is_ok_and(|g| g.auto_sync) {
                continue;
            }
            let Some(result) = run_due(&engine, &game, &mut dirty, &mut last, online, Instant::now()) else {
                continue;
            };
            notify_reminders(&engine, &game.id, result.as_ref().ok(), |reason| notify_attention(&game, reason));
            let outcome = classify(&result);
            let at = Instant::now();
            if !outcome.failed && !outcome.quota_paused {
                next_poll = at;
            }
            record_outcome(&mut last, &mut dirty, &game.id, marker(&game), &outcome, at);
        }
    }
}

/// 只記下畫面該重讀哪些遊戲；是否同步仍由輪詢結果與各遊戲的自動同步設定決定。
fn note_hints(remote: &mut Remote, hints: &ReloadPlan) {
    for game in &remote.games {
        if hints.needs_targets_reload(&game.id) || hints.needs_snapshots_reload(&game.id) {
            *remote.revisions.entry(game.id.clone()).or_default() += 1;
        }
    }
}

fn should_rebuild(rebuild_requested: bool, watcher_alive: bool, now: Instant, next_rebuild: Instant) -> bool {
    (rebuild_requested || !watcher_alive) && now >= next_rebuild
}

/// 重連成功時只清除失敗退避（包含一小時退避）與寫入中重試；配額暫停不可清掉，否則會立刻再次超額。
fn clear_backoff_on_reconnect(was_online: bool, online: bool, last: &mut HashMap<String, Last>) {
    if !was_online && online {
        last.retain(|_, l| l.quota_paused || (l.failures == 0 && !l.writing));
    }
}

/// 完整重建 watcher 後只讓原本沒有失敗或配額暫停的遊戲立即補掃描；失敗退避與配額暫停中的遊戲保留原狀態。
fn clear_clean_after_rebuild(last: &mut HashMap<String, Last>) {
    last.retain(|_, l| l.failures > 0 || l.quota_paused);
}

fn is_remove_or_rename(kind: &EventKind) -> bool {
    matches!(kind, EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)))
}

/// 找出事件路徑中恰好是監看根目錄本身（不是根目錄內的子檔案）的根目錄清單。
fn matching_roots(watched: &[(String, PathBuf, Kind)], paths: &[PathBuf]) -> Vec<PathBuf> {
    if paths.is_empty() {
        return Vec::new();
    }
    let targets: HashSet<String> = paths.iter().map(|p| fold_key(p)).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, path, kind) in watched {
        let (root, _) = root_of(path, *kind);
        if targets.contains(&fold_key(&root)) && seen.insert(root.clone()) {
            out.push(root);
        }
    }
    out
}

fn games_for_roots(wanted: &[(String, PathBuf, Kind)], roots: &[PathBuf]) -> Vec<String> {
    if roots.is_empty() {
        return Vec::new();
    }
    let root_keys: HashSet<String> = roots.iter().map(|r| fold_key(r)).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (game_id, path, kind) in wanted {
        let (root, _) = root_of(path, *kind);
        if root_keys.contains(&fold_key(&root)) && seen.insert(game_id.clone()) {
            out.push(game_id.clone());
        }
    }
    out
}

fn create_watcher(sender: &Sender<Message>) -> notify::Result<RecommendedWatcher> {
    let tx = sender.clone();
    notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
        Ok(event) if event.need_rescan() => {
            // 緩衝區溢位等情況可能以不帶路徑的 rescan 事件回報；不能只看 paths，必須補掃描
            for path in event.paths {
                let _ = tx.send(Message::Changed(path));
            }
            let _ = tx.send(Message::WatchError("檔案監看回報可能遺漏事件（rescan），需要重新掃描".into()));
        }
        Ok(event) if !event.kind.is_access() => {
            if is_remove_or_rename(&event.kind) && !event.paths.is_empty() {
                let _ = tx.send(Message::PathsRemovedOrRenamed(event.paths.clone()));
            }
            for path in event.paths {
                let _ = tx.send(Message::Changed(path));
            }
        }
        Ok(_) => {}
        Err(e) => {
            let _ = tx.send(Message::WatchError(e.to_string()));
        }
    })
}

fn poll(engine: &Engine, remote: &Mutex<Remote>) {
    let result = engine.poll_games();
    update_games(engine, remote, result);
}

fn cached_games(engine: &Engine, key: &str) -> Vec<Game> {
    engine.store.setting(key).ok().flatten()
        .and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

impl Remote {
    pub fn is_missing(&self, id: &str) -> bool {
        self.missing.iter().any(|game| game.id == id)
    }

    pub fn initial(engine: &Engine) -> Self {
        let mut missing = cached_games(engine, "missing-games");
        missing.retain(|g| engine.playing(&g.id).is_ok_and(|s| s.is_some()));
        Self { missing, ..Self::default() }
    }
}

/// 啟動後第一次輪詢就可能少了遊戲。即使舊清單損壞，也從本機綁定找回未結束的遊玩。
fn missing_plays(engine: &Engine, remote: &Remote, games: &[Game]) -> Vec<Game> {
    let known = cached_games(engine, "games");
    let old = cached_games(engine, "missing-games");
    let mut seen: HashSet<_> = games.iter().map(|g| g.id.clone()).collect();
    let mut missing = Vec::new();
    for g in remote.games.iter().chain(&remote.missing).chain(&known).chain(&old) {
        if seen.insert(g.id.clone()) && engine.playing(&g.id).is_ok_and(|s| s.is_some()) {
            missing.push(g.clone());
        }
    }
    for (id, _) in engine.store.all_paths().unwrap_or_default() {
        if seen.insert(id.clone()) && engine.playing(&id).is_ok_and(|s| s.is_some()) {
            missing.push(Game {
                name: format!("遊玩中的遊戲（{id}）"), id, config_version: 0, latest: None,
                open_conflict_count: 0, has_missing_blobs: false, deleted_at: None, archived_at: None,
            });
        }
    }
    missing
}

fn update_games(engine: &Engine, remote: &Mutex<Remote>, result: savehub_core::Result<Vec<Game>>) {
    // 關閉自動同步的遊戲不會自行同步，被解封後由這裡清除過期的封存狀態
    for game in result.iter().flatten().filter(|g| !g.is_archived()) {
        engine.clear_archived_status(&game.id);
    }
    let mut remote = remote.lock().unwrap_or_else(|e| e.into_inner());
    match result {
        Ok(games) => {
            remote.missing = missing_plays(engine, &remote, &games);
            if let Ok(text) = serde_json::to_string(&remote.missing) {
                let _ = engine.store.set_setting("missing-games", &text);
            }
            // 離線啟動時仍能列出遊戲
            if let Ok(text) = serde_json::to_string(&games) {
                let _ = engine.store.set_setting("games", &text);
            }
            remote.games = games;
            remote.error = None;
        }
        Err(Error::LoggedOut) => {
            remote.games = Vec::new();
            remote.missing.clear();
            remote.error = None;
        }
        Err(e) => {
            if remote.games.is_empty() {
                let mut games = cached_games(engine, "games");
                // 若上次在兩份清單寫入之間中斷，已知遺失的遊戲優先維持本機保護。
                let missing = cached_games(engine, "missing-games");
                games.retain(|g| !missing.iter().any(|old| old.id == g.id));
                remote.missing = missing_plays(engine, &remote, &games);
                remote.games = games;
            }
            remote.error = Some(e.to_string());
        }
    }
}

/// 統一 Windows 可能的反斜線、大小寫差異與 `\\?\` 前綴，用於比對事件路徑與監看根目錄。
fn fold_key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    text.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(fold)
        .collect::<Vec<_>>()
        .join("/")
}

fn root_of(path: &Path, kind: Kind) -> (PathBuf, RecursiveMode) {
    match kind {
        Kind::Directory => (path.to_path_buf(), RecursiveMode::Recursive),
        Kind::File => (path.parent().unwrap_or(path).to_path_buf(), RecursiveMode::NonRecursive),
    }
}

fn desired_roots(wanted: &[(String, PathBuf, Kind)]) -> BTreeMap<PathBuf, RecursiveMode> {
    let mut roots = BTreeMap::new();
    for (_, path, kind) in wanted {
        let (root, mode) = root_of(path, *kind);
        roots
            .entry(root)
            .and_modify(|m| {
                if *m == RecursiveMode::NonRecursive {
                    *m = mode;
                }
            })
            .or_insert(mode);
    }
    roots
}

/// 不再需要或已從磁碟消失（例如目錄被刪除）的監看根目錄都應先移除，後續才會重新 watch。
fn is_stale_root(root: &Path, desired: &BTreeMap<PathBuf, RecursiveMode>) -> bool {
    !desired.contains_key(root) || !root.exists()
}

#[derive(Default)]
struct WatchReport {
    error: Option<String>,
    /// 這次成功新掛上或重新掛上的根目錄。
    added: Vec<PathBuf>,
}

/// 只新增缺少的根目錄或移除不再需要的根目錄；單一不存在的位置不影響其他已運作的監看。
fn watch(
    watcher: &mut RecommendedWatcher,
    watched_roots: &mut BTreeMap<PathBuf, RecursiveMode>,
    wanted: &[(String, PathBuf, Kind)],
) -> WatchReport {
    let desired = desired_roots(wanted);
    let mut report = WatchReport::default();
    let old_roots: Vec<PathBuf> = watched_roots.keys().cloned().collect();
    for root in old_roots {
        if is_stale_root(&root, &desired) {
            // 根目錄被刪除後若仍留在 watched_roots，之後重建就會漏掉它
            let _ = watcher.unwatch(&root);
            watched_roots.remove(&root);
        }
    }
    for (root, mode) in &desired {
        if watched_roots.get(root) != Some(mode) {
            match watcher.watch(root, *mode) {
                Ok(()) => {
                    watched_roots.insert(root.clone(), *mode);
                    report.added.push(root.clone());
                }
                Err(e) => {
                    if report.error.is_none() {
                        report.error = Some(format!("{}：{e}", root.display()));
                    }
                }
            }
        }
    }
    report
}

struct WatchRules {
    include: Rules,
    exclude: Rules,
}

impl WatchRules {
    fn new(include: &[String], exclude: &[String]) -> savehub_core::Result<Self> {
        Ok(Self {
            include: Rules::new(include, &[])?,
            exclude: Rules::new(&[], exclude)?,
        })
    }

    fn ignores(&self, rel: &str, path: &Path) -> bool {
        // 掃描器也會略過整個排除目錄。即使已經刪除，符合排除規則的路徑仍可忽略。
        // 只是不符合納入規則時，未知路徑可能是含有存檔的目錄，仍須補掃。
        !self.exclude.allows(rel) || (!self.include.allows(rel) && path.is_file())
    }
}

fn watch_filters(engine: &Engine) -> HashMap<String, WatchRules> {
    engine.store.all_paths().unwrap_or_default().into_iter().filter_map(|(_, row)| {
        let target: SyncTarget = serde_json::from_str(&row.target).ok()?;
        let rules = WatchRules::new(&target.include_patterns, &target.exclude_patterns).ok()?;
        Some((fold_key(&row.path), rules))
    }).collect()
}

#[cfg(test)]
fn owner<'a>(watched: &'a [(String, PathBuf, Kind)], path: &Path) -> Option<&'a str> {
    filtered_owner(watched, &HashMap::new(), path)
}

fn filtered_owner<'a>(
    watched: &'a [(String, PathBuf, Kind)],
    filters: &HashMap<String, WatchRules>,
    path: &Path,
) -> Option<&'a str> {
    let key = fold_key(path);
    if key.split('/').any(|part| part == APP_DIR) {
        return None;
    }
    watched.iter().find_map(|(game_id, root, kind)| {
        let root_key = fold_key(root);
        match kind {
            Kind::File => (key == root_key).then_some(game_id.as_str()),
            Kind::Directory => {
                let rel = key.strip_prefix(&root_key)?.strip_prefix('/')?;
                if filters.get(&root_key).is_some_and(|rules| rules.ignores(rel, path)) {
                    return None;
                }
                Some(game_id.as_str())
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offline_backup_fixture() -> (Engine, PathBuf, PathBuf) {
        use savehub_core::{api::{Api, TokenStore}, store::Store};

        struct Offline;
        impl TokenStore for Offline {
            fn load(&self) -> Option<String> { None }
            fn save(&self, _: Option<&str>) -> Result<(), String> { Ok(()) }
        }

        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let store = Store::open(&dir.join("state.db")).unwrap();
        let target = r#"{"id":"t","key":"save","kind":"directory","includePatterns":[],"excludePatterns":[]}"#;
        let save = dir.join("unavailable");
        store.set_path("g", "t", save.to_str().unwrap(), target).unwrap();
        let engine = Engine::new(store, Api::new("http://127.0.0.1:1".into(), Box::new(Offline)), Box::new(|| {}));
        engine.set_deferred("g", true).unwrap();
        (engine.with_wait(|_| {}), dir, save)
    }

    #[test]
    fn deleted_game_remains_local_while_playing_even_after_offline_restart() {
        let (engine, dir, _) = offline_backup_fixture();
        engine.store.set_setting("play:g", r#"{"sessionId":"session","startedAt":"2026-01-01T00:00:00Z"}"#).unwrap();
        let remote = Mutex::new(Remote::default());
        let mut original = game("g", false, false);
        original.name = "已刪除遊戲".into();
        update_games(&engine, &remote, Ok(vec![original.clone(), game("other", false, false)]));
        // 重啟後的首次線上清單也可能已經沒有這款遊戲。
        let remote = Mutex::new(Remote::default());
        update_games(&engine, &remote, Ok(Vec::new()));
        let cached = engine.store.setting("missing-games").unwrap().unwrap_or_default();
        assert!(remote.lock().unwrap().games.is_empty(), "已刪除的項目不可再排入自動同步");
        let restarted = Mutex::new(Remote::initial(&engine));
        assert!(restarted.lock().unwrap().is_missing("g"));
        update_games(&engine, &restarted, Err(Error::Invalid("offline".into())));
        assert!(restarted.lock().unwrap().games.is_empty());
        assert_eq!(restarted.lock().unwrap().missing[0].name, "已刪除遊戲");
        update_games(&engine, &restarted, Ok(vec![original]));
        assert!(restarted.lock().unwrap().missing.is_empty());
        let restored = engine.store.setting("missing-games").unwrap();
        engine.store.set_setting("play:g", "null").unwrap();
        update_games(&engine, &restarted, Ok(Vec::new()));
        let ended = engine.store.setting("missing-games").unwrap();
        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
        assert!(cached.contains("已刪除遊戲") && !cached.contains("other"), "遊玩中遊戲與名稱已遺失");
        assert_eq!(restored.as_deref(), Some("[]"));
        assert_eq!(ended.as_deref(), Some("[]"));
    }

    #[test]
    fn offline_retries_only_the_failed_local_backup_when_due() {
        let (engine, dir, save) = offline_backup_fixture();
        let game = game("g", false, false);
        let start = Instant::now();
        let mut dirty = HashMap::new();
        let mut last = HashMap::new();
        let failed = engine.sync_background("g");
        assert!(failed.is_err() && engine.progress_backup_failed("g").unwrap());
        record_outcome(&mut last, &mut dirty, "g", marker(&game), &classify(&failed), start);
        let retry = start + RETRY[0];
        let check = |dirty: &mut _, last: &mut _, now| {
            assert!(run_due(&engine, &game, dirty, last, false, now).is_none(), "不可執行一般同步");
        };
        check(&mut dirty, &mut last, retry - Duration::from_secs(1));
        assert_eq!(last["g"].failures, 1);
        check(&mut dirty, &mut last, retry);
        assert_eq!(last["g"].failures, 2, "備份位置仍無法使用時應再次退避");
        assert!(last["g"].next_retry >= retry + RETRY[1]);
        let retry = last["g"].next_retry;
        std::fs::create_dir(&save).unwrap();
        std::fs::write(save.join("slot"), "new").unwrap();
        last.get_mut("g").unwrap().quota_paused = true;
        check(&mut dirty, &mut last, retry);
        last.get_mut("g").unwrap().quota_paused = false;
        dirty.insert("g".into(), Dirty { first: retry, last: retry });
        check(&mut dirty, &mut last, retry);
        assert!(dirty.contains_key("g") && engine.store.backups("g").unwrap().is_empty());
        dirty.clear();
        engine.set_deferred("g", false).unwrap();
        check(&mut dirty, &mut last, retry);
        assert!(engine.store.backups("g").unwrap().is_empty(), "使用者已解除暫停");
        engine.set_fixed("g", true).unwrap();
        let retry = last["g"].next_retry;
        check(&mut dirty, &mut last, retry);
        assert_eq!(engine.store.backups("g").unwrap().len(), 1);
        assert!(!engine.progress_backup_failed("g").unwrap());
        assert_eq!(last["g"].failures, 0);
        assert_eq!(last["g"].at, start, "本機備份不能視為與 NAS 比對成功");
        engine.set_fixed("g", false).unwrap();
        let offline = classify(&Ok(Status::Offline { pending: true }));
        record_outcome(&mut last, &mut dirty, "g", marker(&game), &offline, retry);
        let deadline = last["g"].next_retry;
        check(&mut dirty, &mut last, deadline);
        assert_eq!(last["g"].failures, 1);
        assert_eq!(last["g"].next_retry, deadline, "離線時不重試一般傳輸");
        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn writing_during_offline_retry_keeps_the_warning_and_short_delay() {
        let (engine, dir, save) = offline_backup_fixture();
        let game = game("g", false, false);
        let mut dirty = HashMap::new();
        let mut last = HashMap::new();
        let failed = engine.sync_background("g");
        record_outcome(&mut last, &mut dirty, "g", marker(&game), &classify(&failed), Instant::now());
        std::fs::create_dir(&save).unwrap();
        let slot = save.join("slot");
        std::fs::write(&slot, "v1").unwrap();
        let engine = engine.with_wait(move |_| std::fs::write(&slot, "v2").unwrap());
        let due = last["g"].next_retry;
        assert!(run_due(&engine, &game, &mut dirty, &mut last, false, due).is_none());
        assert!(engine.progress_backup_failed("g").unwrap());
        assert!(engine.store.backups("g").unwrap().is_empty());
        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
        assert!(dirty.is_empty(), "備份重試不應排入一般同步");
        assert_eq!(last["g"].failures, 1, "寫入中不升級退避");
        assert_eq!(last["g"].next_retry, due + DEBOUNCE);
    }

    #[test]
    fn backup_failures_notify_once_without_hiding_other_reminders() {
        let (engine, dir, save) = offline_backup_fixture();
        let mut sent = Vec::new();
        for _ in 0..2 {
            let result = engine.sync_background("g");
            assert!(result.is_err());
            notify_reminders(&engine, "g", result.as_ref().ok(), |r| sent.push(r));
        }
        std::fs::create_dir(&save).unwrap();
        let recovered = engine.sync_background("g").unwrap();
        notify_reminders(&engine, "g", Some(&recovered), |r| sent.push(r));
        std::fs::remove_dir(&save).unwrap();
        engine.store.set_setting("play:g", r#"{"sessionId":"session","startedAt":"2026-01-01T00:00:00Z"}"#).unwrap();
        assert!(engine.renew_play("g").is_err());
        notify_reminders(&engine, "g", None, |r| sent.push(r));
        notify_reminders(&engine, "g", Some(&Status::RecoveryRequired), |r| sent.push(r));
        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(sent, ["backup", "backup", "recovery"]);
    }

    #[test]
    fn deletions_under_excluded_directories_do_not_delay_a_real_save() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let log = root.join("logs/session/temp.sav");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, "tmp").unwrap();
        std::fs::remove_file(&log).unwrap();
        let watched = [("game".to_string(), root.clone(), Kind::Directory)];
        let rules = WatchRules::new(&["**/*.sav".to_string()], &["logs".to_string()]).unwrap();
        let filters = HashMap::from([(fold_key(&root), rules)]);
        let first = Instant::now();
        let mut dirty = Dirty { first, last: first };
        for second in 1..=DEBOUNCE.as_secs() {
            if filtered_owner(&watched, &filters, &log).is_some() {
                dirty.last = first + Duration::from_secs(second);
            }
        }
        std::fs::remove_dir_all(root).unwrap();
        let current = marker(&game("game", false, false));
        assert!(due_game(Some(&dirty), None, true, &current, first + DEBOUNCE));
    }

    #[test]
    fn deleted_excluded_files_do_not_delay_saves_but_unidentified_removals_still_rescan() {
        let rules = WatchRules::new(&["**/*.sav".into()], &["**/*.log".into()]).unwrap();
        let missing = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        assert!(rules.ignores("session/current.log", &missing));
        assert!(!rules.ignores("session/unknown", &missing));
        assert!(!rules.ignores("session/slot.sav", &missing));
    }

    #[test]
    fn excluded_writes_do_not_restart_debounce_but_unknown_paths_still_rescan() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(root.join("logs")).unwrap();
        let watched = [("game".to_string(), root.clone(), Kind::Directory)];
        let rules = WatchRules::new(&["**/*.sav".to_string()], &["logs".to_string()]).unwrap();
        let filters = HashMap::from([(fold_key(&root), rules)]);
        let hit = |rel: &str| filtered_owner(&watched, &filters, &root.join(rel));
        for rel in ["slot.sav", "writing.log", "logs/file.sav"] {
            std::fs::write(root.join(rel), "v2").unwrap();
        }
        assert_eq!(hit("slot.sav"), Some("game"));
        assert_eq!(hit("writing.log"), None);
        assert_eq!(hit("logs/file.sav"), None);
        assert_eq!(hit("logs"), None);
        assert_eq!(hit("removed"), Some("game"));
        assert_eq!(hit("profiles/removed"), Some("game"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn events_map_to_games_and_ignore_own_files() {
        let watched = [
            ("dir".to_string(), PathBuf::from("/s/save"), Kind::Directory),
            ("file".to_string(), PathBuf::from("/s/a.cfg"), Kind::File),
        ];
        let owner = |p: &str| owner(&watched, Path::new(p));
        assert_eq!(owner("/s/save/x/y"), Some("dir"));
        assert_eq!(owner("/s/a.cfg"), Some("file"));
        assert_eq!(owner("/s/b.cfg"), None);
        assert_eq!(owner("/s/save/.savehub/staging/x"), None);
        // 大小寫不同或同字首的鄰近目錄不可誤判或漏判
        assert_eq!(owner("/S/SAVE/x/y"), Some("dir"));
        assert_eq!(owner("/S/A.CFG"), Some("file"));
        assert_eq!(owner("/s/save2/x"), None);
        assert_eq!(owner("/s/save/.SaveHub/staging/x"), None);
    }

    #[test]
    fn windows_paths_ignore_case_and_verbatim_prefix() {
        let watched = [("win".to_string(), PathBuf::from(r"C:\Games\Save"), Kind::Directory)];
        assert_eq!(
            owner(&watched, Path::new(r"\\?\c:\games\save\slot1.sav")),
            Some("win")
        );
        assert_eq!(
            owner(&watched, Path::new(r"c:\games\save\.SAVEHUB\staging\x")),
            None
        );
    }

    #[test]
    fn debounce_caps_wait_but_waits_for_quiet() {
        let base = Instant::now();
        let now = base + Duration::from_secs(120);
        // 正常靜止 10 秒即可同步
        assert!(Dirty { first: base, last: now - Duration::from_secs(10) }.due(now));
        // 尚未靜止滿 MIN_QUIET，即使已超過 MAX_WAIT 也不讀寫入中的檔案
        assert!(!Dirty { first: base, last: now - Duration::from_secs(1) }.due(now));
        // 超過 MAX_WAIT 且至少靜止 MIN_QUIET：避免無限 debounce 餓死
        assert!(Dirty { first: base, last: now - Duration::from_secs(6) }.due(now));
        // 未滿 10 秒也未滿 MAX_WAIT：繼續等待
        assert!(!Dirty {
            first: now - Duration::from_secs(30),
            last: now - Duration::from_secs(6),
        }
        .due(now));
    }

    #[test]
    fn writing_saves_retry_quickly_without_hour_backoff() {
        assert_eq!(retry_delay(4, true), DEBOUNCE);
        assert_eq!(retry_delay(4, false), Duration::from_secs(3600));
        assert_eq!(retry_delay(1, false), Duration::from_secs(30));
        assert_eq!(retry_delay(0, false), Duration::from_secs(30));
    }

    #[test]
    fn offline_failure_backoff_does_not_block_due_after_clearing() {
        let base = Instant::now();
        let current: Marker = (Some("snap".to_string()), 1, 0, false, false);
        let l = Last {
            marker: current.clone(),
            at: base,
            failures: 4,
            writing: false,
            quota_paused: false,
            next_retry: base + Duration::from_secs(3600),
        };
        assert!(!due_game(None, Some(&l), true, &current, base + Duration::from_secs(30)));
        assert!(!due_game(None, Some(&l), false, &current, base + Duration::from_secs(3601)));
        // 重連清除退避後，從 map 移除即視為尚未同步過而立即到期
        let mut map = HashMap::from([("g".to_string(), l)]);
        clear_backoff_on_reconnect(false, true, &mut map);
        assert!(!map.contains_key("g"));
    }

    #[test]
    fn watcher_rebuild_is_throttled() {
        let base = Instant::now();
        assert!(should_rebuild(true, true, base, base));
        assert!(should_rebuild(false, false, base, base));
        // 退避時間內即使持續報錯或 watcher 不存在也不重建
        assert!(!should_rebuild(true, true, base + Duration::from_secs(30), base + POLL));
        assert!(!should_rebuild(false, false, base + Duration::from_secs(30), base + POLL));
        assert!(should_rebuild(true, true, base + POLL, base + POLL));
        assert!(should_rebuild(false, false, base + POLL, base + POLL));
    }

    #[test]
    fn deleted_root_is_pruned_until_recreated() {
        let dir = std::env::temp_dir().join(format!("savehub-watch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut desired = BTreeMap::new();
        desired.insert(dir.clone(), RecursiveMode::Recursive);
        assert!(!is_stale_root(&dir, &desired));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(is_stale_root(&dir, &desired));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_stale_root(&dir, &desired));
        let other = BTreeMap::new();
        assert!(is_stale_root(&dir, &other));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn root_removal_or_rename_matches_only_root_itself() {
        use notify::event::{CreateKind, DataChange, RemoveKind, RenameMode};
        assert!(is_remove_or_rename(&EventKind::Remove(RemoveKind::Folder)));
        assert!(is_remove_or_rename(&EventKind::Modify(ModifyKind::Name(RenameMode::From))));
        assert!(!is_remove_or_rename(&EventKind::Modify(ModifyKind::Data(DataChange::Content))));
        assert!(!is_remove_or_rename(&EventKind::Create(CreateKind::File)));

        let watched = [
            ("g1".to_string(), PathBuf::from("/s/save"), Kind::Directory),
            ("g2".to_string(), PathBuf::from("/s/file.cfg"), Kind::File),
        ];
        assert_eq!(
            matching_roots(&watched, &[PathBuf::from("/s/save/a.sav")]),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            matching_roots(&watched, &[PathBuf::from("/s/file.cfg")]),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            matching_roots(&watched, &[PathBuf::from("/S/SAVE"), PathBuf::from("/s/save")]),
            vec![PathBuf::from("/s/save")]
        );
    }

    #[test]
    fn reattached_roots_only_reset_related_games_and_rebuild_keeps_backoff() {
        let wanted = vec![
            ("g1".to_string(), PathBuf::from("/a"), Kind::Directory),
            ("g2".to_string(), PathBuf::from("/b/file.cfg"), Kind::File),
        ];
        assert_eq!(
            games_for_roots(&wanted, &[PathBuf::from("/b")]),
            vec!["g2".to_string()]
        );
        assert!(games_for_roots(&wanted, &[]).is_empty());

        let base = Instant::now();
        let failed = Last {
            marker: (None, 0, 0, false, false),
            at: base,
            failures: 3,
            writing: false,
            quota_paused: false,
            next_retry: base + Duration::from_secs(600),
        };
        let clean = Last {
            marker: (None, 0, 0, false, false),
            failures: 0,
            ..failed
        };
        let mut last = HashMap::from([("failed".to_string(), failed), ("clean".to_string(), clean)]);
        clear_clean_after_rebuild(&mut last);
        assert_eq!(last.len(), 1);
        assert!(last.contains_key("failed"));
        assert!(!due_game(
            None,
            last.get("failed"),
            true,
            &(None, 0, 0, false, false),
            base + Duration::from_secs(60)
        ));
    }

    fn game(id: &str, missing: bool, archived: bool) -> Game {
        Game {
            id: id.into(),
            name: "game".into(),
            config_version: 1,
            latest: None,
            open_conflict_count: 0,
            has_missing_blobs: missing,
            deleted_at: None,
            archived_at: archived.then(|| "2026-12-27T00:00:00Z".parse().unwrap()),
        }
    }

    #[test]
    fn missing_blob_or_archive_change_updates_marker() {
        let game = |missing, archived| game("g1", missing, archived);
        assert_ne!(marker(&game(false, false)), marker(&game(true, false)));
        assert_ne!(marker(&game(false, false)), marker(&game(false, true)));
        assert_eq!(marker(&game(true, true)), marker(&game(true, true)));
    }

    #[test]
    fn archived_status_is_not_a_failure_to_retry() {
        let outcome = classify(&Ok(Status::Archived { pending: true }));
        assert!(!outcome.failed && !outcome.writing);
    }

    #[test]
    fn polling_relaxes_only_while_realtime_and_rest_both_work() {
        use savehub_core::events::{DisconnectReason, StopReason};
        let connected = ConnectionState::Connected;
        let dropped = ConnectionState::Reconnecting {
            reason: DisconnectReason::Network,
            retry_after: Duration::from_secs(1),
            attempt: 0,
        };
        let replaced = ConnectionState::Stopped(StopReason::ReplacedByNewerConnection);
        assert_eq!(poll_interval(Some(&connected), true), DEFAULT_CONNECTED_POLL_INTERVAL);
        assert_eq!(poll_interval(Some(&connected), false), POLL);
        assert_eq!(poll_interval(Some(&dropped), true), POLL);
        assert_eq!(poll_interval(Some(&replaced), true), POLL);
        assert_eq!(poll_interval(None, true), POLL);

        // 進行中的連線不重建；停止後要等使用者再次登入
        assert!(can_start(None));
        assert!(can_start(Some(&replaced)));
        assert!(!can_start(Some(&connected)));
        assert!(!can_start(Some(&dropped)));
    }

    #[test]
    fn hints_only_refresh_views_and_never_make_a_game_due() {
        use savehub_core::events::ChangeEvent;
        let mut remote = Remote {
            games: vec![game("g1", false, false), game("g2", false, false)],
            ..Remote::default()
        };
        let mut hints = ReloadPlan::default();
        hints.push(ChangeEvent::SnapshotChanged { game_id: "g1".into() }, 8);
        note_hints(&mut remote, &hints);
        assert_eq!(remote.revisions.get("g1"), Some(&1));
        assert_eq!(remote.revisions.get("g2"), None);

        hints.push(ChangeEvent::Resync, 8);
        note_hints(&mut remote, &hints);
        assert_eq!(remote.revisions.get("g1"), Some(&2));
        assert_eq!(remote.revisions.get("g2"), Some(&1));

        // 標記沒變就不同步：提示本身不能觸發下載或上傳
        let now = Instant::now();
        let current = marker(&remote.games[0]);
        let last = Last {
            marker: current.clone(),
            at: now,
            failures: 0,
            writing: false,
            quota_paused: false,
            next_retry: now,
        };
        assert!(!due_game(None, Some(&last), true, &current, now));
    }

    #[test]
    fn cancellation_does_not_schedule_a_failure_retry() {
        let outcome = classify(&Err(Error::Cancelled));
        assert!(!outcome.failed && !outcome.writing && !outcome.quota_paused);
    }

    #[test]
    fn quota_exceeded_is_classified_as_quota_paused_without_failure_backoff() {
        let from_status = classify(&Ok(Status::Error {
            message: "已超過使用者儲存配額（quota_exceeded）".into(),
        }));
        assert!(!from_status.failed && !from_status.writing && from_status.quota_paused);

        let from_api_err = classify(&Err(Error::Api {
            status: 403,
            code: "quota_exceeded".into(),
            message: "已超過使用者儲存配額".into(),
            conflict_id: None,
        }));
        assert!(!from_api_err.failed && !from_api_err.writing && from_api_err.quota_paused);

        let from_wrapped = classify(&Err(Error::Invalid("上傳失敗：quota_exceeded".into())));
        assert!(!from_wrapped.failed && !from_wrapped.writing && from_wrapped.quota_paused);

        let regular_err = classify(&Ok(Status::Error {
            message: "伺服器暫時無法回應".into(),
        }));
        assert!(regular_err.failed && !regular_err.writing && !regular_err.quota_paused);

        let writing = classify(&Ok(Status::Error {
            message: "檔案持續變動，稍後會再試".into(),
        }));
        assert!(writing.failed && writing.writing && !writing.quota_paused);

        let offline = classify(&Ok(Status::Offline { pending: true }));
        assert!(offline.failed && !offline.writing && !offline.quota_paused);

        let archived = classify(&Ok(Status::Archived { pending: true }));
        assert!(!archived.failed && !archived.writing && !archived.quota_paused);
    }

    #[test]
    fn quota_paused_skips_periodic_full_scan_and_reevaluates_on_substantive_changes() {
        let base = Instant::now();
        let current: Marker = (Some("snap-1".into()), 1, 0, false, false);
        let quota = classify(&Ok(Status::Error {
            message: "已超過使用者儲存配額（quota_exceeded）".into(),
        }));
        let mut last = HashMap::new();
        let mut dirty = HashMap::new();
        record_outcome(&mut last, &mut dirty, "g1", current.clone(), &quota, base);

        let entry = last.get("g1").unwrap();
        assert_eq!(entry.failures, 0);
        assert!(!entry.writing);
        assert!(entry.quota_paused);
        assert!(dirty.is_empty());

        // 超過一般退避與定期完整掃描時間仍不可自動重試
        assert!(!due_game(None, Some(entry), true, &current, base + Duration::from_secs(30)));
        assert!(!due_game(None, Some(entry), true, &current, base + FULL_SCAN + Duration::from_secs(1)));
        assert!(!due_game(None, Some(entry), true, &current, base + Duration::from_secs(7200)));

        // 本機存檔有實質變更：靜止未滿 debounce 仍等待，滿 debounce 後重新評估
        let local_edit = Dirty { first: base, last: base };
        assert!(!due_game(
            Some(&local_edit),
            Some(entry),
            true,
            &current,
            base + Duration::from_secs(5),
        ));
        assert!(due_game(
            Some(&local_edit),
            Some(entry),
            true,
            &current,
            base + DEBOUNCE,
        ));

        // 遠端標記有實質變更（版本、設定、衝突、缺檔、封存）：離線等待，線上立即重新評估
        let remote_changes: [Marker; 5] = [
            (Some("snap-2".into()), 1, 0, false, false),
            (Some("snap-1".into()), 2, 0, false, false),
            (Some("snap-1".into()), 1, 1, false, false),
            (Some("snap-1".into()), 1, 0, true, false),
            (Some("snap-1".into()), 1, 0, false, true),
        ];
        for changed in remote_changes {
            assert!(!due_game(None, Some(entry), false, &changed, base + Duration::from_secs(1)));
            assert!(due_game(None, Some(entry), true, &changed, base + Duration::from_secs(1)));
        }
    }

    #[test]
    fn reconnect_rebuild_and_unrelated_hints_keep_quota_pause() {
        use savehub_core::events::ChangeEvent;
        let base = Instant::now();
        let current: Marker = (None, 1, 0, false, false);
        let mk = |failures, writing, quota_paused| Last {
            marker: current.clone(),
            at: base,
            failures,
            writing,
            quota_paused,
            next_retry: base + Duration::from_secs(600),
        };
        let mut last = HashMap::from([
            ("failed".to_string(), mk(3, false, false)),
            ("writing".to_string(), mk(0, true, false)),
            ("clean".to_string(), mk(0, false, false)),
            ("quota".to_string(), mk(0, false, true)),
        ]);

        // 重連只清一般失敗與寫入中重試，不可清掉配額暫停
        clear_backoff_on_reconnect(false, true, &mut last);
        assert!(!last.contains_key("failed"));
        assert!(!last.contains_key("writing"));
        assert!(last.contains_key("clean"));
        assert!(last.get("quota").is_some_and(|l| l.quota_paused));

        // watcher 重建只清一般乾淨基準，保留失敗退避與配額暫停
        last.insert("failed".to_string(), mk(2, false, false));
        clear_clean_after_rebuild(&mut last);
        assert!(!last.contains_key("clean"));
        assert!(last.contains_key("failed"));
        assert!(last.get("quota").is_some_and(|l| l.quota_paused));

        // 收到 resync、其他遊戲或同遊戲但標記未變的即時通知時，僅刷新畫面且不重試配額暫停
        let mut remote = Remote {
            games: vec![game("quota", false, false), game("other", false, false)],
            ..Remote::default()
        };
        let mut hints = ReloadPlan::default();
        hints.push(ChangeEvent::Resync, 8);
        hints.push(ChangeEvent::GameChanged { game_id: "other".into() }, 8);
        hints.push(ChangeEvent::SnapshotChanged { game_id: "quota".into() }, 8);
        note_hints(&mut remote, &hints);
        assert_eq!(remote.revisions.get("quota"), Some(&1));
        assert!(!due_game(
            None,
            last.get("quota"),
            true,
            &marker(&remote.games[0]),
            base + FULL_SCAN + Duration::from_secs(60),
        ));
    }

    #[test]
    fn manual_sync_updates_quota_pause_and_preserves_newer_local_changes() {
        let base = Instant::now();
        let m1: Marker = (Some("snap-1".into()), 1, 0, false, false);
        let m2: Marker = (Some("snap-2".into()), 1, 0, false, false);
        let m1_archived: Marker = (Some("snap-1".into()), 1, 0, false, true);
        let quota = classify(&Ok(Status::Error {
            message: "已超過使用者儲存配額（quota_exceeded）".into(),
        }));
        let synced = classify(&Ok(Status::Synced));

        let mut last = HashMap::new();
        let mut dirty = HashMap::from([
            ("g1".to_string(), Dirty { first: base, last: base }),
            (
                "g2".to_string(),
                Dirty {
                    first: base,
                    last: base + Duration::from_secs(5),
                },
            ),
        ]);
        let prev = HashMap::from([
            ("g1".to_string(), m1.clone()),
            ("g2".to_string(), m1.clone()),
            ("unarch".to_string(), m1_archived),
            ("race".to_string(), m1.clone()),
        ]);
        let post = HashMap::from([
            ("g1".to_string(), m1.clone()),
            ("g2".to_string(), m1.clone()),
            ("unarch".to_string(), m1.clone()),
            ("race".to_string(), m2.clone()),
        ]);

        let started = base + Duration::from_secs(2);
        let finished = base + Duration::from_secs(3);
        apply_manual_syncs(
            vec![
                ManualSync {
                    game_id: "g1".into(),
                    started_at: started,
                    outcome: quota,
                    unarchived: false,
                },
                ManualSync {
                    game_id: "g2".into(),
                    started_at: started,
                    outcome: quota,
                    unarchived: false,
                },
                ManualSync {
                    game_id: "unarch".into(),
                    started_at: started,
                    outcome: quota,
                    unarchived: true,
                },
                ManualSync {
                    game_id: "race".into(),
                    started_at: started,
                    outcome: quota,
                    unarchived: false,
                },
            ],
            &prev,
            &post,
            &mut last,
            &mut dirty,
            finished,
        );

        // 手動同步前就存在的變更已被本次手動同步檢查，清掉 dirty 且維持配額暫停不重試
        assert!(!dirty.contains_key("g1"));
        assert!(!due_game(dirty.get("g1"), last.get("g1"), true, &m1, finished + FULL_SCAN));

        // 手動同步開始後的新本機變更必須保留，待 debounce 後重新評估
        assert!(dirty.contains_key("g2"));
        assert!(due_game(
            dirty.get("g2"),
            last.get("g2"),
            true,
            &m1,
            base + Duration::from_secs(5) + DEBOUNCE,
        ));

        // 手動解除封存後立刻遇到配額超額：封存旗標對齊後不會立刻重試第二次
        assert!(!due_game(None, last.get("unarch"), true, &m1, finished + FULL_SCAN));
        // 若同時有其他裝置上傳新版，仍會依遠端標記變化重新評估
        assert!(due_game(None, last.get("unarch"), true, &m2, finished + Duration::from_secs(1)));

        // 手動同步期間若其他裝置更新了遠端版本，保留舊標記讓排程重評
        assert!(due_game(None, last.get("race"), true, &m2, finished + Duration::from_secs(1)));

        // 手動重試成功後（即使遠端標記沒變），清除配額暫停
        apply_manual_syncs(
            vec![ManualSync {
                game_id: "g1".into(),
                started_at: finished + Duration::from_secs(10),
                outcome: synced,
                unarchived: false,
            }],
            &post,
            &post,
            &mut last,
            &mut dirty,
            finished + Duration::from_secs(11),
        );
        assert!(last.get("g1").is_some_and(|l| !l.quota_paused && l.failures == 0));
    }

    #[test]
    fn options_change_only_enqueues_due_when_reenabling_auto_sync() {
        assert!(should_enqueue_due_on_options_change(false, true));
        assert!(!should_enqueue_due_on_options_change(true, true));
        assert!(!should_enqueue_due_on_options_change(true, false));
        assert!(!should_enqueue_due_on_options_change(false, false));
    }

    #[test]
    fn awaiting_start_is_not_a_failure_or_quota_pause() {
        let outcome = classify(&Ok(Status::AwaitingStart));
        assert!(!outcome.failed && !outcome.writing && !outcome.quota_paused);
    }
}
