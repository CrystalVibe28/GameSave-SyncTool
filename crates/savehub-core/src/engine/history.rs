//! 在重送或更新同步基準之前，核對與最新版一起讀取的 NAS 世代及版號。
use super::*;
use ureq::http::Method;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionedGame {
    #[serde(flatten)]
    game: Game,
    // 欄位型別錯誤也要持久記住歷史不可信，不能因整筆解析失敗而讓下輪照常重送。
    #[serde(default)]
    server_generation: Value,
    #[serde(default)]
    latest_revision: Value,
    #[serde(default)]
    rescue_id: Value,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Marker {
    generation: Option<String>,
    revision: Option<i64>,
    latest: Option<String>,
}

pub(super) struct Expected {
    marker: Marker,
    config: i64,
    reviewed: bool,
    rescue_id: Option<String>,
}

impl VersionedGame {
    fn rescue_id(&self) -> Option<&str> {
        self.rescue_id.as_str().filter(|s| Uuid::parse_str(s).is_ok())
    }

    fn marker(&self) -> Marker {
        Marker {
            generation: self.server_generation.as_str().map(str::to_owned),
            revision: self.latest_revision.as_i64(),
            latest: self.game.latest.as_ref().map(|s| s.id.clone()),
        }
    }
}

impl Marker {
    fn valid(&self) -> bool {
        self.generation.as_ref().is_some_and(|s| Uuid::parse_str(s).is_ok())
            && match self.revision {
                Some(n) if n > 0 => self.latest.is_some(),
                Some(0) => self.latest.is_none(),
                _ => false,
            }
    }

    fn follows(&self, previous: &Self) -> bool {
        self.valid()
            && previous.valid()
            && self.generation == previous.generation
            && (self.revision > previous.revision || self == previous)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPreview {
    pub token: String,
    pub latest_id: Option<String>,
    pub targets: BTreeMap<String, Diff>,
}

impl Engine {
    pub fn deferred(&self, id: &str) -> Result<bool> {
        Ok(self.store.setting(&format!("deferred:{id}"))?.as_deref() == Some("true"))
    }

    /// 「稍後決定」只暫停傳輸。不改動基準、固定版本、待復原紀錄或自動同步設定。
    pub fn set_deferred(&self, id: &str, deferred: bool) -> Result<()> {
        let _gate = self.running();
        let game = self.game_lock(id);
        let _guard = lock(&game);
        if !deferred && self.pending_rescue(id)?.is_some() {
            // 清單已先發現救回時，明確恢復仍須核對當前遊戲，不能由過期的清單解鎖。
            self.require_stopped(id)?;
            self.require_active_history(id)?;
        }
        self.store.set_setting(&format!("deferred:{id}"), if deferred { "true" } else { "false" })
    }

    pub fn fixed(&self, id: &str) -> Result<bool> {
        Ok(self.store.setting(&format!("fixed:{id}"))?.as_deref() == Some("true"))
    }

    pub fn set_fixed(&self, id: &str, fixed: bool) -> Result<()> {
        let _gate = self.running();
        let game = self.game_lock(id);
        let _guard = lock(&game);
        self.require_stopped(id)?;
        let row = self.store.game(id)?;
        if row.journal.is_some() || row.pending.is_some() || row.publishing.is_some() {
            return Err(Error::Invalid("請先處理待復原或未確認的操作".into()));
        }
        if self.fixed(id)? == fixed {
            return Ok(());
        }
        if !fixed {
            // 解除固定只恢復比對，不得因輪詢直接上傳遊玩期間的新內容。
            let bound = self.local_bindings(id)?;
            self.store.set_held(id, Some(&self.scan_all(&bound)?))?;
        }
        self.store
            .set_setting(&format!("fixed:{id}"), if fixed { "true" } else { "false" })?;
        self.set_status(id, Status::Held);
        Ok(())
    }

    /// 清單可能是唯一見到歷史回退的機會（例如遊戲已封存，不會進入同步）。
    /// 以發出請求前的紀錄判斷回退。僅記住已驗證世代的最高版號，不推進同步基準。
    pub fn poll_games(&self) -> Result<Vec<Game>> {
        let _gate = self.running();
        let before = self.store.poll_history()?;
        let plays = self.store.poll_play_records()?;
        self.api.list_games(false, |view: VersionedGame| {
            let id = &view.game.id;
            // 遲到的舊清單不可解除結束遊玩後的核對。只在看見不同識別碼時加上保護。
            if let Some((key, value)) = plays.get(id) {
                let game = self.game_lock(id);
                let _guard = lock(&game);
                if self.store.setting(key)?.as_ref() == Some(value) {
                    self.observe_rescue(&view, true)?;
                }
            }
            if let Some(recorded) = before.get(id) {
                let previous = serde_json::from_str(recorded)?;
                let observed = view.marker();
                if !observed.follows(&previous) {
                    // 手動選版切換至另一世代後，舊請求不再適用。同一世代內的版號前進則不能掩蓋異常。
                    self.store.preserve_requests_if(id, false, |now| {
                        let Some(now) = now else { return Ok(false) };
                        Ok(now == recorded || serde_json::from_str::<Marker>(now)?.follows(&previous))
                    })?;
                } else if observed != previous {
                    // 不改寫正在同步的預期版號，也不讓遲到的清單覆蓋同步期間看見的新版。
                    let game = self.game_lock(id);
                    let _guard = lock(&game);
                    let key = format!("history:{id}");
                    if let Some(now) = self.store.setting(&key)? {
                        let current: Marker = serde_json::from_str(&now)?;
                        if observed != current && observed.follows(&current) && !self.history_blocked(id)? {
                            self.store.set_setting(&key, &serde_json::to_string(&observed)?)?;
                        }
                    }
                }
            }
            Ok(view.game)
        })
    }

    fn versioned_game(&self, id: &str) -> Result<VersionedGame> {
        let view: VersionedGame = self.api.call(Method::GET, &format!("/games/{id}"), None)?;
        if view.game.id != id {
            return Err(Error::HistoryChanged);
        }
        Ok(view)
    }

    pub(super) fn history_blocked(&self, id: &str) -> Result<bool> {
        Ok(self.store.setting(&format!("review-history:{id}"))?.as_deref() == Some("true"))
    }

    pub(super) fn expected(&self, game: &Game) -> Result<Expected> {
        let recorded = self.store.setting(&format!("history:{}", game.id))?.ok_or(Error::HistoryChanged)?;
        Ok(Expected {
            marker: serde_json::from_str(&recorded)?,
            config: game.config_version,
            reviewed: false,
            rescue_id: self.known_rescue(&game.id)?,
        })
    }

    // 比對、等待、備份與傳輸都可能耗時。送出請求或替換前再次檢查原本看到的版本。
    pub(super) fn recheck(&self, id: &str, expected: &Expected, completing: bool) -> Result<Game> {
        let view = self.versioned_game(id)?;
        let current = view.marker();
        // 穩定性等待或傳輸期間，另一個清單請求可能已看見回退。連回原伺服器也不能自動解除。
        if (!expected.reviewed && self.history_blocked(id)?)
            || (current != expected.marker && !current.follows(&expected.marker))
        {
            self.store.preserve_requests(id, false)?;
            return Err(Error::HistoryChanged);
        }
        if view.game.is_archived() {
            return Err(archived_error());
        }
        if view.rescue_id() != expected.rescue_id.as_deref() {
            self.store.set_setting(&format!("deferred:{id}"), "true")?;
            return Err(Error::Invalid("遊戲的救回紀錄已變更，請重新比對".into()));
        }
        if view.game.config_version != expected.config || (!completing && current != expected.marker) {
            return Err(Error::Invalid("遠端版本或設定已變更，請重新比對".into()));
        }
        Ok(view.game)
    }

    fn observe_rescue(&self, view: &VersionedGame, from_list: bool) -> Result<()> {
        let id = &view.game.id;
        let current = view.rescue_id().unwrap_or("");
        let active = self.playing(id)?;
        let pending = self.pending_rescue(id)?;
        let expected = pending.as_deref().or_else(|| active.as_ref()?.rescue_id.as_deref());
        if let Some(seen) = expected
            && (seen != current || current.is_empty())
        {
            self.store.set_setting(&format!("deferred:{id}"), "true")?;
        }
        if !from_list {
            let key = format!("rescue:{id}");
            if self.store.setting(&key)?.as_deref().unwrap_or("") != current {
                self.store.set_setting(&key, current)?;
            }
            // 必須先持久化暫停，再清除待核對紀錄。輪詢回應可能早於遊玩結束。
            if pending.is_some() && active.is_none() {
                self.store.set_setting(&format!("play-rescue:{id}"), "")?;
            }
        }
        Ok(())
    }

    pub(super) fn checked_game(&self, id: &str) -> Result<Game> {
        self.observe_game(id, false)
    }

    pub(super) fn observe_game(&self, id: &str, preview_play: bool) -> Result<Game> {
        let view = self.versioned_game(id)?;
        self.observe_rescue(&view, false)?;
        let marker = view.marker();
        let key = format!("history:{id}");
        let row = self.store.game(id)?;
        let confirmed = if self.history_blocked(id)? || !marker.valid() || (row.base_id.is_some() && marker.latest.is_none()) {
            false
        } else if let Some(last) = self.store.setting(&key)? {
            marker.follows(&serde_json::from_str(&last)?)
        } else if let Some(base) = &row.base_id {
            // 第一次升級時，不能只因 NAS 傳回某個最新版就相信原基準仍屬於同一條歷史。
            match self.api.snapshot(base) {
                Ok(s) => s.game_id == id && s.summary.id == *base && s.summary.status == "completed",
                Err(e) if e.code() == "snapshot_not_found" => false,
                Err(e) => return Err(e),
            }
        } else {
            row.pending.is_none() && row.publishing.is_none()
        };
        if !confirmed {
            self.store.preserve_requests(id, false)?;
            // 封存時仍記住曾看過的異常世代。保留本機還原入口，解封後才要求選版。
            if preview_play || view.game.is_archived() {
                return Ok(view.game);
            }
            return Err(Error::HistoryChanged);
        }
        let value = serde_json::to_string(&marker)?;
        if self.store.setting(&key)?.as_deref() != Some(&value) {
            self.store.set_setting(&key, &value)?;
        }
        Ok(view.game)
    }

    pub(super) fn require_active_history(&self, id: &str) -> Result<()> {
        if self.checked_game(id)?.is_archived() {
            return Err(archived_error());
        }
        Ok(())
    }

    fn compare_history(&self, id: &str) -> Result<(HistoryPreview, VersionedGame, Vec<Bound>, Files, Files)> {
        self.require_stopped(id)?;
        if self.fixed(id)? || self.store.game(id)?.journal.is_some() {
            return Err(Error::Invalid("請先解除固定或處理復原".into()));
        }
        let view = self.versioned_game(id)?;
        self.observe_rescue(&view, false)?;
        if view.game.is_archived() {
            return Err(archived_error());
        }
        let bound = self.bound(id)?;
        if bound.is_empty() {
            return Err(Error::Invalid("請先指定存檔位置".into()));
        }
        let local = self.scan_all(&bound)?;
        let marker = view.marker();
        let remote = match &marker.latest {
            Some(latest) => owned(id, self.api.snapshot(latest)?)?.files(),
            None => Files::new(),
        };
        let seen = json!([
            id,
            marker,
            view.rescue_id(),
            view.game.config_version,
            local_preview_token(id, &bound, &local),
            token(&remote)
        ]);
        let targets = bound
            .iter()
            .map(|b| {
                (
                    b.target.key.clone(),
                    diff(&local[&b.target.key], &covered(&b.target, &remote).unwrap_or_default()),
                )
            })
            .collect();
        let preview = HistoryPreview {
            token: hash_bytes(seen.to_string().as_bytes()),
            latest_id: marker.latest,
            targets,
        };
        Ok((preview, view, bound, local, remote))
    }

    /// 只在兩端仍符合上次比對時解除「稍後決定」。不重設原本的同步基準與還原保護。
    pub fn review_resume(&self, id: &str, seen: Option<&str>) -> Result<Option<HistoryPreview>> {
        let _gate = self.running();
        let game = self.game_lock(id);
        let _guard = lock(&game);
        if !self.deferred(id)? {
            return Err(Error::Invalid("遊戲已不在「稍後決定」狀態，請重新比對".into()));
        }
        self.require_stopped(id)?;
        if self.fixed(id)? || self.store.game(id)?.journal.is_some() {
            return Err(Error::Invalid("請先解除固定或處理復原".into()));
        }
        // 手動比對時即使 NAS 離線，也要先保留暫停期間新寫入的進度。
        self.backup_progress(id)?;
        let current = self.checked_game(id)?;
        let expected = self.expected(&current)?;
        let (mut plan, view, ..) = self.compare_history(id)?;
        if view.marker() != expected.marker || view.game.config_version != expected.config {
            if !view.marker().follows(&expected.marker) {
                self.store.preserve_requests(id, false)?;
                return Err(Error::HistoryChanged);
            }
            return Err(Error::LocalChanged);
        }
        let row = self.store.game(id)?;
        plan.token = hash_bytes(json!(["resume", plan.token, row.base_id, row.held]).to_string().as_bytes());
        if seen != Some(plan.token.as_str()) {
            return Ok(Some(plan));
        }
        self.recheck(id, &expected, false)?;
        self.store.set_setting(&format!("deferred:{id}"), "false")?;
        Ok(None)
    }

    // 只解除使用者剛確認過的還原版本。保留原基準，不能以 NAS 當下最新版作為上傳基準。
    fn compare_held(&self, id: &str) -> Result<(HistoryPreview, Game, Vec<Bound>, Files, Files)> {
        let row = self.store.game(id)?;
        if row.held.is_none() || row.awaiting_start || row.pending.is_some() || row.publishing.is_some()
            || row.conflict_id.is_some() || self.deferred(id)?
        {
            return Err(Error::Invalid("還原或同步狀態已變更，請重新比對".into()));
        }
        self.require_active_history(id)?;
        if self.deferred(id)? {
            return Err(Error::Invalid("遊戲已救回，請重新比對並選版".into()));
        }
        let (mut plan, view, bound, local, remote) = self.compare_history(id)?;
        if self.expected(&view.game)?.marker != view.marker() {
            self.require_active_history(id)?;
            return Err(Error::LocalChanged);
        }
        plan.token = hash_bytes(json!([plan.token, row.base_id, row.held]).to_string().as_bytes());
        Ok((plan, view.game, bound, local, remote))
    }

    pub fn preview_held(&self, id: &str) -> Result<HistoryPreview> {
        let _gate = self.running();
        let game = self.game_lock(id);
        let _guard = lock(&game);
        Ok(self.compare_held(id)?.0)
    }

    pub fn confirm_held_upload(&self, id: &str, seen: &str) -> Result<Status> {
        self.confirm_held(id, seen, false)
    }

    pub(super) fn confirm_held(&self, id: &str, seen: &str, clear: bool) -> Result<Status> {
        {
            let _gate = self.running();
            let game = self.game_lock(id);
            let _guard = lock(&game);
            let (plan, current, bound, local, remote) = self.compare_held(id)?;
            if plan.token != seen {
                return Err(Error::LocalChanged);
            }
            let keys: Vec<_> = bound.iter().filter(|b| {
                local[&b.target.key].is_empty() && covered(&b.target, &remote).is_some_and(|files| !files.is_empty())
            }).map(|b| b.target.key.clone()).collect();
            if !keys.is_empty() && !clear {
                return Ok(Status::ConfirmEmpty { keys, token: format!("held-{seen}") });
            }
            let base = self.store.game(id)?.base_id;
            if let Err(error) = self.upload(&current, &bound, &local, &remote, base, None) {
                self.set_status(id, Status::Held);
                return Err(error);
            }
            self.store.set_held(id, None)?;
        }
        self.sync(id)
    }

    pub fn preview_history(&self, id: &str) -> Result<HistoryPreview> {
        let _gate = self.running();
        let game = self.game_lock(id);
        let _guard = lock(&game);
        Ok(self.compare_history(id)?.0)
    }

    pub fn choose_history(&self, id: &str, seen: &str, use_remote: bool) -> Result<Status> {
        self.confirm_history(id, seen, use_remote, false)
    }

    pub(super) fn confirm_history(&self, id: &str, seen: &str, use_remote: bool, clear: bool) -> Result<Status> {
        {
            let _gate = self.running();
            let game = self.game_lock(id);
            let _guard = lock(&game);
            let (preview, view, bound, local, remote) = self.compare_history(id)?;
            if seen != preview.token {
                return Err(Error::LocalChanged);
            }
            let marker = view.marker();
            let expected = Expected {
                marker: view.marker(),
                config: view.game.config_version,
                reviewed: true,
                rescue_id: view.rescue_id().map(str::to_owned),
            };
            // 此處不經過 run。傳輸失敗或取消後，不可讓進度遮住選版或復原入口。
            let reset_progress = |_: &Error| {
                lock(&self.statuses).remove(id);
                (self.changed)();
            };
            if use_remote {
                let latest = marker
                    .latest
                    .as_deref()
                    .ok_or_else(|| Error::Invalid("伺服器目前沒有可套用的版本".into()))?;
                let keys = bound
                    .iter()
                    .filter(|b| remote.contains_key(&b.target.key))
                    .map(|b| b.target.key.clone())
                    .collect::<Vec<_>>();
                if keys.len() != bound.len() {
                    return Err(Error::Invalid("遠端缺少部分目標，已保留兩邊存檔".into()));
                }
                self.take(id, &bound, &keys, &remote, Some(latest), Some((&local, expected)))
                    .inspect_err(reset_progress)?;
                self.store.preserve_requests(id, true)?;
            } else {
                let keys: Vec<_> = bound.iter().filter(|b| {
                    local[&b.target.key].is_empty() && covered(&b.target, &remote).is_some_and(|files| !files.is_empty())
                }).map(|b| b.target.key.clone()).collect();
                if !keys.is_empty() && !clear {
                    return Ok(Status::ConfirmEmpty { keys, token: format!("history-{}", preview.token) });
                }
                self.upload(&view.game, &bound, &local, &remote, marker.latest.clone(), Some(expected))
                    .inspect_err(reset_progress)?;
                self.store.set_held(id, None)?;
            }
            if self.deferred(id)? {
                self.store.set_setting(&format!("deferred:{id}"), "false")?;
            }
            if marker.valid() {
                self.store
                    .set_setting(&format!("history:{id}"), &serde_json::to_string(&marker)?)?;
                self.store.set_setting(&format!("review-history:{id}"), "false")?;
            }
        }
        self.sync(id)
    }
}
