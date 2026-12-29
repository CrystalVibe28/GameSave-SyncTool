//! 前景 `savehub watch` 與常駐 `savehubd` 共用的自動同步排程。
//!
//! 兩者共用的不變量：
//! 1. 單實例：都透過 `AppContext` 持有 `InstanceLock`（`savehub.lock`），避免同時換發 refresh token。
//! 2. 只有監看迴圈會同步；控制 socket、inotify 與 WebSocket 提示只透過 `WatchControl` 喚醒它。
//! 3. 遇到 `Conflict`、`Choose`、`ConfirmEmpty`、`Interrupted`、`RecoveryRequired`、`Held`、`Playing`、`HistoryChanged` 時一律暫停該遊戲自動同步並僅發出
//!    單次提示，由使用者透過 CLI 明確確認後才繼續。
//!    配額超額（`quota_exceeded`）同樣不自動重試，直到本機檔案或遠端標記改變，或使用者手動同步。
//!    已封存的遊戲不上傳也不下載；具名同步同樣停寫。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use savehub_core::api::{Game, SyncTarget};
use savehub_core::engine::{Engine, Status};
use savehub_core::events::{
    ConnectionState, DEFAULT_CONNECTED_POLL_INTERVAL, EventConfig, EventNotice, EventSubscriber, StopReason,
};
use savehub_core::Error as CoreError;
use savehub_core::scanner::{Kind, Rules};
use serde::Serialize;

use crate::app::{AppContext, resolve_game_from_list};
use crate::cli::{CliError, exit_code};
use crate::ui;

const FULL_SCAN_INTERVAL: Duration = Duration::from_secs(600);
/// inotify 完整生效時的備援掃描間隔；網路磁碟與 mmap 寫入不會產生 inotify 事件，因此仍須定期掃描。
pub(crate) const IDLE_SCAN: Duration = Duration::from_secs(30);
/// 遊玩租約有效 15 分鐘。
pub(crate) const PLAY_RENEWAL: Duration = Duration::from_secs(300);
const SLEEP_SLICE: Duration = Duration::from_millis(200);
/// `last_alerts` 中代表「已提示過封存」的值，輪詢得知與同步途中得知時共用。
const ARCHIVED: &str = "archived";
const RETRY_BACKOFF: [Duration; 4] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
    Duration::from_secs(3600),
];

/// 前景 watch 與 daemon 共用的排程設定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchConfig {
    /// 只有 `savehubd` 會設定；前景 watch 沒有控制 socket。
    pub daemon_socket: Option<PathBuf>,
    pub game_filters: Vec<String>,
    pub interval: Duration,
    pub debounce: Duration,
    pub poll: Duration,
    pub full_scan: Duration,
    pub once: bool,
    pub include_disabled: bool,
}

impl WatchConfig {
    pub fn from_cli(
        game_filters: Vec<String>,
        interval_secs: u64,
        debounce_secs: u64,
        poll_secs: u64,
        once: bool,
        include_disabled: bool,
    ) -> Self {
        Self {
            daemon_socket: None,
            game_filters,
            interval: Duration::from_secs(interval_secs.max(1)),
            debounce: Duration::from_secs(debounce_secs),
            poll: Duration::from_secs(poll_secs.max(5)),
            full_scan: FULL_SCAN_INTERVAL,
            once,
            include_disabled,
        }
    }
}

#[derive(Default)]
struct ControlState {
    woken: bool,
    stop: bool,
    requests: Requests,
    online: bool,
    realtime: bool,
    ws_state: Option<ConnectionState>,
    interval_changed: bool,
}

/// 監看迴圈在下一輪要處理的外部要求。
#[derive(Debug, Default, PartialEq, Eq)]
struct Requests {
    poll: bool,
    sync_all: bool,
    games: HashSet<String>,
}

/// 其他執行緒喚醒監看迴圈的唯一入口；不直接同步，因此同步仍只在監看迴圈中依序執行。
#[derive(Default)]
pub struct WatchControl {
    state: Mutex<ControlState>,
    changed: Condvar,
}

impl WatchControl {
    fn state(&self) -> MutexGuard<'_, ControlState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wake(&self, change: impl FnOnce(&mut ControlState)) {
        let mut state = self.state();
        change(&mut state);
        state.woken = true;
        self.changed.notify_all();
    }

    /// 本機檔案可能已改變：立即重新比對指紋，仍須經過靜止等待才同步。
    pub fn local_changed(&self) {
        self.wake(|_| {});
    }

    /// 遠端資料可能已改變：立即重讀遊戲清單。WebSocket 的 `EventNotice::Reload` 應接到這裡。
    pub fn request_poll(&self) {
        self.wake(|s| s.requests.poll = true);
    }

    /// 即時通知連線狀態改變：只調整輪詢間隔，不直接同步。登入失效時立即輪詢，由監看迴圈確認並結束。
    pub fn set_ws_state(&self, state: ConnectionState) {
        self.wake(|s| {
            s.requests.poll |= state == ConnectionState::Stopped(StopReason::LoggedOut);
            s.ws_state = Some(state);
            s.interval_changed = true;
        });
    }

    fn ws_state(&self) -> Option<ConnectionState> {
        self.state().ws_state.clone()
    }

    fn take_interval_changed(&self) -> bool {
        let mut state = self.state();
        let changed = state.interval_changed;
        state.interval_changed = false;
        changed
    }

    /// 使用者明確要求同步。空清單代表全部開啟自動同步的遊戲；指定的遊戲不受 `auto_sync` 限制。
    pub fn request_sync(&self, game_ids: Vec<String>) {
        self.wake(|s| {
            s.requests.poll = true;
            s.requests.sync_all |= game_ids.is_empty();
            s.requests.games.extend(game_ids);
        });
    }

    /// 等目前的同步動作結束後停止。
    pub fn request_stop(&self) {
        self.wake(|s| s.stop = true);
    }

    pub(crate) fn stopping(&self) -> bool {
        signals::requested() || self.state().stop
    }

    fn take_requests(&self) -> Requests {
        std::mem::take(&mut self.state().requests)
    }

    fn report(&self, online: bool, realtime: bool) {
        let mut state = self.state();
        state.online = online;
        state.realtime = realtime;
    }

    /// （伺服器連線是否正常，inotify 是否涵蓋所有監看目錄）
    pub fn health(&self) -> (bool, bool) {
        let state = self.state();
        (state.online, state.realtime)
    }

    /// 等到逾時、被喚醒或要求停止。
    fn wait(&self, total: Duration) {
        let start = Instant::now();
        let mut state = self.state();
        while !state.woken && !state.stop && !signals::requested() {
            let left = total.saturating_sub(start.elapsed());
            if left.is_zero() {
                break;
            }
            // 訊號處理函式不能通知 Condvar，因此分段等待
            state = self
                .changed
                .wait_timeout(state, left.min(SLEEP_SLICE))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        state.woken = false;
    }
}

/// 監看與同步過程產生的結構化事件（供前景 CLI 與 daemon 輸出）。
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum WatchEvent {
    #[serde(rename_all = "camelCase")]
    Started {
        data_dir: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        daemon_socket: Option<String>,
        interval_secs: u64,
        debounce_secs: u64,
        poll_secs: u64,
        once: bool,
    },
    #[serde(rename_all = "camelCase")]
    LocalChangeDetected {
        game_id: String,
        game_name: String,
    },
    #[serde(rename_all = "camelCase")]
    SyncResult {
        game_id: String,
        game_name: String,
        status: Status,
    },
    #[serde(rename_all = "camelCase")]
    SyncError {
        game_id: String,
        game_name: String,
        message: String,
    },
    /// 已封存的遊戲只提示一次，解封後自動恢復監看。
    #[serde(rename_all = "camelCase")]
    GameArchived {
        game_id: String,
        game_name: String,
    },
    #[serde(rename_all = "camelCase")]
    RemotePollFailed {
        message: String,
    },
    Stopping,
    /// 無論成功、失敗或取消，一定是最後一個事件；`checked_games` 只在沒有錯誤時提供。
    #[serde(rename_all = "camelCase")]
    Finished {
        exit_code: u8,
        error: Option<String>,
        cancelled: bool,
        checked_games: Option<usize>,
    },
}

/// 事件輸出介面，與終端機格式解耦。
pub trait WatchEventSink {
    fn emit(&mut self, event: &WatchEvent);
}

pub struct TerminalSink {
    pub json: bool,
}

impl WatchEventSink for TerminalSink {
    fn emit(&mut self, event: &WatchEvent) {
        if self.json {
            if let Ok(line) = serde_json::to_string(event) {
                println!("{line}");
            }
            return;
        }
        match event {
            WatchEvent::Started {
                data_dir,
                interval_secs,
                debounce_secs,
                poll_secs,
                once,
                daemon_socket,
            } => {
                if let Some(socket) = daemon_socket {
                    println!(
                        "savehubd 已啟動（資料目錄：{data_dir} | 控制 socket：{socket} | 靜止等待：{debounce_secs}s | 遠端輪詢：{poll_secs}s）"
                    );
                } else if *once {
                    println!("開始執行單輪監看同步（資料目錄：{data_dir}）…");
                } else {
                    println!(
                        "前景監看已啟動（資料目錄：{data_dir} | 掃描：{interval_secs}s | 靜止等待：{debounce_secs}s | 遠端輪詢：{poll_secs}s）"
                    );
                    println!("按 Ctrl-C 可安全結束。");
                }
            }
            WatchEvent::LocalChangeDetected { game_name, .. } => {
                println!("[{game_name}] 偵測到本機存檔變動，等待靜止後同步…");
            }
            WatchEvent::SyncResult {
                game_id,
                game_name,
                status,
            } => match status {
                Status::Synced => println!("[{game_name}] {}", ui::ok_badge("已同步")),
                Status::NoTargets => println!("[{game_name}] 尚未綁定本機同步目標，略過。"),
                Status::AwaitingStart => {
                    println!(
                        "[{game_name}] 已套用清單規則，等待使用者確認後才開始首次同步，略過。請執行 `savehub sync {game_id}`。"
                    );
                }
                Status::Offline { pending } => {
                    if *pending {
                        println!("[{game_name}] 離線，本機有未上傳變更，稍後重試。");
                    } else {
                        println!("[{game_name}] 離線，稍後重試。");
                    }
                }
                Status::RecoveryRequired => println!(
                    "[{game_name}] {}。請完全關閉遊戲，再執行 `savehub sync {game_id}` 確認復原。",
                    ui::warn_badge("上次更新存檔中斷，尚未復原，已暫停自動同步")
                ),
                Status::HistoryChanged => println!(
                    "[{game_name}] 無法確認 NAS 版本歷史，已暫停自動寫入。請執行 `savehub sync {game_id}` 比對並重新選版。"
                ),
                Status::Playing { .. } => println!(
                    "[{game_name}] 遊玩保護中，已暫停同步。關閉遊戲後請執行 `savehub play end {game_id}`。"
                ),
                Status::Held => {
                    println!(
                        "[{game_name}] 目前保留本機版本（Held），已暫停自動同步。上傳請執行 `savehub upload {game_id} --from-held`；固定中的遊戲請先執行 `savehub game unfix {game_id}`。"
                    );
                }
                Status::Interrupted { backup_id } => {
                    println!(
                        "[{game_name}] {}（備份 ID：{}）。請先關閉遊戲並執行 `savehub sync {game_id}` 檢視差異與選擇。",
                        ui::warn_badge("上次更新存檔中斷且有後續變動，已暫停自動同步"),
                        backup_id.as_deref().unwrap_or("無")
                    );
                }
                Status::Conflict { conflict_id } => {
                    println!(
                        "[{game_name}] {}（衝突 ID：{conflict_id}）。請執行 `savehub conflict resolve {game_id} {conflict_id}` 處理。",
                        ui::warn_badge("偵測到同步衝突，已暫停此遊戲自動同步")
                    );
                }
                Status::Staged { keys } => {
                    println!(
                        "[{game_name}] 伺服器新版已下載到暫存區（目標：{}），尚未替換存檔。請完全關閉遊戲後執行 `savehub pull {game_id}` 確認套用。",
                        keys.join("、")
                    );
                }
                Status::Choose { keys } => {
                    println!(
                        "[{game_name}] 這台電腦與伺服器的存檔不同，需選擇版本（目標：{}），已暫停此遊戲自動同步。請執行 `savehub sync {game_id}`。",
                        keys.join("、")
                    );
                }
                Status::ConfirmEmpty { keys, token } => {
                    println!(
                        "[{game_name}] {}（目標：{}，確認 token：{token}）。請執行 `savehub pull {game_id} --use-remote` 取回，或 `savehub sync {game_id} --confirm-empty-token {token}` 確認清空。",
                        ui::warn_badge("本機目標為空而遠端仍有存檔，已暫停自動同步"),
                        keys.join("、")
                    );
                }
                Status::MissingBlobs { message } => {
                    eprintln!(
                        "[{game_name}] {}：{message}（請於保有完整檔案的裝置執行 `savehub sync {game_id}` 補傳）",
                        ui::warn_badge("伺服器缺少部分存檔（遠端缺檔待補）")
                    );
                }
                Status::Error { message } => {
                    eprintln!("[{game_name}] {}：{message}", ui::warn_badge("同步失敗"));
                }
                Status::Syncing { .. } => {}
                Status::Archived { .. } => print_archived(game_id, game_name),
            },
            WatchEvent::SyncError { game_name, message, .. } => {
                eprintln!("[{game_name}] {}：{message}", ui::warn_badge("同步錯誤"));
            }
            WatchEvent::GameArchived { game_id, game_name } => print_archived(game_id, game_name),
            WatchEvent::RemotePollFailed { message } => {
                eprintln!("遠端輪詢失敗（稍後重試）：{message}");
            }
            WatchEvent::Stopping => {
                println!("收到結束要求，已安全停止監看。");
            }
            // 錯誤由 main 統一輸出到 stderr
            WatchEvent::Finished { checked_games, .. } => match checked_games {
                Some(0) => println!(
                    "沒有檢查任何遊戲：需先綁定本機路徑、開啟自動同步（`savehub watch` 可改用 --include-disabled），且遊戲未封存。"
                ),
                Some(n) => println!("監看結束，共檢查 {n} 款遊戲。"),
                None => {}
            },
        }
    }
}

fn print_archived(game_id: &str, game_name: &str) {
    println!("[{game_name}] 已封存，暫停同步；恢復請執行 `savehub game unarchive {game_id}`。");
}

/// 封存期間只提示一次；重複呼叫不再輸出。
fn alert_archived(last_alerts: &mut HashMap<String, String>, sink: &mut dyn WatchEventSink, game: &Game) {
    if last_alerts.insert(game.id.clone(), ARCHIVED.into()).as_deref() != Some(ARCHIVED) {
        sink.emit(&WatchEvent::GameArchived {
            game_id: game.id.clone(),
            game_name: game.name.clone(),
        });
    }
}

/// 單一目標的輕量檔案中繼資料指紋（不讀檔、不計算 SHA-256，降低閒置 I/O）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFingerprint {
    size: u64,
    modified: Option<SystemTime>,
    // 遊戲可能在寫入後恢復原修改時間，或以同大小檔案原子取代。
    #[cfg(target_os = "linux")]
    change: (u64, u64, i64, i64),
}

impl From<&fs::Metadata> for FileFingerprint {
    fn from(meta: &fs::Metadata) -> Self {
        #[cfg(target_os = "linux")]
        use std::os::unix::fs::MetadataExt;
        Self {
            size: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(target_os = "linux")]
            change: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        }
    }
}

pub type TargetFingerprint = BTreeMap<String, FileFingerprint>;
pub type GameFingerprint = BTreeMap<PathBuf, Option<TargetFingerprint>>;

/// 本機已綁定的目標；納入範圍與核心 `scanner` 相同。
pub struct WatchTarget {
    path: PathBuf,
    kind: Kind,
    rules: Rules,
    /// 只含排除規則，用來判斷目錄是否整個略過；納入規則只針對檔案。
    dirs: Rules,
}

impl WatchTarget {
    pub fn new(path: PathBuf, kind: Kind, include: &[String], exclude: &[String]) -> Result<Self, CoreError> {
        Ok(Self {
            path,
            kind,
            rules: Rules::new(include, exclude)?,
            dirs: Rules::new(&[], exclude)?,
        })
    }

    /// 監看事件是否可能改變指紋。目錄事件不看納入規則，因為底下可能有納入的檔案。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn affected_by(&self, path: &Path, is_dir: bool) -> bool {
        let Ok(rel) = path.strip_prefix(&self.path) else {
            return false;
        };
        match rel.to_str() {
            Some("") => true,
            _ if self.kind == Kind::File => false,
            Some(rel) if is_dir => self.dirs.allows(rel),
            Some(rel) => self.rules.allows(rel),
            None => true,
        }
    }
}

/// 遊戲 ID 對應的已綁定目標。
pub(crate) type WatchTargets = HashMap<String, Vec<WatchTarget>>;

/// 計算單一同步目標的中繼資料指紋：目標根路徑本身比照核心 `scanner` 跟隨符號連結，
/// 目標目錄內部則忽略排除的檔案與目錄、`.savehub` 及子符號連結。
/// 發生 I/O 錯誤時回傳 `None`，避免誤判未掛載磁碟為空。
pub fn fingerprint_target(target: &WatchTarget) -> Option<TargetFingerprint> {
    fingerprint_target_with(target, &mut |_| {})
}

/// `on_dir` 在讀取每個目錄之前呼叫；先加入 inotify 監看再讀取，才不會漏掉兩者之間的變更。
fn fingerprint_target_with(target: &WatchTarget, on_dir: &mut dyn FnMut(&Path)) -> Option<TargetFingerprint> {
    let path = target.path.as_path();
    let mut out = BTreeMap::new();
    if target.kind == Kind::File {
        // 檔案可能以改名取代，因此監看所在目錄。以符號連結綁定的檔案只靠定期掃描發現
        on_dir(path.parent().unwrap_or(Path::new("/")));
    }
    match target.kind {
        Kind::File => match fs::metadata(path) {
            Ok(meta) => {
                if !meta.is_file() {
                    return None;
                }
                out.insert(".".into(), FileFingerprint::from(&meta));
                Some(out)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let parent = path.parent().unwrap_or(Path::new("/"));
                if parent.is_dir() {
                    Some(out)
                } else {
                    None
                }
            }
            Err(_) => None,
        },
        Kind::Directory => {
            walk_fingerprint(target, path, "", &mut out, on_dir).ok()?;
            Some(out)
        }
    }
}

fn walk_fingerprint(
    target: &WatchTarget,
    dir: &Path,
    prefix: &str,
    out: &mut TargetFingerprint,
    on_dir: &mut dyn FnMut(&Path),
) -> io::Result<()> {
    on_dir(dir);
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let rel = if prefix.is_empty() {
            name_str.into_owned()
        } else {
            format!("{prefix}/{name_str}")
        };
        let path = entry.path();
        if ft.is_dir() {
            if target.dirs.allows(&rel) {
                walk_fingerprint(target, &path, &rel, out, on_dir)?;
            }
        } else if ft.is_file() && target.rules.allows(&rel) {
            let meta = entry.metadata()?;
            out.insert(rel, FileFingerprint::from(&meta));
        }
    }
    Ok(())
}

fn fingerprint_game(targets: &[WatchTarget], on_dir: &mut dyn FnMut(&Path)) -> GameFingerprint {
    targets
        .iter()
        .map(|target| (target.path.clone(), fingerprint_target_with(target, on_dir)))
        .collect()
}

/// 遠端版本標記（含 `has_missing_blobs` 旗標，使缺檔狀態改變時也會重新觸發檢查與補傳）。
type RemoteMarker = (Option<String>, i64, i64, bool);

struct LastSync {
    marker: RemoteMarker,
    at: Instant,
    failures: usize,
    /// 配額超額後暫停自動重試，直到本機檔案或遠端標記改變。
    quota_paused: bool,
}

fn is_quota_exceeded_message(message: &str) -> bool {
    message.contains("quota_exceeded")
}

fn is_quota_exceeded_status(status: &Status) -> bool {
    matches!(status, Status::Error { message } if is_quota_exceeded_message(message))
}

fn remote_marker(game: &Game) -> RemoteMarker {
    (
        game.latest.as_ref().map(|s| s.id.clone()),
        game.config_version,
        game.open_conflict_count,
        game.has_missing_blobs,
    )
}

/// 由離線恢復連線時清除失敗退避，讓先前進入長時間退避的遊戲立即重試。
/// 配額暫停不可被重連清掉，否則會立刻再上傳並再次超額；它的 `failures` 固定為 0，因此會留下。
fn reset_backoff_on_reconnect(was_online: bool, online: bool, last: &mut HashMap<String, LastSync>) {
    if !was_online && online {
        last.retain(|_, l| l.failures == 0);
    }
}

/// 依重試次數回傳退避時間（與桌面端一致：30s -> 2m -> 10m -> 1h）。
pub fn retry_delay(failures: usize) -> Duration {
    let idx = failures.saturating_sub(1).min(RETRY_BACKOFF.len() - 1);
    RETRY_BACKOFF[idx]
}

fn alert_signature(status: &Status) -> Option<String> {
    match status {
        Status::Conflict { conflict_id } => Some(format!("conflict:{conflict_id}")),
        Status::Staged { keys } => Some(format!("staged:{}", keys.join(","))),
        Status::Choose { keys } => Some(format!("choose:{}", keys.join(","))),
        Status::ConfirmEmpty { keys, token } => Some(format!("confirm_empty:{}:{token}", keys.join(","))),
        Status::Interrupted { backup_id } => {
            Some(format!("interrupted:{}", backup_id.as_deref().unwrap_or("")))
        }
        Status::RecoveryRequired => Some("recoveryRequired".into()),
        Status::HistoryChanged => Some("historyChanged".into()),
        Status::Playing { .. } => Some("playing".into()),
        Status::Held => Some("held".into()),
        Status::AwaitingStart => Some("awaiting_start".into()),
        Status::MissingBlobs { message } => Some(format!("missing_blobs:{message}")),
        Status::Archived { .. } => Some(ARCHIVED.into()),
        Status::NoTargets | Status::Synced | Status::Syncing { .. } | Status::Offline { .. } | Status::Error { .. } => {
            None
        }
    }
}

fn once_error_for_status(game_name: &str, status: &Status) -> Option<CliError> {
    match status {
        // 封存是使用者的決定，不算失敗
        Status::Synced | Status::NoTargets | Status::Syncing { .. } | Status::Archived { .. } => None,
        Status::Offline { pending } => Some(CliError::offline(if *pending {
            format!("遊戲「{game_name}」離線且有未上傳變更")
        } else {
            format!("遊戲「{game_name}」離線，無法連線至伺服器")
        })),
        Status::Conflict { conflict_id } => Some(CliError::action_required(format!(
            "遊戲「{game_name}」存在未解決衝突（{conflict_id}）"
        ))),
        Status::Staged { keys } => Some(CliError::action_required(format!(
            "遊戲「{game_name}」的伺服器新版已下載到暫存區，待關閉遊戲後確認套用（{}）",
            keys.join("、")
        ))),
        Status::Choose { keys } => Some(CliError::action_required(format!(
            "遊戲「{game_name}」兩邊存檔不同，需選擇版本（{}）",
            keys.join("、")
        ))),
        Status::ConfirmEmpty { keys, token } => Some(CliError::action_required(format!(
            "遊戲「{game_name}」空目標需確認（{}，token：{token}）",
            keys.join("、")
        ))),
        Status::Interrupted { backup_id } => Some(CliError::action_required(format!(
            "遊戲「{game_name}」處於中斷復原暫停狀態（backupId：{}）",
            backup_id.as_deref().unwrap_or("none")
        ))),
        Status::RecoveryRequired => Some(CliError::action_required(format!(
            "遊戲「{game_name}」上次換檔中斷，需關閉遊戲後確認復原"
        ))),
        Status::HistoryChanged => Some(CliError::action_required("請先核對 NAS 版本歷史")),
        Status::Playing { .. } => Some(CliError::action_required("遊玩保護中，已暫停同步")),
        Status::Held => Some(CliError::action_required(format!(
            "遊戲「{game_name}」處於本機還原保留狀態（Held）"
        ))),
        Status::AwaitingStart => Some(CliError::action_required(format!(
            "遊戲「{game_name}」等待使用者確認後才開始首次同步"
        ))),
        Status::MissingBlobs { message } => Some(CliError::action_required(format!(
            "遊戲「{game_name}」遠端缺檔待補：{message}"
        ))),
        Status::Error { message } if message == "請重新登入" => Some(CliError::auth(
            "登入狀態已失效，前景監看已停止，請重新執行 `savehub login`",
        )),
        Status::Error { message } => Some(CliError::general(format!(
            "遊戲「{game_name}」同步失敗：{message}"
        ))),
    }
}

fn record_once_err(slot: &mut Option<CliError>, candidate: CliError) {
    if slot.as_ref().is_none_or(|cur| candidate.code > cur.code) {
        *slot = Some(candidate);
    }
}

/// 啟動前景監看迴圈（或 `--once` 單輪同步）。
pub fn run(ctx: &AppContext, config: WatchConfig) -> Result<(), CliError> {
    signals::install();
    let mut sink = TerminalSink { json: ctx.global.json };
    let control = Arc::new(WatchControl::default());
    let realtime = start_realtime(ctx.engine.clone(), control.clone(), config.once);
    let result = ctx.require_logged_in().and_then(|()| {
        let renewal = (!config.once).then(|| start_play_renewal(ctx.engine.clone(), PLAY_RENEWAL));
        let result = run_with_sink(ctx, config, &mut sink, &control, None);
        renewal.into_iter().for_each(stop_play_renewal);
        result
    });
    stop_realtime(realtime);
    finish(&mut sink, result, control.stopping())
}

/// 輸出最後的 `Finished` 事件並轉成程序結果；`watch` 與 `savehubd` 都必須以此結束。
pub(crate) fn finish(
    sink: &mut TerminalSink,
    result: Result<usize, CliError>,
    cancelled: bool,
) -> Result<(), CliError> {
    sink.emit(&finished_event(&result, cancelled));
    match result {
        Ok(_) => Ok(()),
        // 錯誤已包含在 Finished 事件，不可再輸出第二份 JSON
        Err(err) if sink.json => Err(err.with_json_emitted()),
        Err(err) => Err(err),
    }
}

/// `--once` 不建立即時通知連線。失敗時改以輪詢繼續。
pub(crate) fn start_realtime(
    engine: Arc<Engine>,
    control: Arc<WatchControl>,
    once: bool,
) -> Option<(EventSubscriber, JoinHandle<()>)> {
    if once {
        return None;
    }
    let (subscriber, receiver) = match EventSubscriber::start_for_engine(engine, EventConfig::default()) {
        Ok(started) => started,
        Err(e) => {
            eprintln!("無法啟動即時通知，只以定期輪詢同步：{e}");
            return None;
        }
    };
    let handle = thread::spawn(move || {
        while !control.stopping() {
            match receiver.recv_timeout(Duration::from_millis(200)) {
                Ok(EventNotice::Reload(_)) => control.request_poll(),
                Ok(EventNotice::StateChanged(state)) => control.set_ws_state(state),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    Some((subscriber, handle))
}

/// 為這台裝置上所有尚未結束的遊玩階段備份並續期，不受監看範圍與自動同步開關影響。
/// 使用獨立執行緒，其他遊戲的大量傳輸才不會讓租約逾時。
pub(crate) fn start_play_renewal(engine: Arc<Engine>, every: Duration) -> (Sender<()>, JoinHandle<()>) {
    let (stop, stopped) = channel();
    let handle = thread::spawn(move || {
        loop {
            let round = Instant::now();
            let ids: HashSet<String> = match engine.store.all_paths() {
                Ok(paths) => paths.into_iter().map(|(id, _)| id).collect(),
                Err(e) => {
                    eprintln!("無法讀取遊玩狀態，稍後重試：{e}");
                    HashSet::new()
                }
            };
            for id in ids {
                if stopped.try_recv() == Err(TryRecvError::Disconnected) {
                    return;
                }
                if let Err(e) = engine.renew_play(&id) {
                    eprintln!("遊玩備份未完成，仍保護本機存檔：{e}");
                }
            }
            if stopped.recv_timeout(every.saturating_sub(round.elapsed())) != Err(RecvTimeoutError::Timeout) {
                return;
            }
        }
    });
    (stop, handle)
}

/// 等進行中的備份結束，避免留下不完整的備份。
pub(crate) fn stop_play_renewal((stop, handle): (Sender<()>, JoinHandle<()>)) {
    drop(stop);
    let _ = handle.join();
}

pub(crate) fn stop_realtime(realtime: Option<(EventSubscriber, JoinHandle<()>)>) {
    if let Some((subscriber, handle)) = realtime {
        subscriber.shutdown();
        let _ = handle.join();
    }
}

/// 只有上次輪詢成功且即時通知已連線時，才放寬輪詢間隔；使用者設定更長的間隔時不可縮短。
pub(crate) fn effective_poll_interval(
    normal: Duration,
    online: bool,
    state: Option<&ConnectionState>,
) -> Duration {
    match state {
        Some(state) if online => state.recommended_poll_interval(normal, normal.max(DEFAULT_CONNECTED_POLL_INTERVAL)),
        _ => normal,
    }
}

fn finished_event(result: &Result<usize, CliError>, cancelled: bool) -> WatchEvent {
    let err = result.as_ref().err();
    WatchEvent::Finished {
        exit_code: err.map_or(exit_code::OK, |e| e.code),
        error: err.map(|e| e.message.clone()),
        cancelled,
        checked_games: result.as_ref().ok().copied(),
    }
}

/// 收到結束訊號時的結果：持續監看屬正常結束；單輪同步沒有做完，不可回報成功。
/// 若取消前已記錄衝突、離線等錯誤，保留該錯誤，避免退出碼被改成一般取消。
fn stopped(once: bool, checked: usize, prior: Option<CliError>) -> Result<usize, CliError> {
    if once {
        Err(prior.unwrap_or_else(|| CliError::general("已取消單輪監看，尚有遊戲未檢查")))
    } else {
        Ok(checked)
    }
}

fn is_logged_out_status(status: &Status) -> bool {
    matches!(status, Status::Error { message } if message == "請重新登入")
}

/// 即時監看。每輪掃描都重新登記全部目錄，因此改名、刪除與規則變更後的範圍都以最新一輪為準。
pub(crate) trait DirWatcher {
    /// 開始新的一輪；`targets` 用來判斷哪些事件與存檔有關。
    fn begin_scan(&self, targets: Arc<WatchTargets>);
    /// 登記目錄，回傳是否成功。重複登記同一目錄必須無副作用。
    fn watch(&self, dir: &Path) -> bool;
    /// 結束這一輪，並停止監看這一輪沒有登記的目錄。
    fn finish_scan(&self);
}

/// 回傳已檢查過的遊戲數。
pub(crate) fn run_with_sink(
    ctx: &AppContext,
    config: WatchConfig,
    sink: &mut dyn WatchEventSink,
    control: &WatchControl,
    watcher: Option<&dyn DirWatcher>,
) -> Result<usize, CliError> {
    sink.emit(&WatchEvent::Started {
        data_dir: ctx.paths.root.display().to_string(),
        daemon_socket: config.daemon_socket.as_ref().map(|p| p.display().to_string()),
        interval_secs: config.interval.as_secs(),
        debounce_secs: config.debounce.as_secs(),
        poll_secs: config.poll.as_secs(),
        once: config.once,
    });

    let mut games: Vec<Game> = Vec::new();
    let mut online = false;
    // 設定可容納 u64 秒。超出平台時鐘範圍時沒有可表示的期限，仍可手動喚醒。
    let mut next_poll = Some(Instant::now());
    let mut fingerprints: HashMap<String, GameFingerprint> = HashMap::new();
    let mut dirty: HashMap<String, Instant> = HashMap::new();
    let mut last: HashMap<String, LastSync> = HashMap::new();
    let mut last_alerts: HashMap<String, String> = HashMap::new();
    let mut poll_error_shown = false;
    let mut once_err: Option<CliError> = None;

    loop {
        if control.stopping() {
            sink.emit(&WatchEvent::Stopping);
            return stopped(config.once, last.len(), once_err);
        }
        let requests = control.take_requests();
        if requests.poll {
            next_poll = Some(Instant::now());
        }
        // 先取走旗標再讀狀態，兩者之間的斷線才會留到下一輪處理
        if control.take_interval_changed() {
            let poll = effective_poll_interval(config.poll, online, control.ws_state().as_ref());
            next_poll = next_poll.into_iter().chain(Instant::now().checked_add(poll)).min();
        }

        // 1. 定期輪詢伺服器遊戲清單與版本標記
        if next_poll.is_some_and(|at| Instant::now() >= at) {
            let was_online = online;
            match ctx.engine.poll_games() {
                Ok(remote_games) => {
                    if let Ok(text) = serde_json::to_string(&remote_games) {
                        let _ = ctx.engine.store.set_setting("games", &text);
                    }
                    games = select_watched_games(&remote_games, &config.game_filters)?;
                    // 已移除的遊戲不會再同步，留著會讓等待時間一直到期
                    dirty.retain(|id, _| games.iter().any(|g| g.id == *id));
                    online = true;
                    reset_backoff_on_reconnect(was_online, online, &mut last);
                    poll_error_shown = false;
                }
                Err(CoreError::LoggedOut) => {
                    return Err(CliError::auth("登入狀態已失效，自動同步已停止，請重新執行 `savehub login`"));
                }
                Err(e) => {
                    online = false;
                    if games.is_empty()
                        && let Ok(Some(cached)) = ctx.engine.store.setting("games")
                        && let Ok(parsed) = serde_json::from_str::<Vec<Game>>(&cached)
                    {
                        games = select_watched_games(&parsed, &config.game_filters).unwrap_or_default();
                    }
                    if !poll_error_shown {
                        sink.emit(&WatchEvent::RemotePollFailed {
                            message: e.to_string(),
                        });
                        poll_error_shown = true;
                    }
                    if config.once {
                        record_once_err(&mut once_err, CliError::offline(format!("遠端輪詢失敗：{e}")));
                    }
                }
            }
            let poll = effective_poll_interval(config.poll, online, control.ws_state().as_ref());
            next_poll = Instant::now().checked_add(poll);
        }

        // 2. 掃描本機已綁定目標的中繼資料指紋
        // 讀不到綁定時必須失敗，否則會安靜地不監看任何遊戲
        let paths_by_game = Arc::new(watch_targets(ctx)?);
        let mut realtime = watcher.is_some();
        if let Some(watcher) = watcher {
            watcher.begin_scan(paths_by_game.clone());
        }
        for game in &games {
            let named = requests.games.contains(&game.id);
            let watched = should_watch_game(ctx, game, &paths_by_game, config.include_disabled);
            if !named && !watched {
                continue;
            }
            if game.is_archived() {
                alert_archived(&mut last_alerts, sink, game);
                // 清掉排程紀錄，解封後會當成第一次檢查而立即重新掃描
                fingerprints.remove(&game.id);
                dirty.remove(&game.id);
                last.remove(&game.id);
                continue;
            }
            let targets = paths_by_game.get(&game.id).map(Vec::as_slice).unwrap_or(&[]);
            let current = fingerprint_game(targets, &mut |dir| {
                if let Some(watcher) = watcher {
                    realtime &= watcher.watch(dir);
                }
            });
            // 掃描中斷時可能還有目錄沒登記，改用較短的掃描間隔
            realtime &= current.values().all(Option::is_some);
            match fingerprints.get(&game.id) {
                None => {
                    fingerprints.insert(game.id.clone(), current);
                }
                Some(prev) if *prev != current => {
                    fingerprints.insert(game.id.clone(), current);
                    let was_dirty = dirty.insert(game.id.clone(), Instant::now()).is_some();
                    if !was_dirty {
                        sink.emit(&WatchEvent::LocalChangeDetected {
                            game_id: game.id.clone(),
                            game_name: game.name.clone(),
                        });
                    }
                }
                Some(_) => {}
            }
        }

        if let Some(watcher) = watcher {
            watcher.finish_scan();
        }
        control.report(online, realtime);

        // 3. 檢查每一款到期遊戲並執行安全三方同步
        let mut scheduled = Vec::new();
        for game in &games {
            if control.stopping() {
                sink.emit(&WatchEvent::Stopping);
                return stopped(config.once, last.len(), once_err);
            }
            let named = requests.games.contains(&game.id);
            let watched = should_watch_game(ctx, game, &paths_by_game, config.include_disabled);
            if !may_sync_game(game, named, watched) {
                continue;
            }
            if watched {
                scheduled.push(game.id.as_str());
            }
            let forced = named || requests.sync_all;
            let marker = remote_marker(game);
            let due = if config.once || forced {
                true
            } else {
                match (dirty.get(&game.id), last.get(&game.id)) {
                    (Some(at), _) => at.elapsed() >= config.debounce,
                    (None, None) => true,
                    // 配額超額不走退避重試，也不因定期完整掃描再試；只等本機變動或遠端標記改變
                    (None, Some(l)) if l.quota_paused => online && l.marker != marker,
                    (None, Some(l)) if l.failures > 0 => l.at.elapsed() >= retry_delay(l.failures),
                    (None, Some(l)) => {
                        online && (l.marker != marker || l.at.elapsed() >= config.full_scan)
                    }
                }
            };
            if !due {
                continue;
            }

            // 同步前先清除 dirty 並保留基準指紋；同步期間若本機檔案再有變動，立即重新標記 dirty
            dirty.remove(&game.id);
            let before_sync = fingerprints.get(&game.id).cloned();
            let sync_result = if forced {
                ctx.engine.sync_repair(&game.id)
            } else if config.once {
                ctx.engine.sync(&game.id)
            } else {
                ctx.engine.sync_background(&game.id)
            };
            match sync_result {
                // 輪詢之後才被封存：不算檢查過，立即重新輪詢，之後由上方的封存處理接手
                Ok(Status::Archived { .. }) => {
                    alert_archived(&mut last_alerts, sink, game);
                    last.remove(&game.id);
                    next_poll = Some(Instant::now());
                }
                Ok(status) => {
                    if let Some(targets) = paths_by_game.get(&game.id) {
                        let after_sync = fingerprint_game(targets, &mut |_| {});
                        let recheck = needs_recheck(watched, before_sync.as_ref(), &after_sync);
                        fingerprints.insert(game.id.clone(), after_sync);
                        if recheck {
                            dirty.insert(game.id.clone(), Instant::now());
                        }
                    }

                    if is_logged_out_status(&status) {
                        return Err(CliError::auth(
                            "登入狀態已失效，前景監看已停止，請重新執行 `savehub login`",
                        ));
                    }
                    let quota_paused = is_quota_exceeded_status(&status);
                    let failed = !quota_paused && matches!(status, Status::Error { .. } | Status::Offline { .. });
                    let paused_sig = if quota_paused {
                        Some("quota_exceeded".into())
                    } else {
                        alert_signature(&status)
                    };
                    let should_emit = match &paused_sig {
                        Some(sig) => forced || last_alerts.get(&game.id) != Some(sig),
                        None => {
                            last_alerts.remove(&game.id);
                            true
                        }
                    };
                    if let Some(sig) = paused_sig {
                        last_alerts.insert(game.id.clone(), sig);
                    }
                    if should_emit {
                        sink.emit(&WatchEvent::SyncResult {
                            game_id: game.id.clone(),
                            game_name: game.name.clone(),
                            status: status.clone(),
                        });
                    }
                    if config.once
                        && let Some(err) = once_error_for_status(&game.name, &status)
                    {
                        record_once_err(&mut once_err, err);
                    }
                    if !failed && matches!(status, Status::Synced) {
                        next_poll = Some(Instant::now());
                    }
                    let failures = if failed {
                        last.get(&game.id).map_or(0, |l| l.failures) + 1
                    } else {
                        0
                    };
                    last.insert(
                        game.id.clone(),
                        LastSync {
                            marker,
                            at: Instant::now(),
                            failures,
                            quota_paused,
                        },
                    );
                }
                Err(CoreError::LoggedOut) => {
                    return Err(CliError::auth("登入狀態已失效，自動同步已停止，請重新執行 `savehub login`"));
                }
                Err(e) => {
                    sink.emit(&WatchEvent::SyncError {
                        game_id: game.id.clone(),
                        game_name: game.name.clone(),
                        message: e.to_string(),
                    });
                    if config.once {
                        record_once_err(
                            &mut once_err,
                            CliError::general(format!("遊戲「{}」同步錯誤：{e}", game.name)),
                        );
                    }
                    let quota_paused = is_quota_exceeded_message(&e.to_string());
                    let failures = if quota_paused {
                        0
                    } else {
                        last.get(&game.id).map_or(0, |l| l.failures) + 1
                    };
                    last.insert(
                        game.id.clone(),
                        LastSync {
                            marker,
                            at: Instant::now(),
                            failures,
                            quota_paused,
                        },
                    );
                }
            }
        }

        if config.once {
            return match once_err {
                Some(err) => Err(err),
                None => Ok(last.len()),
            };
        }

        // 重新取得每款遊戲執行後的期限。已停用或只指定手動執行的項目不喚醒排程。
        let next_sync = scheduled.into_iter().filter_map(|id| {
            if let Some(at) = dirty.get(id) {
                return at.checked_add(config.debounce);
            }
            let l = last.get(id)?;
            if l.quota_paused {
                None
            } else if l.failures > 0 {
                Some(l.at + retry_delay(l.failures))
            } else if online {
                l.at.checked_add(config.full_scan)
            } else {
                None
            }
        }).min();
        let scan = if realtime { IDLE_SCAN } else { config.interval };
        control.wait(idle_wait(Instant::now(), next_poll, next_sync, scan));
    }
}

/// 即時監看失效時仍須遵守輪詢、靜止等待、失敗重試與完整掃描的期限。
fn idle_wait(now: Instant, next_poll: Option<Instant>, next_sync: Option<Instant>, scan: Duration) -> Duration {
    next_sync.into_iter().chain(next_poll).min()
        .map_or(scan, |end| end.saturating_duration_since(now))
        .max(Duration::from_secs(1))
        .min(scan)
}

fn select_watched_games(remote: &[Game], filters: &[String]) -> Result<Vec<Game>, CliError> {
    if filters.is_empty() {
        return Ok(remote.to_vec());
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for query in filters {
        let game = resolve_game_from_list(remote, query)?;
        if seen.insert(game.id.clone()) {
            out.push(game);
        }
    }
    Ok(out)
}

/// 規則取自最後一次取得的目標設定，與離線掃描相同；同步時若規則改變，下一輪會重新比對。
fn watch_targets(ctx: &AppContext) -> Result<WatchTargets, CoreError> {
    let mut map = WatchTargets::new();
    for (game_id, row) in ctx.engine.store.all_paths()? {
        let config: SyncTarget = serde_json::from_str(&row.target)?;
        // 規則無法解析時改為監看全部檔案，由同步回報錯誤，不影響其他遊戲
        let target = WatchTarget::new(row.path.clone(), config.kind, &config.include_patterns, &config.exclude_patterns)
            .or_else(|_| WatchTarget::new(row.path, config.kind, &[], &[]))?;
        map.entry(game_id).or_default().push(target);
    }
    Ok(map)
}

fn should_watch_game(
    ctx: &AppContext,
    game: &Game,
    paths_by_game: &WatchTargets,
    include_disabled: bool,
) -> bool {
    if !paths_by_game.contains_key(&game.id) {
        return false;
    }
    if include_disabled {
        return true;
    }
    ctx.engine
        .store
        .game(&game.id)
        .is_ok_and(|row| row.auto_sync)
}

/// 具名同步可略過 `auto_sync`，但封存期間一般與具名同步都不可上傳或下載。
fn may_sync_game(game: &Game, named: bool, watched: bool) -> bool {
    !game.is_archived() && (named || watched)
}

/// 同步期間檔案改變時是否要再檢查一次。只具名同步一次的遊戲之後不會再檢查，
/// 若留下 dirty 標記就永遠不會清除，讓監看迴圈每秒空轉。
fn needs_recheck(watched: bool, before: Option<&GameFingerprint>, after: &GameFingerprint) -> bool {
    watched && before.is_some_and(|prev| prev != after)
}

#[cfg(unix)]
pub(crate) mod signals {
    use std::sync::atomic::{AtomicBool, Ordering};

    static SHUTDOWN: AtomicBool = AtomicBool::new(false);

    extern "C" fn handle_signal(_sig: libc::c_int) {
        SHUTDOWN.store(true, Ordering::SeqCst);
    }

    pub fn install() {
        SHUTDOWN.store(false, Ordering::SeqCst);
        let f: extern "C" fn(libc::c_int) = handle_signal;
        let handler = f as usize as libc::sighandler_t;
        unsafe {
            libc::signal(libc::SIGINT, handler);
            libc::signal(libc::SIGTERM, handler);
        }
    }

    pub fn requested() -> bool {
        SHUTDOWN.load(Ordering::SeqCst)
    }
}

#[cfg(not(unix))]
pub(crate) mod signals {
    pub fn install() {}
    pub fn requested() -> bool {
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../../tests/save-safety/measure.rs"]
mod measurement;

#[cfg(test)]
mod tests {
    use super::*;

    fn target(path: &Path, kind: Kind, include: &[&str], exclude: &[&str]) -> WatchTarget {
        let list = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        WatchTarget::new(path.into(), kind, &list(include), &list(exclude)).unwrap()
    }

    fn fingerprint_target(path: &Path, kind: Kind) -> Option<TargetFingerprint> {
        super::fingerprint_target(&target(path, kind, &[], &[]))
    }

    #[test]
    fn fingerprint_covers_the_same_files_as_the_scanner() {
        use savehub_core::scanner::{HashCache, Target, scan};

        let dir = tempfile::tempdir().unwrap();
        for path in ["a.sav", "a.SAV.log", "Logs/x.sav", "sub/b.sav", "sub/logs/c.sav", "sub/.SaveHub/d.sav", "note.txt"] {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "1").unwrap();
        }
        let (include, exclude) = (["**/*.sav".to_string(), "**/*.log".into()], ["logs".to_string(), "**/*.log".into()]);
        let watched = WatchTarget::new(dir.path().into(), Kind::Directory, &include, &exclude).unwrap();
        let mut seen = Vec::new();
        let keys: Vec<_> = fingerprint_target_with(&watched, &mut |d| seen.push(d.to_path_buf()))
            .unwrap()
            .into_keys()
            .collect();
        let core = Target {
            id: "t1".into(),
            key: "save".into(),
            kind: Kind::Directory,
            path: dir.path().into(),
            rules: Rules::new(&include, &exclude).unwrap(),
        };
        let scanned: Vec<_> = scan(&core, &mut HashCache::new()).unwrap().into_iter().map(|e| e.path).collect();
        assert_eq!(keys, scanned);
        assert_eq!(keys, ["a.sav", "sub/b.sav", "sub/logs/c.sav"]);
        assert!(!seen.contains(&dir.path().join("Logs")), "整個排除的目錄不可監看");

        // 目錄改名或刪除必須視為變更，包括改成排除的名稱
        let print = || super::fingerprint_target(&watched);
        let before = print();
        fs::rename(dir.path().join("sub"), dir.path().join("sub2")).unwrap();
        let renamed = print();
        assert_ne!(before, renamed);
        fs::remove_dir_all(dir.path().join("Logs")).unwrap();
        assert_eq!(renamed, print(), "刪除排除的目錄不算變更");
        fs::rename(dir.path().join("sub2"), dir.path().join("logs")).unwrap();
        assert_ne!(renamed, print());
    }

    #[test]
    fn fingerprint_detects_changes_and_ignores_savehub_dir_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        fs::create_dir_all(save.join(".savehub/staging")).unwrap();
        fs::write(save.join("slot1.sav"), "v1").unwrap();
        fs::write(save.join(".savehub/staging/tmp"), "ignored").unwrap();

        let fp1 = fingerprint_target(&save, Kind::Directory).unwrap();
        assert!(fp1.contains_key("slot1.sav"));
        assert!(!fp1.keys().any(|k| k.contains(".savehub")));

        // 修改 .savehub 內容不得改變指紋
        fs::write(save.join(".savehub/staging/tmp"), "changed-ignored").unwrap();
        let fp2 = fingerprint_target(&save, Kind::Directory).unwrap();
        assert_eq!(fp1, fp2);

        // 修改真實存檔內容會改變指紋
        fs::write(save.join("slot1.sav"), "v2-longer").unwrap();
        let fp3 = fingerprint_target(&save, Kind::Directory).unwrap();
        assert_ne!(fp1, fp3);

        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            fs::write(outside.path().join("secret"), "x").unwrap();
            std::os::unix::fs::symlink(outside.path(), save.join("link")).unwrap();
            let fp4 = fingerprint_target(&save, Kind::Directory).unwrap();
            assert!(!fp4.keys().any(|k| k.starts_with("link")));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fingerprint_detects_rewrites_even_when_size_and_mtime_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let slot = dir.path().join("slot.sav");
        fs::write(&slot, "v1").unwrap();
        let stamp = fs::metadata(&slot).unwrap().modified().unwrap();
        let prints = || (
            fingerprint_target(&slot, Kind::File).unwrap(),
            fingerprint_target(dir.path(), Kind::Directory).unwrap(),
        );
        let before = prints();
        thread::sleep(Duration::from_millis(20));
        fs::write(&slot, "v2").unwrap();
        fs::File::options().write(true).open(&slot).unwrap().set_modified(stamp).unwrap();
        let after = prints();
        assert_ne!(before.0, after.0, "單檔目標");
        assert_ne!(before.1, after.1, "目錄目標");
    }

    #[test]
    fn fingerprint_missing_directory_returns_none_but_missing_file_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(fingerprint_target(&dir.path().join("missing-dir"), Kind::Directory).is_none());
        let missing_file = fingerprint_target(&dir.path().join("slot.sav"), Kind::File).unwrap();
        assert!(missing_file.is_empty());
        assert!(fingerprint_target(&dir.path().join("missing/slot.sav"), Kind::File).is_none());
    }

    #[test]
    fn control_wakes_loop_and_hands_over_requests_once() {
        let control = WatchControl::default();
        control.request_sync(vec!["g1".into()]);
        control.request_poll();
        let start = Instant::now();
        control.wait(Duration::from_secs(30));
        assert!(start.elapsed() < Duration::from_secs(5), "已有要求時不可等待");

        let requests = control.take_requests();
        assert!(requests.poll && !requests.sync_all);
        assert!(requests.games.contains("g1"));
        assert_eq!(control.take_requests(), Requests::default());

        control.request_sync(vec![]);
        assert!(control.take_requests().sync_all);
        assert!(!control.stopping());
        control.request_stop();
        assert!(control.stopping());
    }

    #[test]
    fn websocket_state_requests_poll_only_when_logged_out() {
        let control = WatchControl::default();
        control.set_ws_state(ConnectionState::Connected);
        assert!(control.take_interval_changed());
        assert_eq!(control.take_requests(), Requests::default());

        control.set_ws_state(ConnectionState::Stopped(StopReason::LoggedOut));
        let requests = control.take_requests();
        assert!(requests.poll && !requests.sync_all && requests.games.is_empty());
    }

    #[test]
    fn idle_wait_follows_nearest_deadline_within_bounds() {
        let now = Instant::now();
        let after = |s| now + Duration::from_secs(s);
        assert_eq!(idle_wait(now, Some(after(60)), None, IDLE_SCAN), IDLE_SCAN);
        assert_eq!(idle_wait(now, Some(after(60)), Some(after(10)), IDLE_SCAN), Duration::from_secs(10));
        assert_eq!(idle_wait(now, Some(after(5)), Some(after(10)), IDLE_SCAN), Duration::from_secs(5));
        let slow = Duration::from_secs(3600);
        assert_eq!(idle_wait(now, Some(after(5)), None, slow), Duration::from_secs(5));
        assert_eq!(idle_wait(now, Some(after(600)), Some(now + retry_delay(1)), slow), retry_delay(1));
        // 已到期時仍至少等待一秒，避免空轉
        assert_eq!(idle_wait(now, Some(now), Some(now), IDLE_SCAN), Duration::from_secs(1));
    }

    #[test]
    fn fingerprint_reports_directories_to_watch_except_app_dir() {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        fs::create_dir_all(save.join("slots")).unwrap();
        fs::create_dir_all(save.join(".savehub/staging")).unwrap();
        let mut seen = Vec::new();
        fingerprint_target_with(&target(&save, Kind::Directory, &[], &[]), &mut |d| seen.push(d.to_path_buf())).unwrap();
        assert_eq!(seen, [save.clone(), save.join("slots")]);

        seen.clear();
        fingerprint_target_with(&target(&save.join("slot.sav"), Kind::File, &[], &[]), &mut |d| seen.push(d.to_path_buf())).unwrap();
        assert_eq!(seen, [save]);
    }

    #[test]
    fn retry_delay_caps_at_one_hour() {
        assert_eq!(retry_delay(1), Duration::from_secs(30));
        assert_eq!(retry_delay(2), Duration::from_secs(120));
        assert_eq!(retry_delay(3), Duration::from_secs(600));
        assert_eq!(retry_delay(4), Duration::from_secs(3600));
        assert_eq!(retry_delay(99), Duration::from_secs(3600));
    }

    #[test]
    fn alert_signature_covers_paused_safety_states() {
        assert!(alert_signature(&Status::Synced).is_none());
        assert!(alert_signature(&Status::AwaitingStart).is_some());
        assert!(alert_signature(&Status::Staged { keys: vec!["save".into()] }).is_some());
        assert!(alert_signature(&Status::Conflict { conflict_id: "c1".into() }).is_some());
        assert!(alert_signature(&Status::ConfirmEmpty {
            keys: vec!["save".into()],
            token: "tok1".into(),
        })
        .is_some());
        assert!(alert_signature(&Status::Interrupted {
            backup_id: Some("b1".into()),
        })
        .is_some());
        assert!(alert_signature(&Status::MissingBlobs {
            message: "missing".into(),
        })
        .is_some());
        assert_eq!(
            alert_signature(&Status::AwaitingStart).as_deref(),
            Some("awaiting_start")
        );
    }

    #[cfg(unix)]
    #[test]
    fn fingerprint_follows_symlinked_root_but_skips_nested_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("real-save");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&real_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(real_dir.join("slot.sav"), "v1").unwrap();
        fs::write(outside.join("secret.sav"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, real_dir.join("nested-link")).unwrap();

        let root_link = dir.path().join("save-link");
        std::os::unix::fs::symlink(&real_dir, &root_link).unwrap();

        let fp1 = fingerprint_target(&root_link, Kind::Directory).unwrap();
        assert!(fp1.contains_key("slot.sav"));
        assert!(!fp1.keys().any(|k| k.starts_with("nested-link")));

        fs::write(real_dir.join("slot.sav"), "v2-changed").unwrap();
        let fp2 = fingerprint_target(&root_link, Kind::Directory).unwrap();
        assert_ne!(fp1, fp2);

        let file_link = dir.path().join("cfg-link");
        std::os::unix::fs::symlink(real_dir.join("slot.sav"), &file_link).unwrap();
        let ffp1 = fingerprint_target(&file_link, Kind::File).unwrap();
        assert!(ffp1.contains_key("."));
        fs::write(real_dir.join("slot.sav"), "v3-longer-file").unwrap();
        let ffp2 = fingerprint_target(&file_link, Kind::File).unwrap();
        assert_ne!(ffp1, ffp2);
    }

    #[test]
    fn reconnect_clears_failure_backoff_only() {
        let mut last = HashMap::new();
        last.insert(
            "failed".into(),
            LastSync {
                marker: (None, 1, 0, false),
                at: Instant::now(),
                failures: 4,
                quota_paused: false,
            },
        );
        last.insert(
            "ok".into(),
            LastSync {
                marker: (None, 1, 0, false),
                at: Instant::now(),
                failures: 0,
                quota_paused: false,
            },
        );
        last.insert(
            "quota".into(),
            LastSync {
                marker: (None, 1, 0, false),
                at: Instant::now(),
                failures: 0,
                quota_paused: true,
            },
        );
        reset_backoff_on_reconnect(false, true, &mut last);
        assert!(!last.contains_key("failed"));
        assert!(last.contains_key("ok"));
        assert!(last.contains_key("quota"), "配額暫停不可被重連清掉");
    }

    #[test]
    fn quota_exceeded_is_detected_from_core_error_text() {
        assert!(is_quota_exceeded_status(&Status::Error {
            message: "已超過使用者儲存配額（quota_exceeded）".into(),
        }));
        assert!(!is_quota_exceeded_status(&Status::Error {
            message: "boom".into(),
        }));
        assert!(!is_quota_exceeded_status(&Status::Synced));
        assert!(is_quota_exceeded_message("上傳失敗：quota_exceeded"));
    }

    #[test]
    fn finished_event_always_reports_exit_code_error_and_cancellation() {
        let line = |result: Result<usize, CliError>, cancelled| {
            serde_json::to_value(finished_event(&result, cancelled)).unwrap()
        };
        assert_eq!(
            line(Ok(0), false),
            serde_json::json!({
                "event": "finished", "exitCode": 0, "error": null, "cancelled": false, "checkedGames": 0
            })
        );
        let failed = line(Err(CliError::offline("離線")), false);
        assert_eq!(failed["exitCode"], 4);
        assert_eq!(failed["error"], "離線");
        let cancelled = line(stopped(true, 1, None), true);
        assert_eq!(cancelled["exitCode"], 1);
        assert_eq!(cancelled["cancelled"], true);
        assert_eq!(line(stopped(false, 1, None), true)["exitCode"], 0);
        let prior = stopped(true, 1, Some(CliError::offline("離線"))).unwrap_err();
        assert_eq!(prior.code, exit_code::OFFLINE);
        assert_eq!(prior.message, "離線");
    }

    #[test]
    fn finish_marks_json_errors_as_already_emitted() {
        for json in [true, false] {
            let mut sink = TerminalSink { json };
            assert!(finish(&mut sink, Ok(1), true).is_ok());
            let err = finish(&mut sink, Err(CliError::auth("登入失效")), false).unwrap_err();
            assert_eq!(err.code, exit_code::AUTH);
            assert_eq!(err.json_emitted, json, "JSON 模式的錯誤已在 finished 事件中，不可重複輸出");
        }
    }

    #[test]
    fn once_error_maps_non_synced_states_to_non_zero_exit_codes() {
        assert!(once_error_for_status("g", &Status::Synced).is_none());
        assert!(once_error_for_status("g", &Status::NoTargets).is_none());
        assert!(once_error_for_status("g", &Status::Archived { pending: true }).is_none());
        assert_eq!(
            once_error_for_status("g", &Status::Staged { keys: vec!["save".into()] }).unwrap().code,
            crate::cli::exit_code::ACTION_REQUIRED
        );
        assert_eq!(
            once_error_for_status("g", &Status::AwaitingStart).unwrap().code,
            exit_code::ACTION_REQUIRED
        );
        assert_eq!(
            once_error_for_status("g", &Status::Offline { pending: true })
                .unwrap()
                .code,
            exit_code::OFFLINE
        );
        assert_eq!(
            once_error_for_status("g", &Status::Conflict { conflict_id: "c1".into() })
                .unwrap()
                .code,
            exit_code::ACTION_REQUIRED
        );
        assert_eq!(
            once_error_for_status(
                "g",
                &Status::MissingBlobs {
                    message: "missing".into()
                }
            )
            .unwrap()
            .code,
            exit_code::ACTION_REQUIRED
        );
        assert_eq!(
            once_error_for_status("g", &Status::AwaitingStart).unwrap().code,
            exit_code::ACTION_REQUIRED
        );
        assert_eq!(
            once_error_for_status("g", &Status::Interrupted { backup_id: None })
                .unwrap()
                .code,
            exit_code::ACTION_REQUIRED
        );
        assert_eq!(
            once_error_for_status("g", &Status::Error { message: "boom".into() })
                .unwrap()
                .code,
            exit_code::GENERAL
        );
        assert_eq!(
            once_error_for_status("g", &Status::Error { message: "請重新登入".into() })
                .unwrap()
                .code,
            exit_code::AUTH
        );
    }

    #[test]
    fn archived_game_is_announced_once_until_another_status() {
        #[derive(Default)]
        struct Count(usize);
        impl WatchEventSink for Count {
            fn emit(&mut self, event: &WatchEvent) {
                assert!(matches!(event, WatchEvent::GameArchived { .. }));
                self.0 += 1;
            }
        }
        let game = Game {
            id: "g1".into(),
            name: "game".into(),
            config_version: 1,
            latest: None,
            open_conflict_count: 0,
            has_missing_blobs: false,
            deleted_at: None,
            archived_at: None,
        };
        let (mut alerts, mut sink) = (HashMap::new(), Count::default());
        alert_archived(&mut alerts, &mut sink, &game);
        alert_archived(&mut alerts, &mut sink, &game);
        assert_eq!(sink.0, 1);
        // 解封並同步後清除，再次封存時重新提示
        alerts.remove(&game.id);
        alert_archived(&mut alerts, &mut sink, &game);
        assert_eq!(sink.0, 2);
        assert_eq!(alert_signature(&Status::Archived { pending: true }).as_deref(), Some(ARCHIVED));
    }

    #[test]
    fn missing_blob_flag_change_updates_remote_marker() {
        let make = |has_missing_blobs: bool| Game {
            id: "g1".into(),
            name: "game".into(),
            config_version: 1,
            latest: None,
            open_conflict_count: 0,
            has_missing_blobs,
            deleted_at: None,
            archived_at: None,
        };
        assert_ne!(remote_marker(&make(false)), remote_marker(&make(true)));
        assert_eq!(remote_marker(&make(true)), remote_marker(&make(true)));
    }

    #[test]
    fn named_and_watched_sync_both_stop_when_archived() {
        let archived = Game {
            id: "g1".into(),
            name: "game".into(),
            config_version: 1,
            latest: None,
            open_conflict_count: 0,
            has_missing_blobs: false,
            deleted_at: None,
            archived_at: Some("1970-01-01T00:00:00Z".parse().unwrap()),
        };
        let open = Game {
            archived_at: None,
            ..archived.clone()
        };
        assert!(!may_sync_game(&archived, true, true), "具名同步也不可寫入封存遊戲");
        assert!(!may_sync_game(&archived, false, true));
        assert!(may_sync_game(&open, true, false), "未封存的具名同步可略過 auto_sync");
        assert!(may_sync_game(&open, false, true));
        assert!(!may_sync_game(&open, false, false));
    }

    #[test]
    fn only_watched_games_are_rechecked_after_changing_during_sync() {
        let file = tempfile::tempfile().unwrap();
        let entry = FileFingerprint::from(&file.metadata().unwrap());
        let before = GameFingerprint::from([(PathBuf::from("/saves/g1"), Some(TargetFingerprint::new()))]);
        let after = GameFingerprint::from([(
            PathBuf::from("/saves/g1"),
            Some(TargetFingerprint::from([("slot.sav".into(), entry)])),
        )]);
        assert!(needs_recheck(true, Some(&before), &after));
        assert!(!needs_recheck(true, Some(&after), &after));
        assert!(
            !needs_recheck(false, Some(&before), &after),
            "關閉自動同步的遊戲具名同步後不可留下標記"
        );
    }

    #[test]
    fn relaxed_poll_requires_online_and_connected_websocket() {
        let normal = Duration::from_secs(60);
        assert_eq!(
            effective_poll_interval(normal, true, Some(&ConnectionState::Connected)),
            DEFAULT_CONNECTED_POLL_INTERVAL
        );
        assert_eq!(
            effective_poll_interval(normal, false, Some(&ConnectionState::Connected)),
            normal,
            "上次輪詢失敗時不可放寬"
        );
        assert_eq!(
            effective_poll_interval(normal, true, Some(&ConnectionState::Connecting)),
            normal
        );
        assert_eq!(effective_poll_interval(normal, true, None), normal);
        let long = Duration::from_secs(900);
        assert_eq!(
            effective_poll_interval(long, true, Some(&ConnectionState::Connected)),
            long,
            "自訂的較長間隔不可因連線而縮短"
        );
    }

    #[test]
    fn play_renewal_counts_backup_time_towards_the_next_round() {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        fs::create_dir(&save).unwrap();
        let slot = save.join("slot");
        fs::write(&slot, "v1").unwrap();
        let ctx = unreachable_context(dir.path(), &save);
        ctx.engine.store.set_setting("play:g1", &serde_json::json!({
            "sessionId": "s1", "revision": null, "startedAt": "2026-01-01T00:00:00Z"
        }).to_string()).unwrap();
        let every = Duration::from_secs(4);
        let (sent, seen) = channel();
        let engine = Arc::try_unwrap(ctx.engine).ok().unwrap().with_wait(move |_| {
            if fs::read(&slot).unwrap() == b"v1" {
                // 第一輪等候中遊戲再次寫入，這輪已用完續期間隔。
                thread::sleep(every);
                fs::write(&slot, "v2").unwrap();
            }
            sent.send(()).unwrap();
        });
        let renewal = start_play_renewal(Arc::new(engine), every);
        seen.recv_timeout(Duration::from_secs(30)).unwrap();
        let second = seen.recv_timeout(every / 2);
        stop_play_renewal(renewal);
        second.expect("前一輪已耗盡續期間隔，不應再等整輪");
    }

    #[test]
    fn play_renewal_keeps_backing_up_progress_until_stopped() {
        assert_eq!(PLAY_RENEWAL, Duration::from_secs(300));
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        fs::create_dir(&save).unwrap();
        fs::write(save.join("a"), "1").unwrap();
        let global = crate::cli::GlobalOptions {
            data_dir: Some(dir.path().join("data")),
            ..Default::default()
        };
        let ctx = AppContext::open(global, Some(crate::credentials::TokenBackend::File)).unwrap();
        let store = &ctx.engine.store;
        let target = serde_json::json!({
            "id": "t1", "key": "save", "kind": "directory", "includePatterns": [], "excludePatterns": []
        });
        store.set_path("g1", "t1", save.to_str().unwrap(), &target.to_string()).unwrap();
        // 關閉自動同步也要保護
        store.set_options("g1", false, 5).unwrap();
        let session = serde_json::json!({
            "sessionId": "s1", "baseId": null, "sourceId": null, "revision": null, "startedAt": "2026-01-01T00:00:00Z"
        });
        store.set_setting("play:g1", &session.to_string()).unwrap();

        let renewal = start_play_renewal(ctx.engine.clone(), Duration::from_millis(50));
        let wait_for = |count: usize| {
            let start = Instant::now();
            while store.backups("g1").unwrap().len() < count {
                assert!(start.elapsed() < Duration::from_secs(60), "沒有第 {count} 份備份");
                thread::sleep(Duration::from_millis(50));
            }
        };
        wait_for(1);
        fs::write(save.join("a"), "22").unwrap();
        wait_for(2);
        stop_play_renewal(renewal);
        assert!(ctx.engine.playing("g1").unwrap().is_some(), "續期不可解除保護");
    }

    #[test]
    fn excluded_writes_do_not_postpone_a_changed_save() {
        sync_while_excluded_files_change(&WatchControl::default(), None, Duration::from_millis(100));
    }

    #[test]
    fn polling_fallback_wakes_for_debounce_before_a_long_scan_interval() {
        sync_while_excluded_files_change(&WatchControl::default(), None, Duration::from_secs(3600));
    }

    /// inotify 有效時備援掃描間隔為 30 秒，因此必須由事件喚醒才能及時同步。
    #[cfg(target_os = "linux")]
    #[test]
    fn inotify_wakes_for_a_changed_save_among_excluded_writes() {
        let control = Arc::new(WatchControl::default());
        let inotify = Arc::new(crate::inotify::Inotify::new().unwrap());
        let (waker, events) = (control.clone(), inotify.clone());
        thread::spawn(move || {
            while let Ok(rescan) = events.wait() {
                if rescan {
                    waker.local_changed();
                }
            }
        });
        sync_while_excluded_files_change(&control, Some(&*inotify), Duration::from_millis(100));
        assert!(control.health().1, "所有目錄都應由 inotify 涵蓋");
    }

    /// 已登入但連不到伺服器，並綁定一款遊戲。
    fn unreachable_context(dir: &Path, save: &Path) -> AppContext {
        let open = || {
            let global = crate::cli::GlobalOptions {
                data_dir: Some(dir.join("data")),
                ..Default::default()
            };
            AppContext::open(global, Some(crate::credentials::TokenBackend::File)).unwrap()
        };
        // 伺服器無法連線時仍以快取的遊戲清單排程
        open().engine.store.set_setting("server", "http://127.0.0.1:1").unwrap();
        let ctx = open();
        crate::credentials::save_token_file(&ctx.paths.token_file_path, Some("test")).unwrap();
        let games = serde_json::json!([{
            "id": "g1", "name": "G", "configVersion": 1, "latest": null, "openConflictCount": 0, "deletedAt": null
        }]);
        ctx.engine.store.set_setting("games", &games.to_string()).unwrap();
        let target = serde_json::json!({
            "id": "t1", "key": "save", "kind": "directory",
            "includePatterns": ["**/*"], "excludePatterns": ["*.LOG", "logs"]
        });
        ctx.engine.store.set_path("g1", "t1", save.to_str().unwrap(), &target.to_string()).unwrap();
        ctx
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "實際等待穩定期與 30 秒退避，單獨執行才能量測程序耗用"]
    fn offline_watch_workload() {
        use savehub_core::{backup_location, backup_restore::backup_file};

        struct Sink<'a> {
            control: &'a WatchControl,
            changes: Vec<String>,
            failures: Vec<Instant>,
        }
        impl WatchEventSink for Sink<'_> {
            fn emit(&mut self, event: &WatchEvent) {
                match event {
                    WatchEvent::LocalChangeDetected { game_id, .. } => self.changes.push(game_id.clone()),
                    WatchEvent::SyncError { game_id, .. } => {
                        assert_eq!(game_id, "g2");
                        self.failures.push(Instant::now());
                        if self.failures.len() == 2 {
                            self.control.request_stop();
                        }
                    }
                    WatchEvent::SyncResult { game_id, status, .. } => {
                        assert_eq!(game_id, "g1");
                        assert_eq!(*status, Status::Held);
                    }
                    _ => {}
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        fs::create_dir(&save).unwrap();
        let slot = save.join("slot.sav");
        fs::write(&slot, b"v1").unwrap();
        let modified = fs::metadata(&slot).unwrap().modified().unwrap();
        let ctx = unreachable_context(dir.path(), &save);
        let store = &ctx.engine.store;
        let mut games: Vec<Game> = serde_json::from_str(&store.setting("games").unwrap().unwrap()).unwrap();
        let mut missing = games[0].clone();
        missing.id = "g2".into();
        missing.name = "missing".into();
        games.push(missing);
        store.set_setting("games", &serde_json::to_string(&games).unwrap()).unwrap();
        let target = serde_json::json!({
            "id":"t2", "key":"save", "kind":"directory", "includePatterns":[], "excludePatterns":[]
        });
        store.set_path("g2", "t2", dir.path().join("missing").to_str().unwrap(), &target.to_string()).unwrap();
        for game in &games {
            ctx.engine.set_deferred(&game.id, true).unwrap();
        }
        // 先取得第一份獨立副本，量測期間只應為真正的變動再建一份。
        assert_eq!(ctx.engine.sync_background("g1").unwrap(), Status::Held);
        let control = WatchControl::default();
        let mut sink = Sink { control: &control, changes: vec![], failures: vec![] };
        let config = WatchConfig::from_cli(vec![], 1, 10, 60, false, true);
        measurement::measure("offline watch", || thread::scope(|scope| {
            let writer = scope.spawn(|| {
                for tick in 0..60 {
                    thread::sleep(Duration::from_secs(1));
                    if control.stopping() {
                        return;
                    }
                    fs::write(save.join("game.log"), tick.to_string()).unwrap();
                    if tick == 2 {
                        fs::write(&slot, b"v2").unwrap();
                        fs::File::options().write(true).open(&slot).unwrap().set_modified(modified).unwrap();
                    }
                }
                control.request_stop();
            });
            run_with_sink(&ctx, config, &mut sink, &control, None).unwrap();
            writer.join().unwrap();
        }));
        assert_eq!(sink.changes, ["g1"]);
        assert_eq!(sink.failures.len(), 2);
        let delay = sink.failures[1] - sink.failures[0];
        eprintln!("retry {delay:?}");
        assert!(delay >= retry_delay(1));
        let copies = store.backups("g1").unwrap();
        assert_eq!(copies.len(), 2);
        for (copy, bytes) in copies.iter().zip([b"v2", b"v1"]) {
            backup_location::verify(copy).unwrap();
            assert_eq!(copy.targets[0].entries.len(), 1);
            assert_eq!(fs::read(backup_file(&copy.targets[0].dir, "slot.sav")).unwrap(), bytes);
        }
        assert!(store.backups("g2").unwrap().is_empty());
        assert_eq!(fs::read(&slot).unwrap(), b"v2");
    }

    #[test]
    fn large_watch_intervals_still_allow_manual_wakeup() {
        struct Sink<'a>(&'a WatchControl, &'a Path, usize);
        impl WatchEventSink for Sink<'_> {
            fn emit(&mut self, event: &WatchEvent) {
                match event {
                    WatchEvent::SyncResult { .. } => {
                        self.2 += 1;
                        if self.2 == 1 {
                            fs::write(self.1.join("slot.sav"), "changed").unwrap();
                            self.0.local_changed();
                        } else {
                            self.0.request_stop();
                        }
                    }
                    WatchEvent::LocalChangeDetected { .. } => self.0.request_sync(vec!["g1".into()]),
                    _ => {}
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        fs::create_dir(&save).unwrap();
        let ctx = unreachable_context(dir.path(), &save);
        for poll in [60, u64::MAX] {
            fs::write(save.join("slot.sav"), "v1").unwrap();
            let control = WatchControl::default();
            let mut sink = Sink(&control, &save, 0);
            let config = WatchConfig::from_cli(vec![], 1, u64::MAX, poll, false, true);
            run_with_sink(&ctx, config, &mut sink, &control, None).unwrap();
            assert_eq!(sink.2, 2);
        }
    }

    /// 背景限速只由背景同步讀取，因此以無效的設定值辨別每種觸發方式走哪條路徑。
    #[test]
    fn only_automatic_sync_uses_the_background_limit() {
        struct Sink<'a>(&'a WatchControl, Vec<bool>);
        impl WatchEventSink for Sink<'_> {
            fn emit(&mut self, event: &WatchEvent) {
                match event {
                    WatchEvent::SyncError { message, .. } => self.1.push(message.contains("背景限速")),
                    WatchEvent::SyncResult { .. } => self.1.push(false),
                    _ => return,
                }
                self.0.request_stop();
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        fs::create_dir(&save).unwrap();
        fs::write(save.join("slot.sav"), "v1").unwrap();
        let ctx = unreachable_context(dir.path(), &save);
        ctx.engine.store.set_setting("background_kib", "invalid").unwrap();
        let limited = |once: bool, request: Option<Vec<String>>| {
            let control = WatchControl::default();
            if let Some(games) = request {
                control.request_sync(games);
            }
            let mut sink = Sink(&control, Vec::new());
            let _ = run_with_sink(&ctx, WatchConfig::from_cli(Vec::new(), 1, 1, 60, once, true), &mut sink, &control, None);
            sink.1
        };
        assert_eq!(limited(false, None), [true], "自動同步須套用限速");
        assert_eq!(limited(true, None), [false], "--once 是手動操作");
        assert_eq!(limited(false, Some(vec!["g1".into()])), [false], "daemon sync 指定遊戲");
        assert_eq!(limited(false, Some(Vec::new())), [false], "daemon sync 全部遊戲");
    }

    fn sync_while_excluded_files_change(control: &WatchControl, watcher: Option<&dyn DirWatcher>, interval: Duration) {
        struct Sink<'a> {
            control: &'a WatchControl,
            synced: &'a std::sync::atomic::AtomicUsize,
            changes: usize,
        }
        impl WatchEventSink for Sink<'_> {
            fn emit(&mut self, event: &WatchEvent) {
                match event {
                    WatchEvent::LocalChangeDetected { .. } => self.changes += 1,
                    WatchEvent::SyncResult { .. } if self.synced.fetch_add(1, Ordering::SeqCst) == 1 => {
                        self.control.request_stop();
                    }
                    _ => {}
                }
            }
        }
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("save");
        for sub in ["logs", ".savehub"] {
            fs::create_dir_all(save.join(sub)).unwrap();
        }
        fs::write(save.join("slot.sav"), "v1").unwrap();
        let ctx = unreachable_context(dir.path(), &save);

        let config = WatchConfig {
            interval,
            debounce: Duration::from_secs(1),
            ..WatchConfig::from_cli(Vec::new(), 1, 1, 60, false, true)
        };
        let wake_on_write = interval > config.debounce;
        let synced = AtomicUsize::new(0);
        let mut sink = Sink { control, synced: &synced, changes: 0 };
        thread::scope(|scope| {
            scope.spawn(|| {
                let start = Instant::now();
                let mut first_sync = None;
                let mut saved = false;
                for i in 1.. {
                    if control.stopping() || start.elapsed() > Duration::from_secs(8) {
                        break;
                    }
                    for log in ["game.log", "logs/a.txt", ".savehub/tmp"] {
                        fs::write(save.join(log), "x".repeat(i)).unwrap();
                    }
                    if synced.load(Ordering::SeqCst) > 0 {
                        let at = *first_sync.get_or_insert_with(Instant::now);
                        if !saved && at.elapsed() > Duration::from_millis(500) {
                            fs::write(save.join("slot.sav"), "v2-changed").unwrap();
                            if wake_on_write {
                                // 最後一次事件喚醒後監看失效，後續只能依賴排程。
                                control.local_changed();
                            }
                            saved = true;
                        }
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                control.request_stop();
            });
            run_with_sink(&ctx, config, &mut sink, control, watcher).unwrap();
        });
        assert_eq!(synced.load(Ordering::SeqCst), 2, "排除檔持續寫入時，存檔靜止後仍須同步");
        assert_eq!(sink.changes, 1, "只有存檔算本機變更");
    }

    #[test]
    fn once_watch_does_not_start_realtime() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = AppContext::open(
            crate::cli::GlobalOptions {
                data_dir: Some(dir.path().join("data")),
                ..Default::default()
            },
            Some(crate::credentials::TokenBackend::File),
        )
        .unwrap();
        let control = Arc::new(WatchControl::default());
        assert!(start_realtime(ctx.engine.clone(), control, true).is_none());
    }
}
