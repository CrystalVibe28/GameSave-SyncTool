package server

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"testing"
	"time"
	"uuid"

	"github.com/coder/websocket"
)

func newHub() *hub { return &hub{open: true, subs: map[*subscriber]bool{}} }

func mustJoin(t *testing.T, h *hub, user, device string) *subscriber {
	t.Helper()
	sub, err := h.join(user, device)
	if err != nil {
		t.Fatal(err)
	}
	return sub
}

func wantJoinError(t *testing.T, h *hub, user, device, code string) {
	t.Helper()
	_, err := h.join(user, device)
	var ae *apiError
	if !errors.As(err, &ae) || ae.code != code {
		t.Fatalf("join = %v, want %s", err, code)
	}
}

func TestHubIsolatesAndCoalesces(t *testing.T) {
	h := newHub()
	a, m := mustJoin(t, h, "alice", "a1"), mustJoin(t, h, "mallory", "m1")

	for range 3 { // 沒有人取走時也不可阻塞
		h.publish("game.changed alice g1")
	}
	h.publish("")
	h.publish("garbage")
	if recheck, batch := h.take(m); recheck || len(batch) != 0 {
		t.Fatalf("mallory got %v %v", recheck, batch)
	}
	if recheck, batch := h.take(a); recheck || len(batch) != 1 || batch[0] != (event{"game.changed", "g1"}) {
		t.Fatalf("alice got %v %v", recheck, batch)
	}

	h.publish("session a1")
	if recheck, _ := h.take(a); !recheck {
		t.Fatal("session change ignored")
	}
	if recheck, _ := h.take(m); recheck {
		t.Fatal("session change reached another device")
	}

	// 慢速 client 的佇列有上限，超過後只剩一次 resync
	for i := range maxPendingEvents * 3 {
		h.publish(fmt.Sprintf("game.changed alice g%d", i))
	}
	if _, batch := h.take(a); len(batch) != 1 || batch[0] != resync {
		t.Fatalf("overflow: %v", batch)
	}
	h.publish("game.changed alice g1")
	if _, batch := h.take(a); len(batch) != 1 || batch[0] == resync {
		t.Fatalf("after overflow: %v", batch)
	}
}

func TestHubLimits(t *testing.T) {
	h := newHub()
	first := mustJoin(t, h, "alice", "d0")
	second := mustJoin(t, h, "alice", "d0")
	other := mustJoin(t, h, "alice", "d1")
	if len(first.kicked) != 0 {
		t.Fatal("kicked before the new connection was verified")
	}
	h.replace(second)
	h.replace(first) // 較早加入的連線較晚通過驗證，不可反過來踢掉新連線
	if reason := <-first.kicked; reason != closeReplaced {
		t.Fatal(reason)
	}
	if len(second.kicked) != 0 || len(other.kicked) != 0 {
		t.Fatal("wrong connection kicked")
	}
	for i := 3; i < maxUserSubscribers; i++ {
		mustJoin(t, h, "alice", fmt.Sprint("d", i))
	}
	wantJoinError(t, h, "alice", "d0", "too_many_connections") // 被取代但尚未關閉的連線也計入
	h.leave(first)
	mustJoin(t, h, "alice", "extra")

	for i := len(h.subs); i < maxSubscribers; i++ {
		mustJoin(t, h, fmt.Sprint("u", i), fmt.Sprint("x", i))
	}
	wantJoinError(t, h, "bob", "b", "too_many_connections")

	h.stop(closeShutdown)
	if reason := <-second.kicked; reason != closeShutdown {
		t.Fatal(reason)
	}
	wantJoinError(t, h, "bob", "b", "events_unavailable")
}

// runEvents 啟動通知服務並等待就緒；回傳的函式可提早停止，並等到所有連線關閉。
func (e *env) runEvents() (stop func()) {
	e.t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		defer close(done)
		e.RunEvents(ctx)
	}()
	stop = func() {
		cancel()
		<-done
	}
	e.t.Cleanup(stop)
	for deadline := time.Now().Add(10 * time.Second); ; time.Sleep(10 * time.Millisecond) {
		e.hub.mu.Lock()
		open := e.hub.open
		e.hub.mu.Unlock()
		if open {
			return stop
		}
		if time.Now().After(deadline) {
			e.t.Fatal("event listener not ready")
		}
	}
}

// subscribe 建立連線並確認第一則訊息是 resync。
func (c *client) subscribe() *websocket.Conn {
	c.e.t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	conn, _, err := websocket.Dial(ctx, c.e.url+"/api/v1/events", &websocket.DialOptions{
		HTTPHeader: http.Header{"Authorization": {"Bearer " + c.token}},
	})
	if err != nil {
		c.e.t.Fatal(err)
	}
	c.e.t.Cleanup(func() { conn.CloseNow() })
	if got, err := readEvent(conn); err != nil || got != resync {
		c.e.t.Fatalf("first message = %v %v", got, err)
	}
	return conn
}

func readEvent(conn *websocket.Conn) (e event, err error) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	_, b, err := conn.Read(ctx)
	if err != nil {
		return e, err
	}
	return e, json.Unmarshal(b, &e)
}

// wantEvents 讀到所有指定類型為止；期間不可出現其他遊戲的事件。同一批提示的順序不固定。
func wantEvents(t *testing.T, conn *websocket.Conn, game string, types ...string) {
	t.Helper()
	missing := map[string]bool{}
	for _, v := range types {
		missing[v] = true
	}
	for len(missing) > 0 {
		e, err := readEvent(conn)
		if err != nil {
			t.Fatalf("waiting for %v: %v", missing, err)
		}
		if e.GameID != game {
			t.Fatalf("unexpected event %v", e)
		}
		delete(missing, e.Type)
	}
}

func wantClose(t *testing.T, conn *websocket.Conn, code websocket.StatusCode) {
	t.Helper()
	for {
		if _, err := readEvent(conn); err != nil {
			if got := websocket.CloseStatus(err); got != code {
				t.Fatalf("closed with %v (%v), want %v", got, err, code)
			}
			return
		}
	}
}

func TestEventsFollowCommittedChanges(t *testing.T) {
	e := newEnv(t)
	a, b, game, target := pair(e)
	e.user("mallory")
	m := e.login("mallory", "evil")
	e.runEvents()
	foreign, conn := m.subscribe(), b.subscribe()

	a.do("PUT", "/games/"+game, obj{"name": "renamed"}).want(200)
	wantEvents(t, conn, game, "game.changed")
	a.do("PUT", "/games/"+game+"/play-session", startPlay(0, a.base)).want(200)
	wantEvents(t, conn, game, "game.changed")
	a.do("PUT", "/sync-targets/"+target, obj{"excludePatterns": []string{"*.tmp"}}).want(200)
	wantEvents(t, conn, game, "target.changed", "game.changed")
	a.sync(game, map[string]files{"save": {"f": "v2"}}).want(200)
	wantEvents(t, conn, game, "snapshot.changed", "game.changed")
	a.do("PUT", "/snapshots/"+a.base.(string)+"/pin", obj{"pinned": true}).want(200)
	wantEvents(t, conn, game, "snapshot.changed")

	conflict := b.sync(game, map[string]files{"save": {"f": "mine"}}).want(409, "snapshot_conflict").str("error.conflictId")
	wantEvents(t, conn, game, "conflict.changed", "snapshot.changed")
	a.do("POST", "/conflicts/"+conflict+"/resolve", obj{"resolution": "keep_local", "expectedLatestSnapshotId": a.base}).want(200)
	wantEvents(t, conn, game, "conflict.changed", "game.changed", "snapshot.changed")
	a.do("DELETE", "/games/"+game, nil).want(204)
	wantEvents(t, conn, game, "game.changed")

	// 上面的事件都已送達 alice；mallory 收到的第一個事件必須是自己的
	own := m.game("own")
	wantEvents(t, foreign, own, "game.changed")
}

func TestEventsSessionLifecycle(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	pc, phone := e.login("alice", "pc"), e.login("alice", "phone")

	(&client{e: e}).do("GET", "/events", nil).want(401, "token_invalid")
	(&client{e: e}).do("GET", "/events?access_token="+pc.token, nil).want(401, "token_invalid")
	pc.do("GET", "/events", nil).want(503, "events_unavailable")
	stop := e.runEvents()

	// 失敗的握手不影響同一裝置原有的連線
	old := pc.subscribe()
	pc.do("GET", "/events", nil).want(426)
	pc.send("GET", "/api/v1/events", nil, "Connection", "Upgrade", "Upgrade", "websocket", "Sec-WebSocket-Version", "13",
		"Sec-WebSocket-Key", "AAAAAAAAAAAAAAAAAAAAAA==", "Origin", "https://evil.example").want(403)
	wantEvents(t, old, pc.game("still connected"), "game.changed")

	// 同一裝置的新連線取代舊連線
	conn := pc.subscribe()
	wantClose(t, old, closeReplaced.Code)

	// refresh 後舊 token 失效，連線跟著關閉；新 token 可重新連線
	r := pc.do("POST", "/auth/refresh", obj{"refreshToken": pc.refresh}).want(200)
	wantClose(t, conn, closeTokenInvalid.Code)
	pc.token, pc.refresh = r.str("accessToken"), r.str("refreshToken")
	conn = pc.subscribe()

	// 撤銷只影響該裝置
	other := phone.subscribe()
	pc.do("DELETE", "/devices/"+phone.device, nil).want(204)
	wantClose(t, other, closeTokenInvalid.Code)
	wantEvents(t, conn, pc.game("G"), "game.changed")

	e.exec(`UPDATE sessions SET access_expires_at = now() + interval '1 second' WHERE device_id = $1`, pc.device)
	wantClose(t, conn, closeTokenInvalid.Code)
	pc.relogin("pc")

	// client 不可送出資料訊息
	conn = pc.subscribe()
	if err := conn.Write(context.Background(), websocket.MessageText, []byte("hi")); err != nil {
		t.Fatal(err)
	}
	wantClose(t, conn, closeUnexpectedData.Code)

	conn = pc.subscribe()
	stopped := make(chan struct{})
	go func() {
		defer close(stopped)
		stop()
	}()
	wantClose(t, conn, closeShutdown.Code)
	<-stopped
	pc.do("GET", "/events", nil).want(503, "events_unavailable")
	if n := len(e.hub.subs); n != 0 {
		t.Fatalf("%d subscribers leaked", n)
	}
}

// 提示來自觸發器，因此復原的 transaction 不可送出，其他程序（例如 CLI）的變更則要送達。
func TestEventsComeFromTheDatabase(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	c := e.login("alice", "pc")
	e.runEvents()
	conn := c.subscribe()

	tx, err := e.db.Begin(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if _, err := tx.Exec(context.Background(), `INSERT INTO games (user_id, name) VALUES ($1, 'rolled back')`, e.userID("alice")); err != nil {
		t.Fatal(err)
	}
	if err := tx.Rollback(context.Background()); err != nil {
		t.Fatal(err)
	}
	id := uuid.New().String()
	e.exec(`INSERT INTO games (id, user_id, name) VALUES ($1, $2, 'external')`, id, e.userID("alice"))
	wantEvents(t, conn, id, "game.changed")

	// 沒有實際變更的寫入不提示
	e.exec(`UPDATE games SET name = name WHERE id = $1`, id)
	own := c.game("next")
	wantEvents(t, conn, own, "game.changed")

	if _, err := e.ResetPassword(context.Background(), "alice"); err != nil {
		t.Fatal(err)
	}
	wantClose(t, conn, closeTokenInvalid.Code)
}
