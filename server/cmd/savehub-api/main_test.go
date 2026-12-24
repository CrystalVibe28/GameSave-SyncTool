package main

import (
	"database/sql"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"
)

func TestReadinessReportsEachDependency(t *testing.T) {
	// port 1 沒有服務，資料庫檢查必定失敗
	db, err := sql.Open("pgx", "postgres://x:x@127.0.0.1:1/x?sslmode=disable")
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()

	dir := t.TempDir()
	for blobDir, wantStorage := range map[string]string{
		dir:                           "ok",
		filepath.Join(dir, "missing"): "error",
	} {
		rec := httptest.NewRecorder()
		readiness(db, blobDir)(rec, httptest.NewRequest("GET", "/readyz", nil))

		var body healthResponse
		if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
			t.Fatal(err)
		}
		if rec.Code != http.StatusServiceUnavailable || body.Status != "degraded" ||
			body.Checks["database"] != "error" || body.Checks["storage"] != wantStorage {
			t.Errorf("%s: code=%d body=%+v, want storage=%s", blobDir, rec.Code, body, wantStorage)
		}
	}

	if left, _ := os.ReadDir(dir); len(left) != 0 {
		t.Errorf("readiness check left files behind: %v", left)
	}
}
