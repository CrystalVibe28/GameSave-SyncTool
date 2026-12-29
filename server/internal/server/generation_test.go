package server

import (
	"context"
	"sync"
	"testing"
)

// revision 讀取遊戲，確認世代符合預期，並回傳版號與最新版 ID。
func (c *client) revision(game, generation string) (float64, any) {
	c.e.t.Helper()
	r := c.do("GET", "/games/"+game, nil).want(200)
	n, ok := r.get("latestRevision").(float64)
	if !ok || r.str("serverGeneration") != generation {
		c.e.t.Fatalf("unexpected generation or revision: %s", r.raw)
	}
	return n, r.get("latest.id")
}

func (c *client) wantRevision(game, generation string, want float64) {
	c.e.t.Helper()
	if n, _ := c.revision(game, generation); n != want {
		c.e.t.Fatalf("latestRevision = %v, want %v", n, want)
	}
}

func TestLatestRevisionFollowsLatest(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	v1 := a.base.(string)
	created := a.do("POST", "/games", obj{"name": "empty"}).want(201)
	gen := created.str("serverGeneration")
	if _, err := parseUUID("serverGeneration", gen); err != nil || created.get("latestRevision") != float64(0) || created.get("latest") != nil {
		t.Fatalf("unexpected new game: %s", created.raw)
	}
	a.wantRevision(game, gen, 1)

	// 完成上傳推進一次；重送完成、內容未變的同步與其他修改都不推進。
	v2 := a.sync(game, map[string]files{"save": {"f": "v2"}}).want(200).str("id")
	a.do("POST", "/snapshots/"+v2+"/complete", nil).want(200)
	a.do("POST", "/games/"+game+"/snapshots", a.snapshotBody(game, map[string]files{"save": {"f": "v2"}})).want(200)
	a.do("PUT", "/snapshots/"+v2+"/pin", obj{"pinned": true}).want(200)
	a.do("PUT", "/games/"+game, obj{"name": "renamed"}).want(200)
	a.wantRevision(game, gen, 2)

	// 產生衝突與保留遠端都沒有新的最新版；保留本機則有。
	conflict := func(content, resolution string) {
		latest, _ := a.latest(game)
		b.base = v1
		id := b.sync(game, map[string]files{"save": {"f": content}}).want(409, "snapshot_conflict").str("error.conflictId")
		b.do("POST", "/conflicts/"+id+"/resolve", obj{"resolution": resolution, "expectedLatestSnapshotId": latest}).want(200)
	}
	conflict("mine", "keep_remote")
	a.wantRevision(game, gen, 2)
	conflict("ours", "keep_local")
	a.wantRevision(game, gen, 3)

	// 發布舊內容仍是新版本，重送不再推進。
	latest, _ := a.latest(game)
	for range 2 {
		a.do("POST", "/snapshots/"+v1+"/publish", obj{"expectedLatestSnapshotId": latest}).want(200)
		a.wantRevision(game, gen, 4)
	}

	a.do("POST", "/games/"+game+"/archive", nil).want(200)
	a.do("POST", "/games/"+game+"/unarchive", nil).want(200)
	a.do("DELETE", "/games/"+game, nil).want(204)
	restored := a.do("POST", "/games/"+game+"/restore", nil).want(200)
	if restored.get("latestRevision") != float64(4) || restored.str("serverGeneration") != gen {
		t.Fatalf("restore changed revision: %s", restored.raw)
	}
	for _, v := range a.do("GET", "/games", nil).want(200).get("games").([]any) {
		g := v.(obj)
		if want := map[bool]float64{true: 4, false: 0}[g["id"] == game]; g["latestRevision"] != want || g["serverGeneration"] != gen {
			t.Fatalf("unexpected game in list: %v", g)
		}
	}
}

// 版號必須與同一次回應的最新版相符，否則 client 會記錯已確認的進度。
func TestLatestRevisionMatchesLatestUnderConcurrentPublish(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	gen := a.do("GET", "/games/"+game, nil).want(200).str("serverGeneration")
	source := a.base.(string)
	ids := map[float64]any{1: source}
	seen := map[float64]any{}
	done := make(chan struct{})
	var wg sync.WaitGroup
	wg.Go(func() {
		for {
			select {
			case <-done:
				return
			default:
				r := b.do("GET", "/games/"+game, nil)
				n, _ := r.get("latestRevision").(float64)
				if old, ok := seen[n]; ok && old != r.get("latest.id") {
					t.Errorf("revision %v returned with both %v and %v", n, old, r.get("latest.id"))
				}
				seen[n] = r.get("latest.id")
			}
		}
	})
	latest := source
	for n := 2; n <= 15; n++ {
		latest = a.do("POST", "/snapshots/"+source+"/publish", obj{"expectedLatestSnapshotId": latest}).str("id")
		ids[float64(n)] = latest
	}
	close(done)
	wg.Wait()
	a.wantRevision(game, gen, 15)
	for n, id := range seen {
		if ids[n] != id {
			t.Errorf("revision %v returned with %v, want %v", n, id, ids[n])
		}
	}
}

func TestGenerationMigrationKeepsExistingGames(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	empty := a.game("empty")
	e.exec(`ALTER TABLE games DROP COLUMN IF EXISTS latest_revision`)
	e.exec(`ALTER TABLE instance DROP COLUMN IF EXISTS generation`)
	e.exec(`DELETE FROM schema_migrations WHERE name = '0018_server_generation.sql'`)
	if err := Migrate(context.Background(), e.db); err != nil {
		t.Fatal(err)
	}
	gen := a.do("GET", "/games/"+game, nil).want(200).str("serverGeneration")
	a.wantRevision(game, gen, 1)
	a.wantRevision(empty, gen, 0)
	// 一般重啟不換發世代
	if err := Migrate(context.Background(), e.db); err != nil {
		t.Fatal(err)
	}
	if err := AttachStorage(context.Background(), e.db, e.blobs); err != nil {
		t.Fatal(err)
	}
	a.wantRevision(game, gen, 1)
}

// 還原舊備份後，寬限期早已過去的項目必須能在開放前救回，不可一啟動就被清除。
func TestFinishRestore(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	old := a.base.(string)
	a.sync(game, map[string]files{"save": {"f": "v2"}}).want(200)
	deleted := a.game("deleted")
	a.do("DELETE", "/games/"+deleted, nil).want(204)
	a.put("orphan").want(204)
	before := a.do("GET", "/games/"+game, nil).want(200)
	e.exec(`UPDATE snapshots SET deleted_at = $2 WHERE id = $1`, old, daysAgo(30))
	e.exec(`UPDATE games SET deleted_at = $2 WHERE id = $1`, deleted, daysAgo(30))
	e.exec(`UPDATE blobs SET unreferenced_since = $1 WHERE hash = $2`, daysAgo(30), sum("orphan"))

	gen, err := e.FinishRestore(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if _, err := parseUUID("generation", gen); err != nil || gen == before.str("serverGeneration") {
		t.Fatalf("generation not renewed: %q", gen)
	}
	a.wantRevision(game, gen, 2)
	e.cleanup()
	a.do("POST", "/games/"+deleted+"/restore", nil).want(200)
	a.do("PUT", "/snapshots/"+old+"/pin", obj{"pinned": true}).want(200)
	if latest, _ := a.latest(game); latest != a.base {
		t.Fatal("finish-restore changed the latest snapshot")
	}
	if e.count(`SELECT count(*) FROM blobs WHERE hash = $1`, sum("orphan")) != 1 {
		t.Fatal("expired blob removed right after restore")
	}
	// 同一份備份再次還原時，也必須得到不同的世代
	if again, err := e.FinishRestore(context.Background()); err != nil || again == gen {
		t.Fatalf("second renewal = %q, %v", again, err)
	}
}

// 已經傳完的舊請求可能在解封、救回或 NAS 換代之後才送達 complete。
func TestRestoreRejectsDelayedComplete(t *testing.T) {
	for _, mode := range []string{"game", "nas", "archive"} {
		t.Run(mode, func(t *testing.T) {
			e := newEnv(t)
			a, _, game, _ := pair(e)
			gen := a.do("GET", "/games/"+game, nil).want(200).str("serverGeneration")
			saves := map[string]files{"save": {"f": "before restore"}}
			body := a.snapshotBody(game, saves)
			created := a.do("POST", "/games/"+game+"/snapshots", body).want(201)
			a.uploadMissing(created, saves)
			id := created.str("snapshotId")
			// 被還原的資料庫可能很舊。啟動清理後也應保留失敗結果供原操作查證。
			e.exec(`UPDATE snapshots SET expires_at = $2 WHERE id = $1`, id, daysAgo(30))
			switch mode {
			case "game":
				a.do("DELETE", "/games/"+game, nil).want(204)
				a.do("POST", "/games/"+game+"/restore", nil).want(200)
			case "nas":
				var err error
				gen, err = e.FinishRestore(context.Background())
				if err != nil {
					t.Fatal(err)
				}
			case "archive":
				a.do("POST", "/games/"+game+"/archive", nil).want(200)
				a.do("POST", "/games/"+game+"/unarchive", nil).want(200)
			}
			e.cleanup()
			a.do("POST", "/snapshots/"+id+"/complete", nil).want(409, "snapshot_already_failed")
			replay := a.do("POST", "/games/"+game+"/snapshots", body).want(200)
			if replay.str("status") != "failed" || replay.str("snapshotId") != id {
				t.Fatal("lost original operation after restore")
			}
			a.do("POST", "/snapshots/"+a.base.(string)+"/complete", nil).want(200)
			a.wantRevision(game, gen, 1)
			if latest, _ := a.latest(game); latest != a.base {
				t.Fatal("delayed complete replaced the restored version")
			}
		})
	}
}
