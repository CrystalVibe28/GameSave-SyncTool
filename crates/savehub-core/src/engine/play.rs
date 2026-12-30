//! 遊玩保護屬於本機。伺服器租約只協調裝置，不能解鎖本機存檔。
use super::*;
use ureq::http::Method;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaySession {
    pub session_id: String,
    pub base_id: Option<String>,
    pub source_id: Option<String>,
    pub revision: Option<i64>,
    pub started_at: Timestamp,
    #[serde(default)]
    pub(super) rescue_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Occupant {
    pub session_id: String,
    pub device_name: String,
    pub expires_at: Timestamp,
}

#[derive(Deserialize)]
struct Lease {
    revision: i64,
    session: Option<Occupant>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayPreview {
    pub token: String,
    pub offline: bool,
    pub occupant: Option<Occupant>,
    pub latest_id: Option<String>,
    pub base_id: Option<String>,
    pub source_id: Option<String>,
    pub differs: bool,
    pub revision: Option<i64>,
}

impl Engine {
    pub fn playing(&self, game_id: &str) -> Result<Option<PlaySession>> {
        let raw = self.store.setting(&format!("play:{game_id}"))?;
        Ok(serde_json::from_str(raw.as_deref().unwrap_or("null"))?)
    }

    pub(super) fn pending_rescue(&self, id: &str) -> Result<Option<String>> {
        Ok(self.store.setting(&format!("play-rescue:{id}"))?.filter(|s| !s.is_empty()))
    }

    pub(super) fn known_rescue(&self, id: &str) -> Result<Option<String>> {
        Ok(self.store.setting(&format!("rescue:{id}"))?.filter(|s| !s.is_empty()))
    }

    fn save_play(&self, game_id: &str, session: Option<&PlaySession>) -> Result<()> {
        self.store
            .set_setting(&format!("play:{game_id}"), &serde_json::to_string(&session)?)
    }

    pub(super) fn require_stopped(&self, game_id: &str) -> Result<()> {
        if self.playing(game_id)?.is_some() {
            return Err(Error::Invalid("遊玩保護中，請先關閉遊戲並結束遊玩".into()));
        }
        Ok(())
    }

    pub(super) fn local_bindings(&self, game_id: &str) -> Result<Vec<Bound>> {
        let bound = self.store
            .paths(game_id)?
            .into_iter()
            .map(|r| {
                let target = local_target(&r, &serde_json::from_str(&r.target)?)?;
                Ok(Bound {
                    directory: target.real_directory()?,
                    target,
                    config: r.target,
                    base: r.base,
                    linked: true,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.require_separate_paths(bound.iter().map(|b| &b.target))?;
        Ok(bound)
    }

    fn lease(&self, id: &str, body: Option<Value>) -> Result<Lease> {
        let method = if body.is_some() { Method::PUT } else { Method::GET };
        self.api.call(method, &format!("/games/{id}/play-session"), body)
    }

    pub fn preview_play(&self, id: &str) -> Result<PlayPreview> {
        let _gate = self.running();
        let game = self.game_lock(id);
        let _guard = lock(&game);
        self.play_preview(id)
    }

    fn play_preview(&self, id: &str) -> Result<PlayPreview> {
        self.require_stopped(id)?;
        let row = self.store.game(id)?;
        if row.journal.is_some()
            || row.conflict_id.is_some()
            || row.pending.is_some()
            || row.publishing.is_some()
            || row.awaiting_start
        {
            return Err(Error::Invalid(
                "請先處理待復原、衝突、首次同步或結果未確認的操作".into(),
            ));
        }
        let bound = self.local_bindings(id)?;
        if bound.is_empty() {
            return Err(Error::Invalid("請先設定本機存檔位置".into()));
        }
        let local = self.scan_all(&bound)?;
        let at_base = bound.iter().all(|b| {
            b.base
                .as_deref()
                .is_some_and(|old| same(&b.target.covered(old), &local[&b.target.key]))
        });
        let source_id = if at_base { row.base_id.clone() } else { None };
        let online = (|| -> Result<_> {
            // 歷史不明仍能遊玩，結束時須保留兩邊供選版。
            let game = self.observe_game(id, true)?;
            if game.is_archived() {
                return Err(archived_error());
            }
            if self.has_device_open_conflict(&game)? {
                return Err(Error::Invalid("請先處理版本衝突".into()));
            }
            let latest = game.latest.map(|s| s.id);
            let remote = match &latest {
                None => Files::new(),
                Some(latest) => owned(id, self.api.snapshot(latest)?)?.files(),
            };
            let differs = bound
                .iter()
                .any(|b| !same(&local[&b.target.key], &covered(&b.target, &remote).unwrap_or_default()));
            let lease = match self.lease(id, None) {
                Ok(state) => Some(state),
                Err(Error::Api { status: 404, code, .. }) if code == "not_found" => None,
                Err(e) => return Err(e),
            };
            Ok((latest, differs, lease, game.config_version))
        })();
        let (latest_id, differs, lease, version, offline) = match online {
            Ok((latest, differs, lease, version)) => (latest, differs, lease, Some(version), false),
            Err(Error::Network(_)) => (None, true, None, None, true),
            Err(e) => return Err(e),
        };
        let revision = lease.as_ref().map(|s| s.revision);
        let occupant = lease.and_then(|s| s.session);
        let seen = json!([
            id,
            local_preview_token(id, &bound, &local),
            row.base_id,
            latest_id,
            version,
            self.known_rescue(id)?,
            offline,
            revision,
            occupant.as_ref().map(|o| &o.session_id)
        ]);
        Ok(PlayPreview {
            token: hash_bytes(seen.to_string().as_bytes()),
            offline,
            occupant,
            latest_id,
            source_id,
            base_id: row.base_id,
            differs,
            revision,
        })
    }

    pub fn start_play(&self, id: &str, seen: &str, take_over: bool) -> Result<PlaySession> {
        let _gate = self.running();
        let game = self.game_lock(id);
        let _guard = lock(&game);
        let plan = self.play_preview(id)?;
        if plan.token != seen {
            return Err(Error::LocalChanged);
        }
        if plan.occupant.is_some() && !take_over {
            return Err(Error::Invalid("其他裝置正在遊玩，請先確認是否接管".into()));
        }
        let mut active = PlaySession {
            session_id: Uuid::new_v4().to_string(),
            source_id: plan.source_id,
            base_id: plan.base_id,
            revision: None,
            started_at: Timestamp::now(),
            rescue_id: self.known_rescue(id)?,
        };
        // 發出請求前先落盤。回應遺失或程序中斷時一律維持保護。
        self.save_play(id, Some(&active))?;
        if let Some(rev) = plan.revision {
            let mut body = json!({"action":"start","sessionId":active.session_id,
                "expectedRevision": rev, "expectedLatestSnapshotId":plan.latest_id});
            if let Some(other) = plan.occupant {
                body["expectedSessionId"] = json!(other.session_id);
            }
            match self.lease(id, Some(body)) {
                Ok(state)
                    if state
                        .session
                        .as_ref()
                        .is_some_and(|s| s.session_id == active.session_id) =>
                {
                    active.revision = Some(state.revision);
                    self.save_play(id, Some(&active))?;
                }
                Err(e) if rejected(&e) || paused(&e) => {
                    self.save_play(id, None)?;
                    return Err(e);
                }
                _ => {}
            }
        }
        // 只有使用者真的開始遊玩才計入最近遊玩。紀錄失敗不得解除已持久化的保護。
        let _ = self.store.set_setting(&format!("last-played:{id}"), &active.started_at.to_string());
        self.set_status(
            id,
            Status::Playing {
                local_only: active.revision.is_none(),
            },
        );
        Ok(active)
    }

    pub fn renew_play(&self, id: &str) -> Result<()> {
        let _gate = self.running();
        // 逐款續期時別等未遊玩遊戲的大量傳輸。取得鎖後仍要重讀，避免遊玩已結束。
        if self.playing(id)?.is_none() {
            return Ok(());
        }
        let game = self.game_lock(id);
        let _guard = lock(&game);
        let Some(mut session) = self.playing(id)? else {
            return Ok(());
        };
        if let Some(rev) = session.revision {
            let request = json!({"action":"renew", "sessionId":session.session_id, "expectedRevision":rev});
            let result = self.lease(id, Some(request));
            if result.is_err() {
                if result.as_ref().is_err_and(|e| e.code() == "play_session_changed") {
                    session.revision = None;
                    self.save_play(id, Some(&session))?;
                }
                self.set_status(id, Status::Playing { local_only: true });
            } else {
                self.set_status(id, Status::Playing { local_only: false });
            }
        }
        self.backup_progress(id)
    }

    /// 遠端遊戲已消失時只處理這台裝置的進度，不嘗試續租或重建遊戲。
    pub fn backup_play_local(&self, id: &str) -> Result<()> {
        let _gate = self.running();
        let game = self.game_lock(id);
        let _guard = lock(&game);
        if self.playing(id)?.is_none() {
            return Err(Error::Invalid("尚未開始遊玩".into()));
        }
        self.backup_progress(id)
    }

    pub fn end_play_local(&self, id: &str) -> Result<()> {
        self.finish_play(id, false)
    }

    pub fn end_play(&self, id: &str) -> Result<Status> {
        self.finish_play(id, true)?;
        self.sync(id)
    }

    fn finish_play(&self, id: &str, release_lease: bool) -> Result<()> {
        {
            let _gate = self.running();
            let game = self.game_lock(id);
            let _guard = lock(&game);
            let session = self.playing(id)?.ok_or_else(|| Error::Invalid("尚未開始遊玩".into()))?;
            if self.store.game(id)?.base_id != session.base_id {
                return Err(Error::Invalid("遊玩基準已變更，保留本機並暫停同步".into()));
            }
            self.backup_progress(id)?;
            // 清單輪詢可能還沒看見其他裝置的刪除。只把明確的遊戲不存在當成刪除。
            let local_only = if !release_lease {
                true
            } else if let Some(rev) = session.revision {
                self.lease(
                    id,
                    Some(json!({"action":"end", "sessionId": session.session_id,
                    "expectedRevision":rev})),
                ).is_err_and(|e| e.code() == "game_not_found")
            } else {
                self.observe_game(id, true).is_err_and(|e| e.code() == "game_not_found")
            };
            if local_only || session.rescue_id.is_none() {
                // 舊版紀錄或舊伺服器無法證明遊玩期間沒有刪除又救回。
                // 先持久化暫停，再結束本機保護。即使此時當機，救回後仍需使用者選版。
                self.store.set_setting(&format!("deferred:{id}"), "true")?;
            } else if let Some(expected) = session.rescue_id
                && self.pending_rescue(id)?.is_none()
            {
                // 離線結束後可能重啟或再玩一次。保留最早尚未核對的識別碼。
                self.store.set_setting(&format!("play-rescue:{id}"), &expected)?;
            }
            self.save_play(id, None)?;
            lock(&self.statuses).remove(id);
        }
        (self.changed)();
        Ok(())
    }

    /// 本機備份失敗與同步、遊玩或衝突狀態並存。通知只記錄狀態，不保存路徑或錯誤原文。
    pub fn progress_backup_failed(&self, id: &str) -> Result<bool> {
        Ok(matches!(
            self.store.setting(&format!("progress-backup:{id}"))?.as_deref(),
            Some("pending" | "shown")
        ))
    }

    pub fn take_backup_reminder(&self, id: &str) -> Result<bool> {
        self.store.take_backup_reminder(id)
    }

    /// 離線退避到期時只補做本機備份。等待遊戲鎖期間若已解除暫停，不可轉成同步。
    pub fn retry_progress_backup(&self, id: &str) -> Result<bool> {
        let _gate = self.running();
        let game = self.game_lock(id);
        let _guard = lock(&game);
        if !self.progress_backup_failed(id)?
            || self.needs_recovery(id)?
            || self.playing(id)?.is_some()
            || !(self.fixed(id)? || self.deferred(id)?)
        {
            return Ok(false);
        }
        self.backup_progress(id)?;
        Ok(true)
    }

    pub(super) fn backup_progress(&self, id: &str) -> Result<()> {
        let result = self.save_progress(id);
        // 遊戲仍在寫入時先保留既有狀態，等下一輪取得穩定副本。
        if !matches!(result, Err(Error::LocalChanged))
            && let Ok(failed) = self.progress_backup_failed(id)
            && failed != result.is_err()
        {
            self.mark_progress_failure(id, result.is_err());
        }
        result
    }

    pub(super) fn mark_progress_failure(&self, id: &str, failed: bool) {
        let value = if failed { "pending" } else { "" };
        if self.store.set_setting(&format!("progress-backup:{id}"), value).is_ok() {
            (self.changed)();
        }
    }

    fn save_progress(&self, id: &str) -> Result<()> {
        let bound = self.local_bindings(id)?;
        let local = self.scan_all(&bound)?;
        if local.values().all(Vec::is_empty) {
            return Ok(());
        }
        if let Some(latest) = self.store.backups(id)?.first()
            && backup_location::verify(latest).is_ok()
            && latest.targets.len() == local.len()
            && latest
                .targets
                .iter()
                .all(|t| local.get(&t.key).is_some_and(|now| same(now, &t.entries)))
        {
            return Ok(());
        }
        self.verify_stable(&bound, &local)?;
        let changes: Vec<_> = bound
            .iter()
            .map(|b| Change {
                target: b.target.clone(),
                local: local[&b.target.key].clone(),
                remote: vec![],
            })
            .collect();
        let backup = backup_location::create(&self.store, id, "play", &changes)?;
        if self.scan_all(&bound)? != local {
            let _ = backup_location::discard(&backup);
            return Err(Error::LocalChanged);
        }
        self.store.save_play_backup(id, &backup)?;
        backup_location::prune(&self.store, None, id)
    }
}
