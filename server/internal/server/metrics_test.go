package server

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

func TestMetricsRenderContainsPlannedMetricsWithoutPII(t *testing.T) {
	m := newMetricsRegistry()
	m.observeRequest("GET /api/v1/games/{gameId}", 200)
	m.observeRequest("GET /api/v1/games/{gameId}", 404)
	m.observeRequest("", 404)
	m.observeRequest("PUT /api/v1/blobs/{hash}", 500)
	m.addBlobUploadBytes(4096)
	m.addBlobDownloadBytes(8192)
	m.incSnapshotCreated()
	m.addSnapshotDeleted("trashed", 2)
	m.addSnapshotDeleted("purged", 1)
	m.incSnapshotConflict()
	m.addSyncJobFailed(3)
	m.observeDBQuery(12 * time.Millisecond)
	m.observeDBQuery(3 * time.Millisecond)
	m.setStorageSnapshot(123456, true, true, 500000, 1000000, time.Now())
	m.recordIntegrityRun("ok", 2500*time.Millisecond, 42, 0, time.Unix(1766840000, 0))
	m.recordAlert(AlertStorageLowSpace, "sent")

	out := m.render()
	wantSubstrings := []string{
		`api_request_total{route="GET /api/v1/games/{gameId}"} 2`,
		`api_request_total{route="unmatched"} 1`,
		`api_error_total{route="GET /api/v1/games/{gameId}",class="4xx"} 1`,
		`api_error_total{route="PUT /api/v1/blobs/{hash}",class="5xx"} 1`,
		`blob_upload_bytes_total 4096`,
		`blob_download_bytes_total 8192`,
		`snapshot_created_total 1`,
		`snapshot_deleted_total{stage="trashed"} 2`,
		`snapshot_deleted_total{stage="purged"} 1`,
		`snapshot_conflict_total 1`,
		`sync_job_failed_total 3`,
		`storage_used_bytes 123456`,
		`storage_free_bytes 500000`,
		`storage_total_bytes 1000000`,
		`storage_available 1`,
		`db_query_duration_ms_bucket{le="5"} 1`,
		`db_query_duration_ms_bucket{le="25"} 2`,
		`db_query_duration_ms_bucket{le="+Inf"} 2`,
		`db_query_duration_ms_count 2`,
		`integrity_check_runs_total{result="ok"} 1`,
		`integrity_check_last_timestamp_seconds 1766840000`,
		`integrity_check_last_duration_seconds 2.500`,
		`integrity_check_last_checked_blobs 42`,
		`integrity_check_last_bad_blobs 0`,
		`alert_webhook_total{event="storage_low_space",result="sent"} 1`,
	}
	for _, want := range wantSubstrings {
		if !strings.Contains(out, want) {
			t.Errorf("metrics output missing %q\nfull output:\n%s", want, out)
		}
	}
	for _, forbidden := range []string{"user_id", "username", "device_id", "local_path", "token", "https://"} {
		if strings.Contains(out, forbidden) {
			t.Errorf("metrics output must not contain %q", forbidden)
		}
	}
}

func TestMetricsHandlerMethodsAndHeaders(t *testing.T) {
	m := newMetricsRegistry()
	refreshed := false
	h := m.handler(func(context.Context) { refreshed = true })

	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, httptest.NewRequest(http.MethodPost, "/metrics", nil))
	if rec.Code != http.StatusMethodNotAllowed {
		t.Fatalf("POST status = %d, want 405", rec.Code)
	}
	if refreshed {
		t.Fatal("POST should not invoke refresh")
	}

	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/metrics", nil))
	if rec.Code != http.StatusOK {
		t.Fatalf("GET status = %d, want 200", rec.Code)
	}
	if !refreshed {
		t.Fatal("GET should invoke refresh")
	}
	if ct := rec.Header().Get("Content-Type"); !strings.HasPrefix(ct, "text/plain; version=0.0.4") {
		t.Fatalf("unexpected Content-Type: %q", ct)
	}
	if rec.Header().Get("Cache-Control") != "no-store" {
		t.Fatalf("expected Cache-Control: no-store")
	}

	recHead := httptest.NewRecorder()
	h.ServeHTTP(recHead, httptest.NewRequest(http.MethodHead, "/metrics", nil))
	if recHead.Code != http.StatusOK || recHead.Body.Len() != 0 {
		t.Fatalf("HEAD status=%d len=%d", recHead.Code, recHead.Body.Len())
	}
}
