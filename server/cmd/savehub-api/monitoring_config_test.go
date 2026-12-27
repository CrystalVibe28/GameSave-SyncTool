package main

import (
	"strings"
	"testing"
	"time"

	"savehub/server/internal/server"
)

func TestParseIntegrityInterval(t *testing.T) {
	if got, err := parseIntegrityInterval(""); err != nil || got != 24*time.Hour {
		t.Fatalf("default: got=%v err=%v", got, err)
	}
	for _, off := range []string{"0", "0s", "off", "OFF", "false", "disabled"} {
		if got, err := parseIntegrityInterval(off); err != nil || got != 0 {
			t.Fatalf("%q: got=%v err=%v", off, got, err)
		}
	}
	if got, err := parseIntegrityInterval("6h"); err != nil || got != 6*time.Hour {
		t.Fatalf("6h: got=%v err=%v", got, err)
	}
	for _, bad := range []string{"30s", "-5m", "invalid"} {
		if _, err := parseIntegrityInterval(bad); err == nil {
			t.Errorf("expected error for %q", bad)
		}
	}
}

func TestLoadMonitoringConfigValidation(t *testing.T) {
	t.Setenv("INTEGRITY_CHECK_INTERVAL", "12h")
	t.Setenv("ALERT_WEBHOOK_URL", "https://hooks.example.com/nas")
	t.Setenv("ALERT_WEBHOOK_TOKEN", "secret-token")
	t.Setenv("ALERT_COOLDOWN", "30m")
	t.Setenv("ALERT_TIMEOUT", "15s")
	t.Setenv("METRICS_ADDR", "127.0.0.1:9090")

	var cfg server.Config
	addr, err := loadMonitoringConfig(&cfg)
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if cfg.IntegrityInterval != 12*time.Hour || cfg.AlertCooldown != 30*time.Minute || cfg.AlertTimeout != 15*time.Second {
		t.Fatalf("unexpected durations: %+v", cfg)
	}
	if addr != "127.0.0.1:9090" {
		t.Fatalf("metrics addr = %q", addr)
	}
}

func TestLoadMonitoringConfigRejectsNonHTTPSWithoutLeakingURL(t *testing.T) {
	t.Setenv("INTEGRITY_CHECK_INTERVAL", "off")
	t.Setenv("ALERT_WEBHOOK_URL", "http://nas.local/secret-webhook?key=TOPSECRET")
	t.Setenv("ALERT_WEBHOOK_TOKEN", "TOPSECRET_TOKEN")
	t.Setenv("ALERT_COOLDOWN", "")
	t.Setenv("ALERT_TIMEOUT", "")
	t.Setenv("METRICS_ADDR", "not-a-valid-addr")

	var cfg server.Config
	_, err := loadMonitoringConfig(&cfg)
	if err == nil {
		t.Fatal("expected validation error")
	}
	msg := err.Error()
	for _, secret := range []string{"TOPSECRET", "secret-webhook", "nas.local"} {
		if strings.Contains(msg, secret) {
			t.Fatalf("error leaked secret %q: %s", secret, msg)
		}
	}
}
