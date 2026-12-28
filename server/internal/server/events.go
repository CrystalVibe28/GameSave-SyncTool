package server

import (
	"context"
	"encoding/json"
	"errors"
	"log/slog"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/coder/websocket"
	"github.com/jackc/pgx/v5"
)

const (
	maxSubscribers     = 256
	maxUserSubscribers = 16
	maxPendingEvents   = 64               // 每條連線尚未送出的提示數；超過就合併成一次 resync
	eventHeartbeat     = 30 * time.Second // 避免 Cloudflare 等代理中斷閒置連線
	eventTimeout       = 10 * time.Second // 每次 ping 或寫入的上限，跟不上的 client 會被斷線
	relistenDelay      = 5 * time.Second
)

var (
	closeTokenInvalid   = websocket.CloseError{Code: 4401, Reason: "access token expired or revoked"}
	closeReplaced       = websocket.CloseError{Code: 4409, Reason: "replaced by a newer connection"}
	closeUnavailable    = websocket.CloseError{Code: websocket.StatusTryAgainLater, Reason: "events unavailable"}
	closeShutdown       = websocket.CloseError{Code: websocket.StatusGoingAway, Reason: "server shutting down"}
	closeUnexpectedData = websocket.CloseError{Code: websocket.StatusPolicyViolation, Reason: "unexpected data message"}
)

// event 只提示 client 該重讀什麼，不帶任何內容。
type event struct {
	Type   string `json:"type"`
	GameID string `json:"gameId,omitempty"`
}

// resync 表示可能漏掉提示，client 必須重讀全部；每條連線的第一則訊息也是它。
var resync = event{Type: "resync"}

type subscriber struct {
	userID, deviceID string
	seq              uint64                    // 加入順序
	kicked           chan websocket.CloseError // 容量 1
	wake             chan struct{}             // 容量 1

	// 以下由 hub.mu 保護
	pending map[event]bool
	recheck bool
}

func (sub *subscriber) kick(reason websocket.CloseError) {
	select {
	case sub.kicked <- reason:
	default:
	}
}

func (sub *subscriber) add(e event) {
	if sub.pending[resync] {
		return
	}
	if len(sub.pending) >= maxPendingEvents {
		clear(sub.pending)
		e = resync
	}
	sub.pending[e] = true
}

// hub 把資料庫通知分送給各連線。只在 LISTEN 有效時開放，因此連線存在就代表不會漏掉提示。
type hub struct {
	mu   sync.Mutex
	open bool
	subs map[*subscriber]bool
	seq  uint64
	wg   sync.WaitGroup
}

func (h *hub) join(userID, deviceID string) (*subscriber, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if !h.open {
		return nil, fail(503, "events_unavailable", "即時通知暫時無法使用，請繼續輪詢")
	}
	// 握手中與被取代但尚未關閉的連線都計入上限，反覆重連才不會累積資源
	mine := 0
	for sub := range h.subs {
		if sub.userID == userID {
			mine++
		}
	}
	if mine >= maxUserSubscribers || len(h.subs) >= maxSubscribers {
		return nil, fail(429, "too_many_connections", "即時通知連線數已達上限，請繼續輪詢")
	}
	h.seq++
	sub := &subscriber{
		userID: userID, deviceID: deviceID, seq: h.seq,
		kicked: make(chan websocket.CloseError, 1), wake: make(chan struct{}, 1),
		pending: map[event]bool{},
	}
	h.subs[sub] = true
	h.wg.Add(1)
	return sub, nil
}

// replace 關閉同一裝置較早加入的連線。只看較早的，同時握手的兩條連線才不會互相踢除。
func (h *hub) replace(sub *subscriber) {
	h.mu.Lock()
	defer h.mu.Unlock()
	for old := range h.subs {
		if old.deviceID == sub.deviceID && old.seq < sub.seq {
			old.kick(closeReplaced)
		}
	}
}

func (h *hub) leave(sub *subscriber) {
	h.mu.Lock()
	defer h.mu.Unlock()
	delete(h.subs, sub)
	h.wg.Done()
}

func (h *hub) take(sub *subscriber) (recheck bool, batch []event) {
	h.mu.Lock()
	defer h.mu.Unlock()
	for e := range sub.pending {
		batch = append(batch, e)
	}
	clear(sub.pending)
	recheck, sub.recheck = sub.recheck, false
	return recheck, batch
}

// publish 分送 migration 0016 的觸發器送出的 payload，永不因慢速 client 而阻塞。
func (h *hub) publish(payload string) {
	f := strings.Fields(payload)
	h.mu.Lock()
	defer h.mu.Unlock()
	for sub := range h.subs {
		switch {
		case len(f) == 2 && f[0] == "session" && f[1] == sub.deviceID:
			sub.recheck = true
		case len(f) == 3 && f[1] == sub.userID:
			sub.add(event{f[0], f[2]})
		default:
			continue
		}
		select {
		case sub.wake <- struct{}{}:
		default:
		}
	}
}

func (h *hub) start() {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.open = true
}

func (h *hub) stop(reason websocket.CloseError) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.open = false
	for sub := range h.subs {
		sub.kick(reason)
	}
}

// RunEvents 接收資料庫通知並維持即時通知服務，直到 ctx 結束且所有連線都已關閉。
func (s *Server) RunEvents(ctx context.Context) {
	for {
		err := s.listen(ctx)
		if ctx.Err() != nil {
			// http.Server.Shutdown 不會處理已升級的連線
			s.hub.stop(closeShutdown)
			s.hub.wg.Wait()
			return
		}
		// 中斷期間的提示已遺失；關閉所有連線，client 重連後會重讀
		s.hub.stop(closeUnavailable)
		slog.Error("event listener stopped", "error", err)
		select {
		case <-ctx.Done():
		case <-time.After(relistenDelay):
		}
	}
}

func (s *Server) listen(ctx context.Context) error {
	// 長期佔用，因此不從 pool 借用
	conn, err := pgx.ConnectConfig(ctx, s.db.Config().ConnConfig)
	if err != nil {
		return err
	}
	defer conn.Close(ctx)
	if _, err := conn.Exec(ctx, `LISTEN savehub_events`); err != nil {
		return err
	}
	s.hub.start()
	for {
		n, err := conn.WaitForNotification(ctx)
		if err != nil {
			return err
		}
		s.hub.publish(n.Payload)
	}
}

func (s *Server) events(w http.ResponseWriter, r *request) error {
	sub, err := s.hub.join(r.userID, r.deviceID)
	if err != nil {
		return err
	}
	defer s.hub.leave(sub)
	token := tokenHash(strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer "))
	c, err := websocket.Accept(w, r.Request, nil)
	if err != nil {
		return nil // Accept 已回應握手錯誤
	}
	defer c.CloseNow()
	// 升級後不可再使用 r.Context()
	ctx, cancel := context.WithCancelCause(context.Background())
	defer cancel(nil)
	go func() {
		// 持續讀取才會處理 pong 與 close。不用 CloseRead：它收到資料訊息時會等待自己 15 秒（coder/websocket#607）
		for {
			if _, _, err := c.Read(ctx); err != nil {
				cancel(err)
				return
			}
			// 不可取消 ctx 或停止讀取：進行中的寫入會中斷連線、ping 會等不到 pong，都送不出 close code
			sub.kick(closeUnexpectedData)
		}
	}()
	err = s.serveEvents(ctx, c, sub, token)
	var reason websocket.CloseError
	if errors.As(context.Cause(ctx), &reason) || errors.As(err, &reason) {
		c.Close(reason.Code, reason.Reason)
	}
	return nil
}

func (s *Server) serveEvents(ctx context.Context, c *websocket.Conn, sub *subscriber, token []byte) error {
	timer := time.NewTimer(eventHeartbeat)
	defer timer.Stop()
	// 加入 hub 之後才檢查 token，兩者之間的撤銷才不會漏掉
	check, batch := true, []event{resync}
	for {
		if check {
			left, err := s.sessionLeft(ctx, token)
			if err != nil {
				if ctx.Err() == nil {
					slog.Error("event session check failed", "user_id", sub.userID, "device_id", sub.deviceID, "error", err)
				}
				return closeUnavailable
			}
			if left <= 0 {
				return closeTokenInvalid
			}
			timer.Reset(min(left, eventHeartbeat))
			if err := withTimeout(ctx, c.Ping); err != nil {
				return err
			}
			// 確認新連線可用後才取代，失敗的握手不會影響原有連線；之後的重複呼叫無害
			s.hub.replace(sub)
		}
		err := withTimeout(ctx, func(ctx context.Context) error {
			for _, e := range batch {
				b, err := json.Marshal(e)
				if err != nil {
					return err
				}
				if err := c.Write(ctx, websocket.MessageText, b); err != nil {
					return err
				}
			}
			return nil
		})
		if err != nil {
			return err
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case reason := <-sub.kicked:
			return reason
		case <-timer.C:
			check, batch = true, nil
		case <-sub.wake:
			check, batch = s.hub.take(sub)
		}
	}
}

func withTimeout(ctx context.Context, f func(context.Context) error) error {
	ctx, cancel := context.WithTimeout(ctx, eventTimeout)
	defer cancel()
	return f(ctx)
}

// sessionLeft 回傳 access token 的剩餘效期；已換新、登出或撤銷時為 0。
func (s *Server) sessionLeft(ctx context.Context, token []byte) (left time.Duration, err error) {
	var seconds float64
	err = withTimeout(ctx, func(ctx context.Context) error {
		return s.db.QueryRow(ctx, `SELECT extract(epoch FROM s.access_expires_at - now())::float8
			FROM sessions s JOIN devices d ON d.id = s.device_id
			WHERE s.access_hash = $1 AND d.revoked_at IS NULL`, token).Scan(&seconds)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return 0, nil
	}
	return time.Duration(seconds * float64(time.Second)), err
}
