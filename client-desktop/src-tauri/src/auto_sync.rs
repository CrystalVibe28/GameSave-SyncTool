//! 自動同步排程：檔案變動後等待靜止，另外定期輪詢 server 與完整掃描。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use savehub_core::api::Game;
use savehub_core::engine::{Engine, Status};
use savehub_core::scanner::Kind;
use savehub_core::{APP_DIR, Error};

/// 遊戲常連續寫入多個檔案，靜止這麼久才視為存檔完成。
const DEBOUNCE: Duration = Duration::from_secs(10);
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
    /// 同步設定已變更，儘快同步這款遊戲。
    Due(String),
    /// 使用者改了設定或登入狀態，立即重新輪詢。
    Refresh,
}

/// 最近一次輪詢的結果。
#[derive(Default)]
pub struct Remote {
    pub games: Vec<Game>,
    pub error: Option<String>,
}

/// 缺檔旗標也放進標記：最新版 id 不變但開始或停止缺檔時都要重新觸發檢查。
type Marker = (Option<String>, i64, i64, bool);

struct Last {
    marker: Marker,
    at: Instant,
    failures: usize,
}

fn marker(game: &Game) -> Marker {
    (
        game.latest.as_ref().map(|s| s.id.clone()),
        game.config_version,
        game.open_conflict_count,
        game.has_missing_blobs,
    )
}

pub fn run(
    engine: Arc<Engine>,
    remote: Arc<Mutex<Remote>>,
    changed: impl Fn(),
    conflicted: impl Fn(&Game),
    sender: Sender<Message>,
    messages: Receiver<Message>,
) {
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event
            && !event.kind.is_access()
        {
            for path in event.paths {
                let _ = sender.send(Message::Changed(path));
            }
        }
    })
    .ok();
    let mut watched: Vec<(String, PathBuf, Kind)> = Vec::new();
    let mut dirty: HashMap<String, Instant> = HashMap::new();
    let mut last: HashMap<String, Last> = HashMap::new();
    // 同一個衝突只通知一次，未解決前每次完整掃描都會再遇到它
    let mut notified: HashSet<String> = HashSet::new();
    let mut next_poll = Instant::now();
    loop {
        let mut message = messages.recv_timeout(Duration::from_secs(1));
        loop {
            match message {
                Ok(Message::Changed(path)) => {
                    if let Some(game_id) = owner(&watched, &path) {
                        dirty.insert(game_id.into(), Instant::now());
                    }
                }
                Ok(Message::Due(game_id)) => {
                    last.remove(&game_id);
                    next_poll = Instant::now();
                }
                Ok(Message::Refresh) => next_poll = Instant::now(),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
            message = messages.recv_timeout(Duration::ZERO);
        }
        if Instant::now() >= next_poll {
            next_poll = Instant::now() + POLL;
            if let Some(watcher) = &mut watcher {
                watch(watcher, &mut watched, engine.watch_paths().unwrap_or_default());
            }
            poll(&engine, &remote);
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
            let due = match (dirty.get(&game.id), last.get(&game.id)) {
                (Some(at), _) => at.elapsed() >= DEBOUNCE,
                (None, None) => true,
                (None, Some(l)) if l.failures > 0 => l.at.elapsed() >= RETRY[(l.failures - 1).min(RETRY.len() - 1)],
                (None, Some(l)) => online && (l.marker != marker(&game) || l.at.elapsed() >= FULL_SCAN),
            };
            if !due {
                continue;
            }
            // 先清除，同步期間的新變動才會再觸發一次
            dirty.remove(&game.id);
            let result = engine.sync(&game.id);
            if let Ok(Status::Conflict { conflict_id }) = &result
                && notified.insert(conflict_id.clone())
            {
                conflicted(&game);
            }
            let failed = matches!(result, Err(_) | Ok(Status::Error { .. } | Status::Offline { .. }));
            // 同步可能產生或發現新的最新版，立即重新取得供畫面顯示；內容沒再變就不會重複同步
            if !failed {
                next_poll = Instant::now();
            }
            let failures = if failed {
                last.get(&game.id).map_or(0, |l| l.failures) + 1
            } else {
                0
            };
            last.insert(
                game.id.clone(),
                Last {
                    marker: marker(&game),
                    at: Instant::now(),
                    failures,
                },
            );
        }
    }
}

fn poll(engine: &Engine, remote: &Mutex<Remote>) {
    let result = engine.api.games();
    let mut remote = remote.lock().unwrap_or_else(|e| e.into_inner());
    match result {
        Ok(games) => {
            // 離線啟動時仍能列出遊戲
            if let Ok(text) = serde_json::to_string(&games) {
                let _ = engine.store.set_setting("games", &text);
            }
            *remote = Remote { games, error: None };
        }
        Err(Error::LoggedOut) => *remote = Remote::default(),
        Err(e) => {
            if remote.games.is_empty()
                && let Ok(Some(text)) = engine.store.setting("games")
            {
                remote.games = serde_json::from_str(&text).unwrap_or_default();
            }
            remote.error = Some(e.to_string());
        }
    }
}

fn watch(
    watcher: &mut RecommendedWatcher,
    watched: &mut Vec<(String, PathBuf, Kind)>,
    wanted: Vec<(String, PathBuf, Kind)>,
) {
    // 檔案目標監看上層目錄，因為遊戲常以改名取代原檔
    let root = |path: &Path, kind: Kind| match kind {
        Kind::Directory => (path.to_path_buf(), RecursiveMode::Recursive),
        Kind::File => (path.parent().unwrap_or(path).to_path_buf(), RecursiveMode::NonRecursive),
    };
    if *watched != wanted {
        for (_, path, kind) in watched.iter() {
            let _ = watcher.unwatch(&root(path, *kind).0);
        }
        watched.clear();
    }
    for item in wanted {
        // 目錄暫時不存在（例如隨身碟）時，下次輪詢再試
        if !watched.contains(&item) {
            let (path, mode) = root(&item.1, item.2);
            if watcher.watch(&path, mode).is_ok() {
                watched.push(item);
            }
        }
    }
}

fn owner<'a>(watched: &'a [(String, PathBuf, Kind)], path: &Path) -> Option<&'a str> {
    if path.components().any(|c| c.as_os_str() == APP_DIR) {
        return None;
    }
    let hit = watched.iter().find(|(_, root, kind)| match kind {
        Kind::Directory => path.starts_with(root),
        Kind::File => path == root,
    })?;
    Some(&hit.0)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn missing_blob_flag_change_updates_marker() {
        let game = |missing: bool| Game {
            id: "g1".into(),
            name: "game".into(),
            config_version: 1,
            latest: None,
            open_conflict_count: 0,
            has_missing_blobs: missing,
            deleted_at: None,
        };
        assert_ne!(marker(&game(false)), marker(&game(true)));
        assert_eq!(marker(&game(true)), marker(&game(true)));
    }
}
