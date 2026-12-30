package server

import (
	"context"
	"testing"
)

// rescueID 讀取單一遊戲的 rescueId，並確認清單（含已刪除）回報相同的值。
func (c *client) rescueID(game string) string {
	c.e.t.Helper()
	for _, list := range []string{"/games", "/games?deleted=true"} {
		for _, v := range c.do("GET", list, nil).want(200).get("games").([]any) {
			g := v.(obj)
			if g["id"] != game {
				continue
			}
			id, _ := g["rescueId"].(string)
			if _, err := parseUUID("rescueId", id); err != nil {
				c.e.t.Fatalf("missing rescueId in %s: %v", list, g)
			}
			if g["deletedAt"] == nil {
				if got := c.do("GET", "/games/"+game, nil).want(200).get("rescueId"); got != id {
					c.e.t.Fatalf("GET /games/{id} rescueId = %v, list = %v", got, id)
				}
			}
			return id
		}
	}
	c.e.t.Fatalf("game %s not listed", game)
	return ""
}

func TestRescueIDChangesOnlyOnGameRestore(t *testing.T) {
	e := newEnv(t)
	a, b, game, target := pair(e)
	v1 := a.base.(string)
	created := a.do("POST", "/games", obj{"name": "other"}).want(201)
	other, otherID := created.str("id"), created.str("rescueId")
	id := a.rescueID(game)
	if otherID != a.rescueID(other) || otherID == id {
		t.Fatalf("new games must have their own rescueId: %q, %q", id, otherID)
	}
	same := func(step string) {
		t.Helper()
		if got := a.rescueID(game); got != id {
			t.Fatalf("%s changed rescueId", step)
		}
	}

	a.sync(game, map[string]files{"save": {"f": "v2"}}).want(200)
	same("sync")
	a.do("PUT", "/games/"+game, obj{"name": "renamed"}).want(200)
	same("rename")
	a.do("PUT", "/games/"+game+"/retention", obj{"maxSnapshots": 5, "keepDailyDays": 1}).want(200)
	same("retention")
	a.do("PUT", "/sync-targets/"+target, obj{"excludePatterns": []string{"*.tmp"}}).want(200)
	same("target update")
	latest, _ := a.latest(game)
	a.do("POST", "/snapshots/"+v1+"/publish", obj{"expectedLatestSnapshotId": latest}).want(200)
	same("snapshot restore")
	latest, _ = a.latest(game)
	b.base = v1
	conflict := b.sync(game, map[string]files{"save": {"f": "mine"}}).want(409, "snapshot_conflict").str("error.conflictId")
	b.do("POST", "/conflicts/"+conflict+"/resolve", obj{"resolution": "keep_local", "expectedLatestSnapshotId": latest}).want(200)
	same("conflict resolution")
	a.do("POST", "/games/"+game+"/archive", nil).want(200)
	same("archive")
	a.do("POST", "/games/"+game+"/unarchive", nil).want(200)
	same("unarchive")
	a.do("POST", "/games/"+game+"/restore", nil).want(404, "game_not_found")
	same("restore of a live game")
	if _, err := e.FinishRestore(context.Background()); err != nil {
		t.Fatal(err)
	}
	same("NAS restore")

	// 每次救回都換發；刪除、他人的救回與重送不換發，版號不受影響。
	e.user("mallory")
	mallory := e.login("mallory", "PC")
	for range 2 {
		before := a.do("GET", "/games/"+game, nil).want(200)
		a.do("DELETE", "/games/"+game, nil).want(204)
		same("delete")
		mallory.do("POST", "/games/"+game+"/restore", nil).want(404, "game_not_found")
		same("restore by another user")
		restored := a.do("POST", "/games/"+game+"/restore", nil).want(200)
		next := a.rescueID(game)
		if next == id || restored.str("rescueId") != next {
			t.Fatalf("rescueId not renewed: %s -> %s, response %s", id, next, restored.raw)
		}
		if restored.get("latestRevision") != before.get("latestRevision") || restored.get("serverGeneration") != before.get("serverGeneration") {
			t.Fatalf("restore changed revision or generation: %s", restored.raw)
		}
		id = next
		a.do("POST", "/games/"+game+"/restore", nil).want(404, "game_not_found")
		same("repeated restore")
	}
	if got := a.rescueID(other); got != otherID {
		t.Fatal("restoring one game changed another")
	}
}

// 救回途中失敗必須整個復原：遊戲仍為已刪除，識別碼不變。
func TestRescueIDUnchangedWhenRestoreFails(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	a.begin(game, map[string]files{"save": {"f": "pending"}})
	a.do("DELETE", "/games/"+game, nil).want(204)
	id := a.rescueID(game)
	e.exec(`CREATE FUNCTION fail_update() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected'; END $$`)
	e.exec(`CREATE TRIGGER fail_update BEFORE UPDATE ON snapshots FOR EACH ROW EXECUTE FUNCTION fail_update()`)
	a.do("POST", "/games/"+game+"/restore", nil).want(500)
	a.do("GET", "/games/"+game, nil).want(404, "game_not_found")
	if got := a.rescueID(game); got != id {
		t.Fatal("failed restore changed rescueId")
	}
	e.exec(`DROP TRIGGER fail_update ON snapshots`)
	a.do("POST", "/games/"+game+"/restore", nil).want(200)
	if a.rescueID(game) == id {
		t.Fatal("rescueId not renewed")
	}
}

func TestRescueIDMigrationKeepsExistingGames(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	deleted := a.game("deleted")
	a.do("DELETE", "/games/"+deleted, nil).want(204)
	e.exec(`ALTER TABLE games DROP COLUMN IF EXISTS rescue_id`)
	e.exec(`DELETE FROM schema_migrations WHERE name = '0020_game_rescue_id.sql'`)
	if err := Migrate(context.Background(), e.db); err != nil {
		t.Fatal(err)
	}
	id, deletedID := a.rescueID(game), a.rescueID(deleted)
	if id == deletedID {
		t.Fatal("existing games share a rescueId")
	}
	// 重啟不換發
	if err := Migrate(context.Background(), e.db); err != nil {
		t.Fatal(err)
	}
	if a.rescueID(game) != id || a.rescueID(deleted) != deletedID {
		t.Fatal("restart changed rescueId")
	}
}
