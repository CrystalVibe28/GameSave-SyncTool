import "./catalog.css";
import { api, type Game, type Kind } from "./api";
import {
  catalogApi,
  type ApplyFailureView,
  type ApplyReport,
  type ApplyStage,
  type CatalogDetectView,
  type CatalogGame,
  type CatalogSearchItem,
  type CatalogSearchView,
  type CatalogSource,
  type CatalogSubmission,
  type CatalogSubmissionPage,
  type CatalogSummary,
  type ConfirmationDraft,
  type ConfirmedPlanView,
  type DraftInspectionView,
  type DraftTarget,
  type EntryKind,
  type GameSuggestion,
  type LocationBase,
  type Platform,
  type RuleProfile,
  type Runtime,
  type SourceKind,
  type SourceReference,
  type SubmissionPreview,
  type SubmissionStatus,
  type TargetInspection,
  type TargetTemplate,
} from "./catalog_api";
import { h, replaceKeepingFocus, size, time } from "./dom";

export interface CatalogControllerHooks {
  getGames: () => Game[];
  refreshApp: () => Promise<void>;
  openGame: (gameId: string) => void;
}

export interface CatalogController {
  mount: (container: HTMLElement) => void;
  reset: () => void;
}

const SOURCE_LABELS: Record<CatalogSource, string> = {
  server_fresh: "自架伺服器最新清單",
  server_cache: "自架伺服器本機快取",
  builtin: "內建清單（離線／舊版伺服器回退）",
};

const LOCATION_BASE_LABELS: Record<LocationBase, string> = {
  user_profile: "Windows 使用者目錄（USERPROFILE）",
  documents: "Windows 文件（Documents）",
  app_data: "Windows AppData\\Roaming",
  local_app_data: "Windows AppData\\Local",
  home: "Linux 家目錄（HOME）",
  xdg_data_home: "Linux XDG_DATA_HOME",
  game_root: "遊戲安裝目錄（game_root）",
  proton_user: "Linux Steam Proton prefix",
};

const SOURCE_KIND_LABELS: Record<SourceKind, string> = {
  official_support: "官方支援文件",
  official_wiki: "官方 Wiki",
  official_forum: "官方論壇",
  official_store: "官方商店說明",
  runtime_source: "執行環境／引擎原始碼",
  community_reference: "社群公開參考",
};

const APPLY_STAGE_LABELS: Record<ApplyStage, string> = {
  validate: "套用前驗證",
  list_existing_targets: "讀取既有遊戲同步目標",
  create_game: "建立遊戲",
  create_target: "建立遠端同步目標",
  update_rules: "寫入 include / exclude 規則",
  bind_target: "綁定本機存檔路徑",
};

/** 由核心的 `awaitingStart` 狀態保證，不是只靠這段提示。 */
function firstSyncNotice(isNew: boolean): HTMLElement {
  return h(
    "div",
    {},
    h("strong", {}, "套用後不會開始同步"),
    h(
      "p",
      {},
      `到這款遊戲按「檢視並開始首次同步」，看過每個位置會上傳或下載什麼之後，才由你開始。${
        isNew ? "" : "在那之前，這款遊戲在這台電腦上原有的位置也會暫停同步；自動同步設定不會改變。"
      }`,
    ),
  );
}

const SUBMISSION_STATUS_LABELS: Record<SubmissionStatus, string> = {
  pending: "待審核",
  approved: "已核准",
  rejected: "已駁回",
};

function todayIsoDate(): string {
  const now = new Date();
  const y = now.getFullYear();
  const m = String(now.getMonth() + 1).padStart(2, "0");
  const d = String(now.getDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

function splitLines(raw: string): string[] {
  return raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

function slugifyName(name: string): string {
  return name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);
}

function folderBaseName(pathText: string): string {
  const normalized = pathText.replace(/[\\/]+$/, "");
  const parts = normalized.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? "";
}

/** 手動選資料夾時該選哪一層；必須與 core 的 `preview_anchor` 一致。 */
function pickHint(profile: RuleProfile): string {
  if (profile.base === "game_root") return "手動選擇時請選遊戲安裝資料夾本身，會自動接上相對基準路徑。";
  return profile.anchorPath
    ? `手動選擇時請選「${folderBaseName(profile.anchorPath)}」這一層資料夾本身，不要選它的上層。`
    : `手動選擇時請直接選對應「${LOCATION_BASE_LABELS[profile.base]}」的資料夾本身。`;
}

function matchText(info: TargetInspection): string {
  if (!info.available) return "路徑目前不可用，無法統計";
  return `${info.matchedFiles} 個符合檔案（${size(info.matchedBytes)}）${info.scanTruncated ? "，已達掃描上限，僅供參考" : ""}`;
}

function renderSourcesList(sources: SourceReference[]): HTMLElement {
  return h(
    "ul",
    { class: "catalog-checks" },
    ...sources.map((src) =>
      h(
        "li",
        {},
        `${src.title}（${SOURCE_KIND_LABELS[src.kind]}，核實於 ${src.verifiedAt}）— `,
        h("code", {}, src.url),
      ),
    ),
  );
}

function draftFromSuggestion(suggestion: GameSuggestion): ConfirmationDraft {
  let initialName = suggestion.suggestedName;
  if (suggestion.entryKind === "engine" && initialName === suggestion.catalogName) {
    const pickedName = folderBaseName(suggestion.anchor);
    if (pickedName) initialName = pickedName;
  }
  return {
    catalogId: suggestion.catalogId,
    catalogRevision: suggestion.catalogRevision,
    gameName: initialName,
    targets: suggestion.targets.map((t) => ({
      key: t.key,
      kind: t.kind,
      localPath: t.localPath,
      includePatterns: [...t.includePatterns],
      excludePatterns: [...t.excludePatterns],
      selected: t.selected,
    })),
  };
}

function defaultSubmissionGame(): CatalogGame {
  return {
    id: "",
    name: "",
    aliases: [],
    engine: undefined,
    kind: "game",
    steamAppId: undefined,
    sources: [
      {
        url: "https://",
        title: "",
        kind: "community_reference",
        verifiedAt: todayIsoDate(),
      },
    ],
    profiles: [
      {
        id: "windows-default",
        platforms: ["windows"],
        runtime: "native",
        base: "documents",
        anchorPath: "",
        markers: [],
        installDirNames: [],
        targets: [
          {
            key: "save",
            kind: "directory",
            relativePath: "",
            includePatterns: ["**/*"],
            excludePatterns: [],
          },
        ],
        note: undefined,
      },
    ],
  };
}

/**
 * 開啟「預覽 → 編輯草稿與即時檢查 → 明確最終確認 → 安全套用」對話框。
 * 不會跳過確認直接套用，也不會靜默覆寫既有目標。回傳對話框，登出時由呼叫端關閉。
 */
function openApplyDialog(
  suggestion: GameSuggestion,
  hooks: CatalogControllerHooks,
): HTMLDialogElement {
  const dialog = h("dialog", {
    class: "catalog-dialog",
    "aria-labelledby": "catalog-apply-title",
  });
  const body = h("div", { class: "catalog-view" });
  dialog.append(body);
  document.body.append(dialog);

  let draft: ConfirmationDraft = draftFromSuggestion(suggestion);
  let mode: "new" | "existing" = "new";
  let existingGameId: string | null = null;
  let inspection: DraftInspectionView | null = null;
  let inspectError = "";
  let inspectSeq = 0;
  /** 保留輸入中的原文；檢查完成重建畫面時，尚未打完的空行不會消失。 */
  const patternText = new Map(
    draft.targets.map((t) => [t.key, { include: t.includePatterns.join("\n"), exclude: t.excludePatterns.join("\n") }]),
  );

  let confirmedPlan: ConfirmedPlanView | null = null;
  let applyReport: ApplyReport | null = null;
  let applyFailure: ApplyFailureView | null = null;
  let actionError = "";
  let busy = false;

  const closeDialog = () => dialog.close();

  dialog.addEventListener("cancel", (event) => {
    if (busy) event.preventDefault();
  });
  let closed = false;
  dialog.addEventListener("close", () => {
    closed = true;
    inspectSeq++;
    // 不論由按鈕或 Esc 關閉，未套用的確認計劃都要作廢
    if (confirmedPlan) void catalogApi.discardPlan(confirmedPlan.token).catch(() => {});
    dialog.remove();
  });

  /** 已修改但尚未重新統計的目標；不可繼續顯示修改前的檔案數。 */
  const staleKeys = new Set<string>();

  // 開始時不重建畫面，否則編輯後直接按按鈕會點不到；確認時後端會重新檢查草稿
  const runInspect = async () => {
    const seq = ++inspectSeq;
    try {
      const res = await catalogApi.inspectDraft(draft, mode === "existing" ? existingGameId : null);
      if (seq !== inspectSeq) return;
      inspection = res;
      staleKeys.clear();
      inspectError = "";
    } catch (e) {
      if (seq !== inspectSeq) return;
      inspection = null;
      inspectError = String(e);
    }
    if (!busy) renderStage();
  };

  /** 換了套用對象，先前的檢查結果不再適用。 */
  const changeDestination = () => {
    inspection = null;
    actionError = "";
    renderStage();
    void runInspect();
  };

  const renderDraftStage = () => {
    const games = hooks.getGames();
    const isGameArchived = (g: Game) => g.archivedAt !== null || g.status?.state === "archived";
    const availableGames = games.filter((g) => !isGameArchived(g));
    if (mode === "existing" && !existingGameId && availableGames.length > 0) {
      existingGameId = availableGames[0].id;
      draft.gameName = availableGames[0].name;
    }
    const inspectMap = new Map((inspection?.targets ?? []).map((t) => [t.key, t]));

    const destRadios = h(
      "div",
      { class: "catalog-inline-radios" },
      h(
        "label",
        {},
        h("input", {
          type: "radio",
          name: "apply-dest",
          checked: mode === "new",
          change: () => {
            mode = "new";
            existingGameId = null;
            changeDestination();
          },
        }),
        "建立新遊戲",
      ),
      h(
        "label",
        {},
        h("input", {
          type: "radio",
          name: "apply-dest",
          checked: mode === "existing",
          disabled: availableGames.length === 0,
          change: () => {
            mode = "existing";
            existingGameId = availableGames[0]?.id ?? null;
            if (availableGames[0]) draft.gameName = availableGames[0].name;
            changeDestination();
          },
        }),
        availableGames.length > 0
          ? "加入既有遊戲（不覆寫既有目標）"
          : games.length > 0
            ? "加入既有遊戲（現有遊戲皆已封存）"
            : "加入既有遊戲（目前尚無既有遊戲）",
      ),
    );

    let destField: HTMLElement;
    if (mode === "new") {
      const nameInput = h("input", {
        type: "text",
        value: draft.gameName,
        maxlength: 128,
        required: true,
        input: (e) => {
          draft.gameName = (e.target as HTMLInputElement).value;
        },
        change: () => {
          void runInspect();
        },
      });
      destField = h("label", {}, "新遊戲名稱", nameInput);
    } else {
      const select = h(
        "select",
        {
          change: (e) => {
            const val = (e.target as HTMLSelectElement).value;
            existingGameId = val || null;
            const found = games.find((g) => g.id === val);
            if (found) draft.gameName = found.name;
            changeDestination();
          },
        },
        // 剛建立的遊戲可能還沒出現在清單，仍要顯示正確的套用對象
        existingGameId !== null &&
          !games.some((g) => g.id === existingGameId) &&
          h("option", { value: existingGameId }, draft.gameName),
        ...games.map((g) =>
          h(
            "option",
            { value: g.id, disabled: isGameArchived(g) },
            isGameArchived(g) ? `${g.name}（已封存，不可套用）` : g.name,
          ),
        ),
      );
      select.value = existingGameId ?? "";
      destField = h(
        "label",
        {},
        "選擇既有遊戲（若有同名同步目標 key、已封存、本機還原保留或衝突／待復原狀態，將拒絕套用且絕不覆寫）",
        select,
      );
    }

    const targetCards = draft.targets.map((target: DraftTarget) => {
      const info = inspectMap.get(target.key);
      const text = patternText.get(target.key)!;
      const hasMessages = (info?.messages.length ?? 0) > 0;
      const staleText = "已修改，尚未重新統計（離開欄位或按「重新檢查」後更新）";
      const stale = staleKeys.has(target.key);
      const stats = h(
        "span",
        { class: "quiet" },
        stale ? staleText : info ? matchText(info) : inspectError ? "無法統計" : "統計中…",
      );
      const warnings =
        !stale && info && info.warnings.length > 0
          ? h("ul", { class: "catalog-checks" }, ...info.warnings.map((w) => h("li", {}, w)))
          : null;
      const markEdited = () => {
        staleKeys.add(target.key);
        // 進行中的檢查用的是修改前的內容，結果作廢
        inspectSeq++;
        stats.textContent = staleText;
        warnings?.remove();
      };

      const pathInput = h("input", {
        type: "text",
        value: target.localPath,
        spellcheck: "false",
        input: (e) => {
          target.localPath = (e.target as HTMLInputElement).value;
          markEdited();
        },
        change: () => {
          target.localPath = target.localPath.trim();
          void runInspect();
        },
      });
      const browseBtn = h(
        "button",
        {
          type: "button",
          click: async () => {
            try {
              const picked = await api.pickPath(target.kind);
              if (!picked) return;
              target.localPath = picked;
              markEdited();
              actionError = "";
            } catch (e) {
              actionError = String(e);
            }
            renderStage();
            void runInspect();
          },
        },
        "瀏覽…",
      );

      const includeArea = h(
        "textarea",
        {
          rows: 3,
          spellcheck: "false",
          input: (e) => {
            text.include = (e.target as HTMLTextAreaElement).value;
            target.includePatterns = splitLines(text.include);
            markEdited();
          },
          change: () => void runInspect(),
        },
        text.include,
      );
      const excludeArea = h(
        "textarea",
        {
          rows: 2,
          spellcheck: "false",
          input: (e) => {
            text.exclude = (e.target as HTMLTextAreaElement).value;
            target.excludePatterns = splitLines(text.exclude);
            markEdited();
          },
          change: () => void runInspect(),
        },
        text.exclude,
      );

      return h(
        "div",
        { class: hasMessages && target.selected ? "catalog-draft-target has-error" : "catalog-draft-target" },
        h(
          "div",
          { class: "catalog-card-head" },
          h(
            "label",
            { class: "check" },
            h("input", {
              type: "checkbox",
              checked: target.selected,
              change: (e) => {
                target.selected = (e.target as HTMLInputElement).checked;
                void runInspect();
              },
            }),
            h("strong", {}, `${target.key}（${target.kind === "directory" ? "資料夾" : "單一檔案"}）`),
          ),
          stats,
        ),
        h("div", { class: "field" }, h("label", {}, "本機存檔路徑", pathInput), browseBtn),
        h(
          "div",
          { class: "catalog-grid-2" },
          h("label", {}, "includePatterns（每行一條，不可為空）", includeArea),
          h("label", {}, "excludePatterns（每行一條，選填）", excludeArea),
        ),
        warnings,
        info && info.messages.length > 0 && h("ul", { class: "catalog-checks error" }, ...info.messages.map((m) => h("li", {}, m))),
        info &&
          info.overlapPaths.length > 0 &&
          h("p", { class: "error" }, `重疊的既有本機綁定：${info.overlapPaths.join("、")}`),
      );
    });

    const proceedBtn = h(
      "button",
      {
        type: "button",
        class: "primary",
        disabled: busy || !inspection?.canConfirm,
        click: async () => {
          busy = true;
          actionError = "";
          renderStage();
          try {
            const targetGameId = mode === "existing" ? existingGameId : null;
            const targetGameName =
              mode === "existing" ? (hooks.getGames().find((g) => g.id === existingGameId)?.name ?? null) : null;
            const plan = await catalogApi.confirmDraft(draft, targetGameId, targetGameName);
            // 等待期間已登出並關閉對話框，計劃不可留著
            if (closed) void catalogApi.discardPlan(plan.token).catch(() => {});
            else confirmedPlan = plan;
          } catch (e) {
            actionError = String(e);
          } finally {
            busy = false;
            renderStage();
          }
        },
      },
      busy ? "鎖定確認中…" : "下一步：檢視最終確認",
    );

    replaceKeepingFocus(
      body,
      h("h1", { id: "catalog-apply-title" }, `預覽與調整規則：${suggestion.catalogName}`),
      h(
        "div",
        { class: "catalog-banner warn" },
        h(
          "p",
          {},
          "此步驟只做本機預覽與檢查，尚未建立遊戲或同步目標，也不會上傳、下載或覆寫任何遊戲存檔。",
        ),
        h(
          "p",
          { class: "quiet" },
          `來源規則：${suggestion.catalogId}（修訂版 #${suggestion.catalogRevision}，profile：${suggestion.profileId}）｜預覽基準目錄：${suggestion.anchor}`,
        ),
        suggestion.missingMarkers.length > 0 &&
          h("p", { class: "error" }, `缺少識別標記：${suggestion.missingMarkers.join("、")}（請務必核對下方路徑是否正確）`),
        suggestion.note && h("p", { class: "quiet" }, `規則備註：${suggestion.note}`),
      ),
      suggestion.sources.length > 0 &&
        h("details", {}, h("summary", {}, `查看公開規則出處（${suggestion.sources.length} 筆，僅供查核，不會自動抓取）`), renderSourcesList(suggestion.sources)),
      destRadios,
      destField,
      inspectError && h("p", { role: "alert", class: "error" }, inspectError),
      inspection &&
        inspection.gameWarnings.length > 0 &&
        h(
          "div",
          { class: "catalog-banner warn" },
          h("strong", {}, "套用前檢查提醒"),
          h("ul", { class: "catalog-checks" }, ...inspection.gameWarnings.map((w) => h("li", {}, w))),
        ),
      h("div", { class: "catalog-list" }, ...targetCards),
      actionError && h("p", { role: "alert", class: "error" }, actionError),
      h(
        "div",
        { class: "actions" },
        h("button", { type: "button", disabled: busy, click: closeDialog }, "取消"),
        h("button", { type: "button", disabled: busy, click: () => void runInspect() }, "重新檢查"),
        proceedBtn,
      ),
    );
  };

  const renderConfirmStage = (plan: ConfirmedPlanView) => {
    const destDesc = plan.existingGameId
      ? `將新同步目標加入既有遊戲「${plan.existingGameName ?? plan.gameName}」（絕不覆寫既有目標與規則）`
      : `將建立新遊戲「${plan.gameName}」`;

    const backBtn = h(
      "button",
      {
        type: "button",
        disabled: busy,
        click: () => {
          const token = plan.token;
          confirmedPlan = null;
          actionError = "";
          void catalogApi.discardPlan(token).catch(() => {});
          renderStage();
        },
      },
      "返回修改草稿",
    );

    const applyBtn = h(
      "button",
      {
        type: "button",
        class: "primary",
        disabled: busy,
        click: async () => {
          busy = true;
          actionError = "";
          renderStage();
          try {
            const outcome = await catalogApi.applyPlan(plan.token);
            if (closed) return;
            confirmedPlan = null;
            if (outcome.ok && outcome.report) {
              applyReport = outcome.report;
              await hooks.refreshApp();
            } else if (outcome.failure) {
              applyFailure = outcome.failure;
              if (outcome.failure.partial || outcome.failure.uncertain) {
                await hooks.refreshApp();
              }
            } else {
              actionError = "套用結果異常，請回到遊戲清單確認目前狀態。";
            }
          } catch (e) {
            if (closed) return;
            confirmedPlan = null;
            actionError = String(e);
          } finally {
            busy = false;
            if (!closed) renderStage();
          }
        },
      },
      busy ? "正在套用…" : "確認並套用規則",
    );

    replaceKeepingFocus(
      body,
      h("h1", { id: "catalog-apply-title" }, "最終確認：套用遊戲存檔規則"),
      h(
        "div",
        { class: "catalog-banner warn" },
        h("strong", {}, destDesc),
        h(
          "p",
          {},
          "套用只會建立同步目標、寫入規則並記錄本機路徑，不會改寫存檔。",
        ),
        firstSyncNotice(!plan.existingGameId),
      ),
      h(
        "ul",
        { class: "catalog-list" },
        ...plan.targets.map((t) => {
          const info = plan.inspections.find((i) => i.key === t.key);
          return h(
            "li",
            { class: "catalog-card" },
            h("strong", {}, `${t.key}（${t.kind === "directory" ? "資料夾" : "單一檔案"}）`),
            h("p", {}, `本機路徑：${t.localPath}`),
            info && h("p", {}, `目前內容：${matchText(info)}`),
            info && info.warnings.length > 0 && h("ul", { class: "catalog-checks error" }, ...info.warnings.map((w) => h("li", {}, w))),
            h("p", { class: "quiet" }, `include：${t.includePatterns.join(", ")}`),
            t.excludePatterns.length > 0 && h("p", { class: "quiet" }, `exclude：${t.excludePatterns.join(", ")}`),
          );
        }),
      ),
      actionError && h("p", { role: "alert", class: "error" }, actionError),
      h("div", { class: "actions" }, h("button", { type: "button", disabled: busy, click: closeDialog }, "取消"), backBtn, applyBtn),
    );
  };

  const renderSuccessStage = (report: ApplyReport) => {
    replaceKeepingFocus(
      body,
      h("h1", { id: "catalog-apply-title" }, "已套用遊戲規則"),
      h(
        "div",
        { class: "catalog-banner" },
        h(
          "p",
          {},
          report.createdGame
            ? `已建立新遊戲並綁定 ${report.applied.length} 個同步目標。`
            : `已將 ${report.applied.length} 個新同步目標加入既有遊戲，原本的目標與規則保持不變。`,
        ),
        firstSyncNotice(report.createdGame),
      ),
      h(
        "ul",
        { class: "catalog-checks" },
        ...report.applied.map((item) => h("li", {}, `${item.key} → ${item.localPath}`)),
      ),
      h(
        "div",
        { class: "actions" },
        h("button", { type: "button", click: closeDialog }, "留在清單"),
        h(
          "button",
          {
            type: "button",
            class: "primary",
            click: () => {
              const gid = report.gameId;
              closeDialog();
              hooks.openGame(gid);
            },
          },
          "前往該遊戲開始首次同步",
        ),
      ),
    );
  };

  const renderFailureStage = (failure: ApplyFailureView) => {
    const stageText = APPLY_STAGE_LABELS[failure.stage];
    const appliedKeys = new Set(failure.applied.map((item) => item.key));
    const createdFailedKey = failure.failedTarget?.remoteTargetId ? failure.failedTarget.key : null;
    const retryablePendingKeys = failure.pending.filter((k) => !appliedKeys.has(k) && k !== createdFailedKey);

    const actions: HTMLElement[] = [h("button", { type: "button", click: closeDialog }, "關閉")];

    if (!failure.partial) {
      actions.push(
        h(
          "button",
          {
            type: "button",
            class: "primary",
            click: () => {
              applyFailure = null;
              renderStage();
              void runInspect();
            },
          },
          failure.uncertain ? "返回草稿重新檢查" : "返回修改草稿",
        ),
      );
    } else {
      if (failure.gameId && retryablePendingKeys.length > 0) {
        actions.push(
          h(
            "button",
            {
              type: "button",
              click: () => {
                // 僅保留尚未在遠端建立的目標，並改以既有遊戲模式回到草稿重新檢查與確認
                const retrySet = new Set(retryablePendingKeys);
                mode = "existing";
                existingGameId = failure.gameId;
                for (const t of draft.targets) {
                  t.selected = retrySet.has(t.key);
                }
                applyFailure = null;
                renderStage();
                void runInspect();
              },
            },
            `僅保留剩餘 ${retryablePendingKeys.length} 個未建立目標繼續編輯`,
          ),
        );
      }
      if (failure.gameId) {
        const gid = failure.gameId;
        actions.push(
          h(
            "button",
            {
              type: "button",
              class: "primary",
              click: () => {
                closeDialog();
                hooks.openGame(gid);
              },
            },
            "前往該遊戲檢查與處理",
          ),
        );
      }
    }

    replaceKeepingFocus(
      body,
      h("h1", { id: "catalog-apply-title" }, failure.partial ? "只套用了一部分" : failure.uncertain ? "套用結果不明" : "套用失敗"),
      h(
        "div",
        { class: "catalog-banner warn" },
        h("strong", {}, `失敗階段：${stageText}`),
        h("p", { class: "error" }, failure.message),
        failure.partial
          ? h(
              "p",
              {},
              "系統不會自動刪除已建立的遊戲或目標，也不會覆寫任何存檔。請檢視下方已完成與未完成項目，前往該遊戲補齊或僅針對未建立的目標重新確認。",
            )
          : !failure.uncertain
            ? h("p", {}, "伺服器與本機都沒有變更。")
            : failure.stage === "create_game"
              ? h("p", {}, "沒有收到伺服器的明確回應，本機沒有變更，但伺服器可能已建立同名的空遊戲。重試前請先看左側清單，有的話改選「加入既有遊戲」。")
              : h("p", {}, "沒有收到伺服器的明確回應，本機沒有變更，但伺服器可能已建立下方的目標。返回草稿會重新比對；若顯示已有同名 key，請到該遊戲的「存檔位置」設定。"),
        failure.awaitingStart &&
          h("p", {}, "為避免只上傳部分目標，這款遊戲的所有位置都已暫停同步，也不會自動恢復。補齊後請到該遊戲按「檢視並開始首次同步」。"),
      ),
      failure.applied.length > 0 &&
        h(
          "div",
          { class: "catalog-card" },
          h("strong", {}, `已成功建立並綁定的目標（${failure.applied.length} 項）`),
          h("ul", { class: "catalog-checks" }, ...failure.applied.map((a) => h("li", {}, `${a.key} → ${a.localPath}`))),
        ),
      failure.failedTarget &&
        h(
          "div",
          { class: "catalog-card danger" },
          h("strong", {}, `發生失敗的目標：${failure.failedTarget.key}`),
          h("p", {}, `本機路徑：${failure.failedTarget.localPath}`),
          failure.failedTarget.remoteTargetId
            ? h(
                "p",
                { class: "quiet" },
                `此目標已在伺服器建立（ID：${failure.failedTarget.remoteTargetId}），但後續規則寫入或本機綁定失敗；請前往該遊戲的「存檔位置」手動設定位置與規則，勿重複建立同名 key。`,
              )
            : h(
                "p",
                { class: "quiet" },
                failure.uncertain
                  ? "沒有收到伺服器建立此目標的確認。重試時若提示已有同名 key，代表它其實已建立，請到該遊戲的「存檔位置」設定。"
                  : "此目標沒有建立，原因見上方訊息。",
              ),
        ),
      failure.pending.length > 0 &&
        h("p", { class: "quiet" }, `尚未完成的目標 key：${failure.pending.join("、")}`),
      h("div", { class: "actions" }, ...actions),
    );
  };

  const renderStage = () => {
    if (applyReport) {
      renderSuccessStage(applyReport);
    } else if (applyFailure) {
      renderFailureStage(applyFailure);
    } else if (confirmedPlan) {
      renderConfirmStage(confirmedPlan);
    } else {
      renderDraftStage();
    }
  };

  dialog.showModal();
  renderStage();
  void runInspect();
  return dialog;
}

export function createCatalogController(hooks: CatalogControllerHooks): CatalogController {
  const root = h("div", { class: "catalog-view" });
  let initialized = false;
  /** 每次登出遞增，用來辨認先前帳號的回應。 */
  let account = 0;
  let activeTab: "browse" | "submit" = "browse";

  // 清單與搜尋狀態
  let summary: CatalogSummary | null = null;
  let syncing = false;
  let syncError = "";

  let searchQuery = "";
  let onlyCurrentPlatform = true;
  let searchResult: CatalogSearchView | null = null;
  let searching = false;
  let searchError = "";

  // 自動偵測狀態
  let gameRoots: string[] = [];
  let libraryRoots: string[] = [];
  let detectResult: CatalogDetectView | null = null;
  let detecting = false;
  let detectError = "";

  // 投稿與我的投稿狀態
  let subGame: CatalogGame = defaultSubmissionGame();
  let subPreview: SubmissionPreview | null = null;
  let subPreviewError = "";
  let subSubmitError = "";
  let subSubmitSuccess = "";
  let subBusy = false;

  let previewPanel: HTMLElement | null = null;
  let applyDialog: HTMLDialogElement | null = null;

  let mySubFilter: SubmissionStatus | null = null;
  let mySubs: CatalogSubmissionPage | null = null;
  let mySubsLoading = false;
  let mySubsError = "";

  /** 表單一改，先前的預覽就不可送出；直接移除以免重建表單而打斷輸入。 */
  const invalidateSubPreview = () => {
    subPreview = null;
    subPreviewError = "";
    subSubmitError = "";
    previewPanel?.remove();
  };

  /** 執行載入並更新畫面；登出後，先前帳號的回應不可寫回。 */
  const load = async <T>(work: () => Promise<T>, done: (value: T) => void, failed: (message: string) => void) => {
    const from = account;
    renderView();
    let update: () => void;
    try {
      const value = await work();
      update = () => done(value);
    } catch (e) {
      update = () => failed(String(e));
    }
    if (from !== account) return;
    update();
    renderView();
  };

  const doSync = async (force = false) => {
    syncing = true;
    syncError = "";
    await load(
      () => catalogApi.sync(force),
      (value) => {
        syncing = false;
        summary = value;
      },
      (message) => {
        syncing = false;
        syncError = message;
      },
    );
  };

  const doSearch = async (page = 1) => {
    if (searching) return;
    searching = true;
    searchError = "";
    await load(
      () => catalogApi.search(searchQuery, onlyCurrentPlatform, page, 20),
      (value) => {
        searching = false;
        searchResult = value;
        // 搜尋時發現伺服器清單已更新，上方顯示的來源與修訂版也要跟上
        if (value.mode === "server" && summary && value.revision !== summary.revision && !syncing) void doSync();
      },
      (message) => {
        searching = false;
        searchError = message;
      },
    );
  };

  const doDetect = async () => {
    detecting = true;
    detectError = "";
    await load(
      () => catalogApi.detect(gameRoots, libraryRoots),
      (value) => {
        detecting = false;
        detectResult = value;
      },
      (message) => {
        detecting = false;
        detectError = message;
      },
    );
  };

  const doLoadMySubmissions = async (page = 1) => {
    mySubsLoading = true;
    mySubsError = "";
    await load(
      () => catalogApi.mySubmissions(mySubFilter, page, 20),
      (value) => {
        mySubsLoading = false;
        mySubs = value;
      },
      (message) => {
        mySubsLoading = false;
        mySubs = null;
        mySubsError = message;
      },
    );
  };

  const previewRuleProfile = async (game: CatalogGame, profile: RuleProfile, pickCustomDir: boolean) => {
    const from = account;
    searchError = "";
    try {
      let anchor: string | null = null;
      if (pickCustomDir) {
        anchor = await api.pickPath("directory");
        if (!anchor || from !== account) return;
      }
      const suggestion = await catalogApi.previewAnchor(game.id, profile.id, anchor);
      if (from !== account) return;
      applyDialog = openApplyDialog(suggestion, hooks);
    } catch (e) {
      if (from !== account) return;
      searchError = String(e);
      renderView();
    }
  };

  const renderStatusBanner = (): HTMLElement => {
    const sourceText = summary ? SOURCE_LABELS[summary.source] : "尚未載入";
    const metaText = summary
      ? `修訂版 #${summary.revision}｜共 ${summary.gameCount} 筆規則｜平台：${summary.platform === "windows" ? "Windows" : "Linux"}`
      : "正在讀取自架清單或本機快取…";
    const isFallback = Boolean(summary?.fallbackReason || summary?.notice || syncError);

    return h(
      "section",
      { class: isFallback ? "catalog-banner warn" : "catalog-banner" },
      h(
        "div",
        { class: "catalog-banner-head" },
        h(
          "div",
          {},
          h("strong", {}, sourceText),
          h("p", { class: "quiet" }, metaText),
        ),
        h(
          "div",
          { class: "actions" },
          h(
            "button",
            {
              type: "button",
              disabled: syncing,
              click: async () => {
                const from = account;
                await doSync(true);
                if (from === account && activeTab === "browse") await doSearch(1);
              },
            },
            syncing ? "同步中…" : "重新整理清單",
          ),
        ),
      ),
      summary?.notice && h("p", {}, summary.notice),
      syncError && h("p", { role: "alert", class: "error" }, syncError),
      h(
        "p",
        { class: "hint" },
        "快取依目前伺服器與帳號獨立隔離，離線或舊版伺服器會安全保留快取或內建清單。管理員審核與匯入更新僅能由 NAS 本機執行 savehub-api catalog CLI。",
      ),
    );
  };

  const renderDetectSection = (): HTMLElement => {
    const addRoot = async (target: "game" | "library") => {
      const from = account;
      try {
        const picked = await api.pickPath("directory");
        const list = target === "game" ? gameRoots : libraryRoots;
        if (!picked || from !== account || list.includes(picked)) return;
        list.push(picked);
      } catch (e) {
        if (from !== account) return;
        detectError = String(e);
      }
      renderView();
    };

    const renderChips = (list: string[], emptyText: string) =>
      list.length > 0
        ? h(
            "div",
            { class: "catalog-root-chips" },
            ...list.map((p, idx) =>
              h(
                "span",
                { class: "catalog-chip" },
                p,
                h(
                  "button",
                  {
                    type: "button",
                    "aria-label": `移除 ${p}`,
                    click: () => {
                      list.splice(idx, 1);
                      renderView();
                    },
                  },
                  "×",
                ),
              ),
            ),
          )
        : h("p", { class: "quiet" }, emptyText);

    const suggestionsNode = (() => {
      if (!detectResult) {
        return h("p", { class: "quiet" }, "按下「掃描本機候選」會以唯讀方式檢查 Windows 常見存檔目錄、Steam 遊戲庫與你加入的資料夾，並列出候選清單供預覽。");
      }
      const { report } = detectResult;
      const nodes: (Node | false)[] = [];
      if (report.warnings.length > 0) {
        nodes.push(
          h(
            "div",
            { class: "catalog-banner warn" },
            h("strong", {}, `偵測警告（${report.warnings.length}）`),
            h(
              "ul",
              { class: "catalog-checks" },
              ...report.warnings.map((w) => h("li", {}, w.path ? `${w.path}：${w.message}` : w.message)),
            ),
          ),
        );
      }
      if (report.suggestions.length === 0) {
        nodes.push(h("p", { class: "quiet" }, "目前在已授權範圍內沒有自動偵測到符合規則的遊戲存檔。你可以加入遊戲資料夾重新掃描，或直接從下方搜尋清單手動預覽。"));
      } else {
        nodes.push(
          h(
            "div",
            { class: "catalog-list" },
            ...report.suggestions.map((sug) =>
              h(
                "article",
                { class: "catalog-card candidate" },
                h(
                  "div",
                  { class: "catalog-card-head" },
                  h(
                    "div",
                    {},
                    h("span", { class: "catalog-badge pending" }, "自動偵測候選（尚未套用）"),
                    " ",
                    h("strong", {}, sug.suggestedName),
                    sug.suggestedName !== sug.catalogName && h("span", { class: "quiet" }, `（規則：${sug.catalogName}）`),
                  ),
                  h(
                    "button",
                    {
                      type: "button",
                      class: "primary",
                      click: () => {
                        applyDialog = openApplyDialog(sug, hooks);
                      },
                    },
                    "預覽並確認套用…",
                  ),
                ),
                h("p", { class: "quiet" }, `基準位置：${sug.anchor}｜profile：${sug.profileId}｜已比對標記：${sug.matchedMarkers.length ? sug.matchedMarkers.join("、") : "無特定標記"}`),
                sug.note && h("p", { class: "quiet" }, `備註：${sug.note}`),
                h(
                  "ul",
                  { class: "catalog-checks" },
                  ...sug.targets.map((t) =>
                    h(
                      "li",
                      {},
                      `${t.key}（${t.kind === "directory" ? "資料夾" : "檔案"}）：${t.localPath} — ${
                        t.available ? `${t.matchedFiles} 個檔案，${size(t.matchedBytes)}` : "路徑目前不可用"
                      }`,
                      t.warnings.length > 0 && h("span", { class: "error" }, `（${t.warnings.join("；")}）`),
                    ),
                  ),
                ),
              ),
            ),
          ),
        );
      }
      return h("div", { class: "catalog-list" }, ...nodes);
    })();

    return h(
      "section",
      { class: "catalog-card" },
      h(
        "div",
        { class: "catalog-card-head" },
        h("h2", {}, "自動偵測本機存檔候選（唯讀）"),
        h(
          "button",
          {
            type: "button",
            class: "primary",
            disabled: detecting,
            click: () => void doDetect(),
          },
          detecting ? "掃描中…" : "掃描本機候選",
        ),
      ),
      h(
        "div",
        { class: "catalog-grid-2" },
        h(
          "div",
          {},
          h(
            "div",
            { class: "catalog-card-head" },
            h("strong", {}, "額外指定遊戲資料夾"),
            h("button", { type: "button", click: () => void addRoot("game") }, "加入資料夾…"),
          ),
          renderChips(gameRoots, "尚未指定額外遊戲資料夾"),
        ),
        h(
          "div",
          {},
          h(
            "div",
            { class: "catalog-card-head" },
            h("strong", {}, "額外遊戲庫父資料夾（只掃一層）"),
            h("button", { type: "button", click: () => void addRoot("library") }, "加入遊戲庫…"),
          ),
          renderChips(libraryRoots, "預設已包含 Steam 遊戲庫與常見 Windows 使用者目錄"),
        ),
      ),
      detectError && h("p", { role: "alert", class: "error" }, detectError),
      suggestionsNode,
    );
  };

  const renderSearchSection = (): HTMLElement => {
    const currentPlatform: Platform = summary?.platform ?? "windows";
    const queryInput = h("input", {
      type: "search",
      "aria-label": "搜尋遊戲規則",
      value: searchQuery,
      maxlength: 128,
      placeholder: "搜尋遊戲名稱、別名、slug 或引擎（例如 Witcher、RPGMZ、Terraria）",
      input: (e) => {
        searchQuery = (e.target as HTMLInputElement).value;
      },
    });
    const platformOnlyCheck = h("input", {
      type: "checkbox",
      checked: onlyCurrentPlatform,
      disabled: searching,
      change: (e) => {
        onlyCurrentPlatform = (e.target as HTMLInputElement).checked;
        void doSearch(1);
      },
    });
    const searchForm = h(
      "form",
      { class: "catalog-search-bar" },
      queryInput,
      h("label", { class: "check" }, platformOnlyCheck, "只顯示此平台適用規則"),
      h("button", { type: "submit", class: "primary", disabled: searching }, searching ? "搜尋中…" : "搜尋"),
    );
    searchForm.addEventListener("submit", (event) => {
      event.preventDefault();
      void doSearch(1);
    });

    const renderGameCard = (item: CatalogSearchItem): HTMLElement => {
      const g = item.game;
      const profileNodes = g.profiles.map((profile) => {
        const usableHere = profile.platforms.includes(currentPlatform) && profile.runtime !== "proton";
        const canDefaultPreview = usableHere && profile.base !== "game_root" && profile.base !== "proton_user";

        return h(
          "div",
          { class: "catalog-profile-row" },
          h(
            "div",
            { class: "catalog-card-head" },
            h(
              "div",
              { class: "catalog-meta-row" },
              h("strong", {}, profile.id),
              h("span", { class: "catalog-badge" }, profile.platforms.join(" / ")),
              h("span", { class: "catalog-badge" }, LOCATION_BASE_LABELS[profile.base]),
              profile.runtime === "proton" && h("span", { class: "catalog-badge" }, "Proton"),
            ),
            usableHere
              ? h(
                  "div",
                  { class: "actions" },
                  canDefaultPreview &&
                    h(
                      "button",
                      {
                        type: "button",
                        class: "primary",
                        click: () => void previewRuleProfile(g, profile, false),
                      },
                      "預覽預設位置",
                    ),
                  h(
                    "button",
                    {
                      type: "button",
                      class: canDefaultPreview ? undefined : "primary",
                      click: () => void previewRuleProfile(g, profile, true),
                    },
                    profile.base === "game_root" ? "選擇遊戲資料夾並預覽…" : "選擇存檔資料夾並預覽…",
                  ),
                )
              : h("span", { class: "quiet" }, "此規則不適用於目前平台"),
          ),
          profile.anchorPath && h("p", { class: "quiet" }, `相對基準路徑：${profile.anchorPath}`),
          usableHere && h("p", { class: "hint" }, pickHint(profile)),
          profile.markers.length > 0 && h("p", { class: "quiet" }, `識別標記：${profile.markers.join("、")}`),
          profile.note && h("p", { class: "quiet" }, `說明：${profile.note}`),
          h(
            "ul",
            { class: "catalog-checks" },
            ...profile.targets.map((t) =>
              h(
                "li",
                {},
                `${t.key}（${t.kind === "directory" ? "資料夾" : "檔案"}）：${t.relativePath || "（基準目錄本身）"}｜include: ${t.includePatterns.join(", ")}${
                  t.excludePatterns.length ? `｜exclude: ${t.excludePatterns.join(", ")}` : ""
                }`,
              ),
            ),
          ),
        );
      });

      return h(
        "article",
        { class: "catalog-card" },
        h(
          "div",
          { class: "catalog-card-head" },
          h(
            "div",
            { class: "catalog-meta-row" },
            h("strong", {}, g.name),
            h("code", {}, g.id),
            h("span", { class: "catalog-badge" }, g.kind === "engine" ? "引擎通用規則" : "遊戲規則"),
            g.engine && h("span", { class: "quiet" }, `引擎：${g.engine}`),
            g.steamAppId !== undefined && h("span", { class: "quiet" }, `Steam AppID：${g.steamAppId}`),
          ),
          item.entryVersion !== null && h("span", { class: "quiet" }, `規則版本 v${item.entryVersion}`),
        ),
        g.aliases.length > 0 && h("p", { class: "quiet" }, `別名：${g.aliases.join("、")}`),
        h("div", { class: "catalog-sub-list" }, ...profileNodes),
        g.sources.length > 0 &&
          h("details", {}, h("summary", {}, `公開來源（${g.sources.length} 筆）`), renderSourcesList(g.sources)),
      );
    };

    const resultNodes: (Node | false)[] = [];
    if (searchResult) {
      resultNodes.push(
        h(
          "p",
          { class: "quiet" },
          `${searchResult.mode === "server" ? "線上自架伺服器搜尋" : "本機快取／內建清單搜尋"}（修訂版 #${searchResult.revision}），共 ${searchResult.meta.total} 筆結果`,
        ),
      );
      if (searchResult.notice) {
        resultNodes.push(h("p", { class: "hint" }, searchResult.notice));
      }
      if (searchResult.items.length === 0) {
        resultNodes.push(h("p", { class: "quiet" }, "沒有符合條件的已核准規則。你可以切換到「投稿新規則與我的投稿」提交規則給 NAS 管理者審核。"));
      } else {
        resultNodes.push(h("div", { class: "catalog-list" }, ...searchResult.items.map(renderGameCard)));
      }
      if (searchResult.meta.totalPages > 1) {
        resultNodes.push(
          h(
            "div",
            { class: "actions" },
            h(
              "button",
              {
                type: "button",
                disabled: searching || searchResult.meta.page <= 1,
                click: () => void doSearch(searchResult!.meta.page - 1),
              },
              "上一頁",
            ),
            h("span", { class: "quiet" }, `第 ${searchResult.meta.page} / ${searchResult.meta.totalPages} 頁`),
            h(
              "button",
              {
                type: "button",
                disabled: searching || searchResult.meta.page >= searchResult.meta.totalPages,
                click: () => void doSearch(searchResult!.meta.page + 1),
              },
              "下一頁",
            ),
          ),
        );
      }
    }

    return h(
      "section",
      { class: "catalog-card" },
      h("h2", {}, "搜尋已核准遊戲規則"),
      searchForm,
      searchError && h("p", { role: "alert", class: "error" }, searchError),
      ...resultNodes,
    );
  };

  const renderSubmissionTab = (): HTMLElement => {
    const games = hooks.getGames();

    const prefillSelect = h(
      "select",
      { "aria-label": "帶入既有遊戲的規則" },
      h("option", { value: "" }, "選擇既有遊戲（僅帶入名稱與 include / exclude 規則，絕不帶入本機路徑）…"),
      ...games.map((g) => h("option", { value: g.id }, g.name)),
    );
    const prefillBtn = h(
      "button",
      {
        type: "button",
        disabled: games.length === 0,
        click: async () => {
          const gid = prefillSelect.value;
          const found = hooks.getGames().find((g) => g.id === gid);
          if (!found) return;
          const from = account;
          try {
            const remoteTargets = await api.targets(found.id);
            if (from !== account || !hooks.getGames().some(g => g.id === gid)) return;
            subGame.name = found.name;
            if (!subGame.id) subGame.id = slugifyName(found.name);
            if (remoteTargets.length > 0 && subGame.profiles.length > 0) {
              subGame.profiles[0].targets = remoteTargets.map((t) => ({
                key: t.key,
                kind: t.kind,
                // 嚴禁複製 t.path（本機絕對路徑），保持空白由使用者填入可攜式相對路徑
                relativePath: "",
                includePatterns: t.includePatterns.length ? [...t.includePatterns] : ["**/*"],
                excludePatterns: [...t.excludePatterns],
              }));
            }
            invalidateSubPreview();
            renderView();
          } catch (e) {
            if (from !== account) return;
            subPreviewError = String(e);
            renderView();
          }
        },
      },
      "帶入規則結構",
    );

    const kindSelect = h(
      "select",
      {
        change: (e) => {
          subGame.kind = (e.target as HTMLSelectElement).value as EntryKind;
          invalidateSubPreview();
        },
      },
      h("option", { value: "game" }, "單一遊戲（game）"),
      h("option", { value: "engine" }, "遊戲引擎通用規則（engine）"),
    );
    kindSelect.value = subGame.kind;

    const sourceRows = subGame.sources.map((src, idx) => {
      const srcKindSelect = h(
        "select",
        {
          change: (e) => {
            src.kind = (e.target as HTMLSelectElement).value as SourceKind;
            invalidateSubPreview();
          },
        },
        ...(Object.entries(SOURCE_KIND_LABELS) as [SourceKind, string][]).map(([k, label]) =>
          h("option", { value: k }, label),
        ),
      );
      srcKindSelect.value = src.kind;
      return h(
        "div",
        { class: "catalog-form-block" },
        h(
          "div",
          { class: "catalog-card-head" },
          h("strong", {}, `公開來源 #${idx + 1}`),
          subGame.sources.length > 1 &&
            h(
              "button",
              {
                type: "button",
                click: () => {
                  subGame.sources.splice(idx, 1);
                  invalidateSubPreview();
                  renderView();
                },
              },
              "移除來源",
            ),
        ),
        h(
          "div",
          { class: "catalog-grid-2" },
          h(
            "label",
            {},
            "來源網址（必須為 https://，不可含帳密）",
            h("input", {
              type: "url",
              value: src.url,
              spellcheck: "false",
              input: (e) => {
                src.url = (e.target as HTMLInputElement).value;
                invalidateSubPreview();
              },
            }),
          ),
          h(
            "label",
            {},
            "來源標題",
            h("input", {
              type: "text",
              value: src.title,
              maxlength: 200,
              input: (e) => {
                src.title = (e.target as HTMLInputElement).value;
                invalidateSubPreview();
              },
            }),
          ),
          h("label", {}, "來源類型", srcKindSelect),
          h(
            "label",
            {},
            "核實日期（YYYY-MM-DD）",
            h("input", {
              type: "text",
              value: src.verifiedAt,
              placeholder: "2026-12-27",
              input: (e) => {
                src.verifiedAt = (e.target as HTMLInputElement).value;
                invalidateSubPreview();
              },
            }),
          ),
        ),
      );
    });

    const profileRows = subGame.profiles.map((prof, pIdx) => {
      const runtimeSelect = h(
        "select",
        {
          change: (e) => {
            prof.runtime = (e.target as HTMLSelectElement).value as Runtime;
            invalidateSubPreview();
          },
        },
        h("option", { value: "native" }, "native（一般本機）"),
        h("option", { value: "proton" }, "proton（Linux Steam Proton）"),
      );
      runtimeSelect.value = prof.runtime;

      const baseSelect = h(
        "select",
        {
          change: (e) => {
            prof.base = (e.target as HTMLSelectElement).value as LocationBase;
            invalidateSubPreview();
          },
        },
        ...(Object.entries(LOCATION_BASE_LABELS) as [LocationBase, string][]).map(([k, label]) =>
          h("option", { value: k }, label),
        ),
      );
      baseSelect.value = prof.base;

      const togglePlatform = (platform: Platform, checked: boolean) => {
        const next = new Set<Platform>(prof.platforms);
        if (checked) next.add(platform);
        else next.delete(platform);
        prof.platforms = (["windows", "linux"] as Platform[]).filter((p) => next.has(p));
        invalidateSubPreview();
      };

      const targetRows = prof.targets.map((target: TargetTemplate, tIdx: number) => {
        const tKindSelect = h(
          "select",
          {
            change: (e) => {
              target.kind = (e.target as HTMLSelectElement).value as Kind;
              invalidateSubPreview();
            },
          },
          h("option", { value: "directory" }, "資料夾（directory）"),
          h("option", { value: "file" }, "單一檔案（file）"),
        );
        tKindSelect.value = target.kind;

        return h(
          "div",
          { class: "catalog-draft-target" },
          h(
            "div",
            { class: "catalog-card-head" },
            h("strong", {}, `同步目標 #${tIdx + 1}`),
            prof.targets.length > 1 &&
              h(
                "button",
                {
                  type: "button",
                  click: () => {
                    prof.targets.splice(tIdx, 1);
                    invalidateSubPreview();
                    renderView();
                  },
                },
                "移除目標",
              ),
          ),
          h(
            "div",
            { class: "catalog-grid-2" },
            h(
              "label",
              {},
              "目標 key（小寫英數字、_、-）",
              h("input", {
                type: "text",
                value: target.key,
                spellcheck: "false",
                input: (e) => {
                  target.key = (e.target as HTMLInputElement).value;
                  invalidateSubPreview();
                },
              }),
            ),
            h("label", {}, "類型", tKindSelect),
          ),
          h(
            "label",
            {},
            "相對路徑 relativePath（POSIX `/` 分隔，資料夾可留空代表基準目錄本身，嚴禁絕對路徑或反斜線）",
            h("input", {
              type: "text",
              value: target.relativePath,
              placeholder: "例如 Saves 或 www/save",
              spellcheck: "false",
              input: (e) => {
                target.relativePath = (e.target as HTMLInputElement).value;
                invalidateSubPreview();
              },
            }),
          ),
          h(
            "div",
            { class: "catalog-grid-2" },
            h(
              "label",
              {},
              "includePatterns（每行一條，全涵蓋請填 **/*）",
              h(
                "textarea",
                {
                  rows: 3,
                  spellcheck: "false",
                  input: (e) => {
                    target.includePatterns = splitLines((e.target as HTMLTextAreaElement).value);
                    invalidateSubPreview();
                  },
                },
                target.includePatterns.join("\n"),
              ),
            ),
            h(
              "label",
              {},
              "excludePatterns（每行一條，選填）",
              h(
                "textarea",
                {
                  rows: 3,
                  spellcheck: "false",
                  input: (e) => {
                    target.excludePatterns = splitLines((e.target as HTMLTextAreaElement).value);
                    invalidateSubPreview();
                  },
                },
                target.excludePatterns.join("\n"),
              ),
            ),
          ),
        );
      });

      return h(
        "div",
        { class: "catalog-form-block" },
        h(
          "div",
          { class: "catalog-card-head" },
          h("strong", {}, `偵測規則 Profile #${pIdx + 1}`),
          subGame.profiles.length > 1 &&
            h(
              "button",
              {
                type: "button",
                click: () => {
                  subGame.profiles.splice(pIdx, 1);
                  invalidateSubPreview();
                  renderView();
                },
              },
              "移除 Profile",
            ),
        ),
        h(
          "div",
          { class: "catalog-grid-2" },
          h(
            "label",
            {},
            "Profile ID（slug，例如 windows-docs）",
            h("input", {
              type: "text",
              value: prof.id,
              spellcheck: "false",
              input: (e) => {
                prof.id = (e.target as HTMLInputElement).value;
                invalidateSubPreview();
              },
            }),
          ),
          h("label", {}, "執行環境 runtime", runtimeSelect),
          h("label", {}, "平台基底 base（勿填絕對路徑）", baseSelect),
          h(
            "label",
            {},
            "相對於 base 的 anchorPath（可空，使用 / 分隔）",
            h("input", {
              type: "text",
              value: prof.anchorPath,
              placeholder: "例如 My Games/Terraria",
              spellcheck: "false",
              input: (e) => {
                prof.anchorPath = (e.target as HTMLInputElement).value;
                invalidateSubPreview();
              },
            }),
          ),
        ),
        h(
          "div",
          { class: "catalog-inline-radios" },
          h("span", {}, "適用平台："),
          h(
            "label",
            {},
            h("input", {
              type: "checkbox",
              checked: prof.platforms.includes("windows"),
              change: (e) => togglePlatform("windows", (e.target as HTMLInputElement).checked),
            }),
            "Windows",
          ),
          h(
            "label",
            {},
            h("input", {
              type: "checkbox",
              checked: prof.platforms.includes("linux"),
              change: (e) => togglePlatform("linux", (e.target as HTMLInputElement).checked),
            }),
            "Linux",
          ),
        ),
        h(
          "div",
          { class: "catalog-grid-2" },
          h(
            "label",
            {},
            "識別標記 markers（每行一個相對路徑，選填）",
            h(
              "textarea",
              {
                rows: 2,
                spellcheck: "false",
                placeholder: "例如 www/js/rpg_core.js",
                input: (e) => {
                  prof.markers = splitLines((e.target as HTMLTextAreaElement).value);
                  invalidateSubPreview();
                },
              },
              prof.markers.join("\n"),
            ),
          ),
          h(
            "label",
            {},
            "Steam 安裝資料夾名稱 installDirNames（僅 game_root 可填，每行一個）",
            h(
              "textarea",
              {
                rows: 2,
                spellcheck: "false",
                input: (e) => {
                  prof.installDirNames = splitLines((e.target as HTMLTextAreaElement).value);
                  invalidateSubPreview();
                },
              },
              prof.installDirNames.join("\n"),
            ),
          ),
        ),
        h(
          "label",
          {},
          "備註 note（選填，勿包含個人路徑或帳密）",
          h("input", {
            type: "text",
            value: prof.note ?? "",
            maxlength: 512,
            input: (e) => {
              const v = (e.target as HTMLInputElement).value;
              prof.note = v.trim() ? v : undefined;
              invalidateSubPreview();
            },
          }),
        ),
        ...targetRows,
        h(
          "div",
          { class: "actions start" },
          h(
            "button",
            {
              type: "button",
              click: () => {
                prof.targets.push({
                  key: `target_${prof.targets.length + 1}`,
                  kind: "directory",
                  relativePath: "",
                  includePatterns: ["**/*"],
                  excludePatterns: [],
                });
                invalidateSubPreview();
                renderView();
              },
            },
            "新增同步目標",
          ),
        ),
      );
    });

    const slugInput = h("input", {
      type: "text",
      value: subGame.id,
      maxlength: 64,
      spellcheck: "false",
      placeholder: "例如 hollow-knight",
      input: (e) => {
        subGame.id = (e.target as HTMLInputElement).value;
        invalidateSubPreview();
      },
    });

    previewPanel = subPreview
      ? h(
          "div",
          { class: "catalog-banner" },
          h("strong", {}, `投稿預覽已通過本機安全檢查（${subPreview.byteLen} / ${subPreview.maxBytes} bytes）`),
          h("ul", { class: "catalog-checks" }, ...subPreview.privacyChecks.map((c) => h("li", {}, c))),
          h(
            "p",
            { class: "hint" },
            "送出後狀態固定為「待審核（pending）」，不會立即進入搜尋清單；須由 NAS 管理者於本機執行 savehub-api catalog approve 後才會生效。",
          ),
          h("pre", { class: "catalog-code" }, subPreview.prettyJson),
          h(
            "div",
            { class: "actions" },
            h(
              "button",
              {
                type: "button",
                class: "primary",
                disabled: subBusy,
                click: () => {
                  if (!subPreview) return;
                  const { game } = subPreview;
                  subBusy = true;
                  subSubmitError = "";
                  subSubmitSuccess = "";
                  void load(
                    () => catalogApi.submitGame(game),
                    (created) => {
                      subBusy = false;
                      subPreview = null;
                      subSubmitSuccess = `投稿已送出（ID：${created.id}，目前狀態：待審核）。請等待 NAS 管理者透過本機 CLI 審核。`;
                      void doLoadMySubmissions(1);
                    },
                    (message) => {
                      subBusy = false;
                      subSubmitError = message;
                    },
                  );
                },
              },
              subBusy ? "送出中…" : "確認送出待審投稿",
            ),
          ),
        )
      : null;

    const statusSelect = h(
      "select",
      {
        "aria-label": "投稿狀態",
        disabled: mySubsLoading,
        change: (e) => {
          const val = (e.target as HTMLSelectElement).value;
          mySubFilter = val ? (val as SubmissionStatus) : null;
          void doLoadMySubmissions(1);
        },
      },
      h("option", { value: "" }, "全部狀態"),
      h("option", { value: "pending" }, "待審核（pending）"),
      h("option", { value: "approved" }, "已核准（approved）"),
      h("option", { value: "rejected" }, "已駁回（rejected）"),
    );
    statusSelect.value = mySubFilter ?? "";

    const mySubsBody: (Node | false)[] = [];
    if (mySubsError) {
      mySubsBody.push(h("p", { role: "alert", class: "error" }, mySubsError));
    } else if (!mySubs) {
      mySubsBody.push(h("p", { class: "quiet" }, mySubsLoading ? "載入本人投稿中…" : "尚無投稿紀錄。"));
    } else if (mySubs.submissions.length === 0) {
      mySubsBody.push(h("p", { class: "quiet" }, "目前篩選條件下沒有你的投稿紀錄。"));
    } else {
      mySubsBody.push(
        h(
          "div",
          { class: "catalog-list" },
          ...mySubs.submissions.map((sub: CatalogSubmission) =>
            h(
              "article",
              { class: "catalog-card" },
              h(
                "div",
                { class: "catalog-card-head" },
                h(
                  "div",
                  { class: "catalog-meta-row" },
                  h("strong", {}, sub.game.name),
                  h("code", {}, sub.game.id),
                  h("span", { class: `catalog-badge ${sub.status}` }, SUBMISSION_STATUS_LABELS[sub.status]),
                ),
                h("span", { class: "quiet" }, `投稿時間：${time(sub.createdAt)}`),
              ),
              sub.reviewedAt && h("p", { class: "quiet" }, `審核時間：${time(sub.reviewedAt)}`),
              sub.reviewNote &&
                h(
                  "p",
                  { class: sub.status === "rejected" ? "error" : "quiet" },
                  `${sub.status === "rejected" ? "駁回原因" : "審核備註"}：${sub.reviewNote}`,
                ),
              sub.catalogEntryId && h("p", { class: "quiet" }, `已對應已核准規則 ID：${sub.catalogEntryId}`),
              h(
                "details",
                {},
                h("summary", {}, `檢視送出內容（${sub.game.profiles.length} 個 profile）`),
                h("pre", { class: "catalog-code" }, JSON.stringify(sub.game, null, 2)),
              ),
            ),
          ),
        ),
      );
      if (mySubs.meta.totalPages > 1) {
        mySubsBody.push(
          h(
            "div",
            { class: "actions" },
            h(
              "button",
              {
                type: "button",
                disabled: mySubsLoading || mySubs.meta.page <= 1,
                click: () => void doLoadMySubmissions(mySubs!.meta.page - 1),
              },
              "上一頁",
            ),
            h("span", { class: "quiet" }, `第 ${mySubs.meta.page} / ${mySubs.meta.totalPages} 頁`),
            h(
              "button",
              {
                type: "button",
                disabled: mySubsLoading || mySubs.meta.page >= mySubs.meta.totalPages,
                click: () => void doLoadMySubmissions(mySubs!.meta.page + 1),
              },
              "下一頁",
            ),
          ),
        );
      }
    }

    return h(
      "div",
      { class: "catalog-view" },
      h(
        "section",
        { class: "catalog-card" },
        h("h2", {}, "投稿新規則（待 NAS 管理者審核）"),
        h(
          "div",
          { class: "catalog-banner warn" },
          h(
            "p",
            {},
            "投稿只送出純文字規則 metadata，不會讀取或上傳任何遊戲存檔。送出前會在本機拒絕常見格式的絕對路徑（例如 C:\\Users\\...、/home/...）、環境變數、可執行檔與疑似憑證字樣，但無法辨識相對路徑、說明或網址中的個人名稱，請自行看過預覽再送出。",
          ),
          h(
            "p",
            { class: "quiet" },
            "依 ADR-018，本介面不提供管理員審核或匯入按鈕；審核與清單匯入僅能由 NAS 管理者在本機透過 savehub-api catalog CLI 執行。",
          ),
        ),
        games.length > 0 && h("div", { class: "field" }, prefillSelect, prefillBtn),
        h(
          "div",
          { class: "catalog-grid-2" },
          h(
            "label",
            {},
            "遊戲或引擎名稱",
            h("input", {
              type: "text",
              value: subGame.name,
              maxlength: 128,
              input: (e) => {
                subGame.name = (e.target as HTMLInputElement).value;
                invalidateSubPreview();
              },
            }),
          ),
          h(
            "div",
            { class: "field" },
            h("label", {}, "清單 ID（slug，小寫英數字與 -）", slugInput),
            h(
              "button",
              {
                type: "button",
                click: () => {
                  const generated = slugifyName(subGame.name);
                  if (generated) {
                    subGame.id = generated;
                    slugInput.value = generated;
                    invalidateSubPreview();
                  }
                },
              },
              "由名稱產生",
            ),
          ),
          h("label", {}, "條目類型", kindSelect),
          h(
            "label",
            {},
            "遊戲引擎（選填）",
            h("input", {
              type: "text",
              value: subGame.engine ?? "",
              maxlength: 64,
              input: (e) => {
                const v = (e.target as HTMLInputElement).value;
                subGame.engine = v.trim() ? v : undefined;
                invalidateSubPreview();
              },
            }),
          ),
          h(
            "label",
            {},
            "Steam AppID（選填，Proton 規則必填）",
            h("input", {
              type: "number",
              min: 1,
              value: subGame.steamAppId ?? "",
              input: (e) => {
                const raw = (e.target as HTMLInputElement).value.trim();
                const parsed = raw ? Number(raw) : NaN;
                subGame.steamAppId = Number.isInteger(parsed) && parsed > 0 ? parsed : undefined;
                invalidateSubPreview();
              },
            }),
          ),
        ),
        h(
          "label",
          {},
          "遊戲別名 aliases（每行一個，選填）",
          h(
            "textarea",
            {
              rows: 2,
              input: (e) => {
                subGame.aliases = splitLines((e.target as HTMLTextAreaElement).value);
                invalidateSubPreview();
              },
            },
            subGame.aliases.join("\n"),
          ),
        ),
        ...sourceRows,
        h(
          "div",
          { class: "actions start" },
          h(
            "button",
            {
              type: "button",
              click: () => {
                subGame.sources.push({
                  url: "https://",
                  title: "",
                  kind: "community_reference",
                  verifiedAt: todayIsoDate(),
                });
                invalidateSubPreview();
                renderView();
              },
            },
            "新增公開來源",
          ),
        ),
        ...profileRows,
        h(
          "div",
          { class: "actions start" },
          h(
            "button",
            {
              type: "button",
              click: () => {
                subGame.profiles.push({
                  id: `profile-${subGame.profiles.length + 1}`,
                  platforms: ["windows"],
                  runtime: "native",
                  base: "documents",
                  anchorPath: "",
                  markers: [],
                  installDirNames: [],
                  targets: [
                    {
                      key: "save",
                      kind: "directory",
                      relativePath: "",
                      includePatterns: ["**/*"],
                      excludePatterns: [],
                    },
                  ],
                  note: undefined,
                });
                invalidateSubPreview();
                renderView();
              },
            },
            "新增偵測 Profile",
          ),
        ),
        subPreviewError && h("p", { role: "alert", class: "error" }, subPreviewError),
        subSubmitError && h("p", { role: "alert", class: "error" }, subSubmitError),
        subSubmitSuccess && h("p", { role: "status" }, subSubmitSuccess),
        h(
          "div",
          { class: "actions start" },
          h(
            "button",
            {
              type: "button",
              class: "primary",
              disabled: subBusy,
              click: () => {
                invalidateSubPreview();
                subBusy = true;
                subSubmitSuccess = "";
                void load(
                  () => catalogApi.previewSubmission(subGame),
                  (value) => {
                    subBusy = false;
                    subPreview = value;
                  },
                  (message) => {
                    subBusy = false;
                    subPreviewError = message;
                  },
                );
              },
            },
            "預覽並檢查投稿內容",
          ),
          h(
            "button",
            {
              type: "button",
              disabled: subBusy,
              click: () => {
                subGame = defaultSubmissionGame();
                subSubmitSuccess = "";
                invalidateSubPreview();
                renderView();
              },
            },
            "重設表單",
          ),
        ),
        previewPanel,
      ),
      h(
        "section",
        { class: "catalog-card" },
        h(
          "div",
          { class: "catalog-card-head" },
          h("h2", {}, "我的投稿紀錄"),
          h(
            "div",
            { class: "actions" },
            statusSelect,
            h(
              "button",
              {
                type: "button",
                disabled: mySubsLoading,
                click: () => void doLoadMySubmissions(1),
              },
              mySubsLoading ? "載入中…" : "重新整理",
            ),
          ),
        ),
        h("p", { class: "quiet" }, "這裡只顯示你目前登入帳號的投稿狀態與管理者審核備註；不包含其他使用者的投稿。"),
        ...mySubsBody,
      ),
    );
  };

  const renderView = () => {
    const tabs = h(
      "div",
      { class: "catalog-tabs", role: "group", "aria-label": "清單功能" },
      h(
        "button",
        {
          type: "button",
          "aria-pressed": activeTab === "browse" ? "true" : "false",
          click: () => {
            activeTab = "browse";
            renderView();
          },
        },
        "自動偵測與搜尋套用",
      ),
      h(
        "button",
        {
          type: "button",
          "aria-pressed": activeTab === "submit" ? "true" : "false",
          click: () => {
            activeTab = "submit";
            renderView();
            if (!mySubs && !mySubsLoading) void doLoadMySubmissions(1);
          },
        },
        "投稿新規則與我的投稿",
      ),
    );

    replaceKeepingFocus(
      root,
      h("h1", {}, "遊戲規則清單"),
      renderStatusBanner(),
      tabs,
      activeTab === "browse"
        ? h("div", { class: "catalog-view" }, renderDetectSection(), renderSearchSection())
        : renderSubmissionTab(),
    );
  };

  return {
    mount(container: HTMLElement) {
      if (!root.isConnected) {
        container.replaceChildren(root);
        renderView();
      }
      if (!initialized) {
        initialized = true;
        void (async () => {
          const from = account;
          await doSync(false);
          if (from === account) await doSearch(1);
        })();
      }
    },
    reset() {
      account++;
      applyDialog?.close();
      applyDialog = null;
      initialized = false;
      onlyCurrentPlatform = true;
      gameRoots = [];
      libraryRoots = [];
      syncing = false;
      searching = false;
      detecting = false;
      mySubsLoading = false;
      subBusy = false;
      summary = null;
      syncError = "";
      searchQuery = "";
      searchResult = null;
      searchError = "";
      detectResult = null;
      detectError = "";
      mySubFilter = null;
      subGame = defaultSubmissionGame();
      subPreview = null;
      subPreviewError = "";
      subSubmitError = "";
      subSubmitSuccess = "";
      mySubs = null;
      mySubsError = "";
      activeTab = "browse";
    },
  };
}
