package main

import (
	"context"
	"database/sql"
	"encoding/json"
	"log"
	"net/http"
	"os"
	"time"

	_ "github.com/jackc/pgx/v5/stdlib"
)

const version = "0.1.0"

type healthResponse struct {
	Status  string            `json:"status"`
	Version string            `json:"version"`
	Checks  map[string]string `json:"checks,omitempty"`
}

func main() {
	db, err := sql.Open("pgx", os.Getenv("DATABASE_URL"))
	if err != nil {
		log.Fatalf("invalid DATABASE_URL: %v", err)
	}
	ready := readiness(db, getenv("BLOB_DIR", "data/blobs"))

	mux := http.NewServeMux()
	mux.HandleFunc("GET /api/v1/health", health)
	mux.HandleFunc("GET /api/v1/health/ready", ready)
	// 保留舊路徑，供 Docker HEALTHCHECK 與 reverse proxy 使用
	mux.HandleFunc("GET /healthz", health)
	mux.HandleFunc("GET /readyz", ready)

	addr := ":" + getenv("PORT", "8080")
	log.Printf("savehub api listening on %s", addr)
	log.Fatal(http.ListenAndServe(addr, mux))
}

func health(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, http.StatusOK, healthResponse{Status: "ok", Version: version})
}

func readiness(db *sql.DB, blobDir string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		ctx, cancel := context.WithTimeout(r.Context(), 3*time.Second)
		defer cancel()

		code := http.StatusOK
		body := healthResponse{Status: "ok", Version: version, Checks: map[string]string{}}
		for name, err := range map[string]error{
			"database": db.PingContext(ctx),
			"storage":  checkWritable(blobDir),
		} {
			body.Checks[name] = "ok"
			if err != nil {
				// 細節只進 log，此 endpoint 不需登入
				log.Printf("readiness check %s failed: %v", name, err)
				body.Checks[name] = "error"
				body.Status = "degraded"
				code = http.StatusServiceUnavailable
			}
		}
		writeJSON(w, code, body)
	}
}

func checkWritable(dir string) error {
	f, err := os.CreateTemp(dir, ".ready-*")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	return f.Close()
}

func writeJSON(w http.ResponseWriter, code int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(code)
	_ = json.NewEncoder(w).Encode(body)
}

func getenv(key, fallback string) string {
	if value := os.Getenv(key); value != "" {
		return value
	}
	return fallback
}
