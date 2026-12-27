package server

import (
	"strings"
	"sync"
	"testing"
	"uuid"
)

func TestSnapshotNote(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	v1 := a.base.(string)
	url := "/snapshots/" + v1 + "/note"
	if r := a.do("GET", "/snapshots/"+v1, nil).want(200); r.get("note") != "" {
		t.Fatalf("default note: %s", r.raw)
	}
	if r := b.do("PUT", url, obj{"note": "  打王前\n第二章  "}).want(200); r.str("note") != "打王前\n第二章" {
		t.Fatalf("%s", r.raw)
	}
	a.do("PUT", url, obj{"note": strings.Repeat("字", 501)}).want(400, "validation_error")
	a.do("PUT", url, obj{"note": "a\x00b"}).want(400)
	// 漏填與 null 不可當成清空
	a.do("PUT", url, obj{}).want(400)
	a.do("PUT", url, obj{"note": nil}).want(400)
	a.do("PUT", url, obj{"note": strings.Repeat("字", 500)}).want(200)

	list := a.do("GET", "/games/"+game+"/snapshots", nil).want(200).get("snapshots").([]any)
	if note := list[0].(obj)["note"]; note != strings.Repeat("字", 500) {
		t.Fatalf("note in history = %v", note)
	}
	// 發布產生的是新版本，不沿用來源的備註
	a.sync(game, map[string]files{"save": {"f": "v2"}}).want(200)
	r := a.do("POST", "/snapshots/"+v1+"/publish", obj{"expectedLatestSnapshotId": a.base}).want(200)
	if r.get("note") != "" {
		t.Fatalf("%s", r.raw)
	}
	a.do("PUT", url, obj{"note": ""}).want(200)
	if r := a.do("GET", "/snapshots/"+v1, nil).want(200); r.get("note") != "" {
		t.Fatalf("note not cleared: %s", r.raw)
	}

	a.base = r.str("id")
	pending := a.begin(game, map[string]files{"save": {"f": "v3"}})
	a.do("PUT", "/snapshots/"+pending+"/note", obj{"note": "x"}).want(409, "snapshot_not_completed")
}

func TestArchiveMakesGameReadOnly(t *testing.T) {
	e := newEnv(t)
	a, b, game, target := pair(e)
	v1 := a.base.(string)
	a.sync(game, map[string]files{"save": {"f": "a2"}}).want(200)
	conflict := b.sync(game, map[string]files{"save": {"f": "b2"}}).want(409, "snapshot_conflict").str("error.conflictId")
	saves := map[string]files{"save": {"f": "a3"}}
	in := a.snapshotBody(game, saves)
	created := a.do("POST", "/games/"+game+"/snapshots", in).want(201)
	pending := created.str("snapshotId")
	a.uploadMissing(created, saves)

	at := a.do("POST", "/games/"+game+"/archive", nil).want(200).str("archivedAt")
	if again := b.do("POST", "/games/"+game+"/archive", nil).want(200).str("archivedAt"); at == "" || again != at {
		t.Fatalf("archivedAt = %q, then %q", at, again)
	}
	latest := obj{"expectedLatestSnapshotId": a.base}
	for _, c := range []struct {
		method, path string
		body         any
	}{
		{"PUT", "/games/" + game, obj{"name": "x"}},
		{"DELETE", "/games/" + game, nil},
		{"PUT", "/games/" + game + "/retention", obj{"maxSnapshots": 1, "keepDailyDays": 0}},
		{"POST", "/games/" + game + "/sync-targets", obj{"key": "new", "kind": "file"}},
		{"PUT", "/sync-targets/" + target, obj{"excludePatterns": []string{"*.log"}}},
		{"DELETE", "/sync-targets/" + target, nil},
		{"POST", "/games/" + game + "/snapshots", in}, // 重送
		{"POST", "/games/" + game + "/snapshots", a.snapshotBody(game, saves)},
		{"POST", "/snapshots/" + pending + "/complete", nil},
		{"POST", "/snapshots/" + pending + "/fail", nil},
		{"PUT", "/snapshots/" + v1 + "/pin", obj{"pinned": true}},
		{"PUT", "/snapshots/" + v1 + "/note", obj{"note": "x"}},
		{"POST", "/snapshots/" + v1 + "/publish", latest},
		{"POST", "/conflicts/" + conflict + "/resolve", obj{"resolution": "keep_local", "expectedLatestSnapshotId": a.base}},
	} {
		if r := a.do(c.method, c.path, c.body); r.status != 409 || r.code() != "game_archived" {
			t.Errorf("%s %s: %d %s", c.method, c.path, r.status, r.raw)
		}
	}
	if n := e.count(`SELECT count(*) FROM sync_targets`); n != 1 {
		t.Fatalf("%d targets", n)
	}

	// 唯讀瀏覽、下載，以及還原到本機所需的綁定照常
	if n := len(a.do("GET", "/games", nil).want(200).get("games").([]any)); n != 1 {
		t.Fatal("archived game missing from the list")
	}
	for _, path := range []string{"/games/" + game + "/snapshots", "/games/" + game + "/sync-targets", "/games/" + game + "/retention",
		"/snapshots/" + v1, "/snapshots/" + v1 + "/export", "/conflicts/" + conflict, "/blobs/" + sum("v1")} {
		a.do("GET", path, nil).want(200)
	}
	b.bind(target, true)
	if id, _ := a.latest(game); id != a.base {
		t.Fatal("latest moved")
	}

	// 解封後恢復普通行為，但封存前未完成的上傳不可復活
	if r := a.do("POST", "/games/"+game+"/unarchive", nil).want(200); r.get("archivedAt") != nil {
		t.Fatalf("%s", r.raw)
	}
	a.do("POST", "/games/"+game+"/unarchive", nil).want(200)
	a.do("POST", "/snapshots/"+pending+"/complete", nil).want(409, "snapshot_already_failed")
	a.sync(game, saves).want(200)

	// 封存與刪除互斥
	a.do("DELETE", "/games/"+game, nil).want(204)
	a.do("POST", "/games/"+game+"/archive", nil).want(404, "game_not_found")
	a.do("POST", "/games/"+game+"/unarchive", nil).want(404, "game_not_found")
	a.do("POST", "/games/"+game+"/restore", nil).want(200)
}

func TestArchivedVersionsAreNeverPurged(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	v1 := a.base.(string)
	for _, v := range []string{"v2", "v3"} {
		a.sync(game, map[string]files{"save": {"f": v}}).want(200)
	}
	a.do("PUT", "/games/"+game+"/retention", obj{"maxSnapshots": 2, "keepDailyDays": 0}).want(200)
	if got := a.history(game, "trashed"); len(got) != 1 || got[0] != v1 {
		t.Fatalf("trashed = %v", got)
	}
	a.do("POST", "/games/"+game+"/archive", nil).want(200)
	if r := a.do("GET", "/snapshots/"+v1, nil).want(200); r.get("purgeAt") != nil {
		t.Fatalf("purge still scheduled: %s", r.raw)
	}
	// 保留規則已改變且寬限期早已過去，仍不清理
	e.exec(`UPDATE games SET max_snapshots = 1`)
	e.exec(`UPDATE snapshots SET completed_at = completed_at - interval '60 days', deleted_at = deleted_at - interval '60 days'`)
	e.cleanup()
	if done, trashed := a.history(game, "completed"), a.history(game, "trashed"); len(done) != 2 || len(trashed) != 1 {
		t.Fatalf("completed %v, trashed %v", done, trashed)
	}
	a.do("GET", "/blobs/"+sum("v1"), nil).want(200)

	// 解封後恢復清理，但寬限期重新起算
	a.do("POST", "/games/"+game+"/unarchive", nil).want(200)
	e.cleanup()
	if done, trashed := a.history(game, "completed"), a.history(game, "trashed"); len(done) != 1 || len(trashed) != 2 {
		t.Fatalf("completed %v, trashed %v", done, trashed)
	}
	// 重送解封不可再延長寬限期
	e.exec(`UPDATE snapshots SET deleted_at = now() - interval '8 days' WHERE deleted_at IS NOT NULL`)
	a.do("POST", "/games/"+game+"/unarchive", nil).want(200)
	e.cleanup()
	a.do("GET", "/snapshots/"+v1, nil).want(404)
}

// 封存與完成同時發生時，完成要嘛先成功，要嘛被拒絕；封存之後最新版不再變動。
func TestArchiveRacesWithComplete(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	for range 20 {
		id := a.begin(game, map[string]files{"save": {"f": uuid.New().String()}})
		var done, archived reply
		var wg sync.WaitGroup
		wg.Go(func() { done = a.do("POST", "/snapshots/"+id+"/complete", nil) })
		wg.Go(func() { archived = a.do("POST", "/games/"+game+"/archive", nil) })
		wg.Wait()
		archived.want(200)
		latest, _ := a.latest(game)
		if done.status == 200 {
			a.base = id
		} else {
			done.want(409, "game_archived")
		}
		if latest != a.base {
			t.Fatalf("complete returned %d but latest = %s, want %v", done.status, latest, a.base)
		}
		if n := e.count(`SELECT count(*) FROM snapshots WHERE status = 'pending'`); n != 0 {
			t.Fatalf("%d pending uploads survived archiving", n)
		}
		a.do("POST", "/games/"+game+"/unarchive", nil).want(200)
	}
}

// 封存與救回同時發生時，回 200 就代表真的已封存。
func TestArchiveRacesWithRestore(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	for range 20 {
		a.do("DELETE", "/games/"+game, nil).want(204)
		var archived reply
		var wg sync.WaitGroup
		wg.Go(func() { archived = a.do("POST", "/games/"+game+"/archive", nil) })
		wg.Go(func() { b.do("POST", "/games/"+game+"/restore", nil) })
		wg.Wait()
		if archived.status != 200 {
			archived.want(404, "game_not_found")
			continue
		}
		if archived.str("archivedAt") == "" {
			t.Fatalf("archive succeeded but the game is not archived: %s", archived.raw)
		}
		a.do("POST", "/games/"+game+"/unarchive", nil).want(200)
	}
}
