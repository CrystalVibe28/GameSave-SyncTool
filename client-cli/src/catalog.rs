//! Linux CLI 自架遊戲清單：搜尋、偵測預覽、明確確認套用、投稿與本人狀態查詢。
//!
//! 本模組只呼叫 `savehub-core` 已規劃的 `catalog_client`、偵測與確認 API，不重做共用客戶端。
//! 搜尋、偵測與預覽不寫入設定；`--apply` 只建立遊戲與未連結綁定，不會開始首次同步。
//! 不提供遠端審核或匯入。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use savehub_core::Error as CoreError;
use savehub_core::catalog::{CatalogGame, LocationBase, Platform, Runtime};
use savehub_core::catalog_client::{
    CatalogCache, CatalogCacheScope, CatalogEntriesQuery, CatalogFallbackReason, CatalogSource,
    CatalogSubmissionsQuery, PaginationMeta, ResolvedCatalog, SubmissionStatus, is_server_unsupported,
    prepare_catalog_submission, MAX_SUBMISSION_BYTES,
};
use savehub_core::confirmation::{ApplyError, ApplyStage, ConfirmationDraft, ConfirmedPlan};
use savehub_core::detection::{DetectionContext, Detector, GameSuggestion, local_existing_bindings};
use savehub_core::hashing::hash_bytes;
use serde_json::{Value, json};

use crate::app::{AppContext, resolve_game};
use crate::cli::{CatalogCommand, CliError};
use crate::paths::resolve_user_path;
use crate::ui;

const SEARCH_PER_PAGE: u32 = 50;

pub fn cmd_catalog(ctx: &AppContext, sub: CatalogCommand) -> Result<(), CliError> {
    match sub {
        CatalogCommand::Status { offline, refresh } => cmd_status(ctx, offline, refresh),
        CatalogCommand::Search {
            query,
            platform,
            offline,
            page,
        } => cmd_search(ctx, &query, platform.as_deref(), offline, page),
        CatalogCommand::Detect {
            game_roots,
            library_roots,
            steam_roots,
            include_proton,
            offline,
        } => cmd_detect(ctx, &game_roots, &library_roots, &steam_roots, include_proton, offline),
        CatalogCommand::Suggest {
            catalog_id,
            profile,
            anchor,
            offline,
        } => cmd_suggest(ctx, &catalog_id, profile.as_deref(), &anchor, offline),
        CatalogCommand::Apply {
            catalog_id,
            profile,
            anchor,
            name,
            game,
            select,
            deselect,
            plan_token,
            confirm,
            apply,
            offline,
        } => cmd_apply(
            ctx,
            &catalog_id,
            profile.as_deref(),
            &anchor,
            name.as_deref(),
            game.as_deref(),
            &select,
            &deselect,
            plan_token.as_deref(),
            confirm,
            apply,
            offline,
        ),
        CatalogCommand::Submit { file, confirm } => cmd_submit(ctx, &file, confirm),
        CatalogCommand::Submissions { status, page } => cmd_submissions(ctx, status.as_deref(), page),
        CatalogCommand::Submission { submission_id } => cmd_submission(ctx, &submission_id),
    }
}

fn cache(ctx: &AppContext) -> CatalogCache {
    CatalogCache::new(ctx.paths.root.join("catalog-cache"))
}

/// 只有在目前仍為登入狀態時才回傳快取範圍；登出後絕不沿用上一個帳號的伺服器快取。
fn current_scope(ctx: &AppContext) -> Result<Option<CatalogCacheScope>, CliError> {
    if !ctx.engine.api.logged_in() {
        return Ok(None);
    }
    Ok(CatalogCacheScope::from_store(&ctx.engine.store)?)
}

fn resolve_catalog(ctx: &AppContext, offline: bool, refresh: bool) -> Result<ResolvedCatalog, CliError> {
    let cache = cache(ctx);
    let scope = current_scope(ctx)?;
    let resolved = if offline {
        cache.load_offline(scope.as_ref())?
    } else {
        cache.sync(&ctx.engine.api, scope.as_ref(), refresh)?
    };
    if !ctx.global.json
        && let Some(notice) = &resolved.notice
    {
        eprintln!("{notice}");
    }
    Ok(resolved)
}

fn cmd_status(ctx: &AppContext, offline: bool, refresh: bool) -> Result<(), CliError> {
    let resolved = resolve_catalog(ctx, offline, refresh)?;
    if ctx.global.json {
        return ui::print_json(&json!({
            "source": resolved.source,
            "revision": resolved.revision,
            "fallbackReason": resolved.fallback_reason,
            "notice": resolved.notice,
            "gameCount": resolved.catalog.games.len(),
            "cacheDir": cache(ctx).dir(),
        }));
    }
    println!("清單來源：{}", source_label(resolved.source));
    println!("修訂版：{}", resolved.revision);
    println!("規則筆數：{}", resolved.catalog.games.len());
    if let Some(reason) = resolved.fallback_reason {
        println!("回退原因：{}", fallback_label(reason));
    }
    println!("快取目錄：{}", cache(ctx).dir().display());
    println!("清單無法更新時仍可手動同步；搜尋與偵測不會改寫設定。");
    Ok(())
}

fn cmd_search(
    ctx: &AppContext,
    query: &str,
    platform: Option<&str>,
    offline: bool,
    page: u32,
) -> Result<(), CliError> {
    if query.chars().count() > 128 || query.chars().any(char::is_control) {
        return Err(CliError::usage("搜尋關鍵字不可超過 128 個字元且不可含控制字元"));
    }
    let platform_filter = match platform {
        Some("windows") => Some(Platform::Windows),
        Some("all") => None,
        Some("linux") | None => Some(Platform::Linux),
        Some(_) => None,
    };

    let mut fallback_override: Option<(CatalogFallbackReason, String)> = None;
    if !offline && ctx.engine.api.logged_in() {
        let trimmed = query.trim();
        match ctx.engine.api.catalog_entries(&CatalogEntriesQuery {
            query: (!trimmed.is_empty()).then(|| trimmed.to_string()),
            platform: platform_filter,
            page: Some(page),
            per_page: Some(SEARCH_PER_PAGE),
        }) {
            Ok(resp) => {
                // 若伺服器修訂版與本機同範圍快取不同，順手同步快取讓後續離線預覽一致
                let cache = cache(ctx);
                let scope = current_scope(ctx)?;
                let source = if let Some(scope_ref) = scope.as_ref() {
                    let cached_rev = cache.load(scope_ref).ok().flatten().map(|c| c.revision);
                    if cached_rev != Some(resp.revision) {
                        match cache.sync(&ctx.engine.api, Some(scope_ref), false) {
                            Ok(synced) => synced.source,
                            Err(_) => CatalogSource::ServerFresh,
                        }
                    } else {
                        CatalogSource::ServerCache
                    }
                } else {
                    CatalogSource::ServerFresh
                };
                if ctx.global.json {
                    let entries: Vec<Value> = resp
                        .entries
                        .iter()
                        .map(|entry| {
                            json!({
                                "id": entry.id,
                                "version": entry.version,
                                "game": entry.game,
                            })
                        })
                        .collect();
                    return ui::print_json(&json!({
                        "mode": "server",
                        "source": source,
                        "revision": resp.revision,
                        "fallbackReason": Value::Null,
                        "notice": Value::Null,
                        "entries": entries,
                        "meta": resp.meta,
                    }));
                }
                println!(
                    "自架伺服器已核准規則（修訂版 {}，第 {} / {} 頁，共 {} 筆）：",
                    resp.revision,
                    resp.meta.page,
                    resp.meta.total_pages.max(1),
                    resp.meta.total
                );
                if resp.entries.is_empty() {
                    println!("沒有符合的已核准規則。");
                }
                for entry in &resp.entries {
                    print_game_summary(&entry.game);
                }
                return Ok(());
            }
            Err(err) if matches!(err, CoreError::LoggedOut) => return Err(err.into()),
            Err(err) if is_search_fallback_error(&err) => {
                let (reason, prefix) = classify_search_fallback(&err);
                let note = format!("{prefix}，改用本機快取或內建清單搜尋（{err}）。");
                if !ctx.global.json {
                    eprintln!("{note}");
                }
                fallback_override = Some((reason, note));
            }
            Err(err) => return Err(err.into()),
        }
    } else if !offline && !ctx.engine.api.logged_in() {
        let note = "尚未登入伺服器，目前使用內建遊戲規則清單搜尋。".to_string();
        if !ctx.global.json {
            eprintln!("{note}");
        }
        fallback_override = Some((CatalogFallbackReason::NotLoggedIn, note));
    }

    let resolved = resolve_catalog(ctx, true, false)?;
    let (fallback_reason, notice) = match fallback_override {
        Some((reason, note)) => {
            let merged = match resolved.notice {
                Some(inner) => format!("{note}（{inner}）"),
                None => note,
            };
            (Some(reason), Some(merged))
        }
        None => (resolved.fallback_reason, resolved.notice),
    };

    let filtered: Vec<&CatalogGame> = resolved
        .catalog
        .search(query)
        .into_iter()
        .filter(|game| match platform_filter {
            Some(target) => game.profiles.iter().any(|p| p.platforms.contains(&target)),
            None => true,
        })
        .collect();
    let (page_items, meta) = paginate_slice(&filtered, page, SEARCH_PER_PAGE);

    if ctx.global.json {
        let entries: Vec<Value> = page_items
            .iter()
            .map(|game| {
                json!({
                    "id": Value::Null,
                    "version": Value::Null,
                    "game": game,
                })
            })
            .collect();
        return ui::print_json(&json!({
            "mode": "local",
            "source": resolved.source,
            "revision": resolved.revision,
            "fallbackReason": fallback_reason,
            "notice": notice,
            "entries": entries,
            "meta": meta,
        }));
    }
    println!(
        "本機清單搜尋（{}，修訂版 {}，第 {} / {} 頁，共 {} 筆）：",
        source_label(resolved.source),
        resolved.revision,
        meta.page,
        meta.total_pages.max(1),
        meta.total
    );
    if page_items.is_empty() {
        println!("沒有符合的規則。");
    }
    for game in page_items {
        print_game_summary(game);
    }
    Ok(())
}

fn cmd_detect(
    ctx: &AppContext,
    game_roots: &[String],
    library_roots: &[String],
    steam_roots: &[String],
    include_proton: bool,
    offline: bool,
) -> Result<(), CliError> {
    let resolved = resolve_catalog(ctx, offline, false)?;
    let mut context = DetectionContext::for_platform(Platform::Linux);
    context.include_proton = include_proton;
    for root in game_roots {
        context.game_roots.push(resolve_user_path(root).map_err(CliError::usage)?);
    }
    for root in library_roots {
        context
            .library_roots
            .push(resolve_user_path(root).map_err(CliError::usage)?);
    }
    for root in steam_roots {
        context
            .steam_roots
            .push(resolve_user_path(root).map_err(CliError::usage)?);
    }
    let existing = local_existing_bindings(&ctx.engine.store)?;
    let detector = Detector::new(&resolved.catalog)?;
    let report = detector.detect(&context, &existing);
    if ctx.global.json {
        return ui::print_json(&json!({
            "source": resolved.source,
            "revision": resolved.revision,
            "fallbackReason": resolved.fallback_reason,
            "notice": resolved.notice,
            "report": report,
        }));
    }
    println!(
        "Linux 偵測結果（{}，{} 筆建議）。這只是預覽，不會建立遊戲或開始同步。",
        source_label(resolved.source),
        report.suggestions.len()
    );
    for warning in &report.warnings {
        println!("警告：{}", ui::single_line(&warning.message));
    }
    if report.suggestions.is_empty() {
        println!("沒有找到可建議的位置。可改用 `savehub catalog search` 後以 `--anchor` 指定資料夾。");
    }
    for suggestion in &report.suggestions {
        print_suggestion(suggestion);
    }
    println!(
        "若要套用，請先執行 `savehub catalog apply <清單 ID> --profile <ID> --anchor <路徑> --confirm` 檢視計劃並取得 token。"
    );
    Ok(())
}

fn cmd_suggest(
    ctx: &AppContext,
    catalog_id: &str,
    profile: Option<&str>,
    anchor: &str,
    offline: bool,
) -> Result<(), CliError> {
    let suggestion = preview_suggestion(ctx, catalog_id, profile, anchor, offline)?;
    if ctx.global.json {
        return ui::print_json(&suggestion);
    }
    print_suggestion(&suggestion);
    println!(
        "這只是預覽，不會寫入設定。請改用 `savehub catalog apply` 加 `--confirm` 檢視計劃，再帶 `--apply --plan-token <TOKEN>` 寫入。"
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_apply(
    ctx: &AppContext,
    catalog_id: &str,
    profile: Option<&str>,
    anchor: &str,
    name: Option<&str>,
    game: Option<&str>,
    select: &[String],
    deselect: &[String],
    plan_token: Option<&str>,
    confirm: bool,
    apply: bool,
    offline: bool,
) -> Result<(), CliError> {
    let suggestion = preview_suggestion(ctx, catalog_id, profile, anchor, offline)?;
    let existing = local_existing_bindings(&ctx.engine.store)?;
    let mut draft = ConfirmationDraft::from_suggestion(&suggestion);
    if let Some(name) = name {
        draft.game_name = name.to_string();
    }
    apply_target_selection(&mut draft, select, deselect)?;
    let mut inspections = draft.inspect(&existing);

    // 預檢既有遊戲：套用時強制連線檢查；預覽/確認階段只要已登入且非離線就預先檢查，避免無效的 planToken
    let mut existing_game_blockers: Vec<String> = Vec::new();
    let mut existing_game_warnings: Vec<String> = Vec::new();
    let mut resolved_existing: Option<savehub_core::api::Game> = None;
    if let Some(query) = game {
        if apply {
            ctx.require_logged_in()?;
        }
        if apply || (!offline && ctx.engine.api.logged_in()) {
            let resolved = resolve_game(ctx, query)?;
            inspect_existing_game(
                ctx,
                &resolved,
                &mut inspections,
                &mut existing_game_blockers,
                &mut existing_game_warnings,
                apply,
            )?;
            resolved_existing = Some(resolved);
        } else {
            existing_game_warnings.push(
                "離線或尚未登入，預覽階段未檢查既有遊戲的封存狀態與遠端目標 key；實際 `--apply` 時仍會強制阻擋衝突。".into(),
            );
        }
    }

    if !ctx.global.json {
        print_suggestion(&suggestion);
        match &resolved_existing {
            Some(g) => println!("套用對象（既有遊戲）：{} ({})", ui::single_line(&g.name), g.id),
            None => println!("草稿遊戲名稱：{}", ui::single_line(&draft.game_name)),
        }
        for (target, item) in draft.targets.iter().zip(&inspections) {
            println!(
                "  [{}] {} | {} | 可用：{} | 勾選：{} | {} 個檔案 / {}{}",
                item.key,
                if item.selected { "將套用" } else { "略過" },
                target.local_path.display(),
                item.available,
                item.selected,
                item.matched_files,
                ui::format_bytes(item.matched_bytes),
                if item.scan_truncated { "（統計已截斷）" } else { "" }
            );
            println!("    include：{}", target.include_patterns.join(", "));
            println!("    exclude：{}", target.exclude_patterns.join(", "));
            if !item.overlap_paths.is_empty() {
                let joined = item
                    .overlap_paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join("、");
                println!("    重疊路徑：{joined}");
            }
            for message in &item.messages {
                println!("    阻擋：{}", ui::single_line(message));
            }
            for warning in &item.warnings {
                println!("    提醒：{}", ui::single_line(warning));
            }
        }
        for blocker in &existing_game_blockers {
            println!("  既有遊戲阻擋：{}", ui::single_line(blocker));
        }
        for warning in &existing_game_warnings {
            println!("  既有遊戲提醒：{}", ui::single_line(warning));
        }
    }

    if !confirm {
        let err = CliError::action_required(
            "尚未確認套用。請核對路徑與規則後加上 --confirm 產生計劃 token；真正寫入還需 --apply 與 --plan-token <TOKEN>。",
        );
        if ctx.global.json {
            ui::print_json(&json!({
                "draft": draft,
                "inspections": inspections,
                "existingGameId": resolved_existing.as_ref().map(|g| &g.id),
                "existingGameBlockers": existing_game_blockers,
                "existingGameWarnings": existing_game_warnings,
                "applied": false,
                "requiresConfirm": true,
                "error": err.message,
                "exitCode": err.code,
            }))?;
            return Err(err.with_json_emitted());
        }
        return Err(err);
    }

    if !existing_game_blockers.is_empty() {
        let err = CliError::action_required(existing_game_blockers.join("；"));
        if ctx.global.json {
            ui::print_json(&json!({
                "draft": draft,
                "inspections": inspections,
                "existingGameId": resolved_existing.as_ref().map(|g| &g.id),
                "existingGameBlockers": existing_game_blockers,
                "existingGameWarnings": existing_game_warnings,
                "applied": false,
                "error": err.message,
                "exitCode": err.code,
            }))?;
            return Err(err.with_json_emitted());
        }
        return Err(err);
    }

    let plan = draft.confirm(&existing)?;
    let scope = current_scope(ctx)?;
    let existing_id_for_token = resolved_existing
        .as_ref()
        .map(|g| g.id.as_str())
        .or(game);
    let expected_token = apply_confirmation_token(&plan, existing_id_for_token, scope.as_ref());

    if !apply {
        let err = CliError::action_required(
            "已確認但尚未套用。請以相同參數加上 --apply --plan-token <TOKEN> 才會建立遊戲與未連結綁定。",
        );
        if ctx.global.json {
            ui::print_json(&json!({
                "planToken": expected_token,
                "corePlanToken": plan.plan_token(),
                "gameName": plan.game_name(),
                "existingGameId": resolved_existing.as_ref().map(|g| &g.id),
                "targets": plan.targets(),
                "inspections": inspections,
                "applied": false,
                "requiresApply": true,
                "error": err.message,
                "exitCode": err.code,
            }))?;
            return Err(err.with_json_emitted());
        }
        println!("已確認計劃，尚未建立任何遊戲或目標。計劃 token：{expected_token}");
        println!(
            "若要寫入設定，請以相同參數加上 `--apply --plan-token {expected_token}`。套用後仍不會開始首次同步。"
        );
        return Err(err);
    }

    ctx.require_logged_in()?;
    // 跨程序套用必須核對先前看過的計劃 token，絕不靜默重算並直接寫入；
    // 僅在互動終端機下允許看過完整預覽後當場再次確認（`--yes` 不能略過）。
    if let Some(provided) = plan_token {
        if provided != expected_token {
            let err = CliError::action_required(format!(
                "計劃 token 不符（目前清單、目標位置、對象遊戲或登入帳號已變動，不會靜默重算並套用）。\n\
                 請先以 `--confirm` 重新檢視並取得最新 token：{expected_token}"
            ));
            if ctx.global.json {
                ui::print_json(&json!({
                    "planToken": expected_token,
                    "providedPlanToken": provided,
                    "applied": false,
                    "tokenMismatch": true,
                    "error": err.message,
                    "exitCode": err.code,
                }))?;
                return Err(err.with_json_emitted());
            }
            return Err(err);
        }
    } else if !ctx.global.json && ui::is_stdin_tty() {
        println!("計劃 token：{expected_token}");
        if !ui::confirm("確認建立上述遊戲與未連結綁定？（套用後不會開始首次同步）", false)? {
            return Err(CliError::action_required("使用者已取消套用清單規則。"));
        }
    } else {
        let err = CliError::action_required(format!(
            "非互動或 `--json` 模式套用時必須傳入先前 `--confirm` 產生的 `--plan-token <TOKEN>`，不可靜默重算並套用。\n\
             目前計劃 token：{expected_token}"
        ));
        if ctx.global.json {
            ui::print_json(&json!({
                "planToken": expected_token,
                "corePlanToken": plan.plan_token(),
                "gameName": plan.game_name(),
                "existingGameId": resolved_existing.as_ref().map(|g| &g.id),
                "targets": plan.targets(),
                "applied": false,
                "requiresPlanToken": true,
                "error": err.message,
                "exitCode": err.code,
            }))?;
            return Err(err.with_json_emitted());
        }
        return Err(err);
    }

    match plan.apply(&ctx.engine, resolved_existing.as_ref().map(|g| g.id.as_str())) {
        Ok(report) => {
            let awaiting = ctx
                .engine
                .store
                .game(&report.game_id)
                .map(|row| row.awaiting_start)
                .unwrap_or(false);
            if ctx.global.json {
                ui::print_json(&json!({
                    "applied": true,
                    "report": report,
                    "awaitingStart": awaiting,
                    "requiresFirstLinkConfirmation": report.requires_first_link_confirmation,
                    "startedFirstSync": false,
                }))?;
            } else {
                println!(
                    "已套用清單規則到遊戲 {}。綁定維持未連結，尚未開始首次同步。",
                    report.game_id
                );
                for target in &report.applied {
                    println!("  - {} -> {}", target.key, target.local_path.display());
                }
                println!(
                    "下一步：savehub sync {}   # 先檢視首次同步預覽，再以 --start-token 明確開始",
                    report.game_id
                );
            }
            Ok(())
        }
        Err(err) => report_apply_error(ctx, err),
    }
}

fn cmd_submit(ctx: &AppContext, file: &str, confirm: bool) -> Result<(), CliError> {
    let path = resolve_user_path(file).map_err(CliError::usage)?;
    let game = read_submission_game(&path)?;
    let preview = prepare_catalog_submission(&game)?;
    if !confirm {
        let err = CliError::action_required("已產生投稿預覽，尚未送出。請核對 JSON 後加上 --confirm。");
        if ctx.global.json {
            ui::print_json(&json!({
                "preview": preview,
                "submitted": false,
                "requiresConfirm": true,
                "error": err.message,
                "exitCode": err.code,
            }))?;
            return Err(err.with_json_emitted());
        }
        println!(
            "即將送出的投稿內容（{} / {} 位元組）：",
            preview.byte_len, preview.max_bytes
        );
        println!("{}", preview.pretty_json);
        for check in &preview.privacy_checks {
            println!("檢查：{check}");
        }
        println!("投稿只含規則 metadata，不含本機絕對路徑、權杖或存檔。送出後狀態為待審。");
        return Err(err);
    }
    ctx.require_logged_in()?;
    if !ctx.global.json {
        println!(
            "即將送出的投稿內容（{} / {} 位元組）：",
            preview.byte_len, preview.max_bytes
        );
        println!("{}", preview.pretty_json);
        for check in &preview.privacy_checks {
            println!("檢查：{check}");
        }
        println!("投稿只含規則 metadata，不含本機絕對路徑、權杖或存檔。送出後狀態為待審。");
    }
    match ctx.engine.api.submit_catalog_game(&preview.game) {
        Ok(submission) => {
            if ctx.global.json {
                ui::print_json(&json!({
                    "submitted": true,
                    "submission": submission,
                }))
            } else {
                println!(
                    "已送出投稿 {}（{}），狀態：{}。請等待 NAS 管理員在本機審核。",
                    submission.id,
                    ui::single_line(&submission.game.id),
                    submission.status.as_str()
                );
                Ok(())
            }
        }
        Err(err) if outcome_unknown(&err) => {
            let msg = format!(
                "投稿結果不明（{err}）。請求可能已送達伺服器，請先執行 `savehub catalog submissions` 查看本人投稿，再決定是否重送。"
            );
            let mut cli_err = if matches!(err, CoreError::Network(_)) {
                CliError::offline(msg)
            } else {
                CliError::general(msg)
            };
            if ctx.global.json {
                ui::print_json(&json!({
                    "submitted": false,
                    "unknownResult": true,
                    "error": cli_err.message,
                    "exitCode": cli_err.code,
                }))?;
                cli_err = cli_err.with_json_emitted();
            }
            Err(cli_err)
        }
        Err(err) if is_server_unsupported(&err) => Err(CliError::general(
            "目前連線的伺服器版本尚未支援遊戲規則投稿，請更新伺服器後再試。",
        )),
        Err(err) => Err(err.into()),
    }
}

fn cmd_submissions(ctx: &AppContext, status: Option<&str>, page: u32) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let status = match status {
        Some("pending") => Some(SubmissionStatus::Pending),
        Some("approved") => Some(SubmissionStatus::Approved),
        Some("rejected") => Some(SubmissionStatus::Rejected),
        Some(_) => {
            return Err(CliError::usage("--status 僅接受 pending、approved 或 rejected"));
        }
        None => None,
    };
    let page = ctx
        .engine
        .api
        .my_catalog_submissions(&CatalogSubmissionsQuery {
            status,
            page: Some(page),
            per_page: Some(50),
        })
        .map_err(map_catalog_server_err)?;
    if ctx.global.json {
        return ui::print_json(&page);
    }
    println!(
        "我的投稿（第 {} / {} 頁，共 {} 筆）：",
        page.meta.page,
        page.meta.total_pages.max(1),
        page.meta.total
    );
    if page.submissions.is_empty() {
        println!("目前沒有符合的投稿。");
    }
    for item in page.submissions {
        let note = if item.review_note.is_empty() {
            "無審核備註".to_string()
        } else {
            ui::single_line(&item.review_note)
        };
        println!(
            "  {} | {} | {} | {}",
            item.id,
            ui::single_line(&item.game.id),
            item.status.as_str(),
            note
        );
    }
    Ok(())
}

fn cmd_submission(ctx: &AppContext, submission_id: &str) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let item = ctx
        .engine
        .api
        .my_catalog_submission(submission_id)
        .map_err(map_catalog_server_err)?;
    if ctx.global.json {
        return ui::print_json(&item);
    }
    println!("投稿 ID：{}", item.id);
    println!(
        "規則：{} ({})",
        ui::single_line(&item.game.name),
        ui::single_line(&item.game.id)
    );
    println!("狀態：{}", item.status.as_str());
    if !item.review_note.is_empty() {
        println!("審核備註：{}", ui::single_line(&item.review_note));
    }
    Ok(())
}

fn preview_suggestion(
    ctx: &AppContext,
    catalog_id: &str,
    profile: Option<&str>,
    anchor: &str,
    offline: bool,
) -> Result<GameSuggestion, CliError> {
    let resolved = resolve_catalog(ctx, offline, false)?;
    let game = resolved
        .catalog
        .game(catalog_id)
        .ok_or_else(|| CliError::usage(format!("清單中找不到遊戲：{catalog_id}")))?;
    let profile_id = match profile {
        Some(id) => id.to_string(),
        None => pick_linux_profile(game)?,
    };
    let existing = local_existing_bindings(&ctx.engine.store)?;
    let detector = Detector::new(&resolved.catalog)?;
    let anchor = resolve_user_path(anchor).map_err(CliError::usage)?;
    detector
        .preview_anchor(catalog_id, &profile_id, Platform::Linux, &anchor, &existing)
        .map_err(Into::into)
}

fn pick_linux_profile(game: &CatalogGame) -> Result<String, CliError> {
    let linux: Vec<_> = game
        .profiles
        .iter()
        .filter(|profile| profile.platforms.contains(&Platform::Linux))
        .collect();
    match linux.as_slice() {
        [only] => Ok(only.id.clone()),
        [] => Err(CliError::usage(format!(
            "規則 {} 沒有適用於 Linux 的 profile，請改指定其他規則",
            game.id
        ))),
        _ => Err(CliError::usage(format!(
            "規則 {} 有多個 Linux profile，請加上 --profile <ID>：{}",
            game.id,
            linux.iter().map(|p| p.id.as_str()).collect::<Vec<_>>().join("、")
        ))),
    }
}

fn apply_target_selection(
    draft: &mut ConfirmationDraft,
    select: &[String],
    deselect: &[String],
) -> Result<(), CliError> {
    if !select.is_empty() {
        for key in select {
            if !draft.targets.iter().any(|target| target.key == *key) {
                let available = draft
                    .targets
                    .iter()
                    .map(|target| target.key.as_str())
                    .collect::<Vec<_>>()
                    .join("、");
                return Err(CliError::usage(format!(
                    "建議中找不到目標「{key}」（可用：{available}）"
                )));
            }
        }
        for target in &mut draft.targets {
            target.selected = select.iter().any(|key| key == &target.key);
        }
    }
    for key in deselect {
        draft.set_target_selected(key, false).map_err(|e| CliError::usage(e.to_string()))?;
    }
    Ok(())
}

fn inspect_existing_game(
    ctx: &AppContext,
    resolved: &savehub_core::api::Game,
    inspections: &mut [savehub_core::confirmation::TargetInspection],
    blockers: &mut Vec<String>,
    warnings: &mut Vec<String>,
    strict_remote: bool,
) -> Result<(), CliError> {
    if resolved.is_archived() {
        blockers.push(format!(
            "遊戲「{}」已封存，不會套用清單規則。請先執行 `savehub game unarchive {}`。",
            resolved.name, resolved.id
        ));
    }
    let row = ctx.engine.store.game(&resolved.id)?;
    if row.conflict_id.is_some() || resolved.open_conflict_count > 0 {
        blockers.push("既有遊戲有未解決衝突，請先處理後再套用規則。".into());
    }
    if row.pending.is_some() {
        blockers.push("既有遊戲有結果不明的上傳待確認，請先同步確認後再套用規則。".into());
    }
    if row.journal.is_some() {
        blockers.push("既有遊戲有待復原的中斷狀態，請先處理後再套用規則。".into());
    }
    if row.held.is_some() {
        blockers.push(
            "既有遊戲目前保留著本機還原版本（Held），請先決定上傳或改回最新版後再套用規則。".into(),
        );
    }
    match ctx.engine.api.targets(&resolved.id) {
        Ok(remote_targets) => {
            let remote_keys: HashSet<&str> = remote_targets.iter().map(|t| t.key.as_str()).collect();
            for item in inspections.iter_mut() {
                if item.selected && remote_keys.contains(item.key.as_str()) {
                    let msg = format!(
                        "既有遊戲已有同名同步目標 key「{}」；不會自動覆寫既有目標或規則",
                        item.key
                    );
                    item.messages.push(msg.clone());
                    blockers.push(msg);
                }
            }
        }
        Err(err) if strict_remote => return Err(err.into()),
        Err(err) => {
            warnings.push(format!(
                "目前無法讀取既有遊戲的遠端目標（套用時仍會強制驗證，不會覆寫既有目標）：{err}"
            ));
        }
    }
    Ok(())
}

fn apply_confirmation_token(
    plan: &ConfirmedPlan,
    existing_game_id: Option<&str>,
    scope: Option<&CatalogCacheScope>,
) -> String {
    let payload = json!([
        "catalog-apply-v1",
        plan.plan_token(),
        existing_game_id,
        scope.map(|s| (&s.server, &s.username)),
    ])
    .to_string();
    hash_bytes(payload.as_bytes())
}

fn read_submission_game(path: &Path) -> Result<CatalogGame, CliError> {
    let preview_meta = fs::metadata(path)
        .map_err(|e| CliError::general(format!("無法讀取投稿檔資訊 {}：{e}", path.display())))?;
    if !preview_meta.is_file() {
        return Err(CliError::usage(format!(
            "投稿檔必須是一般檔案：{}",
            path.display()
        )));
    }
    let file = File::open(path)
        .map_err(|e| CliError::general(format!("無法開啟投稿檔 {}：{e}", path.display())))?;
    let meta = file
        .metadata()
        .map_err(|e| CliError::general(format!("無法讀取投稿檔資訊 {}：{e}", path.display())))?;
    if !meta.is_file() {
        return Err(CliError::usage(format!(
            "投稿檔必須是一般檔案：{}",
            path.display()
        )));
    }
    if meta.len() > MAX_SUBMISSION_BYTES as u64 {
        return Err(CliError::usage("投稿檔超過 256 KiB 上限"));
    }
    let mut bytes = Vec::new();
    file.take((MAX_SUBMISSION_BYTES as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| CliError::general(format!("無法讀取投稿檔 {}：{e}", path.display())))?;
    if bytes.len() > MAX_SUBMISSION_BYTES {
        return Err(CliError::usage("投稿檔超過 256 KiB 上限"));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| CliError::usage("投稿檔不是有效的 UTF-8 編碼"))?;
    serde_json::from_str(&text).map_err(|e| CliError::usage(format!("投稿檔不是合法的 CatalogGame JSON：{e}")))
}

/// 寫入請求沒有得到明確拒絕（斷線、代理 5xx 或回應截斷），伺服器可能已經處理。
fn outcome_unknown(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Network(_) | CoreError::Json(_) | CoreError::Api { status: 500..=599, .. }
    )
}

fn is_search_fallback_error(err: &CoreError) -> bool {
    is_server_unsupported(err)
        || matches!(
            err,
            CoreError::Network(_)
                | CoreError::Json(_)
                | CoreError::Invalid(_)
                | CoreError::Api { status: 500..=599, .. }
        )
}

fn classify_search_fallback(err: &CoreError) -> (CatalogFallbackReason, &'static str) {
    if is_server_unsupported(err) {
        (
            CatalogFallbackReason::ServerUnsupported,
            "目前連線的伺服器尚未提供線上遊戲清單查詢（舊版伺服器）",
        )
    } else if matches!(err, CoreError::Network(_)) {
        (CatalogFallbackReason::Offline, "目前無法連線到伺服器")
    } else if matches!(err, CoreError::Json(_) | CoreError::Invalid(_)) {
        (
            CatalogFallbackReason::InvalidServerCatalog,
            "伺服器回傳的搜尋內容未通過格式驗證",
        )
    } else {
        (CatalogFallbackReason::ServerError, "伺服器暫時無法完成清單搜尋")
    }
}

fn paginate_slice<T>(items: &[T], page: u32, per_page: u32) -> (&[T], PaginationMeta) {
    let page = page.max(1);
    let per_page = per_page.max(1);
    let total = items.len() as u64;
    let total_pages = if total == 0 {
        0
    } else {
        total.div_ceil(u64::from(per_page)) as u32
    };
    let start = ((page - 1) as usize).saturating_mul(per_page as usize);
    let slice = if start >= items.len() {
        &items[0..0]
    } else {
        let end = start.saturating_add(per_page as usize).min(items.len());
        &items[start..end]
    };
    (
        slice,
        PaginationMeta {
            total,
            page,
            per_page,
            total_pages,
        },
    )
}

fn map_catalog_server_err(err: CoreError) -> CliError {
    if is_server_unsupported(&err) {
        CliError::general("目前連線的伺服器版本尚未提供自架遊戲清單投稿 API。")
    } else {
        err.into()
    }
}

fn report_apply_error(ctx: &AppContext, err: ApplyError) -> Result<(), CliError> {
    let unknown = matches!(
        err.stage,
        ApplyStage::CreateGame | ApplyStage::CreateTarget | ApplyStage::UpdateRules | ApplyStage::BindTarget
    ) && outcome_unknown(&err.source);
    let awaiting = err
        .game_id
        .as_ref()
        .and_then(|id| ctx.engine.store.game(id).ok())
        .map(|row| row.awaiting_start)
        .unwrap_or(false);

    let message = if unknown {
        format!("套用清單規則的結果不明：{}", err.source)
    } else {
        format!("套用清單規則失敗：{}", err.source)
    };
    let mut cli_err = match &err.source {
        CoreError::LoggedOut => CliError::auth("尚未登入或登入狀態已失效，請先執行 `savehub login`"),
        CoreError::Network(_) => CliError::offline(message),
        CoreError::Api { code, .. }
            if matches!(
                code.as_str(),
                "game_archived" | "conflict_open" | "latest_changed" | "snapshot_conflict"
            ) =>
        {
            CliError::action_required(message)
        }
        _ if err.stage == ApplyStage::Validate => CliError::action_required(message),
        _ => CliError::general(message),
    };

    if ctx.global.json {
        ui::print_json(&json!({
            "applied": false,
            "unknownResult": unknown,
            "awaitingStart": awaiting,
            "startedFirstSync": false,
            "stage": err.stage,
            "gameId": err.game_id,
            "createdGame": err.created_game,
            "appliedTargets": err.applied,
            "createdTargetIds": err.created_target_ids,
            "failedTarget": err.failed_target,
            "pending": err.pending,
            "error": cli_err.message,
            "exitCode": cli_err.code,
        }))?;
        cli_err = cli_err.with_json_emitted();
    } else {
        eprintln!("套用清單規則未完成（階段：{:?}）：{}", err.stage, err.source);
        if unknown {
            eprintln!("請求可能已送達伺服器（結果不明），請先查看遊戲、遠端目標與本機綁定，不要直接重建。");
        }
        if let Some(game_id) = &err.game_id {
            eprintln!("遊戲 ID：{game_id}");
        }
        if !err.created_target_ids.is_empty() {
            eprintln!("本次已建立的遠端目標 ID：{}", err.created_target_ids.join("、"));
        }
        if !err.applied.is_empty() {
            eprintln!("已完成的目標：");
            for target in &err.applied {
                eprintln!("  - {} -> {}", target.key, target.local_path.display());
            }
        }
        if let Some(failed) = &err.failed_target {
            eprintln!(
                "失敗目標：{} -> {}{}",
                failed.key,
                failed.local_path.display(),
                failed
                    .remote_target_id
                    .as_deref()
                    .map(|id| format!("（遠端目標 ID：{id}）"))
                    .unwrap_or_default()
            );
        }
        if !err.pending.is_empty() {
            eprintln!("尚未完成：{}", err.pending.join("、"));
        }
        if awaiting {
            eprintln!("已綁定的位置維持等待首次同步，不會上傳部分目標。");
        }
        eprintln!("不會自動刪除已建立的遊戲或遠端目標，也不會開始同步。");
    }
    Err(cli_err)
}

fn print_game_summary(game: &CatalogGame) {
    let mut platforms = game
        .profiles
        .iter()
        .flat_map(|profile| profile.platforms.iter().map(|p| format!("{p:?}").to_ascii_lowercase()))
        .collect::<Vec<_>>();
    platforms.sort();
    platforms.dedup();
    println!(
        "  {} | {} | 引擎：{} | 平台：{} | 別名：{}",
        ui::single_line(&game.id),
        ui::single_line(&game.name),
        game.engine
            .as_deref()
            .map(ui::single_line)
            .unwrap_or_else(|| "無".into()),
        platforms.join(","),
        if game.aliases.is_empty() {
            "無".into()
        } else {
            game.aliases
                .iter()
                .map(|a| ui::single_line(a))
                .collect::<Vec<_>>()
                .join("、")
        }
    );
    for profile in game
        .profiles
        .iter()
        .filter(|p| p.platforms.contains(&Platform::Linux))
    {
        let hint = match profile.base {
            LocationBase::GameRoot => {
                if profile.anchor_path.is_empty() {
                    "anchor 傳遊戲根目錄".to_string()
                } else {
                    format!("anchor 傳遊戲根目錄（自動接上 {}）", ui::single_line(&profile.anchor_path))
                }
            }
            _ => {
                if profile.anchor_path.is_empty() {
                    "anchor 傳存檔資料夾本身".to_string()
                } else {
                    format!("anchor 傳存檔資料夾本身（例：{}）", ui::single_line(&profile.anchor_path))
                }
            }
        };
        println!(
            "    profile: {} | {} | base: {} | {}",
            ui::single_line(&profile.id),
            runtime_label(profile.runtime),
            location_base_label(profile.base),
            hint
        );
    }
}

fn print_suggestion(suggestion: &GameSuggestion) {
    println!(
        "{} / {} ({}) | {} | 建議名稱：{} | 錨點：{}",
        ui::single_line(&suggestion.catalog_id),
        ui::single_line(&suggestion.profile_id),
        runtime_label(suggestion.runtime),
        ui::single_line(&suggestion.catalog_name),
        ui::single_line(&suggestion.suggested_name),
        suggestion.anchor.display()
    );
    if let Some(note) = &suggestion.note {
        println!("  說明：{}", ui::single_line(note));
    }
    if !suggestion.sources.is_empty() {
        println!("  參考來源（僅供核對，CLI 不會自動連線）：");
        for src in &suggestion.sources {
            println!(
                "    - {} | {}（查證：{}）",
                ui::single_line(&src.title),
                ui::single_line(&src.url),
                ui::single_line(&src.verified_at)
            );
        }
    }
    if !suggestion.missing_markers.is_empty() {
        println!("  缺少識別標記：{}", suggestion.missing_markers.join("、"));
    }
    for target in &suggestion.targets {
        println!(
            "  - {} | {} | 可用：{} | 預設勾選：{} | {} 個檔案 / {}{}",
            target.key,
            target.local_path.display(),
            target.available,
            target.selected,
            target.matched_files,
            ui::format_bytes(target.matched_bytes),
            if target.scan_truncated { "（統計已截斷）" } else { "" }
        );
        println!("    include：{}", target.include_patterns.join(", "));
        if !target.exclude_patterns.is_empty() {
            println!("    exclude：{}", target.exclude_patterns.join(", "));
        }
        if !target.overlap_paths.is_empty() {
            let joined = target
                .overlap_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("、");
            println!("    重疊路徑：{joined}");
        }
        for warning in &target.warnings {
            println!("    提醒：{}", ui::single_line(warning));
        }
    }
}

fn runtime_label(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::Native => "native",
        Runtime::Proton => "proton",
    }
}

fn location_base_label(base: LocationBase) -> &'static str {
    match base {
        LocationBase::UserProfile => "user_profile",
        LocationBase::Documents => "documents",
        LocationBase::AppData => "app_data",
        LocationBase::LocalAppData => "local_app_data",
        LocationBase::Home => "home",
        LocationBase::XdgDataHome => "xdg_data_home",
        LocationBase::GameRoot => "game_root",
        LocationBase::ProtonUser => "proton_user",
    }
}

fn source_label(source: CatalogSource) -> &'static str {
    match source {
        CatalogSource::ServerFresh => "自架伺服器最新清單",
        CatalogSource::ServerCache => "自架伺服器本機快取",
        CatalogSource::Builtin => "內建清單",
    }
}

fn fallback_label(reason: CatalogFallbackReason) -> &'static str {
    match reason {
        CatalogFallbackReason::NotLoggedIn => "尚未登入",
        CatalogFallbackReason::Offline => "離線",
        CatalogFallbackReason::ServerUnsupported => "舊版伺服器",
        CatalogFallbackReason::InvalidServerCatalog => "伺服器清單未通過驗證",
        CatalogFallbackReason::ServerError => "伺服器錯誤",
    }
}
