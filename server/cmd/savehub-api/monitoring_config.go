package main

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"net/http"
	"os"
	"strings"
	"time"

	"savehub/server/internal/server"
)

const (
	defaultIntegrityInterval = 24 * time.Hour
	minIntegrityInterval     = time.Minute
	defaultAlertCooldown     = time.Hour
	minAlertCooldown         = time.Minute
	defaultAlertTimeout      = 10 * time.Second
	minAlertTimeout          = time.Second
	maxAlertTimeout          = time.Minute
)

func loadMonitoringConfig(cfg *server.Config) (metricsAddr string, err error) {
	interval, ierr := parseIntegrityInterval(os.Getenv("INTEGRITY_CHECK_INTERVAL"))
	if ierr != nil {
		err = errors.Join(err, ierr)
	}
	cfg.IntegrityInterval = interval

	webhookURL, werr := server.ValidateAlertWebhookURL(os.Getenv("ALERT_WEBHOOK_URL"))
	if werr != nil {
		err = errors.Join(err, werr)
	}
	cfg.AlertWebhookURL = webhookURL
	cfg.AlertWebhookToken = strings.TrimSpace(os.Getenv("ALERT_WEBHOOK_TOKEN"))

	cooldown, cerr := parseDurationRange("ALERT_COOLDOWN", os.Getenv("ALERT_COOLDOWN"), defaultAlertCooldown, minAlertCooldown, 0)
	if cerr != nil {
		err = errors.Join(err, cerr)
	}
	cfg.AlertCooldown = cooldown

	timeout, terr := parseDurationRange("ALERT_TIMEOUT", os.Getenv("ALERT_TIMEOUT"), defaultAlertTimeout, minAlertTimeout, maxAlertTimeout)
	if terr != nil {
		err = errors.Join(err, terr)
	}
	cfg.AlertTimeout = timeout

	metricsAddr = strings.TrimSpace(os.Getenv("METRICS_ADDR"))
	if metricsAddr != "" {
		if _, _, serr := net.SplitHostPort(metricsAddr); serr != nil {
			err = errors.Join(err, errors.New("METRICS_ADDR 必須為 host:port 或 :port 格式"))
		}
	}
	return metricsAddr, err
}

func parseIntegrityInterval(raw string) (time.Duration, error) {
	v := strings.TrimSpace(raw)
	if v == "" {
		return defaultIntegrityInterval, nil
	}
	switch strings.ToLower(v) {
	case "0", "0s", "off", "false", "disabled":
		return 0, nil
	}
	d, err := time.ParseDuration(v)
	if err != nil || d < minIntegrityInterval {
		return 0, fmt.Errorf("INTEGRITY_CHECK_INTERVAL 必須為 off/0 或不小於 %s 的時間間隔", minIntegrityInterval)
	}
	return d, nil
}

func parseDurationRange(key, raw string, fallback, min, max time.Duration) (time.Duration, error) {
	v := strings.TrimSpace(raw)
	if v == "" {
		return fallback, nil
	}
	d, err := time.ParseDuration(v)
	if err != nil || d < min || (max > 0 && d > max) {
		if max > 0 {
			return 0, fmt.Errorf("%s 必須為 %s 到 %s 的時間間隔", key, min, max)
		}
		return 0, fmt.Errorf("%s 必須是不小於 %s 的時間間隔", key, min)
	}
	return d, nil
}

func startMetricsServer(addr string, handler http.Handler) *http.Server {
	if addr == "" || handler == nil {
		return nil
	}
	mux := http.NewServeMux()
	mux.Handle("/metrics", handler)
	ms := &http.Server{
		Addr:              addr,
		Handler:           mux,
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       10 * time.Second,
		WriteTimeout:      15 * time.Second,
		IdleTimeout:       30 * time.Second,
	}
	go func() {
		if err := ms.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			slog.Error("metrics server failed", "addr", addr, "error", err)
		}
	}()
	slog.Info("metrics listening", "addr", addr)
	return ms
}

func shutdownMetricsServer(ctx context.Context, ms *http.Server) {
	if ms != nil {
		if err := ms.Shutdown(ctx); err != nil {
			slog.Error("metrics shutdown failed", "error", err)
		}
	}
}
