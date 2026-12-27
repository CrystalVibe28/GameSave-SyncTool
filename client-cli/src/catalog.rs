//! Linux CLI 自架遊戲清單：搜尋、偵測預覽、明確確認套用、投稿與本人狀態查詢。
//!
//! 本模組只呼叫 `savehub-core` 已規劃的 `catalog_client`、偵測與確認 API，不重做共用客戶端。
//! 搜尋、偵測與預覽不寫入設定；`--apply` 只建立遊戲與未連結綁定，不會開始首次同步。
//! 不提供遠端審核或匯入。

use std::fs;
use std::path::Path;

use savehub_core::catalog::{CatalogGame, Platform};
use savehub_core::catalog_client::{
    CatalogCache, CatalogCacheScope, CatalogEntriesQuery, CatalogSubmissionsQuery, SubmissionStatus,
    is_server_unsupported, prepare_catalog_submission, MAX_SUBMISSION_BYTES,
};
use savehub_core::confirmation::{ApplyError, ConfirmationDraft};
use savehub_core::detection::{DetectionContext, Detector, local_existing_bindings};
use serde_json::json;

use crate::app::{resolve_game, AppContext};
use crate::cli::{CatalogCommand, CliError};
use crate::paths::resolve_user_path;
use crate::ui;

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
            include_proton,
            offline,
        } => cmd_detect(ctx, &game_roots, &library_roots, include_proton, offline),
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

fn resolve_catalog(ctx: &AppContext, offline: bool, refresh: bool) -> Result<savehub_core::catalog_client::ResolvedCatalog, CliError> {
    let cache = cache(ctx);
    let scope = CatalogCacheScope::from_store(&ctx.engine.store)?;
    let resolved = if offline || !ctx.engine.api.logged_in() {
        cache.load_offline(scope.as_ref())?
    } else {
        cache.sync(&ctx.engine.api, scope.as_ref(), refresh)?
    };
    if !ctx.global.json {
        if let Some(notice) = &resolved.notice {
            eprintln!("{notice}");
        }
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
    if query.chars().count() > 128 {
        return Err(CliError::usage("搜尋關鍵字不可超過 128 個字元"));
    }
    if !offline && ctx.engine.api.logged_in() {
        let platform = match platform {
            Some("windows") => Some(Platform::Windows),
            Some("linux") | None => Some(Platform::Linux),
            Some(_) => None,
        };
        match ctx.engine.api.catalog_entries(&CatalogEntriesQuery {
            query: if query.trim().is_empty() {
                None
            } else {
                Some(query.to_string())
            },
            platform,
            page: Some(page),
            per_page: Some(50),
        }) {
            Ok(page) => {
                if ctx.global.json {
                    return ui::print_json(&json!({
                        "source": "server",
                        "revision": page.revision,
                        "entries": page.entries,
                        "meta": page.meta,
                    }));
                }
                println!(
                    "自架伺服器已核准規則（修訂版 {}，第 {} / {} 頁，共 {} 筆）：",
                    page.revision, page.meta.page, page.meta.total_pages.max(1), page.meta.total
                );
                if page.entries.is_empty() {
                    println!("沒有符合的已核准規則。");
                }
                for entry in page.entries {
                    print_game_summary(&entry.game);
                }
                return Ok(());
            }
            Err(err) if is_server_unsupported(&err) || matches!(err, savehub_core::Error::Network(_)) => {
                if !ctx.global.json {
                    eprintln!("無法向伺服器搜尋清單，改用本機快取或內建清單（{err}）。");
                }
            }
            Err(err) => return Err(err.into()),
        }
    }

    let resolved = resolve_catalog(ctx, true, false)?;
    let hits = resolved.catalog.search(query);
    let filtered: Vec<_> = hits
        .into_iter()
        .filter(|game| match platform {
            Some("windows") => game.profiles.iter().any(|p| p.platforms.contains(&Platform::Windows)),
            Some("linux") | None => game.profiles.iter().any(|p| p.platforms.contains(&Platform::Linux)),
            Some(_) => true,
        })
        .collect();
    if ctx.global.json {
        return ui::print_json(&json!({
            "source": resolved.source,
            "revision": resolved.revision,
            "fallbackReason": resolved.fallback_reason,
            "notice": resolved.notice,
            "games": filtered,
        }));
    }
    println!(
        "本機清單搜尋（{}，修訂版 {}，{} 筆）：",
        source_label(resolved.source),
        resolved.revision,
        filtered.len()
    );
    if filtered.is_empty() {
        println!("沒有符合的規則。");
    }
    for game in filtered {
        print_game_summary(game);
    }
    Ok(())
}

fn cmd_detect(
    ctx: &AppContext,
    game_roots: &[String],
    library_roots: &[String],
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
        println!("警告：{}", warning.message);
    }
    if report.suggestions.is_empty() {
        println!("沒有找到可建議的位置。可改用 `savehub catalog search` 後以 `--anchor` 指定資料夾。");
    }
    for suggestion in &report.suggestions {
        print_suggestion(suggestion);
    }
    println!("若要套用，請使用 `savehub catalog apply <清單 ID> --profile <ID> --anchor <路徑> --confirm --apply`。");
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
    println!("這只是預覽，不會寫入設定。套用請改用 `savehub catalog apply` 並加上 --confirm --apply。");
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
    if !select.is_empty() {
        for target in &mut draft.targets {
            target.selected = select.iter().any(|key| key == &target.key);
        }
    }
    for key in deselect {
        draft.set_target_selected(key, false)?;
    }
    let inspections = draft.inspect(&existing);
    if ctx.global.json {
        if !confirm {
            return ui::print_json(&json!({
                "draft": draft,
                "inspections": inspections,
                "applied": false,
                "requiresConfirm": true,
            }));
        }
    } else {
        print_suggestion(&suggestion);
        println!("草稿遊戲名稱：{}", draft.game_name);
        for item in &inspections {
            println!(
                "  [{}] {} | 可用：{} | 勾選：{} | {} 個檔案 / {}",
                item.key,
                if item.selected { "將套用" } else { "略過" },
                item.available,
                item.selected,
                item.matched_files,
                ui::format_bytes(item.matched_bytes)
            );
            for message in &item.messages {
                println!("    阻擋：{message}");
            }
            for warning in &item.warnings {
                println!("    提醒：{warning}");
            }
        }
    }

    if !confirm {
        return Err(CliError::action_required(
            "尚未確認套用。請核對路徑與規則後加上 --confirm；真正建立與綁定還需要 --apply。",
        ));
    }

    let plan = draft.confirm(&existing)?;
    if !apply {
        if ctx.global.json {
            return ui::print_json(&json!({
                "planToken": plan.plan_token(),
                "gameName": plan.game_name(),
                "targets": plan.targets(),
                "applied": false,
                "requiresApply": true,
            }));
        }
        println!("已確認計劃，尚未建立任何遊戲或目標。計劃 token：{}", plan.plan_token());
        println!("若要寫入設定，請以相同參數加上 --apply。套用後仍不會開始首次同步。");
        return Err(CliError::action_required(
            "已確認但尚未套用。請加上 --apply 才會建立遊戲與未連結綁定。",
        ));
    }

    ctx.require_logged_in()?;
    let existing_game = if let Some(query) = game {
        let resolved = resolve_game(ctx, query)?;
        if resolved.is_archived() {
            return Err(CliError::action_required(format!(
                "遊戲「{}」已封存，不會套用清單規則。請先執行 `savehub game unarchive {}`。",
                resolved.name, resolved.id
            )));
        }
        Some(resolved)
    } else {
        None
    };

    match plan.apply(&ctx.engine, existing_game.as_ref().map(|g| g.id.as_str())) {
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
    ctx.require_logged_in()?;
    let path = resolve_user_path(file).map_err(CliError::usage)?;
    let game = read_submission_game(&path)?;
    let preview = prepare_catalog_submission(&game)?;
    if ctx.global.json {
        if !confirm {
            ui::print_json(&json!({
                "preview": preview,
                "submitted": false,
                "requiresConfirm": true,
            }))?;
            return Err(CliError::action_required(
                "已產生投稿預覽，尚未送出。請核對 JSON 後加上 --confirm。",
            ));
        }
    } else {
        println!("即將送出的投稿內容（{} / {} 位元組）：", preview.byte_len, preview.max_bytes);
        println!("{}", preview.pretty_json);
        for check in &preview.privacy_checks {
            println!("檢查：{check}");
        }
        println!("投稿只含規則 metadata，不含本機絕對路徑、權杖或存檔。送出後狀態為待審。");
    }
    if !confirm {
        return Err(CliError::action_required(
            "已產生投稿預覽，尚未送出。請核對 JSON 後加上 --confirm。",
        ));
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
                    submission.game.id,
                    submission.status.as_str()
                );
                Ok(())
            }
        }
        Err(err) if matches!(err, savehub_core::Error::Network(_)) => Err(CliError::offline(format!(
            "投稿結果不明（{err}）。請先執行 `savehub catalog submissions` 查看本人投稿，再決定是否重送。"
        ))),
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
    let page = ctx.engine.api.my_catalog_submissions(&CatalogSubmissionsQuery {
        status,
        page: Some(page),
        per_page: Some(50),
    })?;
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
        println!(
            "  {} | {} | {} | {}",
            item.id,
            item.game.id,
            item.status.as_str(),
            if item.review_note.is_empty() {
                "無審核備註"
            } else {
                item.review_note.as_str()
            }
        );
    }
    Ok(())
}

fn cmd_submission(ctx: &AppContext, submission_id: &str) -> Result<(), CliError> {
    ctx.require_logged_in()?;
    let item = ctx.engine.api.my_catalog_submission(submission_id)?;
    if ctx.global.json {
        return ui::print_json(&item);
    }
    println!("投稿 ID：{}", item.id);
    println!("規則：{} ({})", item.game.name, item.game.id);
    println!("狀態：{}", item.status.as_str());
    if !item.review_note.is_empty() {
        println!("審核備註：{}", item.review_note);
    }
    Ok(())
}

fn preview_suggestion(
    ctx: &AppContext,
    catalog_id: &str,
    profile: Option<&str>,
    anchor: &str,
    offline: bool,
) -> Result<savehub_core::detection::GameSuggestion, CliError> {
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

fn read_submission_game(path: &Path) -> Result<CatalogGame, CliError> {
    let meta = fs::metadata(path).map_err(|e| CliError::general(format!("無法讀取投稿檔 {}：{e}", path.display())))?;
    if meta.len() > MAX_SUBMISSION_BYTES as u64 {
        return Err(CliError::usage("投稿檔超過 256 KiB 上限"));
    }
    let text = fs::read_to_string(path)
        .map_err(|e| CliError::general(format!("無法讀取投稿檔 {}：{e}", path.display())))?;
    serde_json::from_str(&text).map_err(|e| CliError::usage(format!("投稿檔不是合法的 CatalogGame JSON：{e}")))
}

fn report_apply_error(ctx: &AppContext, err: ApplyError) -> Result<(), CliError> {
    let unknown = matches!(
        err.stage,
        savehub_core::confirmation::ApplyStage::CreateGame | savehub_core::confirmation::ApplyStage::CreateTarget
    ) && matches!(err.source, savehub_core::Error::Network(_) | savehub_core::Error::Api { status: 500..=599, .. });
    let awaiting = err
        .game_id
        .as_ref()
        .and_then(|id| ctx.engine.store.game(id).ok())
        .map(|row| row.awaiting_start)
        .unwrap_or(false);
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
            "error": err.source.to_string(),
            "exitCode": if unknown { 4 } else { 1 },
        }))?;
    } else {
        eprintln!("套用清單規則未完成（階段：{:?}）：{}", err.stage, err.source);
        if unknown {
            eprintln!("建立請求可能已送達伺服器，結果不明。請先查看遊戲與目標清單，不要直接重建。");
        }
        if let Some(game_id) = &err.game_id {
            eprintln!("遊戲 ID：{game_id}");
        }
        if !err.applied.is_empty() {
            eprintln!("已完成的目標：");
            for target in &err.applied {
                eprintln!("  - {} -> {}", target.key, target.local_path.display());
            }
        }
        if !err.pending.is_empty() {
            eprintln!("尚未完成：{}", err.pending.join("、"));
        }
        if awaiting {
            eprintln!("已綁定的位置維持等待首次同步，不會上傳部分目標。");
        }
        eprintln!("不會自動刪除已建立的遊戲或遠端目標，也不會開始同步。");
    }
    let message = if unknown {
        format!("套用清單規則的結果不明：{}", err.source)
    } else {
        format!("套用清單規則失敗：{}", err.source)
    };
    let mut cli_err = if unknown {
        CliError::offline(message)
    } else {
        CliError::general(message)
    };
    if ctx.global.json {
        cli_err = cli_err.with_json_emitted();
    }
    Err(cli_err)
}

fn print_game_summary(game: &CatalogGame) {
    let platforms = game
        .profiles
        .iter()
        .flat_map(|profile| profile.platforms.iter().map(|p| format!("{p:?}").to_ascii_lowercase()))
        .collect::<Vec<_>>();
    let mut platforms = platforms;
    platforms.sort();
    platforms.dedup();
    println!(
        "  {} | {} | 引擎：{} | 平台：{} | 別名：{}",
        game.id,
        game.name,
        game.engine.as_deref().unwrap_or("無"),
        platforms.join(","),
        if game.aliases.is_empty() {
            "無".into()
        } else {
            game.aliases.join("、")
        }
    );
}

fn print_suggestion(suggestion: &savehub_core::detection::GameSuggestion) {
    println!(
        "{} / {} | {} | 建議名稱：{} | 錨點：{}",
        suggestion.catalog_id,
        suggestion.profile_id,
        suggestion.catalog_name,
        suggestion.suggested_name,
        suggestion.anchor.display()
    );
    if let Some(note) = &suggestion.note {
        println!("  說明：{note}");
    }
    if !suggestion.missing_markers.is_empty() {
        println!("  缺少識別標記：{}", suggestion.missing_markers.join("、"));
    }
    for target in &suggestion.targets {
        println!(
            "  - {} | {} | 可用：{} | 預設勾選：{} | {} 個檔案 / {}",
            target.key,
            target.local_path.display(),
            target.available,
            target.selected,
            target.matched_files,
            ui::format_bytes(target.matched_bytes)
        );
        println!("    include：{}", target.include_patterns.join(", "));
        if !target.exclude_patterns.is_empty() {
            println!("    exclude：{}", target.exclude_patterns.join(", "));
        }
        for warning in &target.warnings {
            println!("    提醒：{warning}");
        }
    }
}

fn source_label(source: savehub_core::catalog_client::CatalogSource) -> &'static str {
    match source {
        savehub_core::catalog_client::CatalogSource::ServerFresh => "自架伺服器最新清單",
        savehub_core::catalog_client::CatalogSource::ServerCache => "自架伺服器本機快取",
        savehub_core::catalog_client::CatalogSource::Builtin => "內建清單",
    }
}

fn fallback_label(reason: savehub_core::catalog_client::CatalogFallbackReason) -> &'static str {
    match reason {
        savehub_core::catalog_client::CatalogFallbackReason::NotLoggedIn => "尚未登入",
        savehub_core::catalog_client::CatalogFallbackReason::Offline => "離線",
        savehub_core::catalog_client::CatalogFallbackReason::ServerUnsupported => "舊版伺服器",
        savehub_core::catalog_client::CatalogFallbackReason::InvalidServerCatalog => "伺服器清單未通過驗證",
        savehub_core::catalog_client::CatalogFallbackReason::ServerError => "伺服器錯誤",
    }
}
