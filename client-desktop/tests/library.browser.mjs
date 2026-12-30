// npm run build && node --test tests/library.browser.mjs
// 透過本機 Chrome 操作正式前端。Tauri 指令使用記憶體內的測試資料，不存取遊戲或帳號。
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { once } from "node:events";

const html = await readFile(new URL("../dist/index.html", import.meta.url), "utf8");
const script = html.match(/src="(\/assets\/[^"]+\.js)"/)[1];
const bundle = await readFile(new URL("../dist" + script, import.meta.url));

async function run(scenario, script) {
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const next = () => new Promise(resolve => setTimeout(resolve, 10));
  const find = (label, root = document) => [...root.querySelectorAll("button")].find(b => b.textContent === label);
  const filter = value => {
    const field = document.querySelector('select[aria-label="篩選遊戲"]');
    field.value = value;
    field.dispatchEvent(new Event("change"));
  };
  const game = { id: "a1", name: "遊戲甲", status: { state: "synced" }, autoSync: true, boundTargets: 1,
    openConflictCount: 0, archivedAt: null, backupCount: 0, backupKeep: 5, latest: null };
  const games = [game, { ...game, id: "b2", name: "遊戲乙", status: { state: "recoveryRequired" } }];
  const calls = [];
  const listeners = {};
  const commands = {
    state: () => ({ loggedIn: true, deviceName: "本機", games: structuredClone(games) }),
    targets: () => [], backups: () => [], history: () => ({ snapshots: [], meta: { totalPages: 1 } }),
    retention: () => null,
  };
  window.__TAURI_INTERNALS__ = {
    transformCallback: fn => fn,
    invoke: async (cmd, args) => {
      if (cmd === "plugin:event|listen") { listeners[args.event] = args.handler; return 1; }
      calls.push({ cmd, args });
      return commands[cmd]?.(args);
    },
  };
  try {
    await import(script);
    await next();
    await scenario({ check, next, find, filter, games, calls, commands,
      openGame: async id => { await listeners["open-game"]({ payload: id }); await next(); },
      refresh: async () => { listeners.changed({}); await next(); } });
    await fetch("/result", { method: "POST", body: "PASS" });
  } catch (e) {
    await fetch("/result", { method: "POST", body: e.message });
  }
}

function browser(name, scenario) {
  test(name, async t => {
    const profile = await mkdtemp(join(tmpdir(), "savehub-ui-"));
    t.after(() => rm(profile, { recursive: true, force: true, maxRetries: 3 }));
    const result = Promise.withResolvers();
    const server = createServer((req, res) => {
      if (req.url === "/result" && req.method === "POST") {
        let message = "";
        req.on("data", bytes => { message += bytes; });
        req.on("end", () => { res.end(); result.resolve(message); });
        return;
      }
      if (req.url === script) return res.writeHead(200, { "Content-Type": "text/javascript" }).end(bundle);
      if (req.url !== "/") return res.writeHead(404).end();
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" })
        .end(`<!doctype html><body><script type="module">await (${run})(${scenario}, "${script}")</script></body>`);
    });
    await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
    t.after(() => { server.close(); server.closeAllConnections(); });
    const chrome = spawn(process.env.CHROME_BIN || "google-chrome", [
      "--headless", "--no-first-run", "--disable-background-networking", "--disable-sync", "--remote-debugging-pipe",
      "--user-data-dir=" + join(profile, "data"), "http://127.0.0.1:" + server.address().port,
    ], {
      env: { ...process.env, TMPDIR: profile, TEMP: profile, TMP: profile },
      stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"],
    });
    const exited = once(chrome, "close");
    const timeout = setTimeout(() => result.reject(Error("前端互動逾時")), 30000);
    try {
      const message = await Promise.race([result.promise, exited.then(() => "Chrome 提早結束")]);
      assert.equal(message, "PASS");
    } finally {
      clearTimeout(timeout);
      // 讓 Chrome 完成設定檔寫入再清理，避免背景程序重新建立剛刪除的目錄。
      if (chrome.exitCode === null && chrome.signalCode === null && chrome.pid) {
        const pipe = chrome.stdio[3];
        pipe.on("error", () => chrome.kill());
        pipe.end(JSON.stringify({ id: 1, method: "Browser.close" }) + "\0");
      }
      const stop = setTimeout(() => chrome.kill(), 5000);
      try { await exited; } finally { clearTimeout(stop); }
    }
  });
}

browser("切換篩選及問題解除後，詳情只允許操作可見的遊戲", async ({ check, filter, games, refresh }) => {
  const title = () => document.querySelector("main h1")?.textContent;
  check(title() === "遊戲甲", "預設清單未載入");
  filter("attention");
  check(title() === "遊戲乙", "篩選後仍能操作清單外的遊戲甲");
  games[1].status = { state: "synced" };
  await refresh();
  check(!document.querySelector("main button"), "問題全數解除後仍有可操作的遊戲");
  check(document.querySelector("main").textContent.includes("沒有符合"), "篩選空清單誤導使用者重新建遊戲");
  filter("all");
  check(title() === "遊戲甲", "恢復全部遊戲後詳情未重建");
});

browser("同步方向和已完成數量隨階段更新，換檔中優先提示等候", async ({ games, refresh, check, find }) => {
  const game = games[0];
  const status = () => document.querySelector("main .status");
  const phase = async (phase, done, total, expected) => {
    game.status = { state: "syncing", phase, done, total };
    await refresh();
    check(document.querySelector("nav li button[aria-current] span")?.textContent === expected, "側欄未更新為" + expected);
    check(status().querySelector("h2")?.textContent === expected, "詳情未更新為" + expected);
    check(!find("開始遊玩") && !status().querySelector("button"), "同步中顯示可變更進度的操作");
  };
  await phase("checking", 0, 0, "比對中");
  for (const [kind, label, done] of [["upload", "上傳中", 0], ["upload", "上傳中", 1], ["download", "下載中", 2]]) {
    await phase(kind, done, 3, label + " " + done + "/3 項");
    const meter = status().querySelector("progress");
    check(meter?.value === done && meter.max === 3 && meter.getAttribute("aria-label")?.includes(label), "傳輸進度錯誤");
    check(status().textContent.includes("相同內容"), "沒有說明傳輸數量的計算方式");
  }
  game.deferred = true;
  await phase("applying", 3, 3, "換檔中");
  check(status().textContent.includes("請等候") && status().textContent.includes("遊戲關閉"), "換檔時未提醒保持遊戲關閉");
  check(!status().querySelector("progress"), "換檔中仍顯示上一階段的傳輸進度");
});

browser("舊版或未知同步階段不猜測方向，未取得總數時不顯示零分母", async ({ games, refresh, check }) => {
  const game = games[0];
  for (const phase of [undefined, "future"]) {
    game.status = { state: "syncing", phase, done: 2, total: 5 };
    await refresh();
    check(document.querySelector("main .status h2")?.textContent === "同步中 2/5", "舊版或未知階段的進度丟失");
  }
  game.status = { state: "syncing", phase: "download", done: 0, total: 0 };
  await refresh();
  check(document.querySelector("main .status h2")?.textContent === "下載中", "未取得傳輸總數時錯誤顯示進度");
});

browser("本機備份失敗列入需要處理，保留遊玩或暫停狀態，恢復後移除提示", async ({ games, refresh, filter, check, find }) => {
  const game = games[0];
  game.autoSync = false;
  game.status = { state: "playing", localOnly: true };
  game.progressBackupFailed = true;
  games[1].status = { state: "synced" };
  await refresh();
  filter("attention");
  const warning = () => document.querySelector("main .status .error")?.textContent.includes("本機備份未完成");
  check(find("結束遊玩並同步"), "需要處理漏列遊玩備份失敗或遊玩保護消失");
  check(warning(), "遊玩時沒有本機備份失敗提示");
  game.status = { state: "held" };
  game.fixed = true;
  await refresh();
  check(find("解除固定並比對") && warning(), "固定本機時漏掉備份失敗或原操作");
  game.fixed = false;
  game.deferred = true;
  await refresh();
  check(find("恢復同步") && warning(), "稍後決定時漏掉備份失敗或原操作");
  game.progressBackupFailed = false;
  await refresh();
  check(find("恢復同步") && !warning(), "備份恢復不應解除暫停或保留錯誤提示");
  game.deferred = false;
  await refresh();
  check(!document.querySelector("main button"), "問題解除後仍在需要處理清單");
});

browser("待復原時保留復原入口，不顯示開始遊玩、固定或無法執行的換檔", async ({ games, commands, refresh, filter, check, find }) => {
  commands.history = () => ({ snapshots: [{ id: "v0", fileCount: 1, totalBytes: 4, purgeAt: null }], meta: { totalPages: 1 } });
  commands.backups = () => [{ id: "b1", reason: "play", pinned: false }];
  games[1].openConflictCount = 1;
  filter("attention");
  await refresh();
  check(find("檢查復原"), "待復原時沒有復原入口");
  for (const name of ["開始遊玩", "固定本機版本", "比較並選擇", "還原", "還原單一檔案", "發布為最新版"]) {
    check(!find(name), "待復原仍顯示「" + name + "」");
  }
  check(find("匯出"), "待復原時應保留匯出");
  games[1].status = { state: "interrupted", backupId: "b1" };
  await refresh();
  check(find("改回中斷前的存檔") && find("還原"), "中斷後選版仍需要整份還原入口");
  check(!find("還原單一檔案") && !find("發布為最新版"), "中斷後不應提供單檔替換或發布");
});

browser("遊玩期間即使其他裝置封存遊戲，仍顯示本機保護和結束入口", async ({ games, commands, refresh, check, find }) => {
  commands.history = () => ({ snapshots: [{ id: "v0", fileCount: 1, totalBytes: 4, purgeAt: null }], meta: { totalPages: 1 } });
  commands.backups = () => [{ id: "b1", reason: "play" }];
  const game = games[0];
  game.status = { state: "playing", localOnly: true };
  game.openConflictCount = 1;
  game.archivedAt = "2026-01-01T00:00:00Z";
  await refresh();
  check(find("結束遊玩並同步"), "封存蓋掉遊玩保護");
  check(document.querySelector("nav li button[aria-current] span").textContent === "遊玩保護中", "側欄漏掉遊玩保護");
  game.archivedAt = null;
  await refresh();
  for (const name of ["比較並選擇", "核對伺服器最新版", "還原", "還原單一檔案", "發布為最新版"]) {
    check(!find(name), "遊玩期間仍顯示「" + name + "」");
  }
});

browser("備份份數改變時重新載入，核對失敗及最新版改變時不沿用上次結果", async ({
  games, commands, calls, refresh, check, find, next,
}) => {
  const game = games[0];
  const backups = [{ id: "first", reason: "play" }, { id: "second", reason: "restore" }, { id: "bad", reason: "play" }];
  commands.backups = () => backups;
  game.backupCount = backups.length;
  await refresh();
  const labels = () => [...document.querySelectorAll("main li.slot .tag")].map(el => el.textContent);
  check(labels().join() === "尚未核對,尚未核對,尚未核對", "份數改變但清單沒有重載");
  check(!calls.some(c => c.cmd === "compare_backups"), "載入清單時不應自動核對");
  commands.compare_backups = () => ({ first: true, second: false, bad: null });
  const compare = async () => { find("核對伺服器最新版").click(); await next(); };
  await compare();
  check(labels().join() === "與最新版相符,與最新版不同，可能含未上傳進度,無法核對", "沒有逐份顯示核對結果");
  check(calls.filter(c => c.cmd === "compare_backups").length === 1, "一次按鈕發出多次核對請求");
  commands.compare_backups = () => { throw Error("離線"); };
  await compare();
  check(labels().join() === "無法核對,無法核對,無法核對", "失敗後仍標記相符");
  let finish;
  commands.compare_backups = () => new Promise(resolve => { finish = resolve; });
  await compare();
  game.latest = { id: "new", deviceName: "手機" };
  await refresh();
  finish({ first: true });
  await next();
  check(labels().every(label => label === "尚未核對") && labels().length === 3, "舊回應覆蓋新版清單");
});

browser("套用前顯示實際備份位置，取消、暫停、同意換檔送出不同指令", async ({
  games, commands, calls, refresh, find, next, check,
}) => {
  const game = games[0];
  const file = { path: "slot.sav", size: 8, modifiedAt: "2026-01-01T00:00:00Z" };
  game.latest = { id: "v2", deviceName: "手機", totalBytes: 8, fileCount: 1 };
  game.status = { state: "staged", keys: ["save"] };
  commands.backup_location = () => ({ path: "D:\\SafeCopy", error: null });
  commands.preview = () => ({ token: "local:remote", targets: { save: { added: [], changed: [file], removed: [] } } });
  commands.preview_current = () => ({ token: "local", targets: { save: { added: [file], changed: [], removed: [] } } });
  await refresh();
  const operations = () => calls.filter(c => ["choose", "sync", "set_deferred"].includes(c.cmd));
  async function open() {
    find("比較並套用…").click();
    await next();
    const dialog = document.querySelector("dialog");
    check(dialog?.textContent.includes("D:\\SafeCopy"), "選版前未告知備份位置");
    check(dialog.textContent.includes("save/slot.sav"), "缺少差異");
    check(find("使用伺服器的存檔").disabled, "未關閉遊戲就能換檔");
    return dialog;
  }
  async function submit(dialog, label) {
    const closed = new Promise(resolve => dialog.addEventListener("close", resolve, { once: true }));
    find(label, dialog).click();
    await closed;
    await next();
  }
  await submit(await open(), "取消");
  check(!operations().length, "取消不應改變排程或存檔");
  await submit(await open(), "保留兩份，稍後決定");
  check(operations().length === 1 && operations()[0].cmd === "set_deferred" && operations()[0].args.deferred, "暫停誤送換檔" + JSON.stringify(operations()));
  const dialog = await open();
  dialog.querySelector("input").click();
  await submit(dialog, "使用伺服器的存檔");
  const op = operations()[1];
  check(operations().length === 2 && op.cmd === "choose" && op.args.useRemote && op.args.token === "local:remote"
    && op.args.snapshotId === "v2" && op.args.gameId === game.id, "確認未綁定原本的預覽和版本");
});

browser("舊同步狀態不能蓋過新版、衝突、缺檔、未設定位置或固定保護", async ({ games, check, refresh }) => {
  const game = games[0];
  const status = () => document.querySelector("nav li button[aria-current] span").textContent;
  game.baseId = "old";
  game.latest = { id: "new", deviceName: "手機", fileCount: 1, totalBytes: 8 };
  await refresh();
  check(status().includes("比對"), "基準落後仍顯示已同步");
  game.baseId = "new";
  game.openConflictCount = 1;
  await refresh();
  check(status().includes("選擇版本"), "有未解決衝突仍顯示已同步");
  game.openConflictCount = 0;
  game.hasMissingBlobs = true;
  await refresh();
  check(status().includes("缺檔"), "伺服器缺檔仍顯示已同步");
  game.hasMissingBlobs = false;
  game.boundTargets = 0;
  await refresh();
  check(status().includes("尚未設定"), "沒有綁定仍顯示已同步");
  game.boundTargets = 1;
  game.fixed = true;
  game.status = { state: "held" };
  await refresh();
  check(status().includes("固定"), "固定版本誤標為一般還原");
});

browser("手動模式離線時不承諾自動上傳", async ({ games, check, refresh }) => {
  const game = games[0];
  game.autoSync = false;
  for (const pending of [true, false]) {
    game.status = { state: "offline", pending };
    await refresh();
    const message = document.querySelector("main .status").textContent;
    check(!message.includes("自動上傳") && !message.includes("自動繼續"), "手動模式誤稱自動重試");
    check(message.includes("手動"), "沒有說明重新連線後的操作");
  }
});

browser("切換遊戲時捨棄遲到的預覽，並取消已開啟的選版", async ({
  games, commands, calls, refresh, find, next, check, filter,
}) => {
  const game = games[0];
  game.latest = { id: "v2", deviceName: "手機", totalBytes: 8, fileCount: 1 };
  game.status = { state: "staged", keys: ["save"] };
  const targets = { save: { added: [], changed: [], removed: [] } };
  commands.preview = () => ({ token: "local:remote", targets });
  commands.preview_current = () => ({ token: "local", targets });
  let finish;
  commands.backup_location = () => new Promise(resolve => { finish = resolve; });
  await refresh();
  filter("attention");
  find("比較並套用…").click();
  await next();
  game.status = { state: "synced" };
  await refresh();
  check(document.querySelector("main h1").textContent === "遊戲乙", "沒有切換遊戲");
  finish({ path: "D:\\SafeCopy" });
  await next();
  check(!document.querySelector("dialog[open]"), "遊戲甲的預覽蓋在遊戲乙上");
  game.status = { state: "staged", keys: ["save"] };
  commands.backup_location = () => ({ path: "D:\\SafeCopy" });
  await refresh();
  document.querySelector("nav li button").click();
  find("比較並套用…").click();
  await next();
  check(document.querySelector("dialog[open]")?.textContent.includes("遊戲甲"), "選版未標示遊戲名稱");
  game.status = { state: "synced" };
  await refresh();
  check(!document.querySelector("dialog[open]"), "切換到乙還能確認甲的選版");
  check(!calls.some(c => ["set_deferred", "choose", "sync"].includes(c.cmd)), "取消時誤改同步狀態");
});

browser("側欄切回同款遊戲時，離開前的預覽不會重新開啟", async ({
  games, commands, refresh, find, next, check,
}) => {
  games[0].latest = { id: "v2", deviceName: "手機", totalBytes: 8, fileCount: 1 };
  games[0].status = { state: "staged", keys: ["save"] };
  const targets = { save: { added: [], changed: [], removed: [] } };
  commands.preview = () => ({ token: "local:remote", targets });
  commands.preview_current = () => ({ token: "local", targets });
  let finish;
  commands.backup_location = () => new Promise(resolve => { finish = resolve; });
  await refresh();
  find("比較並套用…").click();
  await next();
  document.querySelectorAll("nav li button")[1].click();
  document.querySelectorAll("nav li button")[0].click();
  finish({ path: "D:\\SafeCopy" });
  await next();
  check(!document.querySelector("dialog[open]"), "已離開的預覽重新出現");
  commands.backup_location = () => ({ path: "D:\\SafeCopy" });
  find("比較並套用…").click();
  await next();
  check(document.querySelector("dialog[open]")?.textContent.includes("遊戲甲"), "切回後無法重新選版");
});

browser("側欄切回同款遊戲時，過期的衝突查詢不可觸發同步", async ({
  games, commands, calls, refresh, find, next, check,
}) => {
  games[0].status = { state: "conflict", conflictId: "c1" };
  let finish;
  commands.conflicts = () => new Promise(resolve => { finish = resolve; });
  await refresh();
  find("比較並選擇").click();
  document.querySelectorAll("nav li button")[1].click();
  document.querySelectorAll("nav li button")[0].click();
  finish({ localConflictId: null, conflicts: [] });
  await next();
  check(!calls.some(c => c.cmd === "sync"), "已離開的衝突查詢觸發同步");
});

browser("遊玩中遠端遊戲消失時只允許本機備份、匯出及結束遊玩", async ({
  games, calls, commands, refresh, next, find, check, filter,
}) => {
  const g = games[0];
  g.status = { state: "playing", localOnly: true };
  await refresh();
  find("結束遊玩並同步").click();
  await next();
  g.remoteMissing = true;
  g.backupCount = 1;
  commands.backups = () => [{ id: "copy", createdAt: "2026-01-01T00:00:00Z", reason: "play" }];
  calls.length = 0;
  await refresh();
  check(!document.querySelector("dialog[open]"), "刪除後仍可透過舊對話框上傳");
  filter("attention");
  const main = document.querySelector("main");
  check(main.textContent.includes("遠端已找不到遊戲"), "遺失遠端的遊戲沒有保護提示");
  check([...main.querySelectorAll("button")].map(b => b.textContent).sort().join() ===
    ["備份本機進度", "結束遊玩", "匯出本機備份"].sort().join(), "仍可修改設定或操作遠端版本");
  check(!calls.some(c => ["history", "targets", "retention", "compare_backups"].includes(c.cmd)), "本機模式仍查詢遠端遊戲");
  find("備份本機進度").click();
  await next();
  find("匯出本機備份").click();
  await next();
  find("選擇匯出位置").click();
  await next();
  find("結束遊玩").click();
  await next();
  find("已關閉遊戲，僅結束本機保護").click();
  await next();
  for (const cmd of ["backup_play_local", "export_play_backup", "end_play_local"]) {
    check(calls.some(c => c.cmd === cmd && c.args.gameId === g.id), "未操作本機進度 " + cmd);
  }
  check(!calls.some(c => ["sync", "end_play", "create_game"].includes(c.cmd)), "結束時不應上傳或自動重建");
  filter("all");
  g.remoteMissing = false;
  await refresh();
  await next();
  check(find("結束遊玩並同步") && find("儲存設定"), "遊戲恢復後正常介面未重新載入");
});

browser("切換遊戲後，舊查詢的錯誤不會出現在另一款遊戲", async ({
  games, commands, refresh, find, next, check,
}) => {
  games[0].status = { state: "conflict", conflictId: "c1" };
  let fail;
  commands.conflicts = () => new Promise((_, reject) => { fail = reject; });
  await refresh();
  find("比較並選擇").click();
  document.querySelectorAll("nav li button")[1].click();
  fail("遊戲甲查詢失敗");
  await next();
  check(!document.querySelector("main [role=alert]").textContent, "遊戲乙顯示了遊戲甲的錯誤");
});

browser("切回同款遊戲時，離開前的保留設定不得覆蓋新輸入", async ({
  commands, next, check,
}) => {
  let finish;
  commands.retention = ({ gameId }) => gameId === "a1" && !finish
    ? new Promise(resolve => { finish = resolve; })
    : { maxSnapshots: 20, keepDailyDays: 5 };
  for (const index of [1, 0, 1, 0]) document.querySelectorAll("nav li button")[index].click();
  await next();
  const input = () => document.querySelector("input[name=max]");
  input().value = "30";
  finish({ maxSnapshots: 2, keepDailyDays: 1 });
  await next();
  check(input().value === "30", "較早讀取的保留設定覆蓋了新輸入");
});

browser("釘選與解除後即時更新標記，下一次點擊送出相反操作", async ({
  games, commands, calls, refresh, find, next, check,
}) => {
  let pinned = true;
  commands.backups = () => [{ id: "keep", reason: "play", pinned }];
  commands.pin = args => { pinned = args.pinned; };
  games[0].backupCount = 1;
  await refresh();
  const hasTag = () => [...document.querySelectorAll("li.slot .tag")].some(el => el.textContent === "已釘選");
  check(hasTag(), "未載入釘選備份");
  find("取消釘選").click();
  await next();
  check(!hasTag() && find("釘選"), "已解除釘選仍顯示受保護");
  find("釘選").click();
  await next();
  check(hasTag() && find("取消釘選"), "已釘選但未顯示保護");
  const sent = calls.filter(c => c.cmd === "pin").map(c => c.args.pinned);
  check(sent.join() === "false,true", "重複送出同一方向的釘選");
});

browser("從通知直達待處理遊戲，過期通知不誤開別款或執行復原", async ({
  check, games, filter, openGame, calls, find,
}) => {
  filter("recent");
  await openGame(games[1].id);
  check(document.querySelector("main h1").textContent === "遊戲乙" && find("檢查復原"), "通知未直達問題");
  check(document.querySelector('select[aria-label="篩選遊戲"]').value === "all", "通知目標仍被篩選隱藏");
  await openGame("已刪除");
  check(document.querySelector("main h1").textContent === "遊戲乙", "失效通知切換到別款遊戲");
  check(!calls.some(c => ["recover_confirmed", "sync", "choose", "set_deferred"].includes(c.cmd)), "開啟通知不應改變進度");
});

browser("上傳還原版本前必須先預覽影響範圍，取消仍保留還原保護", async ({
  games, commands, calls, refresh, find, next, check,
}) => {
  games[0].status = { state: "held" };
  games[0].held = true;
  games[0].baseId = "base1";
  commands.preview_held = () => ({
    token: "reviewed", latestId: "latest2",
    targets: { save: { added: [{ path: "extra.sav" }], removed: [], changed: [] } },
  });
  commands.upload_held = () => ({ state: "synced" });
  await refresh();
  find("上傳為最新版").click();
  await next();
  check(!calls.some(c => c.cmd === "upload_held"), "預覽前已解除保護");
  const body = document.querySelector("dialog[open]")?.textContent;
  check(body?.includes("save/extra.sav") && body.includes("移除") && body.includes("保留兩份"), "未提示變更與分岔");
  const respond = async label => {
    const dialog = document.querySelector("dialog[open]");
    const closed = new Promise(resolve => dialog.addEventListener("close", resolve, { once: true }));
    find(label, dialog).click();
    await closed;
    await next();
  };
  await respond("取消");
  check(!calls.some(c => ["set_deferred", "upload_held"].includes(c.cmd)), "取消後仍更改排程或上傳");
  find("上傳為最新版").click();
  await next();
  await respond("確認上傳還原版本");
  const sent = calls.filter(c => c.cmd === "upload_held");
  check(sent.length === 1 && sent[0].args.token === "reviewed", "未核對本次預覽");
});

browser("已刪除的遊戲仍在遊玩時，設定不得提供救回入口", async ({
  games, calls, commands, refresh, next, find, check,
}) => {
  games[0].status = { state: "playing", localOnly: true };
  games[0].remoteMissing = true;
  const deletedAt = "2026-01-01T00:00:00Z";
  commands.deleted_games = () => [
    { id: games[0].id, name: games[0].name, deletedAt },
    { id: "other", name: "其他遊戲", deletedAt },
  ];
  await refresh();
  find("SaveHub 設定").click();
  await next();
  const main = document.querySelector("main");
  check(!main.querySelector("button[aria-label='救回 遊戲甲']"), "仍提供受保護遊戲的救回操作");
  check(main.textContent.includes("請先結束本機遊玩"), "沒有說明無法救回的原因");
  check(main.querySelector("button[aria-label='救回 其他遊戲']"), "其他遊戲也被禁止救回");
  check(!calls.some(c => c.cmd === "restore_game"), "未確認就送出了救回請求");
});

browser("遠端已找不到的受保護遊戲不可供規則清單操作", async ({
  games, refresh, next, find, check,
}) => {
  games[0].status = { state: "playing", localOnly: true };
  games[0].remoteMissing = true;
  await refresh();
  find("遊戲規則清單").click();
  await next();
  find("投稿新規則與我的投稿").click();
  const input = document.querySelector("select[aria-label='帶入既有遊戲的規則']");
  check(!input.querySelector("option[value='a1']"), "可從已消失的遊戲查詢規則");
  check(input.querySelector("option[value='b2']"), "其他遊戲的規則被一併隱藏");
});

browser("規則頁開啟後遊戲才消失，舊的選單也不可查詢那款遊戲", async ({
  games, calls, refresh, next, find, check,
}) => {
  games[0].status = { state: "playing", localOnly: true };
  await refresh();
  find("遊戲規則清單").click();
  await next();
  find("投稿新規則與我的投稿").click();
  await next();
  const input = document.querySelector("select[aria-label='帶入既有遊戲的規則']");
  input.value = "a1";
  games[0].remoteMissing = true;
  await refresh();
  calls.length = 0;
  const btn = find("帶入規則結構");
  btn.click();
  await next();
  check(!calls.some(c => c.cmd === "targets" && c.args.gameId === "a1"), "失效選單仍查詢已消失的遊戲");
});

browser("取消只針對當次傳輸，進入換檔後只顯示等待提示", async ({
  games, calls, refresh, next, find, check,
}) => {
  const game = games[0];
  for (const phase of ["upload", "download"]) {
    game.status = { state: "syncing", phase, done: 0, total: 1 };
    game.transferId = phase + "-id";
    await refresh();
    find("取消傳輸").click();
    await next();
    const cancel = calls.filter(c => c.cmd === "cancel_transfer").at(-1);
    check(cancel?.args.gameId === game.id && cancel.args.transferId === game.transferId, "未指定當次傳輸");
  }
  check(!calls.some(c => ["sync", "set_deferred", "set_options"].includes(c.cmd)), "取消改變了排程");
  game.status.phase = "applying";
  await refresh();
  const panel = document.querySelector("main .status");
  check(!panel.textContent.includes("取消傳輸") && panel.textContent.includes("正在換檔，請稍候"), "換檔時仍可取消");
});

browser("恢復同步前比對兩端，離線、取消及舊預覽都保留暫停", async ({
  games, commands, calls, next, refresh, find, check,
}) => {
  games[0].deferred = true;
  const preview = {
    token: "before", latestId: "remote1",
    targets: { save: { added: [], removed: [{ path: "local.sav" }], changed: [] } },
  };
  let offline = true;
  let changed = true;
  commands.review_resume = ({ token }) => {
    if (offline) throw Error("連線中斷");
    if (token === null) return preview;
    check(token === "before", "確認碼未沿用畫面預覽");
    return changed ? { ...preview, token: "after" } : null;
  };
  const writes = () => calls.filter(c => ["set_deferred", "sync"].includes(c.cmd));
  const start = async () => {
    find("恢復同步").click();
    await next();
  };
  const respond = async label => {
    const dialog = document.querySelector("dialog[open]");
    check(dialog?.textContent.includes("save/local.sav") && dialog.textContent.includes("remote1"), "未顯示兩端差異");
    const closed = new Promise(resolve => dialog.addEventListener("close", resolve, { once: true }));
    find(label, dialog).click();
    await closed;
    await next();
  };
  await refresh();
  await start();
  check(!writes().length, "離線時仍解除暫停或啟動同步");
  offline = false;
  await start();
  await respond("取消");
  check(!calls.some(c => c.cmd === "review_resume" && c.args.token) && !writes().length, "取消誤觸恢復");
  await start();
  await respond("確認恢復同步");
  check(!writes().length, "兩端已有變動，仍啟動同步");
  changed = false;
  await start();
  await respond("確認恢復同步");
  check(writes().length === 1 && writes()[0].cmd === "sync", "未在核對通過後同步一次");
});
