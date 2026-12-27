package server

import (
	"reflect"
	"sync"
	"testing"
)

// 兩台裝置同時看到 hasMissingBlobs 並持有相同內容時，按 hash 直接補傳 blob 不需建立或 complete snapshot：
// 旗標在 blob 上傳後立即清除，即使乙比甲晚動作也不會產生假衝突、推進最新版或占用 snapshot 版本數。
func TestTwoDevicesRepairMissingBlobsByHashWithoutFalseConflict(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	saves := map[string]files{"save": {"f": "v1", "g.sav": "body-two"}}
	a.sync(game, saves).want(200)
	b.base = a.base

	flag := func(c *client) bool {
		t.Helper()
		r := c.do("GET", "/games/"+game, nil).want(200)
		if r.get("openConflictCount") != 0.0 {
			t.Fatalf("unexpected open conflict: %s", r.raw)
		}
		return r.get("hasMissingBlobs").(bool)
	}
	latestBefore, manifestBefore := a.latest(game)
	snapshotsBefore := e.count(`SELECT count(*) FROM snapshots WHERE game_id = $1`, game)
	aBaseBefore, bBaseBefore := a.base, b.base

	// 1. 錯開的「同時」：兩台都先看到缺檔、HEAD 都拿到 404，甲補完後乙才補（乙的 base 仍是原最新版）。
	e.exec(`UPDATE blobs SET missing = true WHERE hash = $1`, sum("v1"))
	if !flag(a) || !flag(b) {
		t.Fatal("missing flag should be true on both devices")
	}
	if id, _ := b.do("GET", "/games/"+game+"/latest", nil).str("id"); false || id != latestBefore {
		t.Fatalf("latest changed before repair: %s", id)
	}
	v1Hash := sum("v1")
	if a.send("HEAD", "/api/v1/blobs/"+v1Hash, nil).status != 404 || b.send("HEAD", "/api/v1/blobs/"+v1Hash, nil).status != 404 {
		t.Fatal("both devices should observe missing blob")
	}
	a.put("v1").want(204)
	if flag(b) {
		t.Fatal("blob upload alone must clear missing flag without complete")
	}
	b.put("v1").want(204) // 已被甲補上的 blob 直接回 204，不會失敗或衝突
	if flag(b) {
		t.Fatal("missing flag still true after second device upload")
	}

	// 2. 真正並發：blob 資料庫紀錄被移除時，兩台同時按 hash PUT。
	e.exec(`DELETE FROM blobs WHERE hash = $1`, sum("body-two"))
	if !flag(a) || !flag(b) {
		t.Fatal("deleted blob should set missing flag")
	}
	replies := make([]reply, 2)
	var wg sync.WaitGroup
	for i, c := range []*client{a, b} {
		wg.Go(func() { replies[i] = c.put("body-two") })
	}
	wg.Wait()
	for _, r := range replies {
		if r.status != 204 && !(r.status == 409 && r.code() == "upload_in_progress") {
			t.Fatalf("concurrent by-hash repair returned %d %s", r.status, r.raw)
		}
	}
	if b.send("HEAD", "/api/v1/blobs/"+sum("body-two"), nil).status != 200 || flag(a) || flag(b) {
		t.Fatal("concurrently repaired blob should exist and clear flag")
	}

	// 沒有建立任何 snapshot、沒有推進最新版、manifest 不變、沒有衝突，兩台的本機 base 也不變。
	latestAfter, manifestAfter := a.latest(game)
	if latestAfter != latestBefore || !reflect.DeepEqual(manifestAfter, manifestBefore) {
		t.Fatalf("by-hash repair changed latest manifest: %s -> %s", latestBefore, latestAfter)
	}
	if n := e.count(`SELECT count(*) FROM snapshots WHERE game_id = $1`, game); n != snapshotsBefore {
		t.Fatalf("repair created %d snapshots", n-snapshotsBefore)
	}
	if n := e.count(`SELECT count(*) FROM conflicts`); n != 0 {
		t.Fatalf("repair created %d conflicts", n)
	}
	if a.base != aBaseBefore || b.base != bBaseBefore {
		t.Fatal("repair changed device base")
	}

	// 補傳後乙的正常使用者上傳不受影響，也不會帶入任何補傳造成的衝突。
	changed := map[string]files{"save": {"f": "v2-local-progress", "g.sav": "body-two"}}
	b.sync(game, changed).want(200)
	if n := e.count(`SELECT count(*) FROM conflicts`); n != 0 {
		t.Fatalf("normal upload after repair conflicted: %d conflicts", n)
	}
}
