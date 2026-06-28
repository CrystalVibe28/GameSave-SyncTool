package main

import (
	"encoding/json"
	"log"
	"net/http"
	"os"
)

func main() {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /api/v1/health", status("ok"))
	mux.HandleFunc("GET /api/v1/health/ready", status("ok"))
	// 保留舊路徑，供 Docker HEALTHCHECK 與 reverse proxy 使用
	mux.HandleFunc("GET /healthz", status("ok"))
	mux.HandleFunc("GET /readyz", status("ok"))

	addr := ":" + getenv("PORT", "8080")
	log.Printf("savehub api listening on %s", addr)
	log.Fatal(http.ListenAndServe(addr, mux))
}

func status(value string) http.HandlerFunc {
	return func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]string{"status": value})
	}
}

func getenv(key, fallback string) string {
	if value := os.Getenv(key); value != "" {
		return value
	}
	return fallback
}
