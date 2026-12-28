package server

import (
	"bytes"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

func TestValidateAlertWebhookURL(t *testing.T) {
	if got, err := ValidateAlertWebhookURL(""); err != nil || got != "" {
		t.Fatalf("empty url: got=%q err=%v", got, err)
	}
	if got, err := ValidateAlertWebhookURL("   "); err != nil || got != "" {
		t.Fatalf("blank url: got=%q err=%v", got, err)
	}
	if got, err := ValidateAlertWebhookURL("https://hooks.example.com/notify"); err != nil || got != "https://hooks.example.com/notify" {
		t.Fatalf("valid url: got=%q err=%v", got, err)
	}

	invalid := []string{
		"http://hooks.example.com/secret-path?token=topsecret",
		"ftp://hooks.example.com/secret",
		"https:///missing-host",
		"https://user:supersecret@hooks.example.com/notify",
		"https:opaque",
		"://broken",
	}
	for _, raw := range invalid {
		_, err := ValidateAlertWebhookURL(raw)
		if err == nil {
			t.Errorf("expected error for invalid webhook url")
			continue
		}
		if strings.Contains(err.Error(), "secret") || strings.Contains(err.Error(), "hooks.example.com") {
			t.Errorf("error message leaked url content: %q", err.Error())
		}
	}
}

func TestAlertNotifierDisabledByDefault(t *testing.T) {
	n := newAlertNotifier("", "unused-token", time.Hour, 5*time.Second, nil)
	if n.enabled() {
		t.Fatal("notifier should be disabled when webhook URL is empty")
	}
	if n.notify(AlertStorageUnavailable, "critical", "summary", nil) {
		t.Fatal("disabled notifier should not dispatch")
	}
}

func TestAlertNotifierDeliveryDedupeAndSanitization(t *testing.T) {
	var (
		mu       sync.Mutex
		received []alertPayload
		authHdrs []string
	)
	ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		defer r.Body.Close()
		b, _ := io.ReadAll(r.Body)
		var p alertPayload
		_ = json.Unmarshal(b, &p)
		mu.Lock()
		received = append(received, p)
		authHdrs = append(authHdrs, r.Header.Get("Authorization"))
		mu.Unlock()
		w.WriteHeader(http.StatusNoContent)
	}))
	defer ts.Close()

	var resultsMu sync.Mutex
	results := map[string]int{}
	n := newAlertNotifier(ts.URL+"/hooks/secret-hook-id", "my-secret-token", time.Hour, 5*time.Second, func(event, result string) {
		resultsMu.Lock()
		results[event+":"+result]++
		resultsMu.Unlock()
	})
	if n == nil {
		t.Fatal("expected notifier to be enabled")
	}
	n.client = ts.Client()

	now := time.Date(2026, 12, 27, 12, 0, 0, 0, time.UTC)
	n.now = func() time.Time { return now }

	// details 中的字串（如路徑、網址）必須被過濾掉，只保留數值欄位
	sent := n.notify(AlertBlobCorruption, "critical", "背景完整性巡檢發現損壞區塊", map[string]any{
		"checkedBlobs": 10,
		"badBlobs":     2,
		"path":         "/volume1/savehub/secret",
		"url":          "https://hooks.example.com/secret",
	})
	if !sent {
		t.Fatal("first alert should be dispatched")
	}
	// 冷卻期間內的同類告警必須去重
	if n.notify(AlertBlobCorruption, "critical", "duplicate", map[string]any{"badBlobs": 3}) {
		t.Fatal("duplicate alert within cooldown should be suppressed")
	}
	// 不同類型告警不受影響
	if !n.notify(AlertStorageLowSpace, "warning", "可用空間不足", map[string]any{"freeBytes": int64(1024)}) {
		t.Fatal("different event type should be dispatched")
	}
	// 超過冷卻期後可再次告警；先等前兩則送完，否則會被並發上限丟棄
	n.wait()
	now = now.Add(time.Hour + time.Second)
	if !n.notify(AlertBlobCorruption, "critical", "cooldown expired", map[string]any{"badBlobs": 1}) {
		t.Fatal("alert after cooldown should be dispatched")
	}
	n.wait()

	mu.Lock()
	defer mu.Unlock()
	if len(received) != 3 {
		t.Fatalf("received %d alerts, want 3", len(received))
	}
	for _, h := range authHdrs {
		if h != "Bearer my-secret-token" {
			t.Fatalf("unexpected Authorization header: %q", h)
		}
	}
	for _, p := range received {
		raw, _ := json.Marshal(p)
		if strings.Contains(string(raw), "/volume1") || strings.Contains(string(raw), "secret") {
			t.Fatalf("payload leaked sensitive fields: %s", raw)
		}
	}
	resultsMu.Lock()
	defer resultsMu.Unlock()
	if results[AlertBlobCorruption+":deduped"] != 1 {
		t.Fatalf("expected 1 deduped alert, got %v", results)
	}
	if results[AlertBlobCorruption+":sent"] != 2 || results[AlertStorageLowSpace+":sent"] != 1 {
		t.Fatalf("unexpected sent counts: %v", results)
	}
}

func TestAlertNotifierFailureOnlyBacksOffBriefly(t *testing.T) {
	var hits atomic.Int32
	var healthy atomic.Bool
	ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		hits.Add(1)
		if !healthy.Load() {
			w.WriteHeader(http.StatusBadGateway)
		}
	}))
	defer ts.Close()

	n := newAlertNotifier(ts.URL, "", time.Hour, 5*time.Second, nil)
	n.client.Transport = ts.Client().Transport
	now := time.Date(2026, 12, 27, 12, 0, 0, 0, time.UTC)
	n.now = func() time.Time { return now }
	// 每次都等傳送結束才推進時間，避免與背景傳送同時存取 now
	notify := func() bool {
		sent := n.notify(AlertStorageUnavailable, "critical", "儲存區無法存取", nil)
		n.wait()
		return sent
	}

	if !notify() {
		t.Fatal("first alert should be dispatched")
	}
	now = now.Add(alertRetryBackoff - time.Second)
	if notify() {
		t.Fatal("alert during backoff should be suppressed")
	}
	healthy.Store(true)
	now = now.Add(time.Second)
	if !notify() {
		t.Fatal("failed delivery must not suppress alerts for the whole cooldown")
	}
	// 送達後恢復完整冷卻
	now = now.Add(time.Hour - time.Second)
	if notify() {
		t.Fatal("delivered alert should be deduped within cooldown")
	}
	now = now.Add(time.Second)
	if !notify() || hits.Load() != 3 {
		t.Fatalf("expected 3 deliveries, got %d", hits.Load())
	}
}

func TestAlertNotifierTimeoutAndNoSecretLeakInLogs(t *testing.T) {
	var hits atomic.Int32
	block := make(chan struct{})
	ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits.Add(1)
		select {
		case <-block:
		case <-r.Context().Done():
		}
	}))
	defer func() {
		close(block)
		ts.Close()
	}()

	var logBuf bytes.Buffer
	prev := slog.Default()
	slog.SetDefault(slog.New(slog.NewJSONHandler(&logBuf, nil)))
	defer slog.SetDefault(prev)

	secretURL := ts.URL + "/hook/SUPER_SECRET_URL_SEGMENT?key=SUPER_SECRET_QUERY"
	secretToken := "SUPER_SECRET_BEARER_TOKEN"
	n := newAlertNotifier(secretURL, secretToken, time.Minute, 200*time.Millisecond, nil)
	n.client.Transport = ts.Client().Transport

	start := time.Now()
	if !n.notify(AlertStorageUnavailable, "critical", "儲存區無法存取", nil) {
		t.Fatal("expected alert dispatch")
	}
	if time.Since(start) > 100*time.Millisecond {
		t.Fatal("notify should not block caller")
	}
	n.wait()

	if hits.Load() != 1 {
		t.Fatalf("expected 1 attempt, got %d", hits.Load())
	}
	logs := logBuf.String()
	for _, forbidden := range []string{"SUPER_SECRET_URL_SEGMENT", "SUPER_SECRET_QUERY", secretToken, ts.URL} {
		if strings.Contains(logs, forbidden) {
			t.Fatalf("logs leaked secret %q: %s", forbidden, logs)
		}
	}
	if !strings.Contains(logs, `"reason":"timeout"`) {
		t.Fatalf("expected timeout reason in logs, got: %s", logs)
	}
}

func TestAlertNotifierDoesNotFollowRedirects(t *testing.T) {
	var targetHit atomic.Bool
	target := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		targetHit.Store(true)
		w.WriteHeader(http.StatusOK)
	}))
	defer target.Close()

	redirector := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, target.URL, http.StatusFound)
	}))
	defer redirector.Close()

	var gotResult atomic.Value
	n := newAlertNotifier(redirector.URL+"/hook", "secret", time.Minute, 5*time.Second, func(_, result string) {
		gotResult.Store(result)
	})
	// 保留 CheckRedirect 行為，僅替換 TLS Transport 讓測試憑證可信
	n.client.Transport = redirector.Client().Transport

	if !n.notify(AlertStorageUnavailable, "critical", "儲存區異常", nil) {
		t.Fatal("expected dispatch")
	}
	n.wait()

	if targetHit.Load() {
		t.Fatal("webhook notifier must not follow redirects")
	}
	if gotResult.Load() != "failed" {
		t.Fatalf("expected failed on 302 redirect, got %v", gotResult.Load())
	}
}
