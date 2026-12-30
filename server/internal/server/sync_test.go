package server

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
	"uuid"

	"savehub/server/internal/blobstore"
)

// pair 建立一款遊戲與兩台都已綁定 save 的裝置，且內容一致。
func pair(e *env) (a, b *client, game, target string) {
	e.t.Helper()
	e.user("alice")
	a, b = e.login("alice", "pc"), e.login("alice", "phone")
	game = a.game("G")
	target = a.target(game, "save", "directory")
	a.bind(target)
	a.sync(game, map[string]files{"save": {"f": "v1"}}).want(200)
	b.bind(target, true)
	b.base = a.base
	return
}

func TestRetriesAndNoChange(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	saves := map[string]files{"save": {"f": "v2", "g/h": "v2"}} // 相同內容只需上傳一次
	in := a.snapshotBody(game, saves)
	first := a.do("POST", "/games/"+game+"/snapshots", in).want(201)
	again := a.do("POST", "/games/"+game+"/snapshots", in).want(200)
	id := first.str("snapshotId")
	if again.str("snapshotId") != id || len(again.get("missingBlobHashes").([]any)) != 1 {
		t.Fatalf("retry: %s", again.raw)
	}
	a.do("POST", "/snapshots/"+id+"/complete", nil).want(400, "snapshot_blobs_missing")
	a.uploadMissing(first, saves)
	a.do("POST", "/snapshots/"+id+"/complete", nil).want(200)
	if r := a.do("POST", "/snapshots/"+id+"/complete", nil).want(200); r.str("id") != id {
		t.Fatal("complete retry returned another snapshot")
	}
	a.do("POST", "/snapshots/"+id+"/fail", nil).want(409, "snapshot_already_completed")
	if r := a.do("POST", "/games/"+game+"/snapshots", in).want(200); r.str("status") != "completed" {
		t.Fatalf("%s", r.raw)
	}
	changed := a.snapshotBody(game, map[string]files{"save": {"f": "v3"}})
	changed["operationId"] = in["operationId"]
	a.do("POST", "/games/"+game+"/snapshots", changed).want(409, "operation_id_reused")

	// 內容相同時不建立新版本，即使 base 是舊的
	r := a.do("POST", "/games/"+game+"/snapshots", a.snapshotBody(game, saves)).want(200)
	if r.str("snapshotId") != id || r.str("status") != "completed" {
		t.Fatalf("%s", r.raw)
	}
	if n := len(a.history(game, "completed")); n != 2 {
		t.Fatalf("%d versions, want 2", n)
	}

	// 回應遺失後最新版又推進，重送仍得到原結果，而不是拿舊 base 製造衝突
	b.base = a.base
	same := b.snapshotBody(game, saves)
	b.do("POST", "/games/"+game+"/snapshots", same).want(200)
	a.base = id
	a.sync(game, map[string]files{"save": {"f": "v3"}}).want(200)
	for range 2 {
		r = b.do("POST", "/games/"+game+"/snapshots", same).want(200)
		if r.str("snapshotId") != id || r.str("status") != "completed" || len(r.get("missingBlobHashes").([]any)) != 0 {
			t.Fatalf("%s", r.raw)
		}
	}
	changed = b.snapshotBody(game, map[string]files{"save": {"f": "v4"}})
	changed["operationId"] = same["operationId"]
	b.do("POST", "/games/"+game+"/snapshots", changed).want(409, "operation_id_reused")
	if n := e.count(`SELECT count(*) FROM conflicts`); n != 0 {
		t.Fatalf("%d conflicts", n)
	}
}

func TestUnchangedOperationSupersedesOnlyOlderPendingOnSameDeviceAndGame(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	url := "/games/" + game + "/snapshots"
	latest := map[string]files{"save": {"f": "v1"}}
	earlier := a.snapshotBody(game, latest)
	a.do("POST", url, earlier).want(200)

	phone := b.begin(game, map[string]files{"save": {"f": "phone"}})
	base := a.base
	other := a.game("Other")
	a.bind(a.target(other, "save", "directory"))
	a.base = nil
	otherUpload := a.begin(other, map[string]files{"save": {"f": "other"}})
	a.base = base

	local := map[string]files{"save": {"f": "older"}}
	old := a.snapshotBody(game, local)
	created := a.do("POST", url, old).want(201)
	a.uploadMissing(created, local)
	oldID := created.str("snapshotId")
	// 重送舊操作或新的操作遭拒都不能中止較新的上傳。
	a.do("POST", url, earlier).want(200)
	rejected := a.snapshotBody(game, latest)
	rejected["configVersion"] = 999
	a.do("POST", url, rejected).want(409, "config_outdated")
	if r := a.do("POST", url, old).want(200); r.str("status") != "pending" || r.str("snapshotId") != oldID {
		t.Fatalf("pending upload changed on replay or rejection: %s", r.raw)
	}

	if r := a.do("POST", url, a.snapshotBody(game, latest)).want(200); r.str("snapshotId") != base {
		t.Fatalf("unexpected latest: %s", r.raw)
	}
	a.do("POST", "/snapshots/"+oldID+"/complete", nil).want(409, "snapshot_already_failed")
	if r := a.do("POST", url, old).want(200); r.str("status") != "failed" || r.str("snapshotId") != oldID {
		t.Fatalf("lost result of superseded upload: %s", r.raw)
	}
	if got, _ := a.latest(game); got != base {
		t.Fatal("late completion moved latest")
	}
	b.do("POST", "/snapshots/"+phone+"/complete", nil).want(200)
	a.do("POST", "/snapshots/"+otherUpload+"/complete", nil).want(200)
}

// 同一裝置對兩款遊戲同時送出同一個 operationId，只能有一筆成立，另一筆要得到明確的錯誤。
func TestOperationIDIsUniqueAcrossGames(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	base := a.base
	other := a.game("H")
	a.bind(a.target(other, "save", "directory"))
	a.base = nil
	a.sync(other, map[string]files{"save": {"f": "v1"}}).want(200)
	otherBase := a.base

	for i := range 20 {
		content := "v1" // 內容不變，寫入 unchanged_operations
		if i%2 == 1 {
			content = uuid.New().String() // 兩邊都寫入 snapshots
		}
		a.base = base
		first := a.snapshotBody(game, map[string]files{"save": {"f": content}})
		a.base = otherBase
		second := a.snapshotBody(other, map[string]files{"save": {"f": uuid.New().String()}})
		op := first["operationId"].(string)
		second["operationId"] = strings.ToUpper(op) // 等價的寫法也是同一個 ID

		urls := []string{"/games/" + game + "/snapshots", "/games/" + other + "/snapshots"}
		bodies := []obj{first, second}
		replies := make([]reply, 2)
		var wg sync.WaitGroup
		for j := range 2 {
			wg.Go(func() { replies[j] = a.do("POST", urls[j], bodies[j]) })
		}
		wg.Wait()
		won := 0
		if replies[0].status == 409 {
			won = 1
		}
		if s := replies[won].status; s != 200 && s != 201 {
			t.Fatalf("round %d: %s", i, replies[won].raw)
		}
		replies[1-won].want(409, "operation_id_reused")
		if r := a.do("POST", urls[won], bodies[won]).want(200); r.str("snapshotId") != replies[won].str("snapshotId") {
			t.Fatalf("round %d: retry returned %s", i, r.raw)
		}
		if n := e.count(`SELECT (SELECT count(*) FROM snapshots WHERE operation_id = $1)
			+ (SELECT count(*) FROM unchanged_operations WHERE operation_id = $1)`, op); n != 1 {
			t.Fatalf("round %d: operation recorded %d times", i, n)
		}
	}
}

func TestCreateValidation(t *testing.T) {
	e := newEnv(t)
	a, _, game, target := pair(e)
	url := "/games/" + game + "/snapshots"
	saves := map[string]files{"save": {"f": "v2"}}

	in := a.snapshotBody(game, saves)
	delete(in, "baseSnapshotId") // 漏填不可當成 null
	a.do("POST", url, in).want(400, "validation_error")
	in = a.snapshotBody(game, saves)
	in["targets"].([]obj)[0]["entries"] = nil
	a.do("POST", url, in).want(400)
	a.do("POST", url, a.snapshotBody(game, map[string]files{"save": {"../x": "v"}})).want(400)
	a.do("POST", url, a.snapshotBody(game, map[string]files{"other": {"x": "v"}})).want(400)
	a.do("POST", url, a.snapshotBody(game, map[string]files{})).want(400)

	// 清空需要確認
	in = a.snapshotBody(game, map[string]files{"save": {}})
	a.do("POST", url, in).want(409, "empty_target_unconfirmed")
	in["targets"].([]obj)[0]["confirmEmpty"] = true
	a.do("POST", url, in).want(201)

	// 規則改變後，舊設定的掃描結果不可上傳
	in = a.snapshotBody(game, saves)
	a.do("PUT", "/sync-targets/"+target, obj{"excludePatterns": []string{"*.log"}}).want(200)
	a.do("POST", url, in).want(409, "config_outdated")

	// 宣告的大小與實際內容不符
	in = a.snapshotBody(game, saves)
	in["targets"].([]obj)[0]["entries"].([]obj)[0]["size"] = 999
	r := a.do("POST", url, in).want(201)
	a.put("v2").want(204)
	a.do("POST", "/snapshots/"+r.str("snapshotId")+"/complete", nil).want(400, "validation_error")

	// 新的上傳取代未完成的舊上傳
	a.do("POST", url, a.snapshotBody(game, saves)).want(201)
	a.do("POST", "/snapshots/"+r.str("snapshotId")+"/complete", nil).want(409, "snapshot_already_failed")
	a.do("PUT", "/snapshots/"+r.str("snapshotId")+"/pin", obj{"pinned": true}).want(409, "snapshot_not_completed")
}

func TestUnmanagedTargetsAreKept(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	config := a.target(game, "config", "file")
	a.bind(config)
	a.sync(game, map[string]files{"save": {"f": "v1"}, "config": {".": "cfg"}}).want(200)

	// b 沒有綁定 config，上傳時不可影響它
	b.base = a.base
	b.sync(game, map[string]files{"save": {"f": "v2"}}).want(200)
	_, got := a.latest(game)
	wantFiles(t, got, map[string]string{"save/f": "v2", "config/.": "cfg"})

	// b 事後補綁 config：base 已是最新版，但不可無聲覆蓋
	b.bind(config)
	mine := map[string]files{"save": {"f": "v2"}, "config": {".": "winlator default"}}
	url := "/games/" + game + "/snapshots"
	b.do("POST", url, b.snapshotBody(game, mine)).want(409, "target_link_required")
	b.do("POST", url, b.snapshotBody(game, map[string]files{"save": {"f": "v2"}, "config": {}})).want(409, "target_link_required")
	// 內容相同則自動連結
	b.do("POST", url, b.snapshotBody(game, map[string]files{"save": {"f": "v2"}, "config": {".": "cfg"}})).want(200)
	b.sync(game, mine).want(200)
	// 換路徑後要重新選擇
	b.do("PUT", "/sync-targets/"+config+"/binding", obj{"localPathHint": "/elsewhere"}).want(200)
	b.do("POST", url, b.snapshotBody(game, map[string]files{"save": {"f": "v2"}, "config": {".": "x"}})).want(409, "target_link_required")
	b.bind(config, true)
	b.sync(game, map[string]files{"save": {"f": "v2"}, "config": {".": "x"}}).want(200)

	// 移除目標後，新版本不再包含它
	a.do("DELETE", "/sync-targets/"+config, nil).want(204)
	a.base = b.base
	a.sync(game, map[string]files{"save": {"f": "v3"}}).want(200)
	_, got = a.latest(game)
	wantFiles(t, got, map[string]string{"save/f": "v3"})
}

// 建立之後才改變的綁定，其本機內容不在這次上傳中，不可被 complete 標記為已連結。
func TestCompleteLinksOnlySubmittedBindings(t *testing.T) {
	e := newEnv(t)
	a, b, game, save := pair(e)
	config, extra := a.target(game, "config", "file"), a.target(game, "extra", "file")
	a.bind(config)
	a.bind(extra)
	a.sync(game, map[string]files{"save": {"f": "v1"}, "config": {".": "cfg"}, "extra": {".": "x"}}).want(200)
	b.base = a.base
	linked := func(target string) (ok bool) {
		t.Helper()
		if err := e.db.QueryRow(context.Background(), `SELECT linked FROM target_bindings WHERE target_id = $1 AND device_id = $2`,
			target, b.device).Scan(&ok); err != nil {
			t.Fatal(err)
		}
		return ok
	}

	// 途中補綁 config、移除 extra
	id := b.begin(game, map[string]files{"save": {"f": "v2"}})
	b.bind(config)
	a.do("DELETE", "/sync-targets/"+extra, nil).want(204)
	b.base = b.do("POST", "/snapshots/"+id+"/complete", nil).want(200).str("id")
	if linked(config) || !linked(save) {
		t.Fatal("complete linked the wrong bindings")
	}
	_, got := a.latest(game)
	wantFiles(t, got, map[string]string{"save/f": "v2", "config/.": "cfg"})
	url := "/games/" + game + "/snapshots"
	b.do("POST", url, b.snapshotBody(game, map[string]files{"save": {"f": "v2"}, "config": {".": "default"}})).want(409, "target_link_required")

	// 途中換路徑；途中解除後以原路徑重新綁定；途中明確重設連結
	b.bind(config, true)
	for i, change := range []func(){
		func() { b.do("PUT", "/sync-targets/"+save+"/binding", obj{"localPathHint": "/elsewhere"}).want(200) },
		func() {
			b.do("DELETE", "/sync-targets/"+save+"/binding", nil).want(204)
			b.bind(save)
		},
		func() { b.bind(save, false) },
	} {
		b.bind(save, true)
		id = b.begin(game, map[string]files{"save": {"f": "v" + string(rune('3'+i))}, "config": {".": "cfg"}})
		change()
		b.base = b.do("POST", "/snapshots/"+id+"/complete", nil).want(200).str("id")
		if linked(save) {
			t.Fatalf("change %d: rebound target was linked", i)
		}
	}

	// 沒有改變的新綁定照常連結
	c := e.login("alice", "third")
	c.base = b.base
	c.bind(c.target(game, "fresh", "directory"))
	c.sync(game, map[string]files{"fresh": {"n": "1"}}).want(200)
	if e.count(`SELECT count(*) FROM target_bindings WHERE device_id = $1 AND linked`, c.device) != 1 {
		t.Fatal("submitted binding was not linked")
	}
}

func TestMissingBlobsAreReportedAndRepaired(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	flag := func(id string) bool {
		t.Helper()
		return a.do("GET", "/games/"+id, nil).want(200).get("hasMissingBlobs").(bool)
	}
	a.sync(game, map[string]files{"save": {"f": "v2"}}).want(200)
	if flag(game) || flag(a.game("empty")) {
		t.Fatal("reported missing blobs too early")
	}
	// b 的內容已是 v2，但 base 停在舊版；修復不可因此變成衝突
	saves := map[string]files{"save": {"f": "v2"}}
	url := "/games/" + game + "/snapshots"
	for _, damage := range []string{`UPDATE blobs SET missing = true WHERE hash = $1`, `DELETE FROM blobs WHERE hash = $1`} {
		before, _ := a.latest(game)
		e.exec(damage, sum("v2"))
		if !flag(game) {
			t.Fatalf("not reported after %q", damage)
		}
		r := b.do("POST", url, b.snapshotBody(game, saves)).want(201)
		if n := len(r.get("missingBlobHashes").([]any)); n != 1 {
			t.Fatalf("%d missing", n)
		}
		b.uploadMissing(r, saves)
		if flag(game) {
			t.Fatal("still reported after upload")
		}
		if r = b.do("POST", "/snapshots/"+r.str("snapshotId")+"/complete", nil).want(200); r.str("baseSnapshotId") != before {
			t.Fatalf("%s", r.raw)
		}
	}

	// b 沒有綁定的目標由其他裝置修復；b 不應為此反覆建立版本
	config := a.target(game, "config", "file")
	a.bind(config)
	a.base, _ = a.latest(game)
	a.sync(game, map[string]files{"save": {"f": "v2"}, "config": {".": "cfg"}}).want(200)
	e.exec(`UPDATE blobs SET missing = true WHERE hash = $1`, sum("cfg"))
	if r := b.do("POST", url, b.snapshotBody(game, saves)).want(200); r.str("snapshotId") != a.base || !flag(game) {
		t.Fatalf("%s", r.raw)
	}
	if n := e.count(`SELECT count(*) FROM conflicts`); n != 0 {
		t.Fatalf("%d conflicts", n)
	}
}

func TestConcurrentCompleteHasOneWinner(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	ids := []string{a.begin(game, map[string]files{"save": {"f": "from a"}}), b.begin(game, map[string]files{"save": {"f": "from b"}})}
	codes := make([]int, 2)
	var wg sync.WaitGroup
	for i, c := range []*client{a, b} {
		wg.Go(func() { codes[i] = c.do("POST", "/snapshots/"+ids[i]+"/complete", nil).status })
	}
	wg.Wait()
	if codes[0]+codes[1] != 200+409 {
		t.Fatalf("codes = %v", codes)
	}
	// 落敗的版本完整保存在 server
	conflict := a.do("GET", "/conflicts", nil).want(200).get("conflicts").([]any)[0].(obj)["id"].(string)
	r := a.do("GET", "/conflicts/"+conflict, nil).want(200)
	for _, h := range manifest(r, "localSnapshot.manifest") {
		a.do("GET", "/blobs/"+h, nil).want(200)
	}
	if e.count(`SELECT count(*) FROM conflicts`) != 1 {
		t.Fatal("want exactly one conflict")
	}
}

func TestConflictResolution(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	// a 另外管理 b 沒有的 config
	a.bind(a.target(game, "config", "file"))
	a.sync(game, map[string]files{"save": {"f": "a2"}, "config": {".": "c1"}}).want(200)
	lost := b.sync(game, map[string]files{"save": {"f": "b2"}}).want(409, "snapshot_conflict")
	id := lost.str("error.conflictId")
	seen := a.base

	// 未解決前，b 不可再上傳
	r := b.do("POST", "/games/"+game+"/snapshots", b.snapshotBody(game, map[string]files{"save": {"f": "b3"}})).want(409, "conflict_open")
	if r.str("error.conflictId") != id {
		t.Fatal("conflict_open without conflictId")
	}
	if n := a.do("GET", "/games", nil).want(200).get("games").([]any)[0].(obj)["openConflictCount"]; n != 1.0 {
		t.Fatalf("openConflictCount = %v", n)
	}
	local := e.localSnapshot(id)
	if r := b.do("POST", "/snapshots/"+local+"/complete", nil).want(409, "snapshot_conflict"); r.str("error.conflictId") != id {
		t.Fatal("complete retry created another conflict")
	}

	// 使用者看著舊畫面時，a 又推進了最新版
	a.sync(game, map[string]files{"save": {"f": "a3"}, "config": {".": "c2"}}).want(200)
	url := "/conflicts/" + id + "/resolve"
	for _, how := range []string{"keep_local", "keep_remote"} {
		b.do("POST", url, obj{"resolution": how, "expectedLatestSnapshotId": seen}).want(409, "latest_changed")
	}
	now := b.do("GET", "/conflicts/"+id, nil).want(200).str("latestSnapshot.id")
	in := obj{"resolution": "keep_local", "expectedLatestSnapshotId": now}
	result := b.do("POST", url, in).want(200).str("resultSnapshotId")
	if b.do("POST", url, in).want(200).str("resultSnapshotId") != result {
		t.Fatal("resolve retry changed the result")
	}
	b.do("POST", url, obj{"resolution": "keep_remote", "expectedLatestSnapshotId": now}).want(409, "conflict_already_resolved")

	// 只有 b 提交的目標換成本地版本，config 維持 a 的最新內容
	latest, got := a.latest(game)
	if latest != result {
		t.Fatal("result is not latest")
	}
	wantFiles(t, got, map[string]string{"save/f": "b2", "config/.": "c2"})
	if trashed := a.history(game, "trashed"); len(trashed) != 1 || trashed[0] != local {
		t.Fatalf("trashed = %v", trashed)
	}
	b.base = result
	b.sync(game, map[string]files{"save": {"f": "b3"}}).want(200)

	// keep_remote 不改變最新版
	a.base = result
	id = a.sync(game, map[string]files{"save": {"f": "a4"}, "config": {".": "c2"}}).want(409).str("error.conflictId")
	a.do("POST", "/conflicts/"+id+"/resolve", obj{"resolution": "keep_remote", "expectedLatestSnapshotId": b.base}).want(200)
	if latest, _ := a.latest(game); latest != b.base {
		t.Fatal("keep_remote moved latest")
	}
}

// 落選的本地版本釘選後要能在預設歷史中找到並發布，但不可改變原本的衝突與上傳結果。
func TestRescueConflictLoser(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	a.sync(game, map[string]files{"save": {"f": "a2"}}).want(200)
	saves := map[string]files{"save": {"f": "b2"}}
	in := b.snapshotBody(game, saves)
	r := b.do("POST", "/games/"+game+"/snapshots", in).want(201)
	b.uploadMissing(r, saves)
	local := r.str("snapshotId")
	id := b.do("POST", "/snapshots/"+local+"/complete", nil).want(409, "snapshot_conflict").str("error.conflictId")

	// 未解決前釘選不影響衝突的呈現
	pin := "/snapshots/" + local + "/pin"
	if r := b.do("PUT", pin, obj{"pinned": true}).want(200); r.str("status") != "conflicted" {
		t.Fatalf("%s", r.raw)
	}
	if got := a.history(game, "conflicted"); !equal(got, []string{local}) {
		t.Fatalf("conflicted = %v", got)
	}
	b.do("PUT", pin, obj{"pinned": false}).want(200)
	b.do("POST", "/conflicts/"+id+"/resolve", obj{"resolution": "keep_remote", "expectedLatestSnapshotId": a.base}).want(200)
	if got := a.history(game, "trashed"); !equal(got, []string{local}) {
		t.Fatalf("trashed = %v", got)
	}

	r = a.do("PUT", pin, obj{"pinned": true}).want(200)
	if r.str("status") != "completed" || r.get("purgeAt") != nil {
		t.Fatalf("%s", r.raw)
	}
	e.exec(`UPDATE snapshots SET deleted_at = now() - interval '8 days' WHERE deleted_at IS NOT NULL`)
	e.cleanup()
	if got := a.history(game, "completed"); len(got) != 3 || got[0] != local {
		t.Fatalf("completed = %v", got)
	}
	if n := len(a.history(game, "conflicted")) + len(a.history(game, "trashed")); n != 0 {
		t.Fatalf("listed %d times elsewhere", n)
	}

	// 衝突紀錄與上傳重試的結果不變
	if r := b.do("GET", "/conflicts/"+id, nil).want(200); r.str("conflict.resolution") != "keep_remote" || r.str("conflict.localSnapshotId") != local {
		t.Fatalf("%s", r.raw)
	}
	if r := b.do("POST", "/games/"+game+"/snapshots", in).want(200); r.str("status") != "conflicted" {
		t.Fatalf("%s", r.raw)
	}
	if r := b.do("POST", "/snapshots/"+local+"/complete", nil).want(409, "snapshot_conflict"); r.str("error.conflictId") != id {
		t.Fatalf("%s", r.raw)
	}

	// 內容可下載，也可發布
	for _, h := range manifest(a.do("GET", "/snapshots/"+local, nil).want(200), "manifest") {
		a.do("GET", "/blobs/"+h, nil).want(200)
	}
	a.do("POST", "/snapshots/"+local+"/publish", obj{"expectedLatestSnapshotId": a.base}).want(200)
	_, got := a.latest(game)
	wantFiles(t, got, map[string]string{"save/f": "b2"})

	// 取消釘選後回到寬限期
	if r := a.do("PUT", pin, obj{"pinned": false}).want(200); r.str("status") != "conflicted" || r.get("purgeAt") == nil {
		t.Fatalf("%s", r.raw)
	}
}

func (e *env) localSnapshot(conflict string) (id string) {
	e.db.QueryRow(context.Background(), `SELECT local_snapshot_id FROM conflicts WHERE id = $1`, conflict).Scan(&id)
	return id
}

func TestStaleOrPurgedBaseBecomesConflict(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	old := a.base.(string)
	a.sync(game, map[string]files{"save": {"f": "v2"}}).want(200)
	e.exec(`DELETE FROM snapshots WHERE id = $1`, old) // 離線期間 base 已被清除
	b.sync(game, map[string]files{"save": {"f": "offline"}}).want(409, "snapshot_conflict")

	c := e.login("alice", "new pc") // 從未同步過
	c.bind(a.target(game, "extra", "directory"))
	c.sync(game, map[string]files{"extra": {"x": "1"}}).want(409, "snapshot_conflict")
}

func TestPublishHistory(t *testing.T) {
	e := newEnv(t)
	a, b, game, save := pair(e)
	v1 := a.base.(string)
	config := a.target(game, "config", "file")
	a.bind(config)
	a.sync(game, map[string]files{"save": {"f": "v2"}, "config": {".": "c"}}).want(200)
	in := obj{"expectedLatestSnapshotId": a.base}
	r := b.do("POST", "/snapshots/"+v1+"/publish", in).want(200)
	if r.str("sourceSnapshotId") != v1 || r.str("deviceName") != "phone" {
		t.Fatalf("%s", r.raw)
	}
	// 舊版當時還沒有 config，不可因此清掉它
	_, got := a.latest(game)
	wantFiles(t, got, map[string]string{"save/f": "v1", "config/.": "c"})
	if again := b.do("POST", "/snapshots/"+v1+"/publish", in).want(200); again.str("id") != r.str("id") {
		t.Fatal("retry published twice")
	}
	b.do("POST", "/snapshots/"+a.base.(string)+"/publish", in).want(409, "latest_changed")

	// 回應遺失後最新版又推進：發布的裝置重送得到原結果，且不改變最新版
	old := a.base
	a.base = r.str("id")
	a.sync(game, map[string]files{"save": {"f": "v3"}, "config": {".": "c"}}).want(200)
	if again := b.do("POST", "/snapshots/"+v1+"/publish", in).want(200); again.str("id") != r.str("id") {
		t.Fatal("late retry returned another version")
	}
	if latest, _ := a.latest(game); latest != a.base {
		t.Fatal("late retry moved latest")
	}
	a.do("POST", "/snapshots/"+v1+"/publish", in).want(409, "latest_changed") // 其他裝置並未發布過
	b.do("POST", "/snapshots/"+old.(string)+"/publish", in).want(409, "latest_changed")

	// 目標以相同 key 重建成另一種 kind 後，舊內容不可混入
	a.do("DELETE", "/sync-targets/"+save, nil).want(204)
	a.bind(a.target(game, "save", "file"))
	a.sync(game, map[string]files{"save": {".": "single"}, "config": {".": "c"}}).want(200)
	a.do("POST", "/snapshots/"+v1+"/publish", obj{"expectedLatestSnapshotId": a.base}).want(200)
	_, got = a.latest(game)
	wantFiles(t, got, map[string]string{"save/.": "single", "config/.": "c"})
}

func TestPublishRejectsUnknownEmptyTarget(t *testing.T) {
	for _, kind := range []string{"file", "directory", "legacy"} {
		t.Run(kind, func(t *testing.T) {
			e := newEnv(t)
			a, _, game, _ := pair(e)
			target := a.target(game, "extra", "directory")
			a.bind(target)
			a.sync(game, map[string]files{"save": {"f": "v2"}, "extra": {}}).want(200)
			empty := a.base.(string)
			if kind == "legacy" {
				// 模擬舊版資料庫僅有 key、沒有目標身分的快照。
				if err := e.db.QueryRow(context.Background(), `INSERT INTO snapshots (user_id, game_id, device_id, status, target_keys, completed_at)
					SELECT user_id, game_id, device_id, 'completed', ARRAY['extra'], now() FROM snapshots WHERE id = $1 RETURNING id`, empty).Scan(&empty); err != nil {
					t.Fatal(err)
				}
			} else {
				a.do("DELETE", "/sync-targets/"+target, nil).want(204)
				a.bind(a.target(game, "extra", kind))
			}
			path := "save.dat"
			if kind == "file" {
				path = "."
			}
			a.sync(game, map[string]files{"save": {"f": "v3"}, "extra": {path: "keep"}}).want(200)
			a.do("POST", "/snapshots/"+empty+"/publish", obj{"expectedLatestSnapshotId": a.base}).want(409, "empty_target_identity_unknown")
			a.do("GET", "/snapshots/"+empty, nil).want(200)
			id, got := a.latest(game)
			if id != a.base {
				t.Fatal("rejected publish moved latest")
			}
			wantFiles(t, got, map[string]string{"save/f": "v3", "extra/" + path: "keep"})
		})
	}
}

func TestPublishEmptyTargetPreservesProvenance(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	target := a.target(game, "extra", "directory")
	a.bind(target)
	a.sync(game, map[string]files{"save": {"f": "v2"}, "extra": {}}).want(200)
	// b 未綁定 extra，補齊與再次發布都要保留原來的目標身分。
	b.base = a.base
	b.sync(game, map[string]files{"save": {"f": "v3"}}).want(200)
	a.base = b.base
	a.sync(game, map[string]files{"save": {"f": "v4"}, "extra": {"f": "superseded"}}).want(200)
	empty := b.base.(string)
	for range 2 {
		empty = a.do("POST", "/snapshots/"+empty+"/publish", obj{"expectedLatestSnapshotId": a.base}).want(200).str("id")
		a.base = empty
		_, got := a.latest(game)
		wantFiles(t, got, map[string]string{"save/f": "v3"})
	}
	// 同名重建後，即使從最新版補齊也不可把舊的空目標當成新目標。
	a.do("DELETE", "/sync-targets/"+target, nil).want(204)
	a.bind(a.target(game, "extra", "directory"))
	b.base = a.base
	b.sync(game, map[string]files{"save": {"f": "v5"}}).want(200)
	a.base = b.base
	a.sync(game, map[string]files{"save": {"f": "v6"}, "extra": {"f": "keep"}}).want(200)
	a.do("POST", "/snapshots/"+b.base.(string)+"/publish", obj{"expectedLatestSnapshotId": a.base}).want(409, "empty_target_identity_unknown")
}

func TestConflictRejectsUnknownEmptyTarget(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	target := b.target(game, "extra", "directory")
	b.bind(target)
	pending := b.begin(game, map[string]files{"save": {"f": "b"}, "extra": {}})
	a.do("DELETE", "/sync-targets/"+target, nil).want(204)
	a.bind(a.target(game, "extra", "file"))
	a.sync(game, map[string]files{"save": {"f": "a"}, "extra": {".": "keep"}}).want(200)
	conflict := b.do("POST", "/snapshots/"+pending+"/complete", nil).want(409, "snapshot_conflict").str("error.conflictId")
	url := "/conflicts/" + conflict + "/resolve"
	b.do("POST", url, obj{"resolution": "keep_local", "expectedLatestSnapshotId": a.base}).want(409, "empty_target_identity_unknown")
	b.do("POST", url, obj{"resolution": "keep_remote", "expectedLatestSnapshotId": a.base}).want(200)
	_, got := a.latest(game)
	wantFiles(t, got, map[string]string{"save/f": "a", "extra/.": "keep"})
}

func TestRetentionAndTrash(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	url := "/games/" + game + "/retention"
	if r := a.do("GET", url, nil).want(200); r.get("maxSnapshots") != 20.0 || r.get("keepDailyDays") != 7.0 {
		t.Fatalf("defaults: %s", r.raw)
	}
	a.do("PUT", url, obj{"maxSnapshots": 2}).want(400)
	ids := []string{a.base.(string)}
	for _, v := range []string{"v2", "v3", "v4", "v5", "v6", "v7", "v8"} {
		a.sync(game, map[string]files{"save": {"f": v}}).want(200)
		ids = append(ids, a.base.(string))
	}
	// v1 十天前；v2、v3 三天前同一天；v4 釘選；其餘今天
	for i, d := range []int{10, 3, 3, 1} {
		e.exec(`UPDATE snapshots SET completed_at = date_trunc('day', $2::timestamptz, 'UTC') + $3 * interval '1 minute' WHERE id = $1`, ids[i], daysAgo(d), i)
	}
	a.do("PUT", "/snapshots/"+ids[3]+"/pin", obj{"pinned": true}).want(200)
	a.do("PUT", url, obj{"maxSnapshots": 2, "keepDailyDays": 7}).want(200)
	// 留下最新 2 版、三天前的最後一版（v3）與釘選的 v4
	want := []string{ids[7], ids[6], ids[3], ids[2]}
	if got := a.history(game, "completed"); !equal(got, want) {
		t.Fatalf("kept %v, want %v", got, want)
	}
	if got := a.history(game, "trashed"); len(got) != 4 {
		t.Fatalf("trashed %v", got)
	}

	// 寬限期內釘選即可救回，blob 仍在
	r := a.do("PUT", "/snapshots/"+ids[0]+"/pin", obj{"pinned": true}).want(200)
	if r.get("purgeAt") != nil {
		t.Fatal("still scheduled for purge")
	}
	e.exec(`UPDATE snapshots SET deleted_at = now() - interval '8 days' WHERE deleted_at IS NOT NULL`)
	e.cleanup()
	a.do("GET", "/snapshots/"+ids[4], nil).want(404)
	a.do("GET", "/blobs/"+sum("v5"), nil).want(200) // 剛失去引用，仍在 blob 自己的寬限期
	e.exec(`UPDATE blobs SET unreferenced_since = unreferenced_since - interval '8 days'`)
	e.cleanup()
	a.do("GET", "/blobs/"+sum("v5"), nil).want(404)
	if _, err := os.Stat(filepath.Join(e.dir, e.userID("alice"), sum("v5")[:2], sum("v5"))); !os.IsNotExist(err) {
		t.Fatalf("file kept: %v", err)
	}
	for _, v := range []string{"v1", "v3", "v4", "v7", "v8"} {
		a.do("GET", "/blobs/"+sum(v), nil).want(200)
	}

	// 每日一版過期後，由定期清理淘汰
	e.exec(`UPDATE snapshots SET completed_at = completed_at - interval '30 days' WHERE id = $1`, ids[2])
	e.cleanup()
	if got := a.history(game, "completed"); len(got) != 4 {
		t.Fatalf("kept %v", got)
	}
}

func equal(a, b []string) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i] != b[i] {
			return false
		}
	}
	return true
}

func TestOpenConflictSurvivesRetention(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	a.sync(game, map[string]files{"save": {"f": "a2"}}).want(200)
	id := b.sync(game, map[string]files{"save": {"f": "b2"}}).want(409).str("error.conflictId")
	a.do("PUT", "/games/"+game+"/retention", obj{"maxSnapshots": 1, "keepDailyDays": 0}).want(200)
	a.sync(game, map[string]files{"save": {"f": "a3"}}).want(200)
	a.sync(game, map[string]files{"save": {"f": "a4"}}).want(200)
	e.exec(`UPDATE snapshots SET deleted_at = now() - interval '8 days' WHERE deleted_at IS NOT NULL`)
	e.cleanup()
	if n := e.count(`SELECT count(*) FROM conflicts c JOIN snapshots l ON l.id = c.local_snapshot_id JOIN snapshots r ON r.id = c.remote_snapshot_id
		WHERE c.id = $1 AND l.deleted_at IS NULL AND r.deleted_at IS NULL`, id); n != 1 {
		t.Fatal("conflicting versions were cleaned up")
	}
}

func TestGameDeleteAndRestore(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	a.do("DELETE", "/games/"+game, nil).want(204)
	a.do("GET", "/games/"+game+"/latest", nil).want(404, "game_not_found")
	a.do("GET", "/snapshots/"+a.base.(string), nil).want(404)
	if n := len(a.do("GET", "/games?deleted=true", nil).want(200).get("games").([]any)); n != 1 {
		t.Fatalf("%d deleted games listed", n)
	}
	e.cleanup()
	a.do("POST", "/games/"+game+"/restore", nil).want(200)
	_, got := a.latest(game)
	wantFiles(t, got, map[string]string{"save/f": "v1"})
	a.do("DELETE", "/games/"+game, nil).want(204)
	e.exec(`UPDATE games SET deleted_at = now() - interval '8 days'`)
	e.cleanup()
	a.do("POST", "/games/"+game+"/restore", nil).want(404)
	if e.count(`SELECT count(*) FROM snapshots`) != 0 {
		t.Fatal("snapshots left behind")
	}
}

func TestPendingExpiry(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	saves := map[string]files{"save": {"f": "slow"}}
	r := a.do("POST", "/games/"+game+"/snapshots", a.snapshotBody(game, saves)).want(201)
	id := r.str("snapshotId")
	e.exec(`UPDATE snapshots SET expires_at = now() - interval '1 minute' WHERE id = $1`, id)
	a.uploadMissing(r, saves) // 有上傳進展就延長期限
	e.cleanup()
	a.do("POST", "/snapshots/"+id+"/complete", nil).want(200)
	a.base = id

	id = a.begin(game, map[string]files{"save": {"f": "abandoned"}})
	e.exec(`UPDATE snapshots SET expires_at = now() - interval '1 minute' WHERE id = $1`, id)
	// begin 已完成首次上傳，這裡重送的是既有 blob，也應延長等待它的 pending snapshot
	if e.count(`SELECT count(*) FROM blobs WHERE hash = $1 AND NOT missing`, sum("abandoned")) != 1 ||
		e.count(`SELECT count(*) FROM snapshots WHERE id = $1 AND status = 'pending' AND expires_at < now()`, id) != 1 {
		t.Fatal("setup: blob must already be stored and the snapshot past its deadline")
	}
	a.put("abandoned").want(204)
	e.cleanup()
	a.do("POST", "/snapshots/"+id+"/complete", nil).want(200)
	a.base = id

	id = a.begin(game, map[string]files{"save": {"f": "truly-abandoned"}})
	e.exec(`UPDATE snapshots SET expires_at = now() - interval '1 minute' WHERE id = $1`, id)
	e.cleanup()
	a.do("POST", "/snapshots/"+id+"/complete", nil).want(409, "snapshot_already_failed")
	e.exec(`UPDATE snapshots SET expires_at = now() - interval '2 days' WHERE id = $1`, id)
	e.cleanup()
	a.do("GET", "/snapshots/"+id, nil).want(404)
}

// 清理與上傳延長期限都會鎖定多列 pending，必須依相同順序才不會死結。
func TestPendingRowsAreLockedInIDOrder(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	shared := map[string]files{"save": {"f": "shared"}}
	first, second := a.begin(game, shared), b.begin(game, shared)
	if first > second {
		first, second = second, first
	}
	ctx := context.Background()
	for name, run := range map[string]func() error{
		"cleanup": func() error { return e.Cleanup(ctx) },
		"extend": func() error {
			return e.extendPendingSnapshots(ctx, blobstore.Key{User: e.userID("alice"), Hash: sum("shared")})
		},
	} {
		// 較小的 id 最後更新，實體順序因此與 id 相反；沒有明確排序時會先鎖到 second
		for _, id := range []string{second, first} {
			e.exec(`UPDATE snapshots SET status = 'pending', expires_at = now() - interval '1 minute' WHERE id = $1`, id)
		}
		tx, err := e.db.Begin(ctx)
		if err != nil {
			t.Fatal(err)
		}
		defer tx.Rollback(ctx)
		var pid int
		if err := tx.QueryRow(ctx, `SELECT pg_backend_pid() FROM snapshots WHERE id = $1 FOR UPDATE`, first).Scan(&pid); err != nil {
			t.Fatal(err)
		}
		done := make(chan error, 1)
		go func() { done <- run() }()
		for i := 0; e.count(`SELECT count(*) FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))`, pid) == 0; i++ {
			if i == 200 {
				t.Fatalf("%s: never waited for the first row", name)
			}
			time.Sleep(50 * time.Millisecond)
		}
		if _, err := tx.Exec(ctx, `SELECT 1 FROM snapshots WHERE id = $1 FOR UPDATE NOWAIT`, second); err != nil {
			t.Fatalf("%s: second row locked before the first: %v", name, err)
		}
		tx.Rollback(ctx)
		if err := <-done; err != nil {
			t.Fatalf("%s: %v", name, err)
		}
		if got := e.count(`SELECT count(*) FROM snapshots WHERE id IN ($1, $2) AND status = 'pending' AND expires_at < now()`, first, second); got != 0 {
			t.Fatalf("%s: %d rows left unprocessed", name, got)
		}
	}
}

func TestBlobDeletionRetryAndReuploadSafety(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	c := e.login("alice", "pc")
	uid := e.userID("alice")

	// 1. 模擬已刪 blobs 列但磁碟檔尚未刪除（記錄在 blob_deletions）
	orphan := "orphan-blob"
	orphanHash := sum(orphan)
	c.put(orphan).want(204)
	orphanPath := filepath.Join(e.dir, uid, orphanHash[:2], orphanHash)
	e.exec(`DELETE FROM blobs WHERE user_id = $1 AND hash = $2`, uid, orphanHash)
	e.exec(`INSERT INTO blob_deletions (user_id, hash) VALUES ($1, $2)`, uid, orphanHash)

	// 掛載標記遺失時，不可刪除檔案也不可清空待刪記錄
	marker := filepath.Join(e.dir, ".savehub-storage")
	if err := os.Rename(marker, marker+".bak"); err != nil {
		t.Fatal(err)
	}
	if err := e.Cleanup(context.Background()); err == nil {
		t.Fatal("cleanup succeeded without mount marker")
	}
	if e.count(`SELECT count(*) FROM blob_deletions WHERE hash = $1`, orphanHash) != 1 {
		t.Fatal("blob_deletions cleared while storage unavailable")
	}
	if err := os.Rename(marker+".bak", marker); err != nil {
		t.Fatal(err)
	}

	// 掛載恢復後，下次清理應回收殘留檔並清除佇列
	e.cleanup()
	if _, err := os.Stat(orphanPath); !os.IsNotExist(err) {
		t.Fatalf("orphan file still exists: %v", err)
	}
	if e.count(`SELECT count(*) FROM blob_deletions WHERE hash = $1`, orphanHash) != 0 {
		t.Fatal("blob_deletions entry left behind")
	}

	// 2. 待刪記錄尚未執行前，同一個 hash 重新上傳：必須清除待刪記錄且不可誤刪新檔案
	reup := "reuploaded-blob"
	reupHash := sum(reup)
	c.put(reup).want(204)
	reupPath := filepath.Join(e.dir, uid, reupHash[:2], reupHash)
	e.exec(`DELETE FROM blobs WHERE user_id = $1 AND hash = $2`, uid, reupHash)
	e.exec(`INSERT INTO blob_deletions (user_id, hash) VALUES ($1, $2)`, uid, reupHash)
	c.put(reup).want(204)
	if e.count(`SELECT count(*) FROM blob_deletions WHERE hash = $1`, reupHash) != 0 {
		t.Fatal("reupload did not clear blob_deletions")
	}
	e.cleanup()
	if _, err := os.Stat(reupPath); err != nil {
		t.Fatalf("reuploaded blob was removed: %v", err)
	}
	c.send("GET", "/api/v1/blobs/"+reupHash, nil).want(200)
}

// 檔案已改名但登記 blobs 失敗：沒有對應列的檔案要能回收，已有對應列的檔案不可刪除。
func TestUnregisteredBlobFileIsReclaimed(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	c := e.login("alice", "pc")
	uid := e.userID("alice")
	path := func(content string) string {
		return filepath.Join(e.dir, uid, sum(content)[:2], sum(content))
	}

	c.put("repaired").want(204)
	if err := os.Remove(path("repaired")); err != nil {
		t.Fatal(err)
	}
	e.exec(`UPDATE blobs SET missing = true`)
	e.exec(`ALTER TABLE blobs ADD CONSTRAINT reject_register CHECK (missing)`)
	for _, content := range []string{"unregistered", "repaired"} {
		c.put(content).want(500)
		if _, err := os.Stat(path(content)); err != nil {
			t.Fatalf("setup: %s was not finalized: %v", content, err)
		}
	}
	if n := e.count(`SELECT count(*) FROM blob_deletions`); n != 2 {
		t.Fatalf("%d files queued, want 2", n)
	}
	e.exec(`ALTER TABLE blobs DROP CONSTRAINT reject_register`)

	e.cleanup()
	if _, err := os.Stat(path("unregistered")); !os.IsNotExist(err) {
		t.Fatalf("unregistered file still exists: %v", err)
	}
	if _, err := os.Stat(path("repaired")); err != nil {
		t.Fatalf("file with a blobs row was removed: %v", err)
	}
	for _, content := range []string{"unregistered", "repaired"} {
		c.put(content).want(204)
	}
	if n := e.count(`SELECT count(*) FROM blob_deletions`); n != 0 {
		t.Fatalf("%d queue entries left", n)
	}
	e.cleanup()
	c.send("GET", "/api/v1/blobs/"+sum("unregistered"), nil).want(200)
	c.send("GET", "/api/v1/blobs/"+sum("repaired"), nil).want(200)
}

// 清理與建立 snapshot 同時搶同一個 blob：server 說存在的 blob 就必須真的存在。
func TestCleanupNeverRemovesReferencedBlob(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	uid := e.userID("alice")
	// 過期的標記不足以刪除，必須重新確認引用
	e.exec(`UPDATE blobs SET unreferenced_since = now() - interval '30 days'`)
	if err := e.removeBlob(context.Background(), blobstore.Key{User: uid, Hash: sum("v1")}); err != nil {
		t.Fatal(err)
	}
	a.do("GET", "/blobs/"+sum("v1"), nil).want(200)

	kept, removed := 0, 0
	for i := range 40 {
		content := uuid.New().String()
		a.put(content).want(204)
		e.exec(`UPDATE blobs SET unreferenced_since = now() - interval '30 days' WHERE hash = $1`, sum(content))
		in := a.snapshotBody(game, map[string]files{"save": {"f": content}})
		var r reply
		var wg sync.WaitGroup
		wg.Go(func() { r = a.do("POST", "/games/"+game+"/snapshots", in) })
		wg.Go(func() {
			time.Sleep(time.Duration(i%8) * time.Millisecond) // 讓兩種先後順序都會發生
			if err := e.removeBlob(context.Background(), blobstore.Key{User: uid, Hash: sum(content)}); err != nil {
				t.Error(err)
			}
		})
		wg.Wait()
		r.want(201)
		_, err := os.Stat(filepath.Join(e.dir, uid, sum(content)[:2], sum(content)))
		if missing := len(r.get("missingBlobHashes").([]any)) == 1; missing != os.IsNotExist(err) {
			t.Fatalf("round %d: reported missing=%v, stat: %v", i, missing, err)
		} else if missing {
			removed++
		} else {
			kept++
		}
	}
	if kept == 0 || removed == 0 {
		t.Logf("只發生一種順序：kept %d, removed %d", kept, removed)
	}
}
