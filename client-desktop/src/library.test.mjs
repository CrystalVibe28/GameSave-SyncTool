import assert from "node:assert/strict";
import { test } from "node:test";
import * as library from "./api.ts";

const now = Date.parse("2026-12-29T16:00:00Z");
const game = { autoSync: true, status: { state: "synced" }, lastCompared: new Date(now).toISOString(), boundTargets: 1 };

test("最近遊玩僅依本機手動開始時間排序，封存另列", () => {
  const first = { ...game, lastPlayed: "2026-12-28T22:00:00+02:00" };
  const second = { ...game, lastPlayed: "2026-12-28T21:00:00Z" };
  const archived = { ...second, archivedAt: "2026-12-29T15:00:00Z" };
  const games = [first, game, archived, second];
  assert.deepEqual(library.filterGames(games, "recent", now), [second, first]);
  assert.deepEqual(library.filterGames(games, "archived", now), [archived]);
  assert.deepEqual(games, [first, game, archived, second]);
});

test("需要處理只對自動同步啟用 24 小時未比對提醒，仍顯示手動遊戲的復原、待選與缺少位置", () => {
  const lastCompared = new Date(now - 86_400_001).toISOString();
  const overdue = { ...game, lastCompared };
  const manual = { ...overdue, autoSync: false };
  const cases = [{ ...manual, boundTargets: 0 }, { ...manual, deferred: true },
    ...["recoveryRequired", "historyChanged", "conflict", "choose", "staged", "interrupted", "error"].map(state => ({ ...manual, status: { state } }))];
  const games = [game, manual, overdue, ...cases];
  assert.deepEqual(library.filterGames(games, "attention", now), [overdue, ...cases]);
  assert.deepEqual(library.filterGames([overdue], "attention", now - 2), []);
  assert.deepEqual(library.filterGames([overdue], "attention", now - 1), []);
  const offline = { ...game, lastCompared: null, firstOffline: lastCompared, status: { state: "offline", pending: false } };
  assert.deepEqual(library.filterGames([offline], "attention", now), [offline]);
});

test("換機時先列出尚未指定本機位置的共用目標，保留各組原順序", () => {
  const targets = [{ path: "D:\\save" }, { path: null, key: "slot" }, { path: null, key: "config" }];
  assert.deepEqual(library.setupTargets(targets), [targets[1], targets[2], targets[0]]);
  assert.equal(targets[0].path, "D:\\save");
});

test("選版摘要僅計入選定位置，拒絕兩次預覽之間變動的本機內容", () => {
  const snapshot = { token: "shown", targets: {
    save: { added: [{ size: 8, modifiedAt: "2026-12-29T19:00:00+02:00" }, { size: 7, modifiedAt: "2026-12-29T18:00:01Z" }] },
    other: { added: [{ size: 6, modifiedAt: "2026-12-29T22:00:00Z" }] },
    empty: { added: [] },
  } };
  assert.deepEqual(library.localSummary(snapshot, "shown", ["save"]), {
    count: 2, bytes: 15, saved: "2026-12-29T18:00:01Z"
  });
  assert.deepEqual(library.localSummary(snapshot, "shown", ["empty"]), { count: 0, bytes: 0, saved: null });
  assert.throws(() => library.localSummary(snapshot, "changed", ["save"]), /重新比對/);
  assert.throws(() => library.localSummary(snapshot, "shown", ["gone"]), /重新比對/);
});

test("調低份數預覽不計釘選，確認前名單改變就停止", () => {
  const backups = [{ id: "a" }, { id: "b", pinned: true }, { id: "c" }, { id: "d" }];
  const shown = library.retentionCandidates(backups, 1);
  assert.deepEqual(shown, [backups[2], backups[3]]);
  assert.deepEqual(library.retentionCandidates(backups, 3), []);
  assert.throws(() => library.checkRetentionPreview([...backups, { id: "e" }], 1, shown), /重新/);
  assert.doesNotThrow(() => library.checkRetentionPreview(backups, 1, shown));
});

test("背景限速僅接受整數 KiB/s，空白不可意外停用限速", () => {
  assert.equal(library.backgroundLimit("0"), 0);
  assert.equal(library.backgroundLimit("2048"), 2048);
  for (const text of ["", "-1", "1.2", "1e2", "4294967296"]) {
    assert.throws(() => library.backgroundLimit(text), /KiB/);
  }
});

test("選版摘要只核對本機部分，仍需保留來源版本的確認資料", () => {
  const current = { token: "local", targets: { save: { added: [] } } };
  assert.equal(library.localSummary(current, "local:source", ["save"]).count, 0);
  assert.throws(() => library.localSummary(current, "different:source", ["save"]), /重新比對/);
});

test("未核對、無法核對、相符及不同的備份要清楚區分", () => {
  assert.equal(library.backupMatchLabel(undefined), "尚未核對");
  assert.equal(library.backupMatchLabel(null), "無法核對");
  assert.equal(library.backupMatchLabel(true), "與最新版相符");
  assert.equal(library.backupMatchLabel(false), "與最新版不同，可能含未上傳進度");
});
