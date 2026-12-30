package server

import (
	"sync"
	"testing"
	"time"
	"uuid"
)

func startPlay(revision int, latest any) obj {
	return obj{"action": "start", "sessionId": uuid.New().String(), "expectedRevision": revision, "expectedLatestSnapshotId": latest}
}

func TestPlaySessionLifecycle(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	url := "/games/" + game + "/play-session"
	initial := a.do("GET", url, nil).want(200)
	if initial.get("revision") != float64(0) || initial.get("session") != nil {
		t.Fatalf("unexpected initial state: %s", initial.raw)
	}
	start := startPlay(0, a.base)
	first := a.do("PUT", url, start).want(200)
	if first.get("revision") != float64(1) || first.str("session.deviceId") != a.device ||
		first.str("session.deviceName") != "pc" || first.str("session.sessionId") != start["sessionId"] {
		t.Fatalf("unexpected session: %s", first.raw)
	}
	// 回應遺失時重送開始，不延長租約或產生新階段。
	if retry := a.do("PUT", url, start).want(200); retry.str("session.expiresAt") != first.str("session.expiresAt") {
		t.Fatalf("start replay changed expiry: %s", retry.raw)
	}
	b.do("PUT", url, startPlay(1, a.base)).want(409, "play_session_active")
	renew := obj{"action": "renew", "sessionId": start["sessionId"], "expectedRevision": 1}
	end := obj{"action": "end", "sessionId": start["sessionId"], "expectedRevision": 1}
	b.do("PUT", url, renew).want(409, "play_session_changed")
	b.do("PUT", url, end).want(409, "play_session_changed")
	e.exec("UPDATE play_sessions SET expires_at = clock_timestamp() + interval '1 minute' WHERE game_id = $1", game)
	renewed := a.do("PUT", url, renew).want(200)
	expiry, err := time.Parse(time.RFC3339Nano, renewed.str("session.expiresAt"))
	if err != nil || time.Until(expiry) < 14*time.Minute || time.Until(expiry) > 16*time.Minute ||
		renewed.get("revision") != float64(1) {
		t.Fatalf("unexpected renewal: %s", renewed.raw)
	}
	// 使用者只能接管已確認的那個階段。舊裝置不能靠延遲送達的請求碰新租約。
	take := startPlay(1, a.base)
	take["expectedSessionId"] = uuid.New().String()
	b.do("PUT", url, take).want(409, "play_session_changed")
	take["expectedSessionId"] = start["sessionId"]
	b.do("PUT", url, take).want(200)
	a.do("PUT", url, end).want(409, "play_session_changed")
	a.do("PUT", url, renew).want(409, "play_session_changed")
	if current := a.do("GET", url, nil).want(200); current.str("session.deviceId") != b.device || current.get("revision") != float64(2) {
		t.Fatalf("stale update disturbed takeover: %s", current.raw)
	}
	stop := obj{"action": "end", "sessionId": take["sessionId"], "expectedRevision": 2}
	for range 2 {
		stopped := b.do("PUT", url, stop).want(200)
		if stopped.get("revision") != float64(3) || stopped.get("session") != nil {
			t.Fatalf("end replay changed state: %s", stopped.raw)
		}
	}
	b.do("PUT", url, take).want(409, "play_session_changed")
	a.do("PUT", url, start).want(409, "play_session_changed")
	if latest, _ := a.latest(game); latest != a.base || len(a.history(game, "completed")) != 1 {
		t.Fatal("play requests changed the snapshot history")
	}
}

func TestPlaySessionExpiryAndConcurrentStart(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	url := "/games/" + game + "/play-session"
	clients := []*client{a, b}
	starts := []obj{startPlay(0, a.base), startPlay(0, b.base)}
	replies := make([]reply, 2)
	var wg sync.WaitGroup
	for i := range clients {
		wg.Go(func() { replies[i] = clients[i].do("PUT", url, starts[i]) })
	}
	wg.Wait()
	winner := 0
	if replies[0].status == 409 {
		winner = 1
	}
	replies[winner].want(200)
	replies[1-winner].want(409, "play_session_changed")
	e.exec("UPDATE play_sessions SET expires_at = clock_timestamp() - interval '1 second' WHERE game_id = $1", game)
	current := b.do("GET", url, nil).want(200)
	if current.get("session") != nil || current.get("revision") != float64(1) {
		t.Fatalf("expired lease still active: %s", current.raw)
	}
	owner := clients[winner]
	owner.do("PUT", url, starts[winner]).want(409, "play_session_changed")
	owner.do("PUT", url, obj{"action": "renew", "sessionId": starts[winner]["sessionId"], "expectedRevision": 1}).want(409, "play_session_changed")
	clients[1-winner].do("PUT", url, startPlay(1, b.base)).want(200)
}

func TestPlaySessionAllowsOtherProgressWithoutChangingBase(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	url := "/games/" + game + "/play-session"
	stale := startPlay(0, a.base)
	b.sync(game, map[string]files{"save": {"f": "v2"}}).want(200)
	a.do("PUT", url, stale).want(409, "latest_changed")
	a.base = b.base
	start := startPlay(0, a.base)
	a.do("PUT", url, start).want(200)
	b.sync(game, map[string]files{"save": {"f": "v3"}}).want(200)
	a.do("PUT", url, obj{"action": "end", "sessionId": start["sessionId"], "expectedRevision": 1}).want(200)
	a.sync(game, map[string]files{"save": {"f": "offline"}}).want(409, "snapshot_conflict")
	if latest, _ := a.latest(game); latest != b.base || len(a.history(game, "conflicted")) != 1 {
		t.Fatal("playing device overwrote newer progress")
	}
}

func TestPlaySessionValidationAndAccess(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	e.user("bob")
	a, b := e.login("alice", "pc"), e.login("bob", "pc")
	game := a.game("G")
	url := "/games/" + game + "/play-session"
	start := startPlay(0, nil)
	(&client{e: e}).do("GET", url, nil).want(401)
	b.do("GET", url, nil).want(404, "game_not_found")
	b.do("PUT", url, start).want(404, "game_not_found")
	for _, key := range []string{"action", "sessionId", "expectedRevision", "expectedLatestSnapshotId"} {
		bad := startPlay(0, nil)
		delete(bad, key)
		a.do("PUT", url, bad).want(400, "validation_error")
	}
	for key, value := range (obj{"action": "force", "sessionId": "bad", "expectedRevision": -1, "expectedLatestSnapshotId": "bad", "expectedSessionId": "bad"}) {
		bad := startPlay(0, nil)
		bad[key] = value
		a.do("PUT", url, bad).want(400, "validation_error")
	}
	a.do("POST", "/games/"+game+"/archive", nil).want(200)
	a.do("PUT", url, start).want(409, "game_archived")
	a.do("POST", "/games/"+game+"/unarchive", nil).want(200)
	a.do("PUT", url, start).want(200)
	a.do("DELETE", "/games/"+game, nil).want(204)
	a.do("GET", url, nil).want(404, "game_not_found")
	a.do("PUT", url, start).want(404, "game_not_found")
}
