package server

import (
	"bytes"
	"encoding/json"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
)

type lockedBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (b *lockedBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.Write(p)
}

func (b *lockedBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

func collectAuditEvents(raw string) []map[string]any {
	var out []map[string]any
	for line := range strings.Lines(raw) {
		line = strings.TrimSpace(line)
		if line == "" {
			continue
		}
		var rec map[string]any
		if err := json.Unmarshal([]byte(line), &rec); err != nil {
			continue
		}
		if rec["msg"] == "audit" {
			out = append(out, rec)
		}
	}
	return out
}

func hasAuditEvent(events []map[string]any, name string, match func(map[string]any) bool) bool {
	for _, ev := range events {
		if ev["event"] == name && (match == nil || match(ev)) {
			return true
		}
	}
	return false
}

func TestAuditEventsAndMetricsIntegration(t *testing.T) {
	e := newEnv(t)

	var logBuf lockedBuffer
	prev := slog.Default()
	slog.SetDefault(slog.New(slog.NewJSONHandler(&logBuf, nil)))
	defer slog.SetDefault(prev)

	e.user("alice")
	pc := e.login("alice", "DESKTOP")
	// 同一裝置重新登入不應再產生第二次 device_registered
	pc.relogin("DESKTOP-2")
	phone := e.login("alice", "PHONE")

	game := pc.game("GameA")
	target := pc.target(game, "save", "directory")
	pc.bind(target)
	phone.bind(target)
	pc.do("PUT", "/games/"+game+"/retention", obj{"maxSnapshots": 1, "keepDailyDays": 0}).want(200)

	// 建立與完成 2 個 snapshot，使第 1 版被 retention 淘汰（trashed）
	pc.sync(game, map[string]files{"save": {"slot1.sav": "first-save"}}).want(200)
	pc.sync(game, map[string]files{"save": {"slot1.sav": "second-save"}}).want(200)

	// 建立一個會失敗的 pending snapshot
	failedID := pc.begin(game, map[string]files{"save": {"slot1.sav": "third-save"}})
	pc.do("POST", "/snapshots/"+failedID+"/fail", nil).want(200)

	// 產生一個衝突
	phone.bind(target, true)
	phone.sync(game, map[string]files{"save": {"slot1.sav": "phone-save"}}).want(409, "snapshot_conflict")

	// 下載一次 blob 以確認下載位元組計數
	pc.send("GET", "/api/v1/blobs/"+sum("second-save"), nil).want(200)

	// 讓已淘汰的 snapshot 超過寬限期並執行清理（purged）
	e.exec(`UPDATE snapshots SET deleted_at = $1 WHERE deleted_at IS NOT NULL`, daysAgo(10))
	e.cleanup()

	events := collectAuditEvents(logBuf.String())
	pcRegistered := 0
	for _, ev := range events {
		if ev["event"] == "device_registered" && ev["device_id"] == pc.device {
			pcRegistered++
		}
	}
	if pcRegistered != 1 {
		t.Fatalf("device_registered count for pc = %d, want 1", pcRegistered)
	}
	if !hasAuditEvent(events, "snapshot_created", nil) {
		t.Fatal("missing snapshot_created audit event")
	}
	if !hasAuditEvent(events, "snapshot_deleted", func(ev map[string]any) bool { return ev["stage"] == "trashed" && ev["reason"] == "retention" }) {
		t.Fatal("missing snapshot_deleted (trashed) audit event")
	}
	if !hasAuditEvent(events, "snapshot_deleted", func(ev map[string]any) bool { return ev["stage"] == "purged" && ev["reason"] == "grace_expired" }) {
		t.Fatal("missing snapshot_deleted (purged) audit event")
	}
	if !hasAuditEvent(events, "snapshot_failed", func(ev map[string]any) bool { return ev["snapshot_id"] == failedID }) {
		t.Fatal("missing snapshot_failed audit event")
	}

	// 驗證內部維運指標端點
	rec := httptest.NewRecorder()
	e.MetricsHandler().ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/metrics", nil))
	if rec.Code != http.StatusOK {
		t.Fatalf("metrics status = %d", rec.Code)
	}
	body := rec.Body.String()
	for _, want := range []string{
		`api_request_total{route="POST /api/v1/games/{gameId}/snapshots"}`,
		`snapshot_created_total `,
		`snapshot_deleted_total{stage="purged"} 1`,
		`snapshot_conflict_total 1`,
		`sync_job_failed_total 1`,
		`blob_upload_bytes_total `,
		`blob_download_bytes_total `,
		`storage_used_bytes `,
		`storage_available 1`,
		`db_query_duration_ms_count `,
	} {
		if !strings.Contains(body, want) {
			t.Errorf("metrics output missing %q", want)
		}
	}
	for _, forbidden := range []string{"alice", "DESKTOP", "GameA", "slot1.sav", e.dir} {
		if strings.Contains(body, forbidden) {
			t.Errorf("metrics output leaked sensitive value %q", forbidden)
		}
	}
}
