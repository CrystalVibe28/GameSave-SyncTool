import { listen } from "@tauri-apps/api/event";
import { api, backupMatchLabel, backgroundLimit, filterGames, setupTargets, localSummary, retentionCandidates, checkRetentionPreview, overdue, type LibraryFilter, reverseDiffs, type AppState, type Backup, type Conflict, type DeletedGame, type Device, type Diffs, type Game, type HistoryStatus, type Kind, type Source, type Status, type Storage, type Summary, type Target } from "./api";
import { ask, askVersion, edit, h, size, time } from "./dom";
import { backupLocationHint, renderBackupLocation } from "./backups";
import { createCatalogController } from "./catalog";
import { renderUpdater } from "./updater";

let state: AppState;
let selected: string | null = null;
let libraryFilter: LibraryFilter = "all";
/** 顯示 SaveHub 設定而不是遊戲。 */
let settings = false;
/** 顯示遊戲規則清單（搜尋、自動偵測、套用與投稿）。 */
let catalogOpen = false;
/** 避免內容沒變時重建畫面而失去焦點。 */
let shown = "";
let detailShown = "";

const sidebar = h("nav", { "aria-label": "遊戲" });
const statusBox = h("section", { class: "status", "aria-live": "polite" });
const targetBox = h("section");
const historyBox = h("section");
const backupBox = h("section");
const optionBox = h("section");
const deviceBox = h("section");
const storageBox = h("section");
const deletedBox = h("section");
const appBox = h("section");
const backupLocationBox = h("section");
const updaterBox = h("section");
const alertBox = h("p", { role: "alert", class: "error" });
/** 匯出可能很久，期間版本清單會重建，因此結果另外保留。 */
const exportBox = h("p", { role: "status", class: "hint" });
const main = h("main");
const catalogView = createCatalogController({
  getGames: () => state.games.filter(g => !g.remoteMissing),
  refreshApp: () => refresh(),
  openGame: (gameId) => {
    selected = gameId;
    libraryFilter = "all";
    settings = false;
    catalogOpen = false;
    shown = "";
    void refresh();
  },
});

const game = () => state.games.find((g) => g.id === selected);

// 同一款遊戲可接收多次狀態更新。離開它時，已開的確認及未回來的預覽都失效。
let activeGame: string | null = null;
let gameView = new AbortController();
const gameViews = new WeakMap<Game, AbortSignal>();

function askGame(g: Game, title: string, body: Parameters<typeof ask>[1],
  actions: Parameters<typeof ask>[2], defer?: () => Promise<void>) {
  const signal = gameViews.get(g);
  if (!signal || signal.aborted) return Promise.resolve("");
  const heading = title.includes(`「${g.name}」`) ? title : `「${g.name}」${title}`;
  return defer ? askVersion(heading, body, actions, defer, signal) : ask(heading, body, actions, signal);
}

/** 輪詢結果與同步狀態可能差一次更新，任一方顯示封存就停用變更操作。 */
const isArchived = (g: Game) => g.archivedAt !== null || g.status?.state === "archived";

/** 封存時只有需要立即處理的狀態仍優先顯示。 */
const showsArchived = (g: Game) =>
  isArchived(g) && !["playing", "syncing", "recoveryRequired", "interrupted", "error"].includes(g.status?.state ?? "");

// 中斷後的選版仍能用完整備份復原，不能單檔還原或發布可能混合的內容。
const canRestore = (g: Game) => !g.fixed && !["playing", "recoveryRequired"].includes(g.status?.state ?? "");
const canUseVersions = (g: Game) => canRestore(g) && g.status?.state !== "interrupted";

/** 執行按鈕動作：期間停用按鈕，失敗時顯示原因。 */
function button(label: string, action: () => Promise<unknown>, props: { class?: string; "aria-label"?: string } = {}) {
  const el = h("button", { type: "button", ...props }, label);
  el.addEventListener("click", async () => {
    const { signal } = gameView;
    el.disabled = true;
    alertBox.textContent = "";
    try {
      await action();
    } catch (e) {
      if (!signal.aborted) {
        alertBox.textContent = String(e);
        alertBox.scrollIntoView({ block: "nearest" });
      }
    } finally {
      el.disabled = false;
      await refresh();
    }
  });
  return el;
}

// ── 登入 ──────────────────────────────────────

function loginView() {
  const field = (label: string, props: Parameters<typeof h>[1]) => h("label", {}, label, h("input", { required: true, ...props }));
  const error = h("p", { role: "alert", class: "error" });
  const submit = h("button", { class: "primary" }, "登入");
  const form = h(
    "form",
    { class: "login" },
    h("h1", {}, "SaveHub"),
    h("p", {}, "登入你自己的伺服器，讓遊戲存檔在裝置之間保持同步。帳號由伺服器管理者建立。"),
    field("伺服器網址", { name: "server", type: "url", placeholder: "https://savehub.example.com", value: state.server }),
    field("使用者名稱", { name: "username", autocomplete: "username", value: state.username }),
    field("密碼", { name: "password", type: "password", autocomplete: "current-password" }),
    field("這台裝置的名稱", { name: "device", maxlength: 64, value: state.deviceName }),
    error,
    submit,
  );
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const data = new FormData(form);
    const text = (name: string) => String(data.get(name));
    submit.disabled = true;
    error.textContent = "";
    try {
      await api.login(text("server"), text("username"), text("password"), text("device"));
      await refresh();
    } catch (e) {
      error.textContent = String(e);
    } finally {
      submit.disabled = false;
    }
  });
  return form;
}

// ── 狀態 ──────────────────────────────────────

function statusText(g: Game): string {
  if (g.remoteMissing) return "遠端已找不到遊戲";
  if (g.status?.state === "recoveryRequired") return "換檔中斷，等待復原";
  if (showsArchived(g)) return "已封存";
  const s = g.status;
  if (s?.state !== "playing" && s?.state !== "interrupted" && s?.state !== "syncing") {
    if (g.fixed) return "已固定本機進度";
    if (g.deferred) return "稍後選版，已暫停同步";
  }
  // 輪詢可能比下一次同步先得知遠端變更，手動模式也可能保留上次的成功結果。
  if (!s || s.state === "synced") {
    if (g.boundTargets === 0) return "尚未設定位置";
    if (g.openConflictCount > 0) return "需要選擇版本";
    if (g.hasMissingBlobs) return "遠端缺檔待補";
    if (g.held) return "保留本機還原版本";
    if (s && g.baseId !== (g.latest?.id ?? null)) return "版本已變動，等待比對";
  }
  switch (s?.state) {
    case undefined:
      return state.offline ? "離線" : g.autoSync ? "等待同步" : "自動同步已關閉";
    case "noTargets":
      return "尚未設定";
    case "awaitingStart":
      return "等待開始首次同步";
    case "synced":
      return overdue(g) ? "超過 24 小時未比對" : state.offline ? "離線" : "已同步";
    case "syncing":
      if (s.phase === "checking") return "比對中";
      if (s.phase === "applying") return "換檔中";
      if (s.phase === "upload" || s.phase === "download") {
        const direction = s.phase === "upload" ? "上傳中" : "下載中";
        return s.total ? `${direction} ${s.done}/${s.total} 項` : direction;
      }
      return s.total ? `同步中 ${s.done}/${s.total}` : "同步中";
    case "offline":
      return s.pending ? "離線，有變更待上傳" : overdue(g) ? "離線，超過 24 小時未比對" : "離線";
    case "historyChanged":
      return "需要核對 NAS 版本";
    case "playing":
      return "遊玩保護中";
    case "held":
      return "使用還原的版本";
    case "conflict":
      return "需要選擇版本";
    case "staged":
      return "有新版待套用";
    case "choose":
      return "需要選擇存檔";
    case "confirmEmpty":
      return "需要確認";
    case "interrupted":
      return "更新中斷，需要處理";
    case "missingBlobs":
      return "遠端缺檔待補";
    case "archived":
      return "已封存";
    case "error":
      return "同步失敗";
  }
}

function statusPanel(g: Game, s: Status | null): (Node | string)[] {
  const line = (title: string, text: string, ...actions: Node[]) => [
    h("div", {}, h("h2", {}, title), h("p", {}, text)),
    h("div", { class: "actions" }, ...actions),
  ];
  if (g.remoteMissing) {
    return line(statusText(g), "仍保護這台電腦的存檔。請在結束遊玩前匯出需要的備份，結束後這款遊戲會離開清單。",
      button("備份本機進度", async () => { await api.backupPlayLocal(g.id); detailRevision++; }),
      button("結束遊玩", async () => {
        const answer = await askGame(g, "確定已關閉遊戲？", [
          h("p", {}, "會先備份本機存檔，再結束保護。這款遊戲會離開清單，不會自動重建或上傳。救回後仍會暫停同步，請重新比對再選版。"),
        ], [{ value: "end", label: "已關閉遊戲，僅結束本機保護", primary: true }]);
        if (answer === "end") await api.endPlayLocal(g.id);
      }));
  }
  const syncNow = button("立即同步", () => api.sync(g.id));
  const reconnect = g.autoSync
    ? "恢復連線後會自動重新比對，套用前仍需確認。"
    : "這款遊戲使用手動同步，恢復連線後請按「立即同步」。";
  if (s?.state === "syncing") {
    const title = statusText(g);
    if (s.phase === "applying") {
      return line(title, "正在換檔，請稍候。請等候換檔完成，保持遊戲關閉，並讓 SaveHub 繼續執行。");
    }
    if (s.phase === "checking") return line(title, "正在檢查存檔與同步狀態，完成後會自動更新。");
    if (s.phase === "upload" || s.phase === "download") {
      const transferId = g.transferId;
      const direction = s.phase === "upload" ? "從這台電腦上傳至伺服器" : "從伺服器下載至這台電腦";
      return [
        h("div", {}, h("h2", {}, title),
          s.total > 0 && h("progress", { "aria-label": title, value: s.done, max: s.total }),
          h("p", {}, `${direction}。進度以已傳輸的項目計算，相同內容的檔案可能合併為一項。`)),
        ...(transferId ? [h("div", { class: "actions" },
          button("取消傳輸", () => api.cancelTransfer(g.id, transferId)),
          h("small", {}, "只停止本次傳輸。已送出的部分會先完成，原同步排程不變。"))] : []),
      ];
    }
    return line(title, "完成後會自動更新。");
  }
  if (s?.state === "recoveryRequired") {
    return line("上次換檔中斷", "已暫停同步。請先關閉遊戲，再復原中斷前的存檔。", button("檢查復原", async () => {
      const answer = await askGame(g,
        "復原中斷前的存檔並同步？",
        [h("p", {}, "若發現中斷後的新進度，會保留檔案並暫停，等你選擇版本。")],
        [{ value: "recover", label: "復原並同步", primary: true, swaps: true }],
      );
      if (answer === "recover") await api.recoverConfirmed(g.id);
    }));
  }
  if (g.deferred && !g.fixed && !showsArchived(g) && s?.state !== "playing" && s?.state !== "interrupted") {
    const compare = s?.state === "historyChanged" ? () => compareHistory(g)
      : g.openConflictCount || s?.state === "conflict" ? () => showConflicts(g)
      : g.latest ? () => chooseSide(g) : null;
    return line("已保留兩邊，等待選版", "這款遊戲已暫停同步。恢復前會先比對兩端，套用前仍須確認關閉遊戲。",
      ...(compare ? [button("重新比對並選版", compare, { class: "primary" })] : []),
      ...(s?.state === "historyChanged" ? [] : [button("恢復同步", () => resumeSync(g))]));
  }
  if (s?.state === "historyChanged") {
    return line("無法確認 NAS 版本歷史", "伺服器可能已還原備份或尚未支援版號。已停止自動寫入並保留原請求。",
      button("比較並選版", () => compareHistory(g)));
  }
  if (g.fixed && s?.state !== "playing") {
    return line("已固定本機進度", "即使繼續遊玩也不會自動同步。解除固定後仍會保留本機，等你重新比對。",
      button("解除固定並比對", async () => { await api.setFixed(g.id, false); await api.sync(g.id); }));
  }
  if (s?.state === "playing") {
    return line("遊玩保護中", s.localOnly
      ? "目前只有本機保護。伺服器尚未確認占用，其他裝置可能同時遊玩。"
      : "遊玩期間只備份本機進度。關閉遊戲後，請結束遊玩並同步。",
      button("結束遊玩並同步", () => endPlay(g), { class: "primary" }));
  }
  if (showsArchived(g)) {
    const pending = (s?.state === "archived" || s?.state === "offline") && s.pending;
    return line(
      "已封存",
      [
        "同步已暫停，伺服器保留所有版本。仍可還原到這台電腦或匯出。",
        g.held
          ? "這台電腦目前是還原的版本，解除封存後仍會等你決定是否上傳。"
          : pending && `這台電腦有還沒同步的存檔，會留在原處${g.autoSync ? "，解除封存後重新掃描再同步" : ""}。`,
        !g.autoSync && "這款遊戲已關閉自動同步，解除封存後要按「立即同步」才會同步。",
        g.hasMissingBlobs && "伺服器缺少部分存檔，要先解除封存才能補傳。",
      ]
        .filter(Boolean)
        .join(""),
      button("解除封存", () => api.setArchived(g.id, false), { class: "primary" }),
    );
  }
  switch (s?.state) {
    case "noTargets":
      return line("選擇存檔位置", "加入這款遊戲的存檔檔案或資料夾後，就會開始同步。");
    case "awaitingStart":
      return line(
        "等待開始首次同步",
        "已套用清單規則。確認存檔位置後由你開始，在那之前這款遊戲的所有位置都不會上傳或下載。",
        button("檢視並開始首次同步…", () => startFirstSync(g), { class: "primary" }),
      );
    case "offline":
      return line(
        "連不上伺服器",
        (s.pending ? "這台電腦有尚未上傳的變更。" : "") + reconnect,
        syncNow,
      );
    case "held":
      return line(
        "目前是還原的舊版本",
        "這台電腦保留了還原後的進度。繼續遊玩並存檔後，" +
          (g.autoSync ? "會依原基準重新比對。" : "請手動同步，依原基準重新比對。") +
          "若兩邊都有新進度，會保留兩份讓你選擇。",
        button("改回最新版", () => backToLatest(g)),
        button("上傳為最新版", () => uploadHeld(g), { class: "primary" }),
      );
    case "conflict":
      return line(
        "兩台裝置都有新的存檔",
        "兩份都已保存在伺服器。選擇要繼續使用的版本之前，這款遊戲會暫停同步。",
        button("比較並選擇", () => showConflicts(g, s.conflictId), { class: "primary" }),
      );
    case "staged":
      return line(
        "伺服器有新版，等你確認套用",
        "新版已下載到暫存區並通過驗證，這台電腦的存檔還沒有改變。請先完全關閉遊戲，再比較並套用。",
        button("比較並套用…", () => chooseSide(g, s.keys, true), { class: "primary" }),
      );
    case "choose":
      return line(
        "這台電腦與伺服器的存檔不同",
        "無法判斷該以哪一份為準，可能是第一次連結、存檔位置或檔案規則改變過，或缺少上次同步的紀錄。選擇之前不會上傳或替換任何一邊。",
        button("比較並選擇", () => chooseSide(g, s.keys), { class: "primary" }),
      );
    case "confirmEmpty":
      return line(
        `「${s.keys.join("」「")}」在這台電腦上是空的`,
        "伺服器上還有存檔。如果不是你刪除的，請從伺服器取回。",
        button("清空伺服器上的存檔", () => confirmEmpty(g, s.keys, s.token)),
        button("從伺服器取回", () => backToLatest(g, s.keys), { class: "primary" }),
      );
    case "interrupted": {
      const [source, when]: [Source | undefined, string] = s.backupId
        ? [{ type: "backup", id: s.backupId }, "中斷前"]
        : [g.latest ? { type: "snapshot", id: g.latest.id } : undefined, "伺服器最新版"];
      return line(
        "更新存檔時中斷，檔案可能又有變動",
        "目前的存檔可能新舊混合。選擇要使用哪一份之前，這款遊戲會暫停同步。請先關閉遊戲。",
        button("使用目前的存檔", () => keepInterrupted(g, source, when)),
        ...(source ? [button(`改回${when}的存檔`, () => restore(g, source, when), { class: "primary" })] : []),
      );
    }
    case "missingBlobs":
      return line("伺服器缺少部分存檔", s.message, button("重新檢查並補傳", () => api.repair(g.id), { class: "primary" }));
    case "error":
      return line("同步失敗", s.message, button("再試一次", () => api.sync(g.id), { class: "primary" }));
    default: {
      if (state.offline) {
        return line("連不上伺服器", "畫面保留的是最後一次已知結果。" + reconnect, syncNow);
      }
      const summary = g.latest;
      return line(statusText(g), summary
        ? `伺服器最新版來自 ${summary.deviceName}，共 ${summary.fileCount} 個檔案，${size(summary.totalBytes)}。`
        : "伺服器目前沒有最新版。", syncNow);
    }
  }
}

// ── 比較與還原 ────────────────────────────────

const removedHere =
  "「移除」是這台電腦（或比較基準）有、但目標版本沒有的檔案；若曾調整排除規則，其中可能有過去被排除、並非真正刪除的檔案，請點上方按鈕展開完整移除清單確認。符合目前排除規則的本機檔案不會被移除，還原前的本機存檔也會先備份。";
const removedRemotely =
  "「移除」是伺服器最新版有、但要上傳的版本沒有的檔案。其他裝置套用後也會移除它們；目前的伺服器版本仍會留在歷史中。";

const pickKeys = (targets: Diffs, keys: string[]): Diffs =>
  Object.fromEntries(Object.entries(targets).filter(([key]) => keys.includes(key)));

function diffView(targets: Diffs, removedHint = removedHere): Node {
  const labels = { added: "新增", changed: "改變", removed: "移除" } as const;
  const grouped = { added: [] as string[], changed: [] as string[], removed: [] as string[] };
  for (const [key, diff] of Object.entries(targets)) {
    for (const kind of ["added", "changed", "removed"] as const) {
      for (const file of diff[kind]) {
        grouped[kind].push(file.path === "." ? key : `${key}/${file.path}`);
      }
    }
  }
  const total = grouped.added.length + grouped.changed.length + grouped.removed.length;
  if (!total) return h("p", {}, "檔案內容完全相同。");

  const list = h("ul", { class: "diff", tabindex: 0, "aria-label": "檔案差異" });
  const initialLimit = 200;
  // 移除項目單獨成組並排在最前，避免被大量新增或改變擠出截斷範圍
  for (const kind of ["removed", "changed", "added"] as const) {
    const paths = grouped[kind];
    if (!paths.length) continue;
    list.append(h("li", { class: "diff-heading" }, h("strong", {}, `${labels[kind]}（${paths.length} 個）`)));
    const entry = (p: string) => h("li", { class: kind }, h("span", {}, labels[kind]), p);
    for (const p of paths.slice(0, initialLimit)) list.append(entry(p));
    if (paths.length > initialLimit) {
      const rest = paths.slice(initialLimit);
      const moreItem = h(
        "li",
        { class: "diff-more" },
        h(
          "button",
          {
            type: "button",
            click: () => {
              const fragment = document.createDocumentFragment();
              for (const p of rest) fragment.append(entry(p));
              moreItem.before(fragment);
              moreItem.remove();
            },
          },
          `展開全部 ${paths.length} 個「${labels[kind]}」項目`,
        ),
      );
      list.append(moreItem);
    }
  }

  const children: (Node | false)[] = [
    h("p", { class: "quiet" }, `變動統計：新增 ${grouped.added.length}、改變 ${grouped.changed.length}、移除 ${grouped.removed.length}`),
    list,
    grouped.removed.length > 0 &&
      h("p", { class: "hint" }, removedHint),
  ];
  return h("div", { class: "diff-block" }, ...children);
}

async function restore(g: Game, source: Source, when: string) {
  const preview = await api.preview(g.id, source);
  const answer = await askGame(g,
    `還原 ${when} 的存檔？`,
    [h("p", {}, "只會改變這台電腦。目前的存檔會先備份。"), await backupLocationHint(), diffView(preview.targets)],
    [{ value: "yes", label: "還原到這台電腦", primary: true, swaps: true }],
  );
  if (answer) await api.restore(g.id, source, preview.token);
}

/** 更新中斷後，以目前可能新舊混合的內容繼續同步。 */
async function keepInterrupted(g: Game, source: Source | undefined, when: string) {
  const preview = source ? await api.preview(g.id, source) : await api.previewCurrent(g.id);
  const answer = await askGame(g,
    "使用目前的存檔繼續同步？",
    [
      h("p", {}, "目前的內容會當成這台電腦的新存檔。請先在遊戲中確認它可以正常讀取。"),
      h("p", {}, source ? `與${when}的存檔不同的檔案，標示為改回去時的變動：` : "沒有備份或伺服器版本可比較。這台電腦目前的檔案："),
      diffView(preview.targets),
    ],
    [{ value: "yes", label: "使用目前的存檔" }],
  );
  if (answer) await api.keepInterrupted(g.id, preview.token);
}

/** 從版本中挑一個檔案，預覽後只還原它。 */
async function restoreFile(g: Game, snapshot: Summary, when: string) {
  const files = Object.entries(await api.snapshotFiles(snapshot.id)).flatMap(([targetKey, entries]) =>
    entries.map((entry) => ({
      source: { snapshotId: snapshot.id, targetKey, path: entry.path },
      label: entry.path === "." ? targetKey : `${targetKey}/${entry.path}`,
      size: entry.size,
    })),
  );
  const limit = 200;
  const list = h("ul", { class: "files" });
  const count = h("p", { class: "hint", role: "status" });
  const search = h("input", { type: "search", spellcheck: "false" });
  const show = () => {
    const text = search.value.trim().toLowerCase();
    const found = files.map((file, index) => ({ ...file, index })).filter((f) => f.label.toLowerCase().includes(text));
    count.textContent = found.length > limit ? `符合 ${found.length} 個檔案，只列出前 ${limit} 個，請輸入更多檔名。` : `符合 ${found.length} 個檔案。`;
    list.replaceChildren(
      ...found.slice(0, limit).map((f) => {
        const choose = () => list.closest("dialog")?.close(String(f.index));
        return h("li", {}, h("button", { type: "button", click: choose }, h("span", {}, f.label), h("span", { class: "quiet" }, size(f.size))));
      }),
    );
  };
  search.addEventListener("input", show);
  show();
  const picked = await askGame(g, `從 ${when} 的版本選擇檔案`, [h("label", {}, "搜尋檔名", search), count, list], []);
  if (!picked) return;
  const { source, label } = files[Number(picked)];
  const preview = await api.previewFile(g.id, source);
  const changed = Object.values(preview.targets).some((d) => d.added.length + d.changed.length + d.removed.length > 0);
  const answer = await askGame(g,
    `只還原「${label}」？`,
    [
      h("p", {}, changed ? "只會改變這台電腦上的這個檔案，目前的存檔會先備份。之後的存檔會等你決定才上傳。" : "這台電腦上的檔案已經相同，不需要還原。"),
      changed && await backupLocationHint(),
      changed && diffView(preview.targets),
    ],
    changed ? [{ value: "yes", label: "還原這個檔案", primary: true, swaps: true }] : [],
  );
  if (answer) await api.restoreFile(g.id, source, preview.token);
}

/** 匯出整個版本，核心驗證完成才會產生檔案。 */
async function exportVersion(g: Game, snapshot: Summary) {
  const stamp = (snapshot.completedAt ?? snapshot.createdAt).slice(0, 19).replaceAll(":", "-");
  // Windows 檔名不允許的字元
  const name = `${g.name.replace(/[<>:"/\\|?*\u0000-\u001f]/g, "_")}-${stamp}.zip`;
  exportBox.textContent = `正在匯出「${g.name}」並驗證，請稍候…`;
  let result = "";
  try {
    const keys = await api.exportSnapshot(snapshot.id, name);
    if (!keys) return;
    const targets = await api.targets(g.id).catch(() => []);
    const missing = targets.map((t) => t.key).filter((key) => !keys.includes(key));
    result = `「${g.name}」已匯出並驗證。` + (missing.length ? `這個版本不包含「${missing.join("」「")}」。` : "");
  } finally {
    exportBox.textContent = result;
  }
}

async function resumeSync(g: Game) {
  const plan = await api.reviewResume(g.id, null);
  if (!plan?.token) throw new Error("無法確認比對結果，請重新整理。");
  const answer = await askGame(g, "確認恢復同步？", [
    h("p", {}, `伺服器最新版為 ${plan.latestId ?? "尚未建立"}。恢復後會依原基準同步，本機的新進度可能上傳到其他裝置。`),
    h("p", {}, "兩邊都有改動時會保留兩份。套用伺服器版前仍會請你確認已關閉遊戲。"),
    h("h3", {}, "伺服器版相對於本機的差異"),
    diffView(plan.targets, "下列檔案只在本機，恢復同步時不會自動移除。"),
  ], [{ value: "resume", label: "確認恢復同步", primary: true }]);
  if (answer !== "resume") return;
  if (await api.reviewResume(g.id, plan.token) !== null) {
    throw new Error("比對結果已變更，仍暫停同步。請重新比對。");
  }
  await api.sync(g.id);
}

async function uploadHeld(g: Game) {
  const plan = await api.previewHeld(g.id);
  const answer = await askGame(g, "確認上傳這台電腦還原的進度？", [
    h("p", {}, "上傳會影響其他裝置。若兩邊都從原基準修改過存檔，會保留兩份讓你選擇。"),
    h("p", {}, `原基準為 ${g.baseId ?? "尚未建立"}，伺服器最新版為 ${plan.latestId ?? "尚未建立"}。`),
    h("h3", {}, "若採用本機版，伺服器上的檔案將有以下變動"),
    diffView(reverseDiffs(plan.targets), removedRemotely),
  ], [{ value: "upload", label: "確認上傳還原版本", primary: true }], () => api.setDeferred(g.id, true));
  if (answer !== "upload") return;
  const next = await api.uploadHeld(g.id, plan.token);
  if (next.state === "confirmEmpty") await confirmEmpty(g, next.keys, next.token);
}

async function compareHistory(g: Game) {
  const plan = await api.previewHistory(g.id);
  const answer = await askGame(g, "重新確認 NAS 與本機版本", [
    h("p", {}, "保留本機並重新上傳會影響所有裝置。未確認的舊請求會另行保留。"),
    h("h3", {}, "上傳本機版對伺服器的影響"),
    diffView(reverseDiffs(plan.targets), removedRemotely),
    ...(plan.latestId ? [h("h3", {}, "套用伺服器版對本機的影響"), await backupLocationHint(), diffView(plan.targets)]
      : [h("p", {}, "伺服器目前沒有最新版。本機進度仍保留。")]),
  ], [
    { value: "local", label: "保留本機並重新上傳" },
    ...(plan.latestId ? [{ value: "remote", label: "改用伺服器版", swaps: true }] : []),
  ], () => api.setDeferred(g.id, true));
  if (answer === "remote" || answer === "local") {
    const next = await api.chooseHistory(g.id, plan.token, answer === "remote");
    if (next.state === "confirmEmpty") await confirmEmpty(g, next.keys, next.token);
  }
}

async function startPlay(g: Game) {
  const plan = await api.previewPlay(g.id);
  const warning = plan.offline ? "目前離線，尚未確認其他裝置的進度。"
    : plan.revision === null ? "伺服器不支援遊玩租約，只有本機保護。"
    : plan.differs ? "本機和伺服器的進度不同。若要使用伺服器版，請先取消並同步。" : "本機進度與伺服器相同。";
  const occupied = plan.occupant;
  const answer = await askGame(g, `從這台電腦開始遊玩「${g.name}」？`, [
    h("p", {}, warning),
    h("p", {}, "開始後暫停上下傳及換檔，直到你手動結束遊玩。"),
    ...(occupied ? [h("p", {}, `「${occupied.deviceName}」正在遊玩。接管只解除占用，兩台的進度可能分岔。`)] : []),
  ], [{ value: "yes", label: occupied ? "接管並使用本機進度" : "使用本機進度開始遊玩", primary: !occupied }]);
  if (answer) await api.startPlay(g.id, plan.token, !!occupied);
}

async function endPlay(g: Game) {
  const answer = await askGame(g, "確定已關閉遊戲？", [
    h("p", {}, "會先備份穩定的存檔，再依開始遊玩時的基準比對。遠端有新進度時仍需確認換檔。"),
  ], [{ value: "yes", label: "已關閉遊戲，結束並同步", primary: true }]);
  if (answer) await api.endPlay(g.id);
}

async function archiveGame(g: Game) {
  const answer = await askGame(g,
    `封存「${g.name}」？`,
    [
      h("p", {}, "所有裝置都會暫停同步這款遊戲，伺服器保留現有的所有版本，不再自動清理。各裝置上的存檔不會改變。"),
      h("p", {}, "封存後仍可瀏覽歷史、還原到這台電腦與匯出，隨時可以解除封存。正在同步時會等它完成再封存。"),
    ],
    [{ value: "yes", label: "封存遊戲", primary: true }],
  );
  if (answer) await api.setArchived(g.id, true);
}

async function publish(g: Game, snapshot: Summary) {
  const answer = await askGame(g,
    `把 ${time(snapshot.latestFileModifiedAt)} 的存檔發布為最新版？`,
    [h("p", {}, "所有裝置都會收到這個版本。目前的最新版仍會留在歷史中。")],
    [{ value: "yes", label: "發布為最新版", primary: true }],
  );
  if (!answer || !g.latest) return;
  try {
    await api.publish(g.id, snapshot.id, g.latest.id);
  } finally {
    // 失敗時結果可能不明，或最新版已改變，都要重新讀取版本清單
    detailRevision++;
  }
}

/** 放棄這台電腦的內容，改用伺服器最新版。 */
async function backToLatest(g: Game, keys?: string[]) {
  if (!g.latest) return;
  const preview = await api.preview(g.id, { type: "snapshot", id: g.latest.id });
  const chosen = keys ?? Object.keys(preview.targets);
  const answer = await askGame(g,
    "改用伺服器上的最新版？",
    [h("p", {}, "這台電腦目前的存檔會先備份。"), await backupLocationHint(), diffView(pickKeys(preview.targets, chosen))],
    [{ value: "yes", label: "改用最新版", primary: true, swaps: true }],
  );
  if (answer) await api.choose(g.id, chosen, true, g.latest.id, preview.token);
}

async function confirmEmpty(g: Game, keys: string[], token: string) {
  const answer = await askGame(g,
    `清空伺服器上的「${keys.join("」「")}」？`,
    [h("p", {}, "其他裝置上的這些檔案也會移除。舊版本仍會留在歷史中，之後可以還原。")],
    [{ value: "yes", label: "清空伺服器上的存檔" }],
  );
  if (!answer) return;
  const status = await api.sync(g.id, token);
  if (status.state === "confirmEmpty") throw "存檔或伺服器版本在確認期間有變動，請重新確認。";
}

function slot(summary: Summary, title: string, latest: boolean, ...extra: Node[]) {
  return h(
    "article",
    { class: latest ? "slot latest" : "slot" },
    h("h3", {}, title),
    latest && h("p", { class: "tag" }, "伺服器最新版"),
    summary.status === "conflicted" && h("p", { class: "tag" }, "衝突版本（已保存在伺服器）"),
    h(
      "dl",
      {},
      h("dt", {}, "最後存檔"),
      h("dd", {}, time(summary.latestFileModifiedAt)),
      h("dt", {}, "上傳時間"),
      h("dd", {}, time(summary.completedAt ?? summary.createdAt)),
      h("dt", {}, "檔案"),
      h("dd", {}, `${summary.fileCount} 個，共 ${size(summary.totalBytes)}`),
      summary.note && h("dt", {}, "備註"),
      summary.note && h("dd", {}, summary.note),
      h("dt", {}, "裝置 ID"),
      h("dd", { class: "quiet" }, summary.deviceId),
    ),
    ...extra,
  );
}

/** 套用清單規則後，由使用者看過每個位置會發生的事再開始首次同步。 */
async function startFirstSync(g: Game) {
  const preview = await api.firstSync(g.id);
  const actions = {
    none: preview.held ? "目前保留本機還原版本，解除等待後不會立即傳輸" : "已經相同或都沒有檔案，不會傳輸",
    upload: "上傳這台電腦的存檔",
    download: "下載伺服器的存檔到暫存區，等你關閉遊戲並確認後才套用，現有檔案會先備份",
    choose: "兩邊的存檔不同，開始後會先請你選擇，選擇前不傳輸也不覆蓋任何一邊",
    confirmEmpty: "這台電腦沒有符合規則的檔案但伺服器有存檔，開始後會先請你確認是否清空，確認前不會覆蓋",
    conflict: "兩邊都有新進度，開始後會先上傳這台電腦的存檔建立衝突版本，再由你比較選擇（不覆蓋伺服器最新版）",
  };
  const answer = await askGame(g,
    `開始「${g.name}」的首次同步？`,
    [
      preview.held &&
        h(
          "p",
          {},
          "這台電腦目前保留著本機還原的版本。解除等待後不會立刻上傳或下載，會回到「目前是還原的舊版本」狀態，由你決定「上傳為最新版」或「改回最新版」。",
        ),
      h(
        "ul",
        { class: "slots" },
        ...preview.targets.map((t) =>
          h(
            "li",
            { class: "slot" },
            h("strong", {}, t.key),
            h("span", {}, actions[t.action]),
            h("span", { class: "path quiet" }, `${t.path}（${t.files} 個檔案，共 ${size(t.bytes)}）`),
          ),
        ),
      ),
      preview.unbound.length > 0 &&
        h("p", {}, `「${preview.unbound.join("」「")}」還沒設定這台電腦上的位置，不包含在這次同步。要一起同步請先取消，到「存檔位置」設定。`),
      h(
        "p",
        {},
        g.autoSync
          ? "這款遊戲已開啟自動同步，開始後的新變更會自動同步。"
          : "這款遊戲的自動同步是關閉的，這次只同步一次，不會改變這個設定。",
      ),
    ],
    [{ value: "yes", label: preview.held ? "解除等待並前往處理還原版本" : "開始首次同步", primary: true }],
  );
  if (answer) await api.startFirstSync(g.id, preview.token);
}

/** `staged` 表示伺服器新版已下載到暫存區，只差使用者確認套用。 */
async function chooseSide(g: Game, keys?: string[], staged = false, latest = g.latest) {
  if (!latest) return;
  const preview = await api.preview(g.id, { type: "snapshot", id: latest.id });
  keys ??= Object.keys(preview.targets);
  if (!keys.length) throw new Error("沒有可共同比對的存檔位置，請先檢查設定。");
  const targets = pickKeys(preview.targets, keys);
  const local = localSummary(await api.previewCurrent(g.id), preview.token, keys);
  const different = Object.values(targets).some(d => d.added.length || d.changed.length || d.removed.length);
  const answer = await askGame(g,
    staged ? "要套用伺服器的新版嗎？" : "要以哪一份存檔為準？",
    [
      h("div", { class: "versus" },
        h("article", { class: "slot" },
          h("h3", {}, `${state.deviceName}（這台電腦）`),
          h("p", { class: "tag" }, different ? "與最新版不同，尚未確認上傳" : "選定位置與最新版相同"),
          h("dl", {},
            h("dt", {}, "最後存檔"), h("dd", {}, local.saved ? time(local.saved) : "無存檔"),
            h("dt", {}, "選定位置"), h("dd", {}, `${local.count} 個檔案，共 ${size(local.bytes)}`),
            h("dt", {}, "本機基準"), h("dd", {}, g.baseId ?? "尚未建立"),
          ),
        ),
        slot(latest, `${latest.deviceName}（整款遊戲）`, true),
      ),
      h("p", {}, `改用伺服器版本時，這台電腦的「${keys.join("」「")}」會有以下變動，並先備份：`),
      await backupLocationHint(),
      diffView(targets),
      h("p", {}, "使用這台電腦的存檔時會上傳為最新版。其他裝置下次比對時會看到以下變動。"),
      diffView(reverseDiffs(targets), removedRemotely),
    ],
    [
      { value: "local", label: "使用這台電腦的存檔" },
      { value: "remote", label: "使用伺服器的存檔", primary: staged, swaps: true },
    ],
    () => api.setDeferred(g.id, true),
  );
  if (answer) await api.choose(g.id, keys, answer === "remote", latest.id, preview.token);
}

/** 列出未解決的衝突供使用者挑選（例如來自其他裝置的衝突）。 */
async function pickConflict(g: Game, candidates: Conflict[], localConflictId: string | null): Promise<string> {
  const rows = candidates.map((c) => {
    const open = (event: Event) => {
      const dialog = (event.currentTarget as HTMLElement).closest("dialog");
      if (dialog) {
        dialog.returnValue = c.id;
        dialog.close();
      }
    };
    const isLocal = c.id === localConflictId || c.local.deviceId === state.deviceId;
    return h(
      "li",
      { class: "slot" },
      h("strong", {}, `${c.local.deviceName}${c.local.deviceId === state.deviceId ? "（這台電腦）" : ""}`),
      h("span", { class: isLocal ? "tag" : "quiet" }, isLocal ? "本機衝突" : "其他裝置的衝突"),
      h("span", { class: "quiet" }, `最後存檔 ${time(c.local.latestFileModifiedAt)}，上傳於 ${time(c.local.completedAt ?? c.local.createdAt)}`),
      h("span", { class: "quiet" }, `衝突 ID：${c.id}`),
      h("span", { class: "actions" }, h("button", { type: "button", click: open }, "比較並選擇")),
    );
  });
  return askGame(g,
    "選擇要處理的衝突",
    [
      h("p", {}, `這台電腦：${state.deviceName}（裝置 ID：${state.deviceId}）。以下是有未解決衝突的裝置版本，請選擇要比較的一筆：`),
      h("ul", { class: "slots" }, ...rows),
    ],
    [],
  );
}

async function showConflicts(g: Game, conflictId?: string) {
  const { localConflictId, conflicts } = await api.conflicts(g.id);
  if (gameViews.get(g)?.aborted) return;
  if (!conflicts.length) {
    // 衝突可能已在其他裝置解決；同步一次以清除本機記錄的衝突狀態
    await api.sync(g.id);
    return;
  }
  const preferred = conflictId ?? (g.status?.state === "conflict" ? g.status.conflictId : undefined) ?? localConflictId;
  let conflict = conflicts.find((c) => c.id === preferred);
  if (!conflict) {
    // 本機衝突未由 conflictId 命中時（通常為其他裝置的衝突），提供選擇清單
    const picked = await pickConflict(g, conflicts, localConflictId);
    if (!picked) return;
    conflict = conflicts.find((c) => c.id === picked);
    if (!conflict) return;
  }
  const { local, latest } = conflict;
  const isLocalConflict = local.deviceId === state.deviceId || conflict.id === localConflictId;
  const localLabel = local.deviceId === state.deviceId ? "使用這台電腦的版本" : `使用 ${local.deviceName} 的版本`;
  const answer = await askGame(g,
    "要繼續使用哪個版本？",
    [
      h(
        "p",
        { class: "quiet" },
        `本機身分：${state.deviceName}（裝置 ID：${state.deviceId}）。此筆${isLocalConflict ? "為本機衝突" : `為 ${local.deviceName} 的衝突`}，衝突 ID：${conflict.id}`,
      ),
      h(
        "div",
        { class: "versus" },
        slot(local, local.deviceId === state.deviceId ? `${local.deviceName}（這台電腦）` : local.deviceName, false),
        slot(latest, latest.deviceName, true),
      ),
      h("p", {}, `${local.deviceName} 的版本涵蓋目標「${Object.keys(conflict.targets).join("」「")}」。選它時，伺服器最新版會有以下變動：`),
      diffView(conflict.targets, removedRemotely),
      h("p", {}, `選伺服器最新版時，${local.deviceName} 會有以下變動，替換前會先備份：`),
      isLocalConflict && await backupLocationHint(),
      diffView(reverseDiffs(conflict.targets)),
      h("p", {}, `選「${local.deviceName} 的版本」時，目前的伺服器最新版仍會保留在「版本歷史」中。`),
      h(
        "p",
        {},
        `未選的「${local.deviceName}」衝突版本不會留在一般版本歷史：若未釘選，會移入寬限期（預設 7 天，實際期限以「版本歷史 → 寬限期版本」的預定永久刪除時間為準），逾期將永久刪除；期限內仍可釘選救回或還原。若要確保保留，可先取消，到「衝突版本」頁將它釘選後再回來選擇（解決後也會以 completed 留在版本歷史）。`,
      ),
    ],
    [
      { value: "local", label: localLabel },
      { value: "latest", label: "使用伺服器最新版", swaps: true },
    ],
    () => api.setDeferred(g.id, true),
  );
  if (!answer) return;
  const status = await api.resolve(g.id, conflict.id, answer === "local", latest.id);
  // 衝突已解決，新版還在暫存區；接著列出這台電腦實際的變動供確認套用
  if (answer === "latest" && status.state === "staged") await chooseSide(g, status.keys, true, latest);
}

// ── 同步位置 ──────────────────────────────────

/** 路徑可以貼上，也可以用系統對話框選擇。 */
function pathField(kind: () => Kind, value = "") {
  const input = h("input", { name: "path", required: true, value, spellcheck: "false" });
  const pick = h("button", { type: "button" }, "瀏覽…");
  pick.addEventListener("click", async () => {
    const path = await api.pickPath(kind());
    if (path) input.value = path;
  });
  return h("div", { class: "field" }, h("label", {}, "這台電腦上的位置", input), pick);
}

function addTarget(g: Game, targets: Target[]) {
  const kind = h("select", { name: "kind" }, h("option", { value: "directory" }, "資料夾"), h("option", { value: "file" }, "單一檔案"));
  const used = targets.some((t) => t.key === "save");
  return edit(
    "新增另一個同步目標",
    [
      h("label", {}, "類型", kind),
      pathField(() => kind.value as Kind),
      h(
        "label",
        {},
        "名稱",
        h("input", { name: "key", required: true, pattern: "[a-z0-9][a-z0-9_\\-]{0,63}", value: used ? "" : "save", "aria-describedby": "key-hint" }),
      ),
      h("p", { id: "key-hint", class: "hint" }, "這會建立所有裝置共用的新目標。若已有相同目標，請取消並選擇「設定位置」。只能用小寫英文、數字、- 與 _，之後不能更改。"),
    ],
    g.status?.state === "awaitingStart" ? "加入" : "加入並開始同步",
    (data) => api.addTarget(g.id, String(data.get("key")), kind.value as Kind, String(data.get("path"))),
  );
}

function editRules(g: Game, target: Target) {
  const area = (name: string, value: string[]) => h("textarea", { name, rows: 4, spellcheck: "false" }, value.join("\n"));
  const lines = (value: FormDataEntryValue | null) =>
    String(value).split("\n").map((line) => line.trim()).filter(Boolean);
  return edit(
    `「${target.key}」的檔案規則`,
    [
      h("p", { class: "hint" }, "每行一條，所有裝置共用。* 比對檔名的一部分，** 包含子資料夾，例如 logs/** 或 **/*.tmp。"),
      h("label", {}, "要同步的檔案", area("include", target.includePatterns)),
      h("label", {}, "不要同步的檔案", area("exclude", target.excludePatterns)),
      h("p", { class: "hint" }, "加入「不要同步」只會停止同步，不會刪除任何檔案。"),
    ],
    "儲存規則",
    (data) => api.updateTarget(g.id, target.id, lines(data.get("include")), lines(data.get("exclude"))),
  );
}

async function removeTarget(g: Game, target: Target) {
  const answer = await askGame(g,
    `停止同步「${target.key}」？`,
    [h("p", {}, "各裝置上的檔案與歷史版本都會保留。只停這台電腦時，其他裝置會繼續同步。")],
    [
      ...(isArchived(g) ? [] : [{ value: "all", label: "所有裝置都停止" }]),
      ...(target.path ? [{ value: "here", label: "只停這台電腦", primary: true }] : []),
    ],
  );
  if (answer === "here") await api.unbindTarget(g.id, target.id);
  if (answer === "all") await api.deleteTarget(g.id, target.id);
}

function renderTargets(g: Game, targets: Target[]) {
  const bind = (t: Target) =>
    edit(
      `「${t.key}」在這台電腦的位置`,
      [
        h("p", { class: "hint" }, t.path ? "換位置後，會重新比對兩邊的存檔。" : "選擇這台電腦存放同一份存檔的地方。"),
        pathField(() => t.kind, t.path ?? ""),
      ],
      "使用這個位置",
      (data) => api.bindTarget(g.id, t, String(data.get("path"))),
    );
  const archived = isArchived(g);
  targetBox.replaceChildren(
    h("header", {}, h("h2", {}, "存檔位置")),
    ...(archived ? [h("p", { class: "hint" }, "封存期間只能設定這台電腦的位置，供還原使用。")] : []),
    targets.length
      ? h(
          "ul",
          { class: "targets" },
          ...setupTargets(targets).map((t) =>
            h(
              "li",
              {},
              h("strong", {}, t.key),
              h("span", { class: "path" }, t.path ?? "這台電腦尚未設定"),
              h(
                "span",
                { class: "actions" },
                button(t.path ? "變更" : "設定位置", () => bind(t), { class: t.path ? undefined : "primary", "aria-label": `${t.path ? "變更" : "設定"} ${t.key} 的位置` }),
                !archived && t.kind === "directory" && button("規則", () => editRules(g, t), { "aria-label": `${t.key} 的檔案規則` }),
                (!archived || t.path) && button("停止", () => removeTarget(g, t), { "aria-label": `停止同步 ${t.key}` }),
              ),
            ),
          ),
        )
      : h("p", {}, "還沒有存檔位置。"),
    ...(!archived ? [button(targets.length ? "新增另一個同步目標" : "新增同步目標", () => addTarget(g, targets))] : []),
  );
}

// ── 歷史、備份與設定 ──────────────────────────

let historyView: { gameId: string | null; filter: HistoryStatus; pages: number } = {
  gameId: null,
  filter: "completed",
  pages: 1,
};

const historyLabels: Record<HistoryStatus, string> = {
  completed: "版本歷史",
  conflicted: "衝突版本",
  trashed: "寬限期版本",
};

const historyDescriptions: Record<HistoryStatus, string> = {
  completed: "保留中的正式版本（completed），由新到舊。釘選救回的版本也會列在這裡；調低保留版數時，超出部分會立即移入「寬限期版本」。",
  conflicted: "尚未解決衝突的本地版本（狀態 conflicted），未解決前不會被自動清理。若已釘選，衝突解決後會以 completed 留在「版本歷史」；未釘選且未選中的版本則移入寬限期。",
  trashed: "已被保留策略淘汰或衝突落選、仍在寬限期內的版本。到期前按「釘選救回」即可恢復為 completed 並回到「版本歷史」，不會被永久刪除。",
};

async function renderHistory(g: Game) {
  if (historyView.gameId !== g.id) {
    historyView = { gameId: g.id, filter: "completed", pages: 1 };
  }
  const tabs = h("div", { class: "actions history-tabs", role: "group", "aria-label": "歷史分類" });
  const desc = h("p", { class: "hint" });
  const note = h("p", { role: "status", class: "hint" });
  const content = h("div");
  const more = h("div", { class: "actions" });
  let seq = 0;
  const archived = isArchived(g);

  const editNote = (s: Summary) =>
    edit(
      "版本備註",
      [
        h("label", {}, "備註", h("textarea", { name: "note", rows: 3 }, s.note)),
        h("p", { class: "hint" }, "最多 500 個字，留空可清除。備註不影響保留時間，要長期保留請使用釘選。"),
      ],
      "儲存備註",
      async (data) => {
        const text = String(data.get("note")).replaceAll("\r\n", "\n").trim();
        if ([...text].length > 500) throw "備註最多 500 個字";
        await api.setNote(s.id, text);
        await reload();
      },
    );

  const item = (s: Summary) => {
    const latest = s.id === g.latest?.id;
    const trashed = historyView.filter === "trashed" || s.purgeAt !== null;
    const when = time(s.latestFileModifiedAt);
    const pin = button(s.pinned ? "取消釘選" : trashed ? "釘選救回" : "釘選", async () => {
      await api.pin({ type: "snapshot", id: s.id }, !s.pinned);
      note.textContent = s.pinned
        ? "已取消釘選。"
        : trashed
          ? "已釘選救回，此版本已恢復為 completed，可在「版本歷史」檢視與還原。"
          : s.status === "conflicted"
            ? "已釘選；衝突解決後即使未選中，也會以 completed 保留在「版本歷史」，不會進入寬限期。"
            : "已釘選，此版本不會被自動清理。";
      await reload();
    });
    return h(
      "li",
      { class: latest ? "slot latest" : "slot" },
      h("strong", {}, when),
      h("span", {}, s.deviceName),
      h("span", { class: "quiet" }, `${s.fileCount} 個檔案，${size(s.totalBytes)}`),
      s.note && h("span", { class: "note" }, s.note),
      latest && h("span", { class: "tag" }, "最新版"),
      s.status === "conflicted" && h("span", { class: "tag" }, "衝突版本"),
      s.pinned && h("span", { class: "tag" }, "已釘選"),
      s.purgeAt
        ? h("span", { class: "quiet" }, `預定永久刪除：${time(s.purgeAt)}`)
        : s.status === "conflicted" && h("span", { class: "quiet" }, "尚未進入寬限期"),
      h(
        "span",
        { class: "actions" },
        !archived && pin,
        !archived && button("備註", () => editNote(s), { "aria-label": `編輯 ${when} 版本的備註` }),
        button("匯出", () => exportVersion(g, s), { "aria-label": `匯出 ${when} 的版本` }),
        canUseVersions(g) &&
          button("還原單一檔案", () => restoreFile(g, s, when), { "aria-label": `從 ${when} 的版本還原單一檔案` }),
        canRestore(g) && button("還原", () => restore(g, { type: "snapshot", id: s.id }, when), { "aria-label": `還原 ${when} 的版本` }),
        canUseVersions(g) && !archived && !latest && s.status !== "conflicted" && button("發布為最新版", () => publish(g, s)),
      ),
    );
  };

  const show = (snapshots: Summary[], totalPages: number) => {
    desc.textContent = historyDescriptions[historyView.filter];
    tabs.replaceChildren(
      ...(Object.keys(historyLabels) as HistoryStatus[]).map((key) =>
        h(
          "button",
          {
            type: "button",
            class: historyView.filter === key ? "primary" : undefined,
            "aria-pressed": historyView.filter === key ? "true" : "false",
            click: () => {
              // 再按同一分頁也視為手動重新整理，保留已展開頁數
              if (historyView.filter !== key) {
                historyView.filter = key;
                historyView.pages = 1;
              }
              note.textContent = "";
              reload().catch((e) => (note.textContent = String(e)));
            },
          },
          historyLabels[key],
        ),
      ),
    );
    const empty =
      historyView.filter === "trashed"
        ? "沒有寬限期內的版本。"
        : historyView.filter === "conflicted"
          ? "沒有尚未解決的衝突版本。"
          : "第一次同步後，每個版本都會列在這裡。";
    content.replaceChildren(
      snapshots.length
        ? h("ol", { class: "slots" }, ...snapshots.map(item))
        : h("p", {}, empty),
    );
    more.replaceChildren(
      ...(historyView.pages < totalPages
        ? [
            button("載入更早的版本", async () => {
              historyView.pages += 1;
              await reload();
            }),
          ]
        : []),
    );
  };

  async function reload() {
    const mySeq = ++seq;
    const filter = historyView.filter;
    const wanted = historyView.pages;
    const snapshots: Summary[] = [];
    const seen = new Set<string>();
    let totalPages = 1;
    let loadedPages = 0;
    for (let page = 1; page <= wanted; page++) {
      const res = await api.history(g.id, page, filter);
      totalPages = Math.max(1, res.meta.totalPages);
      for (const s of res.snapshots) {
        if (!seen.has(s.id)) {
          seen.add(s.id);
          snapshots.push(s);
        }
      }
      loadedPages = page;
      if (page >= totalPages || res.snapshots.length === 0) break;
    }
    if (mySeq !== seq) return;
    historyView.pages = Math.max(1, Math.min(loadedPages, totalPages));
    show(snapshots, totalPages);
  }

  await reload();
  return [h("h2", {}, "版本歷史"), tabs, desc, note, exportBox, content, more];
}

const reasons = { download: "下載新版前", restore: "還原前", play: "遊玩進度" };

async function confirmRetention(g: Game, keep: number) {
  const shown = retentionCandidates(await api.backups(g.id), keep);
  if (!shown.length) return true;
  const pins = shown.map(() => h("input", { type: "checkbox" }));
  const answer = await askGame(g, `將「${g.name}」的本機備份調低為 ${keep} 份？`, [
    h("p", {}, "以下備份會超出保留份數。勾選要釘選的備份，釘選不占份數。"),
    h("ul", { class: "slots" }, ...shown.map((backup, i) =>
      h("li", {}, h("label", { class: "check" }, pins[i], `釘選 ${time(backup.createdAt)} · ${reasons[backup.reason]}`)))),
    h("p", { class: "hint" }, "現在不會刪除備份。後續清理時，無法證明另有完整副本或仍需復原的備份都會保留。"),
  ], [{ value: "save", label: "套用釘選並調低份數" }]);
  if (answer !== "save") return false;
  checkRetentionPreview(await api.backups(g.id), keep, shown);
  for (const [index, backup] of shown.entries()) {
    if (pins[index].checked) await api.pin({ type: "backup", id: backup.id }, true);
  }
  detailShown = "";
  return true;
}

function renderBackups(g: Game, backups: Backup[]) {
  const labels = new Map(backups.map(b => [b.id, h("span", { class: "tag" }, backupMatchLabel(undefined))]));
  const compare = button("核對伺服器最新版", async () => {
    for (const label of labels.values()) label.textContent = "核對中…";
    let results: Record<string, boolean | null> = {};
    try {
      results = await api.compareBackups(g.id);
    } finally {
      for (const [id, label] of labels) label.textContent = backupMatchLabel(results[id] ?? null);
    }
  });
  backupBox.replaceChildren(
    h("h2", {}, "這台電腦的備份"),
    h("p", { class: "hint" }, `保留最近 ${g.backupKeep} 份，以及已釘選、復原中或無法驗證另有副本的備份。`),
    ...(backups.length && !g.remoteMissing && g.status?.state !== "playing"
      ? [compare, h("p", { class: "hint" }, "只核對當下的最新版清單。相符不代表伺服器檔案可還原，核對結果不會用來清理備份。")]
      : []),
    backups.length
      ? h(
          "ul",
          { class: "slots" },
          ...backups.map((b) => {
            const source: Source = { type: "backup", id: b.id };
            return h(
              "li",
              { class: "slot" },
              h("strong", {}, time(b.createdAt)),
              h("span", { class: "quiet" }, reasons[b.reason]),
              labels.get(b.id)!,
              b.pinned && h("span", { class: "tag" }, "已釘選"),
              h(
                "span",
                { class: "actions" },
                g.remoteMissing ? button("匯出本機備份", async () => {
                  const answer = await askGame(g, "匯出這份本機備份？", [
                    h("p", {}, `將 ${time(b.createdAt)} 的備份複製到所選位置的新資料夾。內容未加密，可能含有私人資料。`),
                  ], [{ value: "export", label: "選擇匯出位置", primary: true }]);
                  if (answer === "export" && await api.exportPlayBackup(g.id, b.id)) {
                    labels.get(b.id)!.textContent = "已匯出並驗證";
                  }
                }) : button(b.pinned ? "取消釘選" : "釘選", async () => {
                  await api.pin(source, !b.pinned);
                  detailRevision++;
                }),
                !g.remoteMissing && canRestore(g) && button("還原", () => restore(g, source, time(b.createdAt)), { "aria-label": `還原 ${time(b.createdAt)} 的備份` }),
              ),
            );
          }),
        )
      : h("p", {}, "SaveHub 替換這台電腦的存檔前，會先備份到這裡。"),
  );
}

/** 設定區塊顯示的是否為封存時的內容；改變時才需要重建，以免清掉未儲存的輸入。 */
let optionsArchived = false;

async function renderOptions(g: Game) {
  const archived = isArchived(g);
  // 封存期間不能修改保留設定
  const retention = archived ? null : await api.retention(g.id).catch(() => null);
  const number = (label: string, name: string, value: number, min: number, max: number) =>
    h("label", {}, label, h("input", { type: "number", name, value, min, max, required: true }));
  const nameDone = h("span", { role: "status" });
  let currentName = g.name;
  let currentKeep = g.backupKeep;
  const nameInput = h("input", { name: "name", value: g.name, maxlength: 128, required: true, disabled: archived });
  const nameForm = h(
    "form",
    { class: "options" },
    h("label", {}, "遊戲名稱", nameInput),
    h("p", { class: "hint" }, "只更新伺服器上的顯示名稱，不會改變這台電腦的存檔位置或開始同步。"),
    h("div", { class: "actions" }, nameDone, h("button", { disabled: archived }, "更新名稱")),
  );
  nameForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    nameDone.textContent = "";
    alertBox.textContent = "";
    const name = nameInput.value.trim();
    if (!name) {
      alertBox.textContent = "請輸入遊戲名稱";
      return;
    }
    if (name === currentName) {
      nameDone.textContent = "名稱沒有變更";
      return;
    }
    try {
      const updated = await api.updateGame(g.id, name);
      currentName = updated.name;
      nameInput.value = updated.name;
      nameDone.textContent = "已更新名稱";
    } catch (e) {
      if (!gameViews.get(g)?.aborted) alertBox.textContent = String(e);
    }
    await refresh();
  });
  const done = h("span", { role: "status" });
  const form = h(
    "form",
    { class: "options" },
    h("label", { class: "check" }, h("input", { type: "checkbox", name: "auto", checked: g.autoSync }), "自動同步這款遊戲"),
    number("這台電腦保留的備份份數", "backups", g.backupKeep, 1, 100),
    h("p", { class: "hint" }, "超過份數時刪除較舊的備份。已釘選，或還不能確認伺服器或其他備份有相同內容的，會一直保留。"),
    retention && number("伺服器保留的版本數", "max", retention.maxSnapshots, 1, 1000),
    retention && number("另外保留最近幾天的每日版本", "days", retention.keepDailyDays, 0, 365),
    retention && h("p", { class: "hint" }, "調低保留版數後，超出的舊版本會立即移入「寬限期版本」，預設 7 天內可釘選救回。"),
    h("div", { class: "actions" }, done, h("button", {}, "儲存設定")),
  );
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const data = new FormData(form);
    done.textContent = "";
    alertBox.textContent = "";
    try {
      const keep = Number(data.get("backups"));
      if (keep < currentKeep && !(await confirmRetention(g, keep))) return;
      await api.setOptions(g.id, data.has("auto"), keep);
      currentKeep = keep;
      if (retention) {
        await api.setRetention(g.id, { maxSnapshots: Number(data.get("max")), keepDailyDays: Number(data.get("days")) });
        detailRevision++;
      }
      done.textContent = "已儲存";
    } catch (e) {
      if (!gameViews.get(g)?.aborted) alertBox.textContent = String(e);
    }
    await refresh();
  });
  return [
    h("h2", {}, "設定"),
    nameForm,
    form,
    ...(archived ? [h("p", { class: "hint" }, "要修改遊戲名稱、伺服器的保留設定或刪除遊戲，請先解除封存。")] : []),
    h(
      "div",
      { class: "actions start" },
      archived
        ? button("解除封存", () => api.setArchived(g.id, false))
        : button("封存遊戲", () => archiveGame(g)),
      !archived && button("刪除遊戲", () => deleteGame(g)),
    ),
  ];
}

async function deleteGame(g: Game) {
  const answer = await askGame(g,
    `刪除「${g.name}」？`,
    [
      h("p", {}, "所有裝置都會停止同步這款遊戲。各裝置上的存檔與備份都會保留。"),
      h("p", {}, "伺服器會保留所有版本一段時間（預設 7 天），期間可以從「SaveHub 設定」救回，之後永久刪除。"),
    ],
    [{ value: "yes", label: "刪除遊戲" }],
  );
  if (answer) await api.deleteGame(g.id);
}

// ── SaveHub 設定 ──────────────────────────────

function renderDevices(devices: Device[]) {
  const platforms = { windows: "Windows", linux: "Linux", android: "Android" };
  const revoke = async (d: Device) => {
    const answer = await ask(
      `移除「${d.name}」？`,
      [h("p", {}, "這台裝置會立即登出並停止同步，它上面的存檔會保留。重新登入後，需要再選擇一次存檔位置。")],
      [{ value: "yes", label: "移除裝置" }],
    );
    if (!answer) return;
    await api.revokeDevice(d.id);
    await renderSettings();
  };
  deviceBox.replaceChildren(
    h("h2", {}, "裝置"),
    h(
      "ul",
      { class: "slots" },
      ...devices.map((d) =>
        h(
          "li",
          { class: "slot" },
          h("strong", {}, d.name),
          h("span", { class: "quiet" }, `${platforms[d.platform]}，最後連線 ${time(d.lastSeenAt)}`),
          d.id === state.deviceId
            ? h("span", { class: "tag" }, "這台電腦")
            : h("span", { class: "actions" }, button("移除", () => revoke(d), { "aria-label": `移除 ${d.name}` })),
        ),
      ),
    ),
  );
}

function renderStorage(s: Storage) {
  const problems = {
    ok: "",
    low_space: "伺服器的可用空間不足，新的存檔可能無法上傳。",
    unavailable: "伺服器的存檔磁碟目前無法使用，請檢查 NAS。",
  };
  storageBox.replaceChildren(
    h("h2", {}, "伺服器空間"),
    h("p", {}, `你的存檔使用 ${size(s.usedBytes)}`, s.status !== "unavailable" && `，磁碟還有 ${size(s.freeBytes)} 可用，共 ${size(s.totalBytes)}`),
    h("p", { class: "error" }, problems[s.status]),
    ...quota(s),
  );
}

/** 配額依去重後的實際容量計算，與磁碟空間分開。 */
function quota(s: Storage): Node[] {
  if (s.quotaUsedBytes === undefined) return [];
  if (s.quotaBytes == null) return [h("p", {}, `帳號配額：無限制，計入配額的容量 ${size(s.quotaUsedBytes)}。`)];
  const text = `帳號配額：已使用 ${size(s.quotaUsedBytes)}，上限 ${size(s.quotaBytes)}`;
  return [
    h("p", {}, text),
    h("meter", { min: 0, max: Math.max(s.quotaBytes, 1), value: s.quotaUsedBytes, "aria-label": text }),
    h("p", { class: "hint" }, "包含寬限期內的版本，因此可能大於上面的使用量。"),
    h("p", { class: "error" }, s.quotaUsedBytes >= s.quotaBytes ? "已達配額上限，新的存檔無法上傳。請減少保留的版本，或請伺服器管理者調高配額。" : ""),
  ];
}

function renderDeleted(games: DeletedGame[]) {
  const restoreGame = async (g: DeletedGame) => {
    await api.restoreGame(g.id);
    await renderSettings();
  };
  deletedBox.replaceChildren(
    h("h2", {}, "已刪除的遊戲"),
    games.length
      ? h(
          "ul",
          { class: "slots" },
          ...games.map((g) =>
            h(
              "li",
              { class: "slot" },
              h("strong", {}, g.name),
              h("span", { class: "quiet" }, `刪除於 ${time(g.deletedAt)}`),
              state.games.some(item => item.id === g.id && item.status?.state === "playing")
                ? h("span", { class: "quiet" }, "請先結束本機遊玩")
                : h("span", { class: "actions" }, button("救回", () => restoreGame(g), { "aria-label": `救回 ${g.name}` })),
            ),
          ),
        )
      : h("p", {}, "沒有可以救回的遊戲。"),
  );
}

function changePassword(done: HTMLElement) {
  const field = (label: string, name: string, props: Parameters<typeof h>[1]) =>
    h("label", {}, label, h("input", { name, type: "password", required: true, ...props }));
  const next = { autocomplete: "new-password", minlength: 8, maxlength: 128 };
  return edit(
    "修改密碼",
    [
      field("目前的密碼", "current", { autocomplete: "current-password" }),
      field("新密碼（至少 8 個字元）", "next", next),
      field("再輸入一次新密碼", "repeat", next),
      h("p", { class: "hint" }, "修改後，其他裝置需要用新密碼重新登入。"),
    ],
    "修改密碼",
    async (data) => {
      if (data.get("next") !== data.get("repeat")) throw "兩次輸入的新密碼不同";
      await api.changePassword(String(data.get("current")), String(data.get("next")));
      done.textContent = "密碼已修改";
    },
  );
}

function renderApp(autostart: boolean) {
  const done = h("span", { role: "status" });
  const start = h("input", { type: "checkbox", checked: autostart });
  start.addEventListener("change", async () => {
    alertBox.textContent = "";
    start.disabled = true;
    try {
      await api.setAutostart(start.checked);
    } catch (e) {
      start.checked = !start.checked;
      if (start.isConnected) alertBox.textContent = String(e);
    } finally {
      start.disabled = false;
    }
  });
  const diagnose = async () => {
    done.textContent = "";
    if (await api.exportDiagnostics()) done.textContent = "診斷資料已匯出";
  };
  const rate = h("input", { type: "number", min: 0, step: 1, value: state.backgroundKib });
  const saveRate = async () => {
    const kib = backgroundLimit(rate.value);
    await api.setBackgroundLimit(kib);
    done.textContent = kib ? `背景上下載合計上限為 ${kib} KiB/s` : "背景傳輸不限速";
  };
  appBox.replaceChildren(
    h("h2", {}, "這台電腦與帳號"),
    h("label", {}, "背景上下載合計上限（KiB/s）", rate),
    h("p", { class: "hint" }, "0 表示不限速。下一款遊戲開始背景同步時套用，手動同步不受影響。"),
    button("儲存限速", saveRate),
    h("label", { class: "check" }, start, "開機時自動啟動，並留在通知區同步"),
    h("div", { class: "actions start" }, button("修改密碼", () => changePassword(done)), button("匯出診斷資料", diagnose), done),
    h("p", { class: "hint" }, "診斷資料用於回報問題，不含密碼、登入狀態、遊戲名稱與存檔內容。"),
  );
}

async function renderSettings() {
  const { signal } = gameView;
  // 各區塊分開載入，離線時仍可使用這台電腦的設定
  const load = async <T>(box: HTMLElement, title: string, work: () => Promise<T>, show: (value: T) => void) => {
    try {
      show(await work());
    } catch (e) {
      box.replaceChildren(h("h2", {}, title), h("p", { class: "error" }, String(e)));
    }
  };
  await Promise.all([
    load(appBox, "這台電腦與帳號", api.autostart, renderApp),
    renderBackupLocation(backupLocationBox, button),
    renderUpdater(updaterBox, (message) => {
      if (!signal.aborted) alertBox.textContent = message;
    }),
    load(deviceBox, "裝置", api.devices, ({ devices }) => renderDevices(devices)),
    load(storageBox, "伺服器空間", api.storage, renderStorage),
    load(deletedBox, "已刪除的遊戲", async () => (await api.deletedGames()).filter((g) => g.deletedAt), renderDeleted),
  ]);
}

// ── 畫面 ──────────────────────────────────────

function renderSidebar(games: Game[]) {
  const newGame = () =>
    edit("新增遊戲", [h("label", {}, "遊戲名稱", h("input", { name: "name", required: true, maxlength: 128 }))], "新增遊戲", async (data) => {
      const created = await api.createGame(String(data.get("name")).trim());
      selected = created.id;
      libraryFilter = "all";
      settings = false;
      catalogOpen = false;
      await refresh();
    });
  const filters: Record<LibraryFilter, string> = { all: "全部遊戲", recent: "最近遊玩", attention: "需要處理", archived: "已封存" };
  const select = h("select", { "aria-label": "篩選遊戲" },
    ...Object.entries(filters).map(([value, label]) => h("option", { value, selected: value === libraryFilter }, label)));
  select.addEventListener("change", () => {
    libraryFilter = select.value as LibraryFilter;
    render();
  });
  sidebar.replaceChildren(
    select,
    ...(!games.length ? [h("p", { class: "hint" }, "目前沒有符合條件的遊戲。")] : []),
    h(
      "ul",
      {},
      ...games.map((g) =>
        h(
          "li",
          {},
          h(
            "button",
            {
              type: "button",
              "aria-current": !settings && !catalogOpen && g.id === selected && "true",
              "data-state": showsArchived(g) ? "archived" : g.status?.state,
              click: () => {
                selected = g.id;
                settings = false;
                catalogOpen = false;
                shown = "";
                render();
              },
            },
            h("strong", {}, g.name),
            h("span", {}, statusText(g)),
            h("small", {}, `${g.boundTargets} 個位置 · ${g.backupCount} 份備份`),
            libraryFilter === "recent" && h("small", {}, time(g.lastPlayed)),
          ),
        ),
      ),
    ),
    button("新增遊戲", newGame),
    h(
      "button",
      {
        type: "button",
        "aria-current": catalogOpen && "true",
        click: () => {
          catalogOpen = true;
          settings = false;
          shown = "";
          render();
        },
      },
      "遊戲規則清單",
    ),
    h(
      "footer",
      {},
      h("p", {}, `${state.username}，${state.deviceName}`),
      state.offline && h("p", { class: "error" }, "連不上伺服器"),
      h(
        "button",
        {
          type: "button",
          "aria-current": settings && "true",
          click: () => {
            settings = true;
            catalogOpen = false;
            shown = "";
            render();
          },
        },
        "SaveHub 設定",
      ),
      button("登出", async () => {
        const answer = await ask("登出這台裝置？", [h("p", {}, "存檔會留在這台電腦，但不再同步，直到重新登入。")], [{ value: "yes", label: "登出", primary: true }]);
        if (answer) await api.logout();
      }),
    ),
  );
}

let detailTurn = 0;
let optionsTurn = 0;
let detailRevision = 0;

async function renderDetails(g: Game, first: boolean) {
  const turn = ++detailTurn;
  const options = first || optionsArchived !== isArchived(g);
  if (options) optionsTurn = turn;
  optionsArchived = isArchived(g);
  const load = async <T>(box: HTMLElement, work: () => Promise<T>, show: (value: T) => void) => {
    // 較早開始的載入可能較晚完成，不可蓋掉新的；設定只在切換遊戲、封存或解封時載入一次
    const current = () => !gameViews.get(g)?.aborted && turn === (box === optionBox ? optionsTurn : detailTurn);
    try {
      const value = await work();
      if (current()) show(value);
    } catch (e) {
      if (current()) box.replaceChildren(h("p", { class: "error" }, String(e)));
    }
  };
  await Promise.all([
    !g.remoteMissing && load(targetBox, () => api.targets(g.id), (targets) => renderTargets(g, targets)),
    !g.remoteMissing && load(historyBox, () => renderHistory(g), (nodes) => historyBox.replaceChildren(...nodes)),
    load(backupBox, () => api.backups(g.id), (backups) => renderBackups(g, backups)),
    !g.remoteMissing && options && load(optionBox, () => renderOptions(g), (nodes) => optionBox.replaceChildren(...nodes)),
  ]);
}

function render() {
  // 篩選切換、背景同步和問題解除都有可能讓原本選取的遊戲離開清單。
  const games = filterGames(state.games, libraryFilter);
  if (!games.some(g => g.id === selected)) selected = games[0]?.id ?? null;
  const view = JSON.stringify([state, selected, settings, libraryFilter, detailRevision]);
  if (view === shown) return;
  const visible = state.loggedIn && !settings && !catalogOpen ? game() : undefined;
  const active = visible ? JSON.stringify([visible.id, !!visible.remoteMissing]) : null;
  if (activeGame !== active) {
    gameView.abort();
    gameView = new AbortController();
    activeGame = active;
    detailShown = "";
  }
  // 側欄切換時 state 可能沿用同一個物件。每次繪製都保留自己的畫面信號，
  // 以免切回同款遊戲後，先前的預覽或衝突查詢重新取得操作權。
  const g = visible && { ...visible };
  if (g) gameViews.set(g, gameView.signal);
  const before: AppState | undefined = shown ? JSON.parse(shown)[0] : undefined;
  shown = view;
  if (!state.loggedIn) {
    libraryFilter = "all";
    settings = false;
    catalogOpen = false;
    catalogView.reset();
    if (before?.loggedIn !== false) document.body.replaceChildren(loginView());
    return;
  }
  if (!before?.loggedIn) document.body.replaceChildren(sidebar, main);
  renderSidebar(games);
  if (settings) {
    // 只在進入時載入一次，狀態更新時不重建，以免失去焦點
    detailShown = "";
    if (!deviceBox.isConnected) {
      alertBox.textContent = "";
      const boxes = [appBox, backupLocationBox, updaterBox, deviceBox, storageBox, deletedBox];
      for (const box of boxes) box.replaceChildren();
      main.replaceChildren(h("h1", {}, "SaveHub 設定"), alertBox, ...boxes);
      void renderSettings();
    }
    return;
  }
  if (catalogOpen) {
    detailShown = "";
    catalogView.mount(main);
    return;
  }
  if (!g) {
    detailShown = "";
    ++detailTurn;
    if (state.games.length) main.replaceChildren(h("h1", {}, "目前沒有符合條件的遊戲。"));
    else main.replaceChildren(h("h1", {}, "還沒有遊戲"), h("p", {}, "按「新增遊戲」，再選擇它的存檔位置。"));
    return;
  }
  const panel = statusPanel(g, g.status);
  statusBox.dataset.state = showsArchived(g) ? "archived" : (g.status?.state ?? "");
  statusBox.replaceChildren(...panel);
  if (g.progressBackupFailed) {
    statusBox.append(h("p", { class: "error" }, "本機備份未完成。請確認存檔與備份位置可讀寫，並檢查剩餘空間。"));
  }
  if (!g.remoteMissing && (g.lastCompared || g.latest)) {
    const source = g.latest ? ` · 最新存檔 ${time(g.latest.latestFileModifiedAt)}（${g.latest.deviceName}）` : "";
    const base = !g.baseId ? "尚未建立同步基準" : g.baseId === g.latest?.id ? "基準為伺服器最新版" : "基準與伺服器最新版不同";
    statusBox.append(h("p", { class: "hint" }, `${base} · 上次成功比對 ${time(g.lastCompared)}${source}`));
  }
  if (!g.remoteMissing && !isArchived(g) && !["playing", "syncing", "recoveryRequired", "interrupted", "conflict", "awaitingStart", "noTargets"].includes(g.status?.state ?? "")) {
    statusBox.append(button("開始遊玩", () => startPlay(g)));
    if (!g.fixed) statusBox.append(button("固定本機版本", () => api.setFixed(g.id, true)));
  }
  if (!g.remoteMissing && state.watcherError) {
    statusBox.append(h("p", { class: "hint" }, `檔案即時監看提示：${state.watcherError}（自動同步與定期掃描仍會運作）`));
  }
  if (
    !g.remoteMissing && !isArchived(g) &&
    g.openConflictCount > 0 && canUseVersions(g) &&
    g.status?.state !== "conflict" &&
    g.status?.state !== "confirmEmpty" &&
    g.status?.state !== "syncing"
  ) {
    statusBox.append(h("p", {}, "有尚未選擇的版本（可能來自其他裝置）。", button("比較並選擇", () => showConflicts(g))));
  }
  const settled = g.status?.state !== "syncing";
  const detail = JSON.stringify([
    g.id,
    g.latest?.id,
    g.configVersion,
    g.backupCount,
    g.backupKeep,
    g.fixed,
    g.status,
    isArchived(g),
    g.openConflictCount,
    g.revision,
    detailRevision,
  ]);
  if (!detailShown || JSON.parse(detailShown)[0] !== g.id) {
    alertBox.textContent = "";
    for (const box of [targetBox, historyBox, backupBox, optionBox]) box.replaceChildren();
    main.replaceChildren(h("h1", {}, g.name), alertBox, statusBox, targetBox, historyBox, backupBox, optionBox);
    detailShown = detail;
    void renderDetails(g, true);
  } else {
    const heading = main.querySelector("h1");
    if (heading) heading.textContent = g.name;
    if (settled && detail !== detailShown) {
      // 保護狀態切換後，讀取歷史時也不可留下前一次畫面的換檔按鈕。
      if (!canUseVersions(g)) {
        historyBox.replaceChildren();
        backupBox.replaceChildren();
      }
      detailShown = detail;
      void renderDetails(g, false);
    }
  }
}

let refreshing: Promise<void> | null = null;
let again = false;

/** 合併短時間內的多次通知。 */
function refresh(): Promise<void> {
  if (refreshing) {
    again = true;
    return refreshing;
  }
  refreshing = (async () => {
    do {
      again = false;
      state = await api.state();
      render();
    } while (again);
  })().finally(() => (refreshing = null));
  return refreshing;
}

void listen<string>("open-game", async ({ payload }) => {
  await refresh();
  if (!state.loggedIn || !state.games.some(g => g.id === payload)) return;
  selected = payload;
  settings = false;
  catalogOpen = false;
  libraryFilter = "all";
  shown = "";
  render();
});
void listen("changed", () => void refresh());
void refresh();
