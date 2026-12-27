import { listen } from "@tauri-apps/api/event";
import { api, type AppState, type Backup, type Conflict, type DeletedGame, type Device, type Diffs, type Game, type HistoryStatus, type Kind, type Source, type Status, type Storage, type Summary, type Target } from "./api";
import { ask, edit, h, size, time } from "./dom";
import { createCatalogController } from "./catalog";
import { renderUpdater } from "./updater";

let state: AppState;
let selected: string | null = null;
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
const updaterBox = h("section");
const alertBox = h("p", { role: "alert", class: "error" });
const main = h("main");
const catalogView = createCatalogController({
  getGames: () => state.games,
  refreshApp: () => refresh(),
  openGame: (gameId) => {
    selected = gameId;
    settings = false;
    catalogOpen = false;
    shown = "";
    void refresh();
  },
});

const game = () => state.games.find((g) => g.id === selected);

/** 執行按鈕動作：期間停用按鈕，失敗時顯示原因。 */
function button(label: string, action: () => Promise<unknown>, props: { class?: string; "aria-label"?: string } = {}) {
  const el = h("button", { type: "button", ...props }, label);
  el.addEventListener("click", async () => {
    el.disabled = true;
    alertBox.textContent = "";
    try {
      await action();
    } catch (e) {
      alertBox.textContent = String(e);
      alertBox.scrollIntoView({ block: "nearest" });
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
  const s = g.status;
  switch (s?.state) {
    case undefined:
      return state.offline ? "離線" : g.autoSync ? "等待同步" : "自動同步已關閉";
    case "noTargets":
      return "尚未設定";
    case "synced":
      return state.offline ? "離線" : "已同步";
    case "syncing":
      return s.total ? `同步中 ${s.done}/${s.total}` : "同步中";
    case "offline":
      return s.pending ? "離線，有變更待上傳" : "離線";
    case "held":
      return "使用還原的版本";
    case "conflict":
      return "需要選擇版本";
    case "choose":
      return "需要選擇存檔";
    case "confirmEmpty":
      return "需要確認";
    case "interrupted":
      return "更新中斷，需要處理";
    case "missingBlobs":
      return "遠端缺檔待補";
    case "error":
      return "同步失敗";
  }
}

function statusPanel(g: Game, s: Status | null): (Node | string)[] {
  const line = (title: string, text: string, ...actions: Node[]) => [
    h("div", {}, h("h2", {}, title), h("p", {}, text)),
    h("div", { class: "actions" }, ...actions),
  ];
  const syncNow = button("立即同步", () => api.sync(g.id));
  switch (s?.state) {
    case "noTargets":
      return line("選擇存檔位置", "加入這款遊戲的存檔檔案或資料夾後，就會開始同步。");
    case "syncing":
      return line(statusText(g), "可以繼續使用其他功能，完成後會自動更新。");
    case "offline":
      return line(
        "連不上伺服器",
        s.pending ? "這台電腦有新的存檔，恢復連線後會自動上傳。" : "恢復連線後會自動繼續同步。",
        syncNow,
      );
    case "held":
      return line(
        "目前是還原的舊版本",
        "這份存檔只在這台電腦，繼續遊玩並存檔後會自動上傳。若還原後改過存檔位置或檔案規則，只新增檔案時不會自動上傳，請按「上傳為最新版」。",
        button("改回最新版", () => backToLatest(g)),
        button("上傳為最新版", () => api.uploadHeld(g.id), { class: "primary" }),
      );
    case "conflict":
      return line(
        "兩台裝置都有新的存檔",
        "兩份都已保存在伺服器。選擇要繼續使用的版本之前，這款遊戲會暫停同步。",
        button("比較並選擇", () => showConflicts(g, s.conflictId), { class: "primary" }),
      );
    case "choose":
      return line(
        "這台電腦與伺服器的存檔不同",
        "選擇要以哪一份為準，才會開始同步。",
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
      return line("伺服器缺少部分存檔", s.message, button("重新檢查並補傳", () => api.sync(g.id), { class: "primary" }));
    case "error":
      return line("同步失敗", s.message, button("再試一次", () => api.sync(g.id), { class: "primary" }));
    default: {
      if (state.offline) {
        return line("連不上伺服器", "目前無法與伺服器確認同步狀態，畫面保留的是最後一次已知結果。恢復連線後會自動繼續。", syncNow);
      }
      const saved = g.latest?.latestFileModifiedAt;
      return line(statusText(g), saved ? `最新存檔：${time(saved)}，來自 ${g.latest!.deviceName}` : "還沒有上傳過存檔。", syncNow);
    }
  }
}

// ── 比較與還原 ────────────────────────────────

function diffView(targets: Diffs): Node {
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
      h(
        "p",
        { class: "hint" },
        "「移除」是這台電腦（或比較基準）有、但目標版本沒有的檔案；若曾調整排除規則，其中可能有過去被排除、並非真正刪除的檔案，請點上方按鈕展開完整移除清單確認。符合目前排除規則的本機檔案不會被移除，還原前的本機存檔也會先備份。",
      ),
  ];
  return h("div", { class: "diff-block" }, ...children);
}

async function restore(g: Game, source: Source, when: string) {
  const preview = await api.preview(g.id, source);
  const answer = await ask(
    `還原 ${when} 的存檔？`,
    [h("p", {}, "只會改變這台電腦。目前的存檔會先備份。"), diffView(preview.targets)],
    [{ value: "yes", label: "還原到這台電腦", primary: true }],
  );
  if (answer) await api.restore(g.id, source, preview.token);
}

/** 更新中斷後，以目前可能新舊混合的內容繼續同步。 */
async function keepInterrupted(g: Game, source: Source | undefined, when: string) {
  const preview = source ? await api.preview(g.id, source) : await api.previewCurrent(g.id);
  const answer = await ask(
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

async function publish(g: Game, snapshot: Summary) {
  const answer = await ask(
    `把 ${time(snapshot.latestFileModifiedAt)} 的存檔發布為最新版？`,
    [h("p", {}, "所有裝置都會換成這個版本。目前的最新版仍會留在歷史中。")],
    [{ value: "yes", label: "發布為最新版", primary: true }],
  );
  if (answer && g.latest) await api.publish(g.id, snapshot.id, g.latest.id);
}

/** 放棄這台電腦的內容，改用伺服器最新版。 */
async function backToLatest(g: Game, keys?: string[]) {
  if (!g.latest) return;
  const preview = await api.preview(g.id, { type: "snapshot", id: g.latest.id });
  const answer = await ask(
    "改用伺服器上的最新版？",
    [h("p", {}, "這台電腦目前的存檔會先備份。"), diffView(preview.targets)],
    [{ value: "yes", label: "改用最新版", primary: true }],
  );
  if (answer) await api.choose(g.id, keys ?? Object.keys(preview.targets), true, g.latest.id, preview.token);
}

async function confirmEmpty(g: Game, keys: string[], token: string) {
  const answer = await ask(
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
      h("dt", {}, "裝置 ID"),
      h("dd", { class: "quiet" }, summary.deviceId),
    ),
    ...extra,
  );
}

async function chooseSide(g: Game, keys: string[]) {
  if (!g.latest) return;
  const preview = await api.preview(g.id, { type: "snapshot", id: g.latest.id });
  const targets = Object.fromEntries(keys.map((key) => [key, preview.targets[key]]));
  const answer = await ask(
    "要以哪一份存檔為準？",
    [
      slot(g.latest, g.latest.deviceName, true),
      h("p", {}, `改用伺服器版本時，這台電腦的「${keys.join("」「")}」會有以下變動，並先備份：`),
      diffView(targets),
    ],
    [
      { value: "local", label: "使用這台電腦的存檔" },
      { value: "remote", label: "使用伺服器的存檔" },
    ],
  );
  if (answer) await api.choose(g.id, keys, answer === "remote", g.latest.id, preview.token);
}

/** 列出未解決的衝突供使用者挑選（例如來自其他裝置的衝突）。 */
async function pickConflict(candidates: Conflict[], localConflictId: string | null): Promise<string> {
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
  return ask(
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
  if (!conflicts.length) {
    // 衝突可能已在其他裝置解決；同步一次以清除本機記錄的衝突狀態
    await api.sync(g.id);
    return;
  }
  const preferred = conflictId ?? (g.status?.state === "conflict" ? g.status.conflictId : undefined) ?? localConflictId;
  let conflict = conflicts.find((c) => c.id === preferred);
  if (!conflict) {
    // 本機衝突未由 conflictId 命中時（通常為其他裝置的衝突），提供選擇清單
    const picked = await pickConflict(conflicts, localConflictId);
    if (!picked) return;
    conflict = conflicts.find((c) => c.id === picked);
    if (!conflict) return;
  }
  const { local, latest } = conflict;
  const isLocalConflict = local.deviceId === state.deviceId || conflict.id === localConflictId;
  const localLabel = local.deviceId === state.deviceId ? "使用這台電腦的版本" : `使用 ${local.deviceName} 的版本`;
  const answer = await ask(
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
      h("p", {}, `${local.deviceName} 的版本涵蓋目標「${Object.keys(conflict.targets).join("」「")}」，與目前伺服器最新版相比：`),
      diffView(conflict.targets),
      h("p", {}, `選「${local.deviceName} 的版本」時，目前的伺服器最新版仍會保留在「版本歷史」中。`),
      h(
        "p",
        {},
        `未選的「${local.deviceName}」衝突版本不會留在一般版本歷史：若未釘選，會移入寬限期（預設 7 天，實際期限以「版本歷史 → 寬限期版本」的預定永久刪除時間為準），逾期將永久刪除；期限內仍可釘選救回或還原。若要確保保留，可先取消，到「衝突版本」頁將它釘選後再回來選擇（解決後也會以 completed 留在版本歷史）。`,
      ),
    ],
    [
      { value: "local", label: localLabel },
      { value: "latest", label: "使用伺服器最新版" },
    ],
  );
  if (answer) await api.resolve(g.id, conflict.id, answer === "local", latest.id);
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
    "加入存檔位置",
    [
      h("label", {}, "類型", kind),
      pathField(() => kind.value as Kind),
      h(
        "label",
        {},
        "名稱",
        h("input", { name: "key", required: true, pattern: "[a-z0-9][a-z0-9_\\-]{0,63}", value: used ? "" : "save", "aria-describedby": "key-hint" }),
      ),
      h("p", { id: "key-hint", class: "hint" }, "其他裝置以這個名稱辨識同一份存檔。只能用小寫英文、數字、- 與 _，之後不能更改。"),
    ],
    "加入並開始同步",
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
  const answer = await ask(
    `停止同步「${target.key}」？`,
    [h("p", {}, "各裝置上的檔案與歷史版本都會保留。只停這台電腦時，其他裝置會繼續同步。")],
    [
      { value: "all", label: "所有裝置都停止" },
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
  targetBox.replaceChildren(
    h("header", {}, h("h2", {}, "存檔位置"), button("加入位置", () => addTarget(g, targets))),
    targets.length
      ? h(
          "ul",
          { class: "targets" },
          ...targets.map((t) =>
            h(
              "li",
              {},
              h("strong", {}, t.key),
              h("span", { class: "path" }, t.path ?? "這台電腦尚未設定"),
              h(
                "span",
                { class: "actions" },
                button(t.path ? "變更" : "設定位置", () => bind(t), { class: t.path ? undefined : "primary", "aria-label": `${t.path ? "變更" : "設定"} ${t.key} 的位置` }),
                t.kind === "directory" && button("規則", () => editRules(g, t), { "aria-label": `${t.key} 的檔案規則` }),
                button("停止", () => removeTarget(g, t), { "aria-label": `停止同步 ${t.key}` }),
              ),
            ),
          ),
        )
      : h("p", {}, "還沒有存檔位置。"),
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
      latest && h("span", { class: "tag" }, "最新版"),
      s.status === "conflicted" && h("span", { class: "tag" }, "衝突版本"),
      s.pinned && h("span", { class: "tag" }, "已釘選"),
      s.purgeAt
        ? h("span", { class: "quiet" }, `預定永久刪除：${time(s.purgeAt)}`)
        : s.status === "conflicted" && h("span", { class: "quiet" }, "尚未進入寬限期"),
      h(
        "span",
        { class: "actions" },
        pin,
        button("還原", () => restore(g, { type: "snapshot", id: s.id }, when), { "aria-label": `還原 ${when} 的版本` }),
        !latest && s.status !== "conflicted" && button("發布為最新版", () => publish(g, s)),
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
  return [h("h2", {}, "版本歷史"), tabs, desc, note, content, more];
}

function renderBackups(g: Game, backups: Backup[]) {
  const reasons = { download: "下載新版前", restore: "還原前" };
  backupBox.replaceChildren(
    h("h2", {}, "這台電腦的備份"),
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
              b.pinned && h("span", { class: "tag" }, "已釘選"),
              h(
                "span",
                { class: "actions" },
                button(b.pinned ? "取消釘選" : "釘選", async () => {
                  await api.pin(source, !b.pinned);
                  detailShown = "";
                }),
                button("還原", () => restore(g, source, time(b.createdAt)), { "aria-label": `還原 ${time(b.createdAt)} 的備份` }),
              ),
            );
          }),
        )
      : h("p", {}, "SaveHub 替換這台電腦的存檔前，會先備份到這裡。"),
  );
}

async function renderOptions(g: Game) {
  const retention = await api.retention(g.id).catch(() => null);
  const number = (label: string, name: string, value: number, min: number, max: number) =>
    h("label", {}, label, h("input", { type: "number", name, value, min, max, required: true }));
  const done = h("span", { role: "status" });
  const form = h(
    "form",
    { class: "options" },
    h("label", { class: "check" }, h("input", { type: "checkbox", name: "auto", checked: g.autoSync }), "自動同步這款遊戲"),
    number("這台電腦保留的備份份數", "backups", g.backupKeep, 1, 100),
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
      await api.setOptions(g.id, data.has("auto"), Number(data.get("backups")));
      if (retention) {
        await api.setRetention(g.id, { maxSnapshots: Number(data.get("max")), keepDailyDays: Number(data.get("days")) });
        detailRevision++;
      }
      done.textContent = "已儲存";
    } catch (e) {
      alertBox.textContent = String(e);
    }
    await refresh();
  });
  return [h("h2", {}, "設定"), form, h("div", {}, button("刪除遊戲", () => deleteGame(g)))];
}

async function deleteGame(g: Game) {
  const answer = await ask(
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
  );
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
              h("span", { class: "actions" }, button("救回", () => restoreGame(g), { "aria-label": `救回 ${g.name}` })),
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
      alertBox.textContent = String(e);
    } finally {
      start.disabled = false;
    }
  });
  const diagnose = async () => {
    done.textContent = "";
    if (await api.exportDiagnostics()) done.textContent = "診斷資料已匯出";
  };
  appBox.replaceChildren(
    h("h2", {}, "這台電腦與帳號"),
    h("label", { class: "check" }, start, "開機時自動啟動，並留在通知區同步"),
    h("div", { class: "actions start" }, button("修改密碼", () => changePassword(done)), button("匯出診斷資料", diagnose), done),
    h("p", { class: "hint" }, "診斷資料用於回報問題，不含密碼、登入狀態、遊戲名稱與存檔內容。"),
  );
}

async function renderSettings() {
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
    renderUpdater(updaterBox, (message) => {
      alertBox.textContent = message;
    }),
    load(deviceBox, "裝置", api.devices, ({ devices }) => renderDevices(devices)),
    load(storageBox, "伺服器空間", api.storage, renderStorage),
    load(deletedBox, "已刪除的遊戲", api.deletedGames, renderDeleted),
  ]);
}

// ── 畫面 ──────────────────────────────────────

function renderSidebar() {
  const newGame = () =>
    edit("新增遊戲", [h("label", {}, "遊戲名稱", h("input", { name: "name", required: true, maxlength: 128 }))], "新增遊戲", async (data) => {
      const created = await api.createGame(String(data.get("name")).trim());
      selected = created.id;
      settings = false;
      catalogOpen = false;
      await refresh();
    });
  sidebar.replaceChildren(
    h(
      "ul",
      {},
      ...state.games.map((g) =>
        h(
          "li",
          {},
          h(
            "button",
            {
              type: "button",
              "aria-current": !settings && !catalogOpen && g.id === selected && "true",
              "data-state": g.status?.state,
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
let detailRevision = 0;

async function renderDetails(g: Game, first: boolean) {
  const turn = ++detailTurn;
  const load = async <T>(box: HTMLElement, work: () => Promise<T>, show: (value: T) => void) => {
    // 較早開始的載入可能較晚完成，不可蓋掉新的；設定只在切換遊戲時載入一次
    const current = () => (box === optionBox ? selected === g.id : turn === detailTurn);
    try {
      const value = await work();
      if (current()) show(value);
    } catch (e) {
      if (current()) box.replaceChildren(h("p", { class: "error" }, String(e)));
    }
  };
  await Promise.all([
    load(targetBox, () => api.targets(g.id), (targets) => renderTargets(g, targets)),
    load(historyBox, () => renderHistory(g), (nodes) => historyBox.replaceChildren(...nodes)),
    load(backupBox, () => api.backups(g.id), (backups) => renderBackups(g, backups)),
    first && load(optionBox, () => renderOptions(g), (nodes) => optionBox.replaceChildren(...nodes)),
  ]);
}

function render() {
  const view = JSON.stringify([state, selected, settings, detailRevision]);
  if (view === shown) return;
  const before: AppState | undefined = shown ? JSON.parse(shown)[0] : undefined;
  shown = view;
  if (!state.loggedIn) {
    settings = false;
    catalogOpen = false;
    catalogView.reset();
    if (before?.loggedIn !== false) document.body.replaceChildren(loginView());
    return;
  }
  if (!before?.loggedIn) document.body.replaceChildren(sidebar, main);
  if (!game()) selected = state.games[0]?.id ?? null;
  renderSidebar();
  if (settings) {
    // 只在進入時載入一次，狀態更新時不重建，以免失去焦點
    detailShown = "";
    if (!deviceBox.isConnected) {
      alertBox.textContent = "";
      const boxes = [appBox, updaterBox, deviceBox, storageBox, deletedBox];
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
  const g = game();
  if (!g) {
    detailShown = "";
    main.replaceChildren(h("h1", {}, "還沒有遊戲"), h("p", {}, "按「新增遊戲」，再選擇它的存檔位置。"));
    return;
  }
  const panel = statusPanel(g, g.status);
  statusBox.dataset.state = g.status?.state ?? "";
  statusBox.replaceChildren(...panel);
  if (state.watcherError) {
    statusBox.append(h("p", { class: "hint" }, `檔案即時監看提示：${state.watcherError}（自動同步與定期掃描仍會運作）`));
  }
  if (
    g.openConflictCount > 0 &&
    g.status?.state !== "conflict" &&
    g.status?.state !== "confirmEmpty" &&
    g.status?.state !== "syncing"
  ) {
    statusBox.append(h("p", {}, "有尚未選擇的版本（可能來自其他裝置）。", button("比較並選擇", () => showConflicts(g))));
  }
  const settled = g.status?.state !== "syncing";
  const detail = JSON.stringify([g.id, g.latest?.id, g.configVersion, g.status, g.openConflictCount, g.revision, detailRevision]);
  if (!detailShown.includes(g.id)) {
    alertBox.textContent = "";
    for (const box of [targetBox, historyBox, backupBox, optionBox]) box.replaceChildren();
    main.replaceChildren(h("h1", {}, g.name), alertBox, statusBox, targetBox, historyBox, backupBox, optionBox);
    detailShown = detail;
    void renderDetails(g, true);
  } else if (settled && detail !== detailShown) {
    detailShown = detail;
    void renderDetails(g, false);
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

void listen("changed", () => void refresh());
void refresh();
