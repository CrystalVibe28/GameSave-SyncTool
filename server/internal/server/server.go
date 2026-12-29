// Package server 實作 api/openapi.yaml 定義的 SaveHub API。
package server

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
	"unicode/utf8"
	"uuid"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"savehub/server/internal/blobstore"
)

const (
	Version = "0.0.1"

	ioTimeout      = 60 * time.Second // 每次讀寫的閒置上限，不限制總傳輸時間
	maxBody        = 1 << 20
	maxSnapshotReq = 16 << 20
)

type Config struct {
	AllowRegistration bool
	MaxUploadBytes    int64 // 單次 PUT 上限，須低於 Cloudflare 的 100 MB
	MaxBlobBytes      int64
	GraceDays         int           // 軟刪除與無引用 blob 的寬限期
	LoginPerMinute    int           // 每個來源 IP
	IntegrityInterval time.Duration // 背景 checksum 巡檢週期；<= 0 表示關閉
	AlertWebhookURL   string        // 選填 HTTPS Webhook 網址；留空表示停用告警
	AlertWebhookToken string        // 選填 Webhook Bearer 權杖
	AlertCooldown     time.Duration // 同類告警去重冷卻時間
	AlertTimeout      time.Duration // 單次 Webhook 請求逾時
}

type Server struct {
	cfg     Config
	db      *pgxpool.Pool
	blobs   *blobstore.Store
	uploads chan struct{}
	limiter limiter
	quota   quotaTracker
	hub     hub
	alerts  *alertNotifier
	metrics *metricsRegistry

	integrityRunning   atomic.Bool
	onPatrolBeforeBlob func(blobstore.Key) // 僅供測試注入巡檢與 verify 中途狀態
	onVerifyBeforeMark func(blobstore.Key) // 僅供測試在 verify 讀檔後、寫入標記前插入其他程序的操作

	readyMu   sync.Mutex
	readyAt   time.Time
	readyBody healthResponse
}

func New(cfg Config, db *pgxpool.Pool, blobs *blobstore.Store) *Server {
	metrics := newMetricsRegistry()
	return &Server{
		cfg: cfg, db: db, blobs: blobs,
		// 同時上傳數 × MaxUploadBytes 應小於 MIN_FREE_BYTES，剩餘空間檢查才擋得住並發上傳
		uploads: make(chan struct{}, 8),
		limiter: limiter{limit: cfg.LoginPerMinute, hits: map[string]int{}},
		hub:     hub{subs: map[*subscriber]bool{}},
		alerts:  newAlertNotifier(cfg.AlertWebhookURL, cfg.AlertWebhookToken, cfg.AlertCooldown, cfg.AlertTimeout, metrics.recordAlert),
		metrics: metrics,
	}
}

// request 附帶已驗證的身分；公開端點的 userID 與 deviceID 為空。
type request struct {
	*http.Request
	id, userID, deviceID string
}

type route struct {
	pattern string
	public  bool
	handle  func(http.ResponseWriter, *request) error
}

func (s *Server) routes() []route {
	return append([]route{
		{"POST /api/v1/auth/register", true, s.register},
		{"POST /api/v1/auth/login", true, s.login},
		{"POST /api/v1/auth/refresh", true, s.refresh},
		{"POST /api/v1/auth/logout", true, s.logout},
		{"POST /api/v1/auth/password", false, s.changePassword},
		{"GET /api/v1/devices", false, s.listDevices},
		{"DELETE /api/v1/devices/{deviceId}", false, s.revokeDevice},
		{"GET /api/v1/storage", false, s.getStorage},
		{"POST /api/v1/games", false, s.createGame},
		{"GET /api/v1/games", false, s.listGames},
		{"GET /api/v1/games/{gameId}", false, s.getGame},
		{"PUT /api/v1/games/{gameId}", false, s.updateGame},
		{"DELETE /api/v1/games/{gameId}", false, s.deleteGame},
		{"POST /api/v1/games/{gameId}/restore", false, s.restoreGame},
		{"POST /api/v1/games/{gameId}/archive", false, s.archiveGame},
		{"POST /api/v1/games/{gameId}/unarchive", false, s.unarchiveGame},
		{"GET /api/v1/games/{gameId}/play-session", false, s.getPlaySession},
		{"PUT /api/v1/games/{gameId}/play-session", false, s.updatePlaySession},
		{"POST /api/v1/games/{gameId}/sync-targets", false, s.createTarget},
		{"GET /api/v1/games/{gameId}/sync-targets", false, s.listTargets},
		{"PUT /api/v1/sync-targets/{targetId}", false, s.updateTarget},
		{"DELETE /api/v1/sync-targets/{targetId}", false, s.deleteTarget},
		{"PUT /api/v1/sync-targets/{targetId}/binding", false, s.bindTarget},
		{"DELETE /api/v1/sync-targets/{targetId}/binding", false, s.unbindTarget},
		{"GET /api/v1/games/{gameId}/latest", false, s.getLatest},
		{"GET /api/v1/games/{gameId}/snapshots", false, s.listSnapshots},
		{"POST /api/v1/games/{gameId}/snapshots", false, s.createSnapshot},
		{"GET /api/v1/snapshots/{snapshotId}", false, s.getSnapshot},
		{"GET /api/v1/snapshots/{snapshotId}/export", false, s.exportSnapshot},
		{"POST /api/v1/snapshots/{snapshotId}/complete", false, s.completeSnapshot},
		{"POST /api/v1/snapshots/{snapshotId}/fail", false, s.failSnapshot},
		{"PUT /api/v1/snapshots/{snapshotId}/pin", false, s.pinSnapshot},
		{"PUT /api/v1/snapshots/{snapshotId}/note", false, s.updateNote},
		{"POST /api/v1/snapshots/{snapshotId}/publish", false, s.publishSnapshot},
		{"HEAD /api/v1/blobs/{hash}", false, s.headBlob},
		{"GET /api/v1/blobs/{hash}", false, s.getBlob},
		{"PUT /api/v1/blobs/{hash}", false, s.putBlob},
		{"GET /api/v1/games/{gameId}/retention", false, s.getRetention},
		{"PUT /api/v1/games/{gameId}/retention", false, s.updateRetention},
		{"GET /api/v1/conflicts", false, s.listConflicts},
		{"GET /api/v1/conflicts/{conflictId}", false, s.getConflict},
		{"POST /api/v1/conflicts/{conflictId}/resolve", false, s.resolveConflict},
		{"GET /api/v1/events", false, s.events},
		{"GET /api/v1/health", true, s.health},
		{"GET /api/v1/health/ready", true, s.ready},
	}, s.catalogRoutes()...)
}

func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	for _, rt := range s.routes() {
		mux.Handle(rt.pattern, s.wrap(rt))
	}
	mux.Handle("/", s.wrap(route{public: true, handle: func(http.ResponseWriter, *request) error {
		return fail(404, "not_found", "此路徑不存在")
	}}))
	return mux
}

// apiError 是會原樣回給 client 的錯誤；其他 error 一律記錄後回 500。
type apiError struct {
	status     int
	code, msg  string
	conflictID string
}

func (e *apiError) Error() string { return e.code + ": " + e.msg }

func fail(status int, code, format string, args ...any) *apiError {
	return &apiError{status: status, code: code, msg: fmt.Sprintf(format, args...)}
}

func invalid(format string, args ...any) *apiError {
	return fail(400, "validation_error", format, args...)
}

type statusWriter struct {
	http.ResponseWriter
	status int
}

func (w *statusWriter) WriteHeader(code int) {
	if w.status == 0 {
		w.status = code
	}
	w.ResponseWriter.WriteHeader(code)
}
func (w *statusWriter) Write(b []byte) (int, error) {
	if w.status == 0 {
		w.status = 200
	}
	return w.ResponseWriter.Write(b)
}
func (w *statusWriter) Unwrap() http.ResponseWriter { return w.ResponseWriter }

func (s *Server) wrap(rt route) http.Handler {
	return http.HandlerFunc(func(rw http.ResponseWriter, hr *http.Request) {
		start := time.Now()
		w := &statusWriter{ResponseWriter: rw}
		r := &request{Request: hr, id: uuid.New().String()}
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Cache-Control", "no-store")
		extendDeadlines(w)

		err := s.authenticate(rt, r)
		if err == nil {
			err = rt.handle(w, r)
		}
		var ae *apiError
		if err != nil {
			if !errors.As(err, &ae) {
				slog.Error("request failed", "request_id", r.id, "route", rt.pattern, "error", err)
				ae = fail(500, "internal_error", "伺服器內部錯誤")
			}
			if w.status == 0 {
				writeError(w, r, ae)
			}
		}
		attrs := []any{"request_id", r.id, "route", rt.pattern, "status", w.status, "duration_ms", time.Since(start).Milliseconds()}
		if r.userID != "" {
			attrs = append(attrs, "user_id", r.userID, "device_id", r.deviceID)
		}
		if ae != nil {
			attrs = append(attrs, "error_code", ae.code)
		}
		s.metrics.observeRequest(rt.pattern, w.status)
		slog.Info("request", attrs...)
	})
}

func writeError(w http.ResponseWriter, r *request, e *apiError) {
	body := map[string]string{"code": e.code, "message": e.msg, "requestId": r.id}
	if e.conflictID != "" {
		body["conflictId"] = e.conflictID
	}
	if e.status == 429 {
		w.Header().Set("Retry-After", "60")
	} else if e.status == 503 {
		w.Header().Set("Retry-After", "10")
	}
	writeJSON(w, e.status, map[string]any{"error": body})
}

func writeJSON(w http.ResponseWriter, status int, body any) error {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	// 標頭已送出，寫入失敗代表 client 已斷線
	_ = json.NewEncoder(w).Encode(body)
	return nil
}

func noContent(w http.ResponseWriter) error {
	w.WriteHeader(http.StatusNoContent)
	return nil
}

func extendDeadlines(w http.ResponseWriter) {
	rc, t := http.NewResponseController(w), time.Now().Add(ioTimeout)
	_ = rc.SetReadDeadline(t)
	_ = rc.SetWriteDeadline(t)
}

func readJSON(w http.ResponseWriter, r *request, limit int64, v any) error {
	d := json.NewDecoder(http.MaxBytesReader(w, r.Body, limit))
	if err := d.Decode(v); err != nil {
		var tooBig *http.MaxBytesError
		if errors.As(err, &tooBig) {
			return invalid("請求內容超過 %d 位元組", limit)
		}
		return invalid("JSON 格式錯誤：%v", err)
	}
	if _, err := d.Token(); err != io.EOF {
		return invalid("JSON 之後有多餘內容")
	}
	return nil
}

// pathID 取得路徑中的 UUID；格式錯誤與不存在同樣回 404。
func (r *request) pathID(name string, notFound *apiError) (string, error) {
	id, err := uuid.Parse(r.PathValue(name))
	if err != nil {
		return "", notFound
	}
	return id.String(), nil
}

func parseUUID(field, v string) (string, error) {
	id, err := uuid.Parse(v)
	if err != nil {
		return "", invalid("%s 必須是 UUID", field)
	}
	return id.String(), nil
}

func checkText(field, v string, minLen, maxLen int) error {
	if n := utf8.RuneCountInString(v); n > maxLen || len(strings.TrimSpace(v)) < minLen {
		return invalid("%s 長度必須為 %d 到 %d", field, minLen, maxLen)
	}
	if strings.ContainsRune(v, 0) || !utf8.ValidString(v) {
		return invalid("%s 含有無效字元", field)
	}
	return nil
}

type pageMeta struct {
	Total      int `json:"total"`
	Page       int `json:"page"`
	PerPage    int `json:"perPage"`
	TotalPages int `json:"totalPages"`
}

func (r *request) page() (pageMeta, error) {
	p := pageMeta{Page: 1, PerPage: 20}
	for name, dst := range map[string]*int{"page": &p.Page, "perPage": &p.PerPage} {
		if v := r.URL.Query().Get(name); v != "" {
			n, err := strconv.Atoi(v)
			if err != nil || n < 1 || n > 1_000_000 || (name == "perPage" && n > 100) {
				return p, invalid("%s 超出範圍", name)
			}
			*dst = n
		}
	}
	return p, nil
}

func (p pageMeta) offset() int { return (p.Page - 1) * p.PerPage }
func (p pageMeta) withTotal(n int) pageMeta {
	p.Total, p.TotalPages = n, (n+p.PerPage-1)/p.PerPage
	return p
}

func (s *Server) tx(ctx context.Context, f func(pgx.Tx) error) error {
	start := time.Now()
	err := pgx.BeginFunc(ctx, s.db, f)
	s.metrics.observeDBQuery(time.Since(start))
	return err
}

// querier 讓讀取函式可用於 pool 或 transaction。
type querier interface {
	Query(context.Context, string, ...any) (pgx.Rows, error)
	QueryRow(context.Context, string, ...any) pgx.Row
}

func collect[T any](ctx context.Context, q querier, sql string, args ...any) ([]T, error) {
	rows, err := q.Query(ctx, sql, args...)
	if err != nil {
		return nil, err
	}
	out, err := pgx.CollectRows(rows, pgx.RowToStructByPos[T])
	if out == nil {
		out = []T{}
	}
	return out, err
}

// limiter 是每分鐘重置的固定窗口計數。
type limiter struct {
	mu    sync.Mutex
	limit int
	reset time.Time
	hits  map[string]int
}

func (l *limiter) allow(key string) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	if now := time.Now(); now.After(l.reset) {
		l.reset = now.Add(time.Minute)
		clear(l.hits)
	}
	l.hits[key]++
	return l.hits[key] <= l.limit
}

type healthResponse struct {
	Status  string            `json:"status"`
	Version string            `json:"version"`
	Checks  map[string]string `json:"checks,omitempty"`
}

func (s *Server) health(w http.ResponseWriter, _ *request) error {
	return writeJSON(w, 200, healthResponse{Status: "ok", Version: Version})
}

func (s *Server) ready(w http.ResponseWriter, r *request) error {
	s.readyMu.Lock()
	defer s.readyMu.Unlock()
	// 此端點公開，快取避免被用來大量觸發磁碟寫入
	if time.Since(s.readyAt) > 5*time.Second {
		ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 3*time.Second)
		defer cancel()
		body := healthResponse{Status: "ok", Version: Version, Checks: map[string]string{}}
		for name, err := range map[string]error{"database": s.db.Ping(ctx), "storage": s.blobs.CheckWritable()} {
			body.Checks[name] = "ok"
			if err != nil {
				slog.Error("readiness check failed", "check", name, "error", err)
				body.Checks[name], body.Status = "error", "degraded"
				if name == "storage" {
					s.reportStorageUnavailable("readiness")
				}
			}
		}
		s.readyBody, s.readyAt = body, time.Now()
	}
	if s.readyBody.Status != "ok" {
		return writeJSON(w, 503, s.readyBody)
	}
	return writeJSON(w, 200, s.readyBody)
}
