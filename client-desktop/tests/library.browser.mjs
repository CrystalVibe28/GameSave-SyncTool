// npm run build && node --test tests/library.browser.mjs
// 透過本機 Chrome 操作正式前端。Tauri 指令使用記憶體內的測試資料，不存取遊戲或帳號。
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { promisify } from "node:util";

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
    state: () => ({ loggedIn: true, deviceName: "本機", games }),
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
      refresh: async () => { listeners.changed({}); await next(); } });
    document.body.textContent = "PASS";
  } catch (e) {
    document.body.textContent = "FAIL " + e.message;
  }
}

function browser(name, scenario) {
  test(name, async t => {
    const profile = await mkdtemp(join(tmpdir(), "savehub-ui-"));
    t.after(() => rm(profile, { recursive: true, force: true, maxRetries: 3 }));
    const server = createServer((req, res) => {
      if (req.url === script) return res.writeHead(200, { "Content-Type": "text/javascript" }).end(bundle);
      if (req.url !== "/") return res.writeHead(404).end();
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" })
        .end(`<!doctype html><body><script type="module">await (${run})(${scenario}, "${script}")</script></body>`);
    });
    await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
    t.after(() => server.close());
    const { stdout } = await promisify(execFile)(process.env.CHROME_BIN || "google-chrome", [
      "--headless", "--no-first-run", "--disable-background-networking", "--disable-sync",
      "--user-data-dir=" + profile, "--virtual-time-budget=5000", "--dump-dom",
      "http://127.0.0.1:" + server.address().port,
    ], { timeout: 30000 });
    assert.match(stdout, /<body>PASS<\/body>/, stdout.match(/FAIL [^<]+/)?.[0] || "前端互動測試未完成");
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
