//! Windows / 桌面端遊戲規則清單 Tauri 命令模組。
//!
//! 獨立於 `main.rs` 以減少與其他桌面端分支的合併衝突，完整對接：
//! - `savehub_core::catalog` / `detection` / `confirmation`（偵測、草稿與確認套用）
//! - `savehub_core::catalog_client`（自架清單 API、分伺服器與帳號快取、投稿驗證）
//!
//! 安全邊界：
//! - 偵測、搜尋、預覽、草稿檢查與投稿預覽皆不修改遊戲存檔或遠端同步目標。
//! - 套用規則一律經過 `ConfirmationDraft::confirm` → 暫存單次 `ConfirmedPlan` → `ConfirmedPlan::apply`，
//!   不可跳過使用者確認，也不會靜默覆寫既有遊戲目標。
//! - 套用不代表同意開始同步：核心讓整款遊戲停在 `Status::AwaitingStart`，成功或部分失敗都一樣，
//!   直到使用者在遊戲頁看過 `first_sync` 並按下開始。這裡不改動自動同步設定。
//! - 部分失敗時完整回報已完成／已建立／失敗／剩餘項目，不自動刪除任何遠端資料。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use savehub_core::Error;
use savehub_core::catalog::{CatalogGame, LocationBase, Platform, RuleProfile};
use savehub_core::catalog_client::{
    CatalogCache, CatalogCacheScope, CatalogEntriesQuery, CatalogFallbackReason, CatalogSource, CatalogSubmission,
    CatalogSubmissionPage, CatalogSubmissionsQuery, PaginationMeta, ResolvedCatalog, SubmissionPreview,
    SubmissionStatus, is_server_unsupported, prepare_catalog_submission,
};
use savehub_core::confirmation::{
    AppliedTarget, ApplyError, ApplyReport, ApplyStage, ConfirmationDraft, ConfirmedPlan, ConfirmedTarget,
    FailedTarget, TargetInspection,
};
use savehub_core::detection::{DetectionContext, DetectionReport, Detector, GameSuggestion, local_existing_bindings};
use savehub_core::engine::Engine;
use serde::Serialize;
use tauri::State;
use uuid::Uuid;

use crate::App;
use crate::auto_sync::{Message, Remote};

type Reply<T> = Result<T, String>;

const MAX_PENDING_PLANS: usize = 16;

struct StoredPlan {
    plan: ConfirmedPlan,
    existing_game_id: Option<String>,
    scope: Option<CatalogCacheScope>,
}

/// 遊戲清單快取與已確認待套用計劃的記憶體狀態。
pub(crate) struct CatalogState {
    cache: CatalogCache,
    pending_plans: Mutex<HashMap<String, StoredPlan>>,
}

impl CatalogState {
    pub(crate) fn new(cache_dir: PathBuf) -> Self {
        Self {
            cache: CatalogCache::new(cache_dir),
            pending_plans: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn clear_pending(&self) {
        self.pending_plans
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn store_plan(&self, token: String, entry: StoredPlan) {
        let mut plans = self.pending_plans.lock().unwrap_or_else(|e| e.into_inner());
        if plans.len() >= MAX_PENDING_PLANS {
            plans.clear();
        }
        plans.insert(token, entry);
    }

    fn take_plan(&self, token: &str) -> Option<StoredPlan> {
        self.pending_plans
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSummaryView {
    pub platform: Platform,
    pub source: CatalogSource,
    pub revision: u64,
    pub game_count: usize,
    pub fallback_reason: Option<CatalogFallbackReason>,
    pub notice: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSearchItem {
    pub entry_id: Option<String>,
    pub entry_version: Option<u32>,
    pub game: CatalogGame,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSearchView {
    /// `"server"` 代表線上自架伺服器查詢；`"local"` 代表本機快取或內建清單查詢。
    pub mode: String,
    pub source: CatalogSource,
    pub revision: u64,
    pub items: Vec<CatalogSearchItem>,
    pub meta: PaginationMeta,
    pub notice: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogDetectView {
    pub source: CatalogSource,
    pub revision: u64,
    pub report: DetectionReport,
    pub notice: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftInspectionView {
    pub targets: Vec<TargetInspection>,
    pub conflicting_keys: Vec<String>,
    pub existing_game_blocked: Option<String>,
    pub game_warnings: Vec<String>,
    pub can_confirm: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedPlanView {
    pub token: String,
    pub catalog_id: String,
    pub catalog_revision: u64,
    pub game_name: String,
    pub existing_game_id: Option<String>,
    pub existing_game_name: Option<String>,
    pub targets: Vec<ConfirmedTarget>,
    /// 鎖定計劃時重新統計的結果，只含勾選的目標。
    pub inspections: Vec<TargetInspection>,
    pub requires_first_link_confirmation: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyFailureView {
    pub stage: ApplyStage,
    pub message: String,
    pub game_id: Option<String>,
    pub created_game: bool,
    pub partial: bool,
    /// 建立請求已送出但沒有收到明確結果，伺服器可能已建立該項目。
    pub uncertain: bool,
    /// 整款遊戲已停下來等使用者開始首次同步；為 false 時既有遊戲照常同步。
    pub awaiting_start: bool,
    pub applied: Vec<AppliedTarget>,
    pub created_target_ids: Vec<String>,
    pub failed_target: Option<FailedTarget>,
    pub pending: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyOutcomeView {
    pub ok: bool,
    pub report: Option<ApplyReport>,
    pub failure: Option<ApplyFailureView>,
}

async fn run_blocking<T: Send + 'static>(
    action: impl FnOnce() -> Reply<T> + Send + 'static,
) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(action)
        .await
        .map_err(|e| e.to_string())?
}

fn current_scope(engine: &Engine) -> Reply<Option<CatalogCacheScope>> {
    if !engine.api.logged_in() {
        return Ok(None);
    }
    CatalogCacheScope::from_store(&engine.store).map_err(|e| e.to_string())
}

fn load_active_catalog(
    engine: &Engine,
    cache: &CatalogCache,
    sync_remote: bool,
    force_refresh: bool,
) -> Reply<ResolvedCatalog> {
    let scope = current_scope(engine)?;
    let resolved = if sync_remote {
        cache.sync(&engine.api, scope.as_ref(), force_refresh)
    } else {
        cache.load_offline(scope.as_ref())
    };
    resolved.map_err(|e| e.to_string())
}

fn resolve_default_anchor(profile: &RuleProfile, context: &DetectionContext) -> Reply<PathBuf> {
    let base = match profile.base {
        LocationBase::UserProfile => context.user_profile.as_ref(),
        LocationBase::Documents => context.documents.as_ref(),
        LocationBase::AppData => context.app_data.as_ref(),
        LocationBase::LocalAppData => context.local_app_data.as_ref(),
        LocationBase::Home => context.home.as_ref(),
        LocationBase::XdgDataHome => context.xdg_data_home.as_ref(),
        LocationBase::GameRoot => {
            return Err("此規則位於遊戲安裝目錄，請手動選擇該遊戲資料夾進行預覽".into());
        }
        LocationBase::ProtonUser => {
            return Err("Proton 規則僅適用於 Linux，請選擇 Windows 規則或手動指定資料夾".into());
        }
    };
    let Some(base) = base else {
        return Err("無法從目前系統環境解析此規則的基底目錄，請手動選擇資料夾".into());
    };
    let anchor = profile
        .anchor_path
        .split('/')
        .filter(|s| !s.is_empty())
        .fold(base.clone(), |acc, seg| acc.join(seg));
    Ok(anchor)
}

fn check_existing_game_state(engine: &Engine, game_id: &str) -> Reply<Option<String>> {
    let state = engine.store.game(game_id).map_err(|e| e.to_string())?;
    if state.conflict_id.is_some() || state.pending.is_some() || state.journal.is_some() {
        return Ok(Some(
            "此既有遊戲有未解決衝突、未確認上傳或待復原狀態，請先回到遊戲頁面處理後再套用規則。".into(),
        ));
    }
    if state.held.is_some() {
        return Ok(Some(
            "此既有遊戲目前保留著本機還原版本（Held），請先回到遊戲頁面決定上傳或改回最新版後再套用規則。".into(),
        ));
    }
    Ok(None)
}

/// 同步或重新整理自架伺服器的已核准遊戲規則清單（離線或舊版伺服器安全回退）。
#[tauri::command]
pub(crate) async fn catalog_sync(app: State<'_, App>, force_refresh: Option<bool>) -> Reply<CatalogSummaryView> {
    let engine = app.engine.clone();
    let cache = app.catalog.cache.clone();
    let force = force_refresh.unwrap_or(false);
    run_blocking(move || {
        let resolved = load_active_catalog(&engine, &cache, true, force)?;
        Ok(CatalogSummaryView {
            platform: Platform::current(),
            source: resolved.source,
            revision: resolved.revision,
            game_count: resolved.catalog.games.len(),
            fallback_reason: resolved.fallback_reason,
            notice: resolved.notice,
        })
    })
    .await
}

/// 依名稱、別名、ID 或引擎搜尋已核准遊戲規則。
///
/// 連線正常時優先查詢自架伺服器 `GET /game-catalog/entries`，並於偵測到 `revision` 變動時同步快取；
/// 離線或舊版伺服器則自動回退到本機快取或內建清單搜尋。
#[tauri::command]
pub(crate) async fn catalog_search(
    app: State<'_, App>,
    query: String,
    only_current_platform: Option<bool>,
    page: Option<u32>,
    per_page: Option<u32>,
) -> Reply<CatalogSearchView> {
    let engine = app.engine.clone();
    let cache = app.catalog.cache.clone();
    let platform = if only_current_platform.unwrap_or(true) {
        Some(Platform::current())
    } else {
        None
    };
    let page = page.unwrap_or(1).max(1);
    let per_page = per_page.unwrap_or(20).clamp(1, 100);

    run_blocking(move || {
        let scope = current_scope(&engine)?;
        let trimmed = query.trim().to_string();

        if let Some(scope_ref) = scope.as_ref() {
            let api_query = CatalogEntriesQuery {
                query: (!trimmed.is_empty()).then(|| trimmed.clone()),
                platform,
                page: Some(page),
                per_page: Some(per_page),
            };
            match engine.api.catalog_entries(&api_query) {
                Ok(resp) => {
                    // 若遠端 revision 與本機同範圍快取不同，順手更新快取讓後續偵測與預覽一致
                    let cached_rev = cache.load(scope_ref).ok().flatten().map(|c| c.revision);
                    let source = if cached_rev != Some(resp.revision) {
                        match cache.sync(&engine.api, Some(scope_ref), false) {
                            Ok(synced) => synced.source,
                            Err(_) => CatalogSource::ServerFresh,
                        }
                    } else {
                        CatalogSource::ServerCache
                    };
                    let items = resp
                        .entries
                        .into_iter()
                        .map(|entry| CatalogSearchItem {
                            entry_id: Some(entry.id),
                            entry_version: Some(entry.version),
                            game: entry.game,
                        })
                        .collect();
                    return Ok(CatalogSearchView {
                        mode: "server".into(),
                        source,
                        revision: resp.revision,
                        items,
                        meta: resp.meta,
                        notice: None,
                    });
                }
                Err(err) => {
                    let fallback = load_active_catalog(&engine, &cache, false, false)?;
                    let note = if is_server_unsupported(&err) {
                        "目前伺服器尚未支援線上遊戲清單查詢（舊版伺服器），已改用本機清單搜尋。".into()
                    } else {
                        format!("線上搜尋暫時不可用，已改用本機清單搜尋（{err}）。")
                    };
                    return Ok(local_search_view(
                        fallback,
                        &trimmed,
                        platform,
                        page,
                        per_page,
                        Some(note),
                    ));
                }
            }
        }

        let offline = load_active_catalog(&engine, &cache, false, false)?;
        let notice = offline.notice.clone();
        Ok(local_search_view(offline, &trimmed, platform, page, per_page, notice))
    })
    .await
}

fn local_search_view(
    resolved: ResolvedCatalog,
    query: &str,
    platform: Option<Platform>,
    page: u32,
    per_page: u32,
    notice: Option<String>,
) -> CatalogSearchView {
    let matched: Vec<CatalogGame> = resolved
        .catalog
        .search(query)
        .into_iter()
        .filter(|game| match platform {
            Some(target_platform) => game.profiles.iter().any(|p| p.platforms.contains(&target_platform)),
            None => true,
        })
        .cloned()
        .collect();
    let total = matched.len() as u64;
    let per_page_usize = per_page as usize;
    let total_pages = if total == 0 {
        0
    } else {
        total.div_ceil(u64::from(per_page)) as u32
    };
    let start = ((page - 1) as usize).saturating_mul(per_page_usize);
    let items = matched
        .into_iter()
        .skip(start)
        .take(per_page_usize)
        .map(|game| CatalogSearchItem {
            entry_id: None,
            entry_version: None,
            game,
        })
        .collect();

    CatalogSearchView {
        mode: "local".into(),
        source: resolved.source,
        revision: resolved.revision,
        items,
        meta: PaginationMeta {
            total,
            page,
            per_page,
            total_pages,
        },
        notice,
    }
}

/// 唯讀自動偵測本機存檔候選位置；不建立目錄、不寫入任何檔案，也不自動綁定。
#[tauri::command]
pub(crate) async fn catalog_detect(
    app: State<'_, App>,
    game_roots: Vec<String>,
    library_roots: Vec<String>,
) -> Reply<CatalogDetectView> {
    let engine = app.engine.clone();
    let cache = app.catalog.cache.clone();
    run_blocking(move || {
        let resolved = load_active_catalog(&engine, &cache, false, false)?;
        let detector = Detector::new(&resolved.catalog).map_err(|e| e.to_string())?;
        let mut context = DetectionContext::for_platform(Platform::current());
        for root in game_roots {
            let trimmed = root.trim();
            if !trimmed.is_empty() {
                context.game_roots.push(PathBuf::from(trimmed));
            }
        }
        for root in library_roots {
            let trimmed = root.trim();
            if !trimmed.is_empty() {
                context.library_roots.push(PathBuf::from(trimmed));
            }
        }
        let existing = local_existing_bindings(&engine.store).map_err(|e| e.to_string())?;
        let report = detector.detect(&context, &existing);
        Ok(CatalogDetectView {
            source: resolved.source,
            revision: resolved.revision,
            report,
            notice: resolved.notice,
        })
    })
    .await
}

/// 對指定遊戲規則與 profile 進行唯讀路徑預覽（可指定自訂資料夾，或使用平台預設基底）。
#[tauri::command]
pub(crate) async fn catalog_preview_anchor(
    app: State<'_, App>,
    game_id: String,
    profile_id: String,
    anchor: Option<String>,
) -> Reply<GameSuggestion> {
    let engine = app.engine.clone();
    let cache = app.catalog.cache.clone();
    run_blocking(move || {
        let mut resolved = load_active_catalog(&engine, &cache, false, false)?;
        if resolved.catalog.game(&game_id).is_none() && engine.api.logged_in() {
            resolved = load_active_catalog(&engine, &cache, true, true)?;
        }
        let game = resolved
            .catalog
            .game(&game_id)
            .ok_or_else(|| format!("目前清單找不到遊戲規則：{game_id}"))?;
        let profile = game
            .profile(&profile_id)
            .ok_or_else(|| format!("遊戲 {game_id} 找不到規則 profile：{profile_id}"))?;

        let platform = Platform::current();
        let anchor_path = match anchor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => {
                let ctx = DetectionContext::for_platform(platform);
                resolve_default_anchor(profile, &ctx)?
            }
        };

        let detector = Detector::new(&resolved.catalog).map_err(|e| e.to_string())?;
        let existing = local_existing_bindings(&engine.store).map_err(|e| e.to_string())?;
        detector
            .preview_anchor(&game_id, &profile_id, platform, Path::new(&anchor_path), &existing)
            .map_err(|e| e.to_string())
    })
    .await
}

/// 即時檢查編輯中的草稿（純唯讀，不產生副作用），含本機路徑重疊、glob 檢查與既有遊戲目標衝突檢查。
#[tauri::command]
pub(crate) async fn catalog_inspect_draft(
    app: State<'_, App>,
    draft: ConfirmationDraft,
    existing_game_id: Option<String>,
) -> Reply<DraftInspectionView> {
    let engine = app.engine.clone();
    run_blocking(move || {
        let existing = local_existing_bindings(&engine.store).map_err(|e| e.to_string())?;
        let mut targets = draft.inspect(&existing);
        let mut conflicting_keys = Vec::new();
        let mut game_warnings = Vec::new();
        let mut existing_game_blocked = None;

        let selected_count = draft.targets.iter().filter(|t| t.selected).count();
        if selected_count == 0 {
            game_warnings.push("至少須勾選一個同步目標才能確認套用。".into());
        }

        if let Some(gid) = existing_game_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(reason) = check_existing_game_state(&engine, gid)? {
                existing_game_blocked = Some(reason.clone());
                game_warnings.push(reason);
            }
            match engine.api.game(gid) {
                Ok(game) if game.is_archived() => {
                    let reason = "此既有遊戲已封存，封存期間不可變更規則或新增目標；請先解除封存後再套用。".to_string();
                    existing_game_blocked.get_or_insert_with(|| reason.clone());
                    game_warnings.push(reason);
                }
                Ok(_) => {}
                Err(err) => {
                    game_warnings.push(format!(
                        "目前無法從伺服器讀取既有遊戲狀態（套用時仍會強制驗證，不會修改已封存遊戲）：{err}"
                    ));
                }
            }
            match engine.api.targets(gid) {
                Ok(remote_targets) => {
                    let remote_keys: HashSet<&str> = remote_targets.iter().map(|t| t.key.as_str()).collect();
                    for inspection in &mut targets {
                        if inspection.selected && remote_keys.contains(inspection.key.as_str()) {
                            conflicting_keys.push(inspection.key.clone());
                            inspection.messages.push(format!(
                                "既有遊戲已有同名同步目標 key「{}」；不會覆寫既有目標或規則",
                                inspection.key
                            ));
                        }
                    }
                    if !conflicting_keys.is_empty() {
                        game_warnings.push(format!(
                            "以下目標 key 已存在於該既有遊戲：{}。系統不會靜默覆寫，請取消勾選衝突項目或改為建立新遊戲。",
                            conflicting_keys.join("、")
                        ));
                    }
                }
                Err(err) => {
                    game_warnings.push(format!(
                        "目前無法從伺服器讀取既有遊戲的同步目標（套用時仍會強制驗證，不會覆寫既有目標）：{err}"
                    ));
                }
            }
        } else if draft.game_name.trim().is_empty() {
            game_warnings.push("建立新遊戲時必須填寫遊戲名稱。".into());
        }

        let confirm_ok = draft.confirm(&existing).is_ok();
        let can_confirm = confirm_ok && existing_game_blocked.is_none() && conflicting_keys.is_empty();

        Ok(DraftInspectionView {
            targets,
            conflicting_keys,
            existing_game_blocked,
            game_warnings,
            can_confirm,
        })
    })
    .await
}

/// 產生並鎖定不可變的 `ConfirmedPlan`，回傳給 UI 供使用者作最終確認（尚未建立任何遊戲或目標）。
#[tauri::command]
pub(crate) async fn catalog_confirm_draft(
    app: State<'_, App>,
    draft: ConfirmationDraft,
    existing_game_id: Option<String>,
    existing_game_name: Option<String>,
) -> Reply<ConfirmedPlanView> {
    let engine = app.engine.clone();
    let existing_id = existing_game_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let existing_name = existing_game_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (stored, view) = run_blocking(move || {
        if !engine.api.logged_in() {
            return Err("請先登入伺服器後再套用遊戲規則。".into());
        }
        let scope = current_scope(&engine)?;
        let existing = local_existing_bindings(&engine.store).map_err(|e| e.to_string())?;
        let plan = draft.confirm(&existing).map_err(|e| e.to_string())?;

        if let Some(gid) = existing_id.as_deref() {
            if let Some(reason) = check_existing_game_state(&engine, gid)? {
                return Err(reason);
            }
            let game = engine.api.game(gid).map_err(|e| e.to_string())?;
            if game.is_archived() {
                return Err("此既有遊戲已封存，封存期間不可變更規則或新增目標；請先解除封存後再套用。".into());
            }
            let remote_targets = engine.api.targets(gid).map_err(|e| e.to_string())?;
            let remote_keys: HashSet<&str> = remote_targets.iter().map(|t| t.key.as_str()).collect();
            for target in plan.targets() {
                if remote_keys.contains(target.key.as_str()) {
                    return Err(format!(
                        "既有遊戲已有同步目標 key「{}」；系統不會自動覆寫既有目標或規則，請取消勾選或改建立新遊戲。",
                        target.key
                    ));
                }
            }
        }

        let view = ConfirmedPlanView {
            // 內容相同但套用對象不同的計劃不可共用憑證，因此不用內容雜湊
            token: Uuid::new_v4().to_string(),
            catalog_id: plan.catalog_id().to_string(),
            catalog_revision: plan.catalog_revision(),
            game_name: plan.game_name().to_string(),
            existing_game_id: existing_id.clone(),
            existing_game_name: existing_name,
            targets: plan.targets().to_vec(),
            inspections: draft.inspect(&existing).into_iter().filter(|t| t.selected).collect(),
            requires_first_link_confirmation: true,
        };
        let stored = StoredPlan {
            plan,
            existing_game_id: existing_id,
            scope,
        };
        Ok((stored, view))
    })
    .await?;

    app.catalog.store_plan(view.token.clone(), stored);
    Ok(view)
}

/// 取消尚未套用的確認計劃並釋放暫存憑證。
#[tauri::command]
pub(crate) fn catalog_discard_plan(app: State<'_, App>, token: String) -> Reply<()> {
    let _ = app.catalog.take_plan(&token);
    Ok(())
}

/// 使用者按下最終「確認並套用」後執行單次 `ConfirmedPlan::apply`。
///
/// 套用只建立遊戲／同步目標、寫入規則並以 `linked = false` 綁定路徑，不執行同步也不改寫存檔。
#[tauri::command]
pub(crate) async fn catalog_apply_plan(app: State<'_, App>, token: String) -> Reply<ApplyOutcomeView> {
    let Some(stored) = app.catalog.take_plan(&token) else {
        return Err("確認憑證不存在、已過期或已套用，請重新檢視並確認草稿。".into());
    };
    let engine = app.engine.clone();
    let wake = app.wake.clone();
    let remote = app.remote.clone();

    run_blocking(move || {
        let now_scope = current_scope(&engine)?;
        if now_scope != stored.scope {
            return Err("登入帳號或伺服器已變更，確認計劃已作廢，請重新預覽並確認。".into());
        }

        match stored.plan.apply(&engine, stored.existing_game_id.as_deref()) {
            Ok(report) => {
                if report.created_game {
                    show_new_game(&engine, &remote, &report.game_id);
                }
                let _ = wake.send(Message::Refresh);
                Ok(ApplyOutcomeView {
                    ok: true,
                    report: Some(report),
                    failure: None,
                })
            }
            Err(err) => {
                let failure = handle_apply_error(&engine, &wake, err);
                if failure.created_game
                    && let Some(game_id) = failure.game_id.as_deref()
                {
                    show_new_game(&engine, &remote, game_id);
                }
                Ok(ApplyOutcomeView {
                    ok: false,
                    report: None,
                    failure: Some(failure),
                })
            }
        }
    })
    .await
}

/// 不等下一次輪詢就能顯示並前往新遊戲；讀取失敗時由輪詢補上。
fn show_new_game(engine: &Engine, remote: &Mutex<Remote>, game_id: &str) {
    let Ok(game) = engine.api.game(game_id) else {
        return;
    };
    let mut remote = remote.lock().unwrap_or_else(|e| e.into_inner());
    if remote.games.iter().all(|g| g.id != game.id) {
        remote.games.push(game);
    }
}

/// 寫入請求沒有得到明確的拒絕，伺服器可能已經處理。
fn outcome_unknown(err: &Error) -> bool {
    matches!(err, Error::Network(_) | Error::Json(_) | Error::Api { status: 500.., .. })
}

fn handle_apply_error(
    engine: &Engine,
    wake: &std::sync::mpsc::Sender<Message>,
    err: ApplyError,
) -> ApplyFailureView {
    let partial = err.created_game || !err.applied.is_empty() || !err.created_target_ids.is_empty();
    let uncertain =
        matches!(err.stage, ApplyStage::CreateGame | ApplyStage::CreateTarget) && outcome_unknown(&err.source);
    let awaiting_start = err
        .game_id
        .as_deref()
        .is_some_and(|gid| engine.store.game(gid).is_ok_and(|row| row.awaiting_start));
    if partial || uncertain {
        let _ = wake.send(Message::Refresh);
    }
    ApplyFailureView {
        stage: err.stage,
        message: err.to_string(),
        game_id: err.game_id,
        created_game: err.created_game,
        partial,
        uncertain,
        awaiting_start,
        applied: err.applied,
        created_target_ids: err.created_target_ids,
        failed_target: err.failed_target,
        pending: err.pending,
    }
}

/// 純本機驗證並產生投稿 JSON 預覽（不讀存檔、不連線、拒絕本機絕對路徑與憑證）。
#[tauri::command]
pub(crate) fn catalog_preview_submission(game: CatalogGame) -> Reply<SubmissionPreview> {
    prepare_catalog_submission(&game).map_err(|e| e.to_string())
}

/// 送出待審核規則投稿（伺服器固定建立為 `pending`，由 NAS 管理者本機 CLI 審核）。
#[tauri::command]
pub(crate) async fn catalog_submit_game(app: State<'_, App>, game: CatalogGame) -> Reply<CatalogSubmission> {
    let engine = app.engine.clone();
    run_blocking(move || {
        if !engine.api.logged_in() {
            return Err("請先登入伺服器後再投稿規則。".into());
        }
        engine.api.submit_catalog_game(&game).map_err(|err| {
            if is_server_unsupported(&err) {
                "目前連線的伺服器尚未支援遊戲規則投稿（舊版伺服器）。".into()
            } else if outcome_unknown(&err) {
                format!(
                    "沒有收到伺服器的明確回應，投稿可能已經送達。請先重新整理「我的投稿紀錄」確認，再決定是否重送。（{err}）"
                )
            } else {
                err.to_string()
            }
        })
    })
    .await
}

/// 查看目前登入帳號自己的投稿紀錄與審核狀態。
#[tauri::command]
pub(crate) async fn catalog_my_submissions(
    app: State<'_, App>,
    status: Option<SubmissionStatus>,
    page: Option<u32>,
    per_page: Option<u32>,
) -> Reply<CatalogSubmissionPage> {
    let engine = app.engine.clone();
    run_blocking(move || {
        if !engine.api.logged_in() {
            return Err("請先登入伺服器後才能查看本人投稿。".into());
        }
        let query = CatalogSubmissionsQuery {
            status,
            page: Some(page.unwrap_or(1).max(1)),
            per_page: Some(per_page.unwrap_or(20).clamp(1, 100)),
        };
        engine.api.my_catalog_submissions(&query).map_err(|err| {
            if is_server_unsupported(&err) {
                "目前連線的伺服器尚未支援遊戲規則清單投稿功能（舊版伺服器）。".into()
            } else {
                err.to_string()
            }
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use savehub_core::api::{Api, TokenStore};
    use savehub_core::confirmation::DraftTarget;
    use savehub_core::scanner::Kind;
    use savehub_core::store::Store;

    struct DummyTokens;

    impl TokenStore for DummyTokens {
        fn load(&self) -> Option<String> {
            None
        }
        fn save(&self, _token: Option<&str>) -> std::result::Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn pending_plan_store_is_single_use_and_clearable() {
        let dir = std::env::temp_dir().join(format!("savehub-catalog-ui-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let save_dir = dir.join("save");
        std::fs::create_dir_all(&save_dir).unwrap();

        let draft = ConfirmationDraft {
            catalog_id: "sample".into(),
            catalog_revision: 1,
            game_name: "Sample Game".into(),
            targets: vec![DraftTarget {
                key: "save".into(),
                kind: Kind::Directory,
                local_path: save_dir,
                include_patterns: vec!["**/*".into()],
                exclude_patterns: vec![],
                selected: true,
            }],
        };
        let plan = draft.confirm(&[]).unwrap();
        let token = plan.plan_token().to_string();

        let state = CatalogState::new(dir.join("cache"));
        state.store_plan(
            token.clone(),
            StoredPlan {
                plan,
                existing_game_id: None,
                scope: None,
            },
        );
        // 單次取用後立即消失，避免重複點擊重複套用
        assert!(state.take_plan(&token).is_some());
        assert!(state.take_plan(&token).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_failure_reports_waiting_without_touching_auto_sync() {
        let dir = std::env::temp_dir().join(format!("savehub-catalog-ui-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("client.db")).unwrap();
        let api = Api::new("https://127.0.0.1:1".into(), Box::new(DummyTokens));
        let engine = Engine::new(store, api, Box::new(|| {}));
        let (tx, _rx) = std::sync::mpsc::channel();

        let err = ApplyError {
            stage: ApplyStage::CreateTarget,
            game_id: Some("game-new".into()),
            created_game: true,
            applied: vec![AppliedTarget {
                target_id: "t1".into(),
                key: "save".into(),
                local_path: dir.join("save"),
            }],
            created_target_ids: vec!["t1".into()],
            failed_target: Some(FailedTarget {
                key: "config".into(),
                local_path: dir.join("config"),
                remote_target_id: None,
            }),
            pending: vec!["config".into()],
            source: savehub_core::Error::Network("timeout".into()),
        };

        // 由核心的 `ConfirmedPlan::apply` 設定
        engine.store.set_awaiting_start("game-new", true).unwrap();
        let view = handle_apply_error(&engine, &tx, err);
        assert!(view.partial);
        assert!(view.awaiting_start);
        let row = engine.store.game("game-new").unwrap();
        assert!(row.awaiting_start && row.auto_sync, "失敗不解除等待，也不改使用者的設定");
        assert_eq!(view.applied.len(), 1);
        assert_eq!(view.pending, vec!["config"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lost_response_on_first_target_is_reported_as_uncertain() {
        let dir = std::env::temp_dir().join(format!("savehub-catalog-ui-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("client.db")).unwrap();
        let api = Api::new("https://127.0.0.1:1".into(), Box::new(DummyTokens));
        let engine = Engine::new(store, api, Box::new(|| {}));
        let (tx, rx) = std::sync::mpsc::channel();
        let failure = |stage, source| ApplyError {
            stage,
            game_id: Some("game-1".into()),
            created_game: false,
            applied: vec![],
            created_target_ids: vec![],
            failed_target: None,
            pending: vec!["save".into()],
            source,
        };
        let api_error = |status| Error::Api {
            status,
            code: "x".into(),
            message: "x".into(),
            conflict_id: None,
        };

        let view = handle_apply_error(&engine, &tx, failure(ApplyStage::CreateTarget, Error::Network("timeout".into())));
        assert!(!view.partial);
        assert!(view.uncertain, "請求可能已送達，不可宣稱伺服器沒有變更");
        assert!(!view.awaiting_start, "既有遊戲沒有任何改變，照常同步");
        assert!(rx.try_recv().is_ok(), "結果不明時要立即重讀伺服器狀態");

        assert!(handle_apply_error(&engine, &tx, failure(ApplyStage::CreateTarget, api_error(503))).uncertain);
        // 明確拒絕，或只是讀取階段斷線，都確定沒有建立任何東西
        assert!(!handle_apply_error(&engine, &tx, failure(ApplyStage::CreateTarget, api_error(409))).uncertain);
        let listing = failure(ApplyStage::ListExistingTargets, Error::Network("timeout".into()));
        assert!(!handle_apply_error(&engine, &tx, listing).uncertain);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
