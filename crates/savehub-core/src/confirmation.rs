//! 使用者檢視建議、修改路徑與規則、明確確認後才產生可執行計劃。
//!
//! `apply` 只建立遊戲 / 同步目標、寫入規則並以 `linked = false` 綁定路徑；
//! 不會呼叫 `sync`、不會上傳或下載，也不會改寫任何遊戲存檔。
//! 確認計劃只代表同意建立設定，不代表同意開始同步：遊戲會停在 `Status::AwaitingStart`，
//! 直到使用者另外以 `Engine::start_first_sync` 開始。

use std::collections::HashSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::api::SyncTarget;
use crate::catalog::{validate_patterns, validate_target_key, validate_text};
use crate::detection::{
    ExistingBinding, GameSuggestion, Measurement, bindability_error, local_existing_bindings, measure_target,
    overlaps_with_existing, paths_overlap,
};
use crate::engine::{Engine, LockedGame};
use crate::hashing::hash_bytes;
use crate::scanner::Kind;
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftTarget {
    pub key: String,
    pub kind: Kind,
    pub local_path: PathBuf,
    pub include_patterns: Vec<String>,
    pub exclude_patterns: Vec<String>,
    pub selected: bool,
}

/// 提供給 UI 的即時檢查結果（未確認，不會產生副作用）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetInspection {
    pub key: String,
    pub available: bool,
    pub overlap_paths: Vec<PathBuf>,
    pub selected: bool,
    /// 阻擋確認的問題。
    pub messages: Vec<String>,
    /// 依草稿目前的路徑與規則重新統計，不沿用偵測當時的結果。
    pub matched_files: u64,
    pub matched_bytes: u64,
    pub scan_truncated: bool,
    /// 不阻擋確認的提醒，例如沒有符合規則的檔案。
    pub warnings: Vec<String>,
}

/// UI 可自由編輯的草稿；只有 `confirm` 通過完整驗證後才能轉成 `ConfirmedPlan`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmationDraft {
    pub catalog_id: String,
    pub catalog_revision: u64,
    pub game_name: String,
    pub targets: Vec<DraftTarget>,
}

impl ConfirmationDraft {
    pub fn from_suggestion(suggestion: &GameSuggestion) -> Self {
        Self {
            catalog_id: suggestion.catalog_id.clone(),
            catalog_revision: suggestion.catalog_revision,
            game_name: suggestion.suggested_name.clone(),
            targets: suggestion
                .targets
                .iter()
                .map(|target| DraftTarget {
                    key: target.key.clone(),
                    kind: target.kind,
                    local_path: target.local_path.clone(),
                    include_patterns: target.include_patterns.clone(),
                    exclude_patterns: with_savehub_exclude(&target.exclude_patterns),
                    selected: target.selected,
                })
                .collect(),
        }
    }

    pub fn set_target_selected(&mut self, key: &str, selected: bool) -> Result<()> {
        let target = self
            .targets
            .iter_mut()
            .find(|target| target.key == key)
            .ok_or_else(|| Error::Invalid(format!("建議中找不到同步目標：{key}")))?;
        target.selected = selected;
        Ok(())
    }

    pub fn update_target(
        &mut self,
        key: &str,
        local_path: PathBuf,
        include_patterns: Vec<String>,
        exclude_patterns: Vec<String>,
    ) -> Result<()> {
        let exclude_patterns = with_savehub_exclude(&exclude_patterns);
        validate_patterns(&include_patterns, &exclude_patterns)?;
        let target = self
            .targets
            .iter_mut()
            .find(|target| target.key == key)
            .ok_or_else(|| Error::Invalid(format!("建議中找不到同步目標：{key}")))?;
        target.local_path = local_path;
        target.include_patterns = include_patterns;
        target.exclude_patterns = exclude_patterns;
        Ok(())
    }

    pub fn inspect(&self, existing: &[ExistingBinding]) -> Vec<TargetInspection> {
        self.targets
            .iter()
            .map(|target| {
                let mut messages = Vec::new();
                let unavailable = bindability_error(&target.local_path, target.kind);
                if let Some(reason) = &unavailable {
                    messages.push(reason.clone());
                }
                let mut measured = Measurement::default();
                // 與實際寫入的規則一致，統計時也補上 `.savehub/**`
                let exclude = with_savehub_exclude(&target.exclude_patterns);
                if let Err(err) = validate_patterns(&target.include_patterns, &exclude) {
                    messages.push(err.to_string());
                } else if unavailable.is_none() {
                    match measure_target(&target.local_path, target.kind, &target.include_patterns, &exclude) {
                        Ok(result) => measured = result,
                        Err(err) => messages.push(err.to_string()),
                    }
                }
                let overlap_paths = overlaps_with_existing(&target.local_path, existing);
                if !overlap_paths.is_empty() {
                    messages.push("與既有本機綁定路徑重疊".into());
                }
                TargetInspection {
                    key: target.key.clone(),
                    available: unavailable.is_none(),
                    overlap_paths,
                    selected: target.selected,
                    messages,
                    matched_files: measured.files,
                    matched_bytes: measured.bytes,
                    scan_truncated: measured.truncated,
                    warnings: measured.warnings,
                }
            })
            .collect()
    }

    /// 明確確認勾選項目。未勾選的目標完全不會進入計劃，也不需符合路徑存在性。
    pub fn confirm(&self, existing: &[ExistingBinding]) -> Result<ConfirmedPlan> {
        let selected: Vec<ConfirmedTarget> = self
            .targets
            .iter()
            .filter(|target| target.selected)
            .map(ConfirmedTarget::from)
            .collect();
        validate_plan_inputs(&self.game_name, &selected, existing)?;

        let payload = PlanTokenPayload {
            catalog_id: &self.catalog_id,
            catalog_revision: self.catalog_revision,
            game_name: &self.game_name,
            targets: &selected,
        };
        let token = compute_token(&payload)?;
        Ok(ConfirmedPlan {
            catalog_id: self.catalog_id.clone(),
            catalog_revision: self.catalog_revision,
            game_name: self.game_name.clone(),
            targets: selected,
            token,
        })
    }
}

impl From<&DraftTarget> for ConfirmedTarget {
    fn from(target: &DraftTarget) -> Self {
        Self {
            key: target.key.clone(),
            kind: target.kind,
            local_path: target.local_path.clone(),
            include_patterns: target.include_patterns.clone(),
            exclude_patterns: with_savehub_exclude(&target.exclude_patterns),
        }
    }
}

const SAVEHUB_EXCLUDE_PATTERN: &str = ".savehub/**";

/// server 建立目標時預設 `excludePatterns = [".savehub/**"]`；更新規則若送空陣列會清掉該預設值。
/// 因此在寫入前保留任何已有的同值規則（不分大小寫），缺少時補上 `.savehub/**`。
fn with_savehub_exclude(exclude: &[String]) -> Vec<String> {
    let mut patterns = exclude.to_vec();
    if !patterns
        .iter()
        .any(|pattern| pattern.eq_ignore_ascii_case(SAVEHUB_EXCLUDE_PATTERN))
    {
        patterns.push(SAVEHUB_EXCLUDE_PATTERN.to_string());
    }
    patterns
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedTarget {
    pub key: String,
    pub kind: Kind,
    pub local_path: PathBuf,
    pub include_patterns: Vec<String>,
    pub exclude_patterns: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlanTokenPayload<'a> {
    catalog_id: &'a str,
    catalog_revision: u64,
    game_name: &'a str,
    targets: &'a [ConfirmedTarget],
}

/// 已由使用者確認的不可變計劃；無法直接反序列化或任意改欄位，`apply` 前會重算 token。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedPlan {
    catalog_id: String,
    catalog_revision: u64,
    game_name: String,
    targets: Vec<ConfirmedTarget>,
    token: String,
}

impl ConfirmedPlan {
    pub fn catalog_id(&self) -> &str {
        &self.catalog_id
    }

    pub fn catalog_revision(&self) -> u64 {
        self.catalog_revision
    }

    pub fn game_name(&self) -> &str {
        &self.game_name
    }

    pub fn targets(&self) -> &[ConfirmedTarget] {
        &self.targets
    }

    pub fn plan_token(&self) -> &str {
        &self.token
    }

    pub fn verify(&self) -> Result<()> {
        let expected = compute_token(&PlanTokenPayload {
            catalog_id: &self.catalog_id,
            catalog_revision: self.catalog_revision,
            game_name: &self.game_name,
            targets: &self.targets,
        })?;
        if expected != self.token {
            return Err(Error::Invalid("確認後的計劃內容已變更，請重新確認".into()));
        }
        Ok(())
    }

    /// 在使用者按下「確認套用」後由呼叫端（背景執行緒）呼叫。
    ///
    /// - `existing_game_id` 為 `None` 時建立新遊戲；為 `Some` 時加入既有遊戲（不可有同名 key）。
    /// - 全程持有 `Engine` 的執行鎖（對應 `Engine::pause()`），且在每遊戲互斥鎖內完成既有遊戲預檢與目標綁定，
    ///   避免與更新重啟或背景自動同步競態，也不會巢狀取鎖。
    /// - 建立目標後立刻更新 include / exclude 再綁定，避免把預設 `**/*` 留在本機設定。
    /// - 所有綁定保持 server 預設 `linked = false`，之後必須走既有首次連結流程。
    /// - 整款遊戲（含既有目標）進入 `Status::AwaitingStart`，套用途中與之後的背景同步都不會傳輸；
    ///   失敗時也不解除。呼叫端以 `Engine::first_sync` 讓使用者看過，再以 `Engine::start_first_sync` 開始。
    pub fn apply(
        &self,
        engine: &Engine,
        existing_game_id: Option<&str>,
    ) -> std::result::Result<ApplyReport, ApplyError> {
        let session = engine.begin_apply();
        let pending_keys = || self.targets.iter().map(|target| target.key.clone()).collect::<Vec<_>>();
        let apply_targets = |locked: &LockedGame<'_>, game_id: String, created_game: bool| {
            let mut created_target_ids = Vec::new();
            let mut applied = Vec::new();
            for (index, target) in self.targets.iter().enumerate() {
                let path_text = target.local_path.to_str().unwrap_or_default();
                // 新遊戲在有任何目標之前就先等待；之後不論成敗都只有使用者能開始首次同步
                let ready = if created_game {
                    locked.set_awaiting_start()
                } else {
                    Ok(())
                };
                let created = match ready.and_then(|()| engine.api.create_target(&game_id, &target.key, target.kind)) {
                    Ok(created) => created,
                    Err(error) => {
                        return Err(ApplyError::target_failure(
                            game_id,
                            created_game,
                            applied,
                            created_target_ids,
                            &self.targets,
                            index,
                            target,
                            None,
                            ApplyStage::CreateTarget,
                            error,
                        ));
                    }
                };
                created_target_ids.push(created.id.clone());

                // 雙重保險：即使未來有其他內部路徑建立 ConfirmedPlan，也不把空排除清單寫到 server。
                let exclude_patterns = with_savehub_exclude(&target.exclude_patterns);
                // 既有遊戲在第一個目標建立成功時開始等待；目標還沒綁定，在此之前的同步不會包含它。
                // 建立前就失敗時什麼都沒改變，不可讓既有遊戲停止同步
                let waiting = locked.set_awaiting_start();
                let configured: SyncTarget = match waiting.and_then(|()| {
                    engine
                        .api
                        .update_target(&created.id, &target.include_patterns, &exclude_patterns)
                }) {
                    Ok(configured) => configured,
                    Err(error) => {
                        return Err(ApplyError::target_failure(
                            game_id,
                            created_game,
                            applied,
                            created_target_ids,
                            &self.targets,
                            index,
                            target,
                            Some(created.id),
                            ApplyStage::UpdateRules,
                            error,
                        ));
                    }
                };

                if let Err(error) = locked.bind_awaiting_start(&configured, path_text) {
                    return Err(ApplyError::target_failure(
                        game_id,
                        created_game,
                        applied,
                        created_target_ids,
                        &self.targets,
                        index,
                        target,
                        Some(configured.id),
                        ApplyStage::BindTarget,
                        error,
                    ));
                }

                applied.push(AppliedTarget {
                    target_id: configured.id,
                    key: target.key.clone(),
                    local_path: target.local_path.clone(),
                });
            }

            Ok(ApplyReport {
                game_id,
                created_game,
                applied,
                requires_first_link_confirmation: true,
            })
        };

        if let Some(game_id) = existing_game_id {
            return session.with_game(game_id, |locked| {
                let local_existing = local_existing_bindings(&engine.store).map_err(|error| {
                    ApplyError::preflight(Some(game_id.to_string()), pending_keys(), ApplyStage::Validate, error)
                })?;
                self.verify()
                    .and_then(|_| validate_plan_inputs(&self.game_name, &self.targets, &local_existing))
                    .map_err(|error| {
                        ApplyError::preflight(Some(game_id.to_string()), pending_keys(), ApplyStage::Validate, error)
                    })?;
                locked.check_existing_for_apply().map_err(|error| {
                    ApplyError::preflight(Some(game_id.to_string()), pending_keys(), ApplyStage::Validate, error)
                })?;
                let remote_targets = engine.api.targets(game_id).map_err(|error| {
                    ApplyError::preflight(
                        Some(game_id.to_string()),
                        pending_keys(),
                        ApplyStage::ListExistingTargets,
                        error,
                    )
                })?;
                ensure_keys_available(&self.targets, &remote_targets).map_err(|error| {
                    ApplyError::preflight(Some(game_id.to_string()), pending_keys(), ApplyStage::Validate, error)
                })?;
                apply_targets(locked, game_id.to_string(), false)
            });
        }

        let local_existing = match local_existing_bindings(&engine.store) {
            Ok(bindings) => bindings,
            Err(error) => return Err(ApplyError::preflight(None, pending_keys(), ApplyStage::Validate, error)),
        };
        if let Err(error) = self
            .verify()
            .and_then(|_| validate_plan_inputs(&self.game_name, &self.targets, &local_existing))
        {
            return Err(ApplyError::preflight(None, pending_keys(), ApplyStage::Validate, error));
        }

        let game_id = match engine.api.create_game(&self.game_name) {
            Ok(game) => game.id,
            Err(error) => return Err(ApplyError::preflight(None, pending_keys(), ApplyStage::CreateGame, error)),
        };
        session.with_game(&game_id, |locked| apply_targets(locked, game_id.clone(), true))
    }
}

fn compute_token(payload: &PlanTokenPayload<'_>) -> Result<String> {
    let bytes = serde_json::to_vec(payload)?;
    Ok(hash_bytes(&bytes))
}

fn ensure_keys_available(plan: &[ConfirmedTarget], existing: &[SyncTarget]) -> Result<()> {
    let keys: HashSet<&str> = existing.iter().map(|target| target.key.as_str()).collect();
    for target in plan {
        if keys.contains(target.key.as_str()) {
            return Err(Error::Invalid(format!(
                "遊戲已有同步目標 key「{}」；不會自動覆寫既有目標或規則",
                target.key
            )));
        }
    }
    Ok(())
}

fn validate_plan_inputs(game_name: &str, targets: &[ConfirmedTarget], existing: &[ExistingBinding]) -> Result<()> {
    validate_text(game_name, 1, 128, "遊戲名稱")?;
    if targets.is_empty() {
        return Err(Error::Invalid("至少要勾選一個同步目標才能確認".into()));
    }
    if targets.len() > 32 {
        return Err(Error::Invalid("單次確認最多 32 個同步目標".into()));
    }

    let mut keys = HashSet::new();
    for target in targets {
        validate_target_key(&target.key)?;
        if !keys.insert(&target.key) {
            return Err(Error::Invalid(format!("重複的同步目標 key：{}", target.key)));
        }
        validate_patterns(&target.include_patterns, &target.exclude_patterns)?;
        if let Some(reason) = bindability_error(&target.local_path, target.kind) {
            return Err(Error::Invalid(format!("目標「{}」的位置無法使用：{reason}", target.key)));
        }
    }
    for (index, left) in targets.iter().enumerate() {
        for right in &targets[index + 1..] {
            if paths_overlap(&left.local_path, &right.local_path) {
                return Err(Error::Invalid(format!(
                    "同步目標「{}」與「{}」的本機路徑重疊",
                    left.key, right.key
                )));
            }
        }
        let overlaps = overlaps_with_existing(&left.local_path, existing);
        if !overlaps.is_empty() {
            return Err(Error::Invalid(format!(
                "同步目標「{}」與既有綁定路徑 {} 重疊",
                left.key,
                overlaps[0].display()
            )));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedTarget {
    pub target_id: String,
    pub key: String,
    pub local_path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyReport {
    pub game_id: String,
    pub created_game: bool,
    pub applied: Vec<AppliedTarget>,
    /// 固定為 true：此次套用不會建立 `linked = true`，也不會觸發同步；使用者開始前遊戲維持 `AwaitingStart`。
    pub requires_first_link_confirmation: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyStage {
    Validate,
    ListExistingTargets,
    CreateGame,
    CreateTarget,
    UpdateRules,
    BindTarget,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedTarget {
    pub key: String,
    pub local_path: PathBuf,
    pub remote_target_id: Option<String>,
}

/// 失敗時保留已完成的項目與未處理項目（`pending` 包含失敗當下那一項）。
/// 已建立的遊戲或遠端目標不會自動刪除，交由使用者檢視與決定如何處理。
#[derive(Debug, thiserror::Error)]
#[error("套用同步目標失敗（{stage:?}）：{source}")]
pub struct ApplyError {
    pub stage: ApplyStage,
    pub game_id: Option<String>,
    pub created_game: bool,
    pub applied: Vec<AppliedTarget>,
    pub created_target_ids: Vec<String>,
    pub failed_target: Option<FailedTarget>,
    pub pending: Vec<String>,
    #[source]
    pub source: Error,
}

impl ApplyError {
    fn preflight(game_id: Option<String>, pending: Vec<String>, stage: ApplyStage, error: Error) -> Self {
        Self {
            stage,
            game_id,
            created_game: false,
            applied: Vec::new(),
            created_target_ids: Vec::new(),
            failed_target: None,
            pending,
            source: error,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn target_failure(
        game_id: String,
        created_game: bool,
        applied: Vec<AppliedTarget>,
        created_target_ids: Vec<String>,
        all_targets: &[ConfirmedTarget],
        failed_index: usize,
        failed: &ConfirmedTarget,
        remote_target_id: Option<String>,
        stage: ApplyStage,
        source: Error,
    ) -> Self {
        Self {
            stage,
            game_id: Some(game_id),
            created_game,
            applied,
            created_target_ids,
            failed_target: Some(FailedTarget {
                key: failed.key.clone(),
                local_path: failed.local_path.clone(),
                remote_target_id,
            }),
            pending: all_targets[failed_index..].iter().map(|target| target.key.clone()).collect(),
            source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;
    use crate::detection::Detector;

    #[test]
    fn confirmation_requires_explicit_valid_selection() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join("www/js")).unwrap();
        std::fs::write(temp.path().join("www/js/rpg_core.js"), "//mv").unwrap();
        let saves = temp.path().join("www/save");
        std::fs::create_dir_all(&saves).unwrap();
        std::fs::write(saves.join("file1.rpgsave"), "save").unwrap();

        let catalog = Catalog::builtin().unwrap();
        let detector = Detector::new(&catalog).unwrap();
        let anchor = temp.path();
        let suggestion = detector
            .preview_anchor("rpg-maker-mv", "local-game-dir", crate::catalog::Platform::Linux, anchor, &[])
            .unwrap();

        let mut draft = ConfirmationDraft::from_suggestion(&suggestion);
        assert!(draft.confirm(&[]).is_ok());

        draft.set_target_selected("save", false).unwrap();
        assert!(draft.confirm(&[]).is_err(), "全未勾選不可確認");

        draft.set_target_selected("save", true).unwrap();
        draft.targets[0].include_patterns = vec!["../escape".into()];
        assert!(draft.confirm(&[]).is_err());

        draft.targets[0].include_patterns = vec!["*.rpgsave".into()];
        draft.targets[0].local_path = temp.path().join("missing-dir");
        assert!(draft.confirm(&[]).is_err());
    }

    #[test]
    fn inspect_measures_the_edited_path_and_rules() {
        let temp = tempfile::tempdir().unwrap();
        for (name, content) in [("a/one.sav", "123"), ("a/two.log", "1"), ("b/three.sav", "12345")] {
            let path = temp.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let mut draft = ConfirmationDraft {
            catalog_id: "custom".into(),
            catalog_revision: 1,
            game_name: "重新統計".into(),
            targets: vec![DraftTarget {
                key: "save".into(),
                kind: Kind::Directory,
                local_path: temp.path().join("a"),
                include_patterns: vec!["**/*".into()],
                exclude_patterns: vec![],
                selected: true,
            }],
        };
        let stats = |draft: &ConfirmationDraft| {
            let result = draft.inspect(&[]).remove(0);
            assert!(result.messages.is_empty(), "提醒不可混入阻擋訊息：{:?}", result.messages);
            (result.matched_files, result.matched_bytes, result.warnings.len())
        };
        assert_eq!(stats(&draft), (2, 4, 0));

        draft.targets[0].include_patterns = vec!["*.sav".into()];
        assert_eq!(stats(&draft), (1, 3, 0));

        draft.targets[0].local_path = temp.path().join("b");
        assert_eq!(stats(&draft), (1, 5, 0));

        draft.targets[0].include_patterns = vec!["*.none".into()];
        assert_eq!(stats(&draft), (0, 0, 1));
    }

    #[test]
    fn confirm_rejects_overlap_and_plan_detects_tampering() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path()).unwrap();
        let suggestion_target = DraftTarget {
            key: "save".into(),
            kind: Kind::Directory,
            local_path: temp.path().to_path_buf(),
            include_patterns: vec!["**/*".into()],
            exclude_patterns: vec![],
            selected: true,
        };
        let draft = ConfirmationDraft {
            catalog_id: "custom".into(),
            catalog_revision: 1,
            game_name: "測試遊戲".into(),
            targets: vec![suggestion_target],
        };
        let existing = vec![ExistingBinding {
            game_id: Some("other".into()),
            target_id: Some("t1".into()),
            path: temp.path().join("sub"),
            kind: Kind::Directory,
        }];
        assert!(draft.confirm(&existing).is_err(), "子目錄綁定也屬於重疊");

        let mut plan = draft.confirm(&[]).unwrap();
        assert!(plan.verify().is_ok());
        plan.game_name.push_str("（已竄改）");
        assert!(plan.verify().is_err());
    }

    #[test]
    fn apply_preflight_blocks_conflicted_game_before_network_calls() {
        struct NoTokens;
        impl crate::api::TokenStore for NoTokens {
            fn load(&self) -> Option<String> {
                None
            }
            fn save(&self, _token: Option<&str>) -> std::result::Result<(), String> {
                Ok(())
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("local-save");
        std::fs::create_dir_all(&local).unwrap();
        let store = crate::store::Store::open(&temp.path().join("client.db")).unwrap();
        let api = crate::api::Api::new("https://127.0.0.1:1".into(), Box::new(NoTokens));
        let engine = Engine::new(store, api, Box::new(|| {}));
        engine.store.set_conflict("game-1", Some("conflict-1")).unwrap();

        let plan = ConfirmationDraft {
            catalog_id: "custom".into(),
            catalog_revision: 1,
            game_name: "既有遊戲".into(),
            targets: vec![DraftTarget {
                key: "save".into(),
                kind: Kind::Directory,
                local_path: local,
                include_patterns: vec!["**/*".into()],
                exclude_patterns: vec![],
                selected: true,
            }],
        }
        .confirm(&[])
        .unwrap();

        let error = plan.apply(&engine, Some("game-1")).unwrap_err();
        assert_eq!(error.stage, ApplyStage::Validate);
        assert!(error.applied.is_empty());
        assert!(error.created_target_ids.is_empty());
        assert!(!engine.store.game("game-1").unwrap().awaiting_start, "什麼都沒改變時不可停止既有同步");
    }

    #[test]
    fn apply_preflight_blocks_held_game_and_respects_pause_lock() {
        struct NoTokens;
        impl crate::api::TokenStore for NoTokens {
            fn load(&self) -> Option<String> {
                None
            }
            fn save(&self, _token: Option<&str>) -> std::result::Result<(), String> {
                Ok(())
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("local-save");
        std::fs::create_dir_all(&local).unwrap();
        let store = crate::store::Store::open(&temp.path().join("client.db")).unwrap();
        let api = crate::api::Api::new("https://127.0.0.1:1".into(), Box::new(NoTokens));
        let engine = Engine::new(store, api, Box::new(|| {}));
        let held_files = crate::manifest::Files::new();
        engine.store.set_held("game-held", Some(&held_files)).unwrap();

        let plan = ConfirmationDraft {
            catalog_id: "custom".into(),
            catalog_revision: 1,
            game_name: "既有遊戲".into(),
            targets: vec![DraftTarget {
                key: "save".into(),
                kind: Kind::Directory,
                local_path: local,
                include_patterns: vec!["**/*".into()],
                exclude_patterns: vec![],
                selected: true,
            }],
        }
        .confirm(&[])
        .unwrap();

        let error = plan.apply(&engine, Some("game-held")).unwrap_err();
        assert_eq!(error.stage, ApplyStage::Validate);
        assert!(error.applied.is_empty());
        assert!(!engine.store.game("game-held").unwrap().awaiting_start);

        let paused = engine.pause().expect("沒有操作時可以暫停");
        let finished = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let job = s.spawn(|| {
                let res = plan.apply(&engine, Some("game-held"));
                finished.store(true, std::sync::atomic::Ordering::SeqCst);
                res
            });
            std::thread::sleep(std::time::Duration::from_millis(80));
            assert!(
                !finished.load(std::sync::atomic::Ordering::SeqCst),
                "引擎暫停期間不可進入 apply"
            );
            drop(paused);
            assert_eq!(job.join().unwrap().unwrap_err().stage, ApplyStage::Validate);
        });
        assert!(engine.pause().is_some(), "apply 結束後必須釋放執行鎖");
    }

    #[test]
    fn ensure_keys_available_never_overwrites_existing_targets() {
        let plan = vec![ConfirmedTarget {
            key: "save".into(),
            kind: Kind::Directory,
            local_path: PathBuf::from("/tmp/save"),
            include_patterns: vec!["**/*".into()],
            exclude_patterns: vec![],
        }];
        let existing = vec![SyncTarget {
            id: "remote-1".into(),
            key: "save".into(),
            kind: Kind::Directory,
            include_patterns: vec!["**/*".into()],
            exclude_patterns: vec![],
            bindings: vec![],
        }];
        assert!(ensure_keys_available(&plan, &existing).is_err());
    }

    #[test]
    fn confirm_preserves_savehub_default_exclude() {
        let temp = tempfile::tempdir().unwrap();
        let draft_with = |exclude: Vec<String>| ConfirmationDraft {
            catalog_id: "custom".into(),
            catalog_revision: 1,
            game_name: "保留預設排除".into(),
            targets: vec![DraftTarget {
                key: "save".into(),
                kind: Kind::Directory,
                local_path: temp.path().to_path_buf(),
                include_patterns: vec!["**/*".into()],
                exclude_patterns: exclude,
                selected: true,
            }],
        };

        let empty_plan = draft_with(Vec::new()).confirm(&[]).unwrap();
        assert_eq!(
            empty_plan.targets()[0].exclude_patterns,
            vec![".savehub/**".to_string()]
        );
        assert!(empty_plan.verify().is_ok());

        let custom_plan = draft_with(vec!["*.tmp".into()]).confirm(&[]).unwrap();
        assert_eq!(
            custom_plan.targets()[0].exclude_patterns,
            vec!["*.tmp".to_string(), ".savehub/**".to_string()]
        );

        let existing_default = draft_with(vec![".SAVEHUB/**".into()]).confirm(&[]).unwrap();
        assert_eq!(
            existing_default.targets()[0].exclude_patterns,
            vec![".SAVEHUB/**".to_string()],
            "已含不分大小寫相同的預設排除時不重複新增"
        );

        let mut draft = draft_with(vec!["*.log".into()]);
        draft
            .update_target("save", temp.path().to_path_buf(), vec!["**/*".into()], Vec::new())
            .unwrap();
        assert_eq!(
            draft.targets[0].exclude_patterns,
            vec![".savehub/**".to_string()]
        );
    }
}
