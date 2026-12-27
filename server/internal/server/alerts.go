package server

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"
)

const (
	AlertStorageUnavailable = "storage_unavailable"
	AlertStorageLowSpace    = "storage_low_space"
	AlertBlobCorruption     = "blob_corruption"
	AlertBlobUnreadable     = "blob_unreadable"

	defaultAlertCooldown = time.Hour
	defaultAlertTimeout  = 10 * time.Second
	alertRetryBackoff    = time.Minute // 傳送失敗後的退避；短於冷卻時間，接收端恢復後很快就能再送
	alertMaxConcurrency  = 2
	alertMaxRespDrain    = 4096
)

// ValidateAlertWebhookURL 驗證選填的 NAS 告警 Webhook 網址。
// 留空表示關閉告警；有值時必須是有效的 https:// 網址，且不可內嵌帳號密碼。
// 錯誤訊息刻意不回顯原始網址，避免啟動日誌洩漏路徑或權杖。
func ValidateAlertWebhookURL(raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", nil
	}
	u, err := url.Parse(trimmed)
	if err != nil || !strings.EqualFold(u.Scheme, "https") || u.Opaque != "" || u.Host == "" || u.Hostname() == "" {
		return "", errors.New("ALERT_WEBHOOK_URL 必須是有效的 https:// 網址")
	}
	if u.User != nil {
		return "", errors.New("ALERT_WEBHOOK_URL 不可包含內嵌帳號密碼，請改用 ALERT_WEBHOOK_TOKEN")
	}
	u.Scheme = "https"
	return u.String(), nil
}

type alertPayload struct {
	Service   string         `json:"service"`
	Version   string         `json:"version"`
	Event     string         `json:"event"`
	Severity  string         `json:"severity"`
	Timestamp time.Time      `json:"timestamp"`
	Summary   string         `json:"summary"`
	Details   map[string]any `json:"details,omitempty"`
}

// alertNotifier 負責以隔離的 HTTPS 請求非同步送出 NAS 告警並進行冷卻去重。
// 未設定 webhook URL 時為 nil（停用）。
type alertNotifier struct {
	webhookURL string
	token      string
	cooldown   time.Duration
	timeout    time.Duration
	client     *http.Client
	sem        chan struct{}
	onResult   func(event, result string)

	mu     sync.Mutex
	nextAt map[string]time.Time // 各事件下次可傳送的時間
	now    func() time.Time
	wg     sync.WaitGroup
}

func newAlertNotifier(rawURL, token string, cooldown, timeout time.Duration, onResult func(event, result string)) *alertNotifier {
	validURL, err := ValidateAlertWebhookURL(rawURL)
	if err != nil {
		slog.Error("alert webhook disabled", "reason", "invalid_url")
		return nil
	}
	if validURL == "" {
		return nil
	}
	if cooldown <= 0 {
		cooldown = defaultAlertCooldown
	}
	if timeout <= 0 {
		timeout = defaultAlertTimeout
	}
	tr := &http.Transport{
		Proxy: http.ProxyFromEnvironment,
		DialContext: (&net.Dialer{
			Timeout:   timeout,
			KeepAlive: 30 * time.Second,
		}).DialContext,
		TLSHandshakeTimeout:   timeout,
		ResponseHeaderTimeout: timeout,
		IdleConnTimeout:       30 * time.Second,
		MaxIdleConns:          4,
		TLSClientConfig: &tls.Config{
			MinVersion: tls.VersionTLS12,
		},
	}
	return &alertNotifier{
		webhookURL: validURL,
		token:      strings.TrimSpace(token),
		cooldown:   cooldown,
		timeout:    timeout,
		client: &http.Client{
			Transport: tr,
			Timeout:   timeout,
			// 禁止自動跳轉，避免跳轉到非 HTTPS 目標或外洩 Authorization 標頭
			CheckRedirect: func(*http.Request, []*http.Request) error {
				return http.ErrUseLastResponse
			},
		},
		sem:      make(chan struct{}, alertMaxConcurrency),
		onResult: onResult,
		nextAt:   map[string]time.Time{},
		now:      time.Now,
	}
}

func (n *alertNotifier) enabled() bool { return n != nil }

func (n *alertNotifier) record(event, result string) {
	if n != nil && n.onResult != nil {
		n.onResult(event, result)
	}
}

// notify 非同步排程一次告警；受冷卻時間去重與並發上限保護，不阻塞呼叫端。
// 傳送失敗只退避 alertRetryBackoff，之後同類事件再發生即可重送。
// shortcut: 失敗的告警不會自動重送，要保證送達時改為保存內容並定時重試
func (n *alertNotifier) notify(event, severity, summary string, details map[string]any) bool {
	if n == nil {
		return false
	}
	now := n.now()
	n.mu.Lock()
	if now.Before(n.nextAt[event]) {
		n.mu.Unlock()
		n.record(event, "deduped")
		return false
	}
	select {
	case n.sem <- struct{}{}:
	default:
		n.mu.Unlock()
		n.record(event, "dropped")
		slog.Warn("alert webhook dropped", "event", event, "reason", "concurrency_limit")
		return false
	}
	// 傳送期間先以完整冷卻擋下重複事件，失敗後再縮短
	n.nextAt[event] = now.Add(n.cooldown)
	n.mu.Unlock()

	payload := alertPayload{
		Service:   "savehub-api",
		Version:   Version,
		Event:     event,
		Severity:  severity,
		Timestamp: now.UTC(),
		Summary:   summary,
		Details:   sanitizeAlertDetails(details),
	}
	n.wg.Add(1)
	go func() {
		defer func() {
			<-n.sem
			n.wg.Done()
		}()
		if !n.send(payload) {
			n.mu.Lock()
			n.nextAt[event] = n.now().Add(min(alertRetryBackoff, n.cooldown))
			n.mu.Unlock()
		}
	}()
	return true
}

func (n *alertNotifier) wait() {
	if n != nil {
		n.wg.Wait()
	}
}

// send 回報接收端是否以 2xx 收下告警。
func (n *alertNotifier) send(payload alertPayload) bool {
	body, err := json.Marshal(payload)
	if err != nil {
		slog.Error("alert webhook failed", "event", payload.Event, "reason", "marshal_error")
		n.record(payload.Event, "failed")
		return false
	}
	ctx, cancel := context.WithTimeout(context.Background(), n.timeout)
	defer cancel()

	req, err := http.NewRequestWithContext(ctx, http.MethodPost, n.webhookURL, bytes.NewReader(body))
	if err != nil {
		slog.Error("alert webhook failed", "event", payload.Event, "reason", "request_error")
		n.record(payload.Event, "failed")
		return false
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("User-Agent", "savehub-api/"+Version)
	if n.token != "" {
		req.Header.Set("Authorization", "Bearer "+n.token)
	}

	resp, err := n.client.Do(req)
	if err != nil {
		// 嚴禁直接記錄 err，因為 *url.Error 會包含完整的 webhook 網址與查詢參數
		slog.Error("alert webhook failed", "event", payload.Event, "reason", classifyWebhookError(err))
		n.record(payload.Event, "failed")
		return false
	}
	defer resp.Body.Close()
	_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, alertMaxRespDrain))

	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		slog.Error("alert webhook failed", "event", payload.Event, "reason", "unexpected_status", "status", resp.StatusCode)
		n.record(payload.Event, "failed")
		return false
	}
	slog.Info("alert webhook sent", "event", payload.Event, "status", resp.StatusCode)
	n.record(payload.Event, "sent")
	return true
}

// sanitizeAlertDetails 只允許數值與布林欄位進入外部 Webhook，防止誤帶入路徑、個資或憑證。
func sanitizeAlertDetails(in map[string]any) map[string]any {
	if len(in) == 0 {
		return nil
	}
	out := make(map[string]any, len(in))
	for k, v := range in {
		switch v.(type) {
		case int, int64, uint64, float64, bool:
			out[k] = v
		}
	}
	if len(out) == 0 {
		return nil
	}
	return out
}

// classifyWebhookError 只回傳固定分類字串，確保不外洩網址、主機名稱、路徑或權杖。
func classifyWebhookError(err error) string {
	if errors.Is(err, context.DeadlineExceeded) {
		return "timeout"
	}
	if errors.Is(err, context.Canceled) {
		return "canceled"
	}
	var ne net.Error
	if errors.As(err, &ne) && ne.Timeout() {
		return "timeout"
	}
	var (
		recErr  tls.RecordHeaderError
		authErr x509.UnknownAuthorityError
		hostErr x509.HostnameError
		certErr x509.CertificateInvalidError
	)
	if errors.As(err, &recErr) || errors.As(err, &authErr) || errors.As(err, &hostErr) || errors.As(err, &certErr) {
		return "tls_error"
	}
	var dnsErr *net.DNSError
	if errors.As(err, &dnsErr) {
		return "dns_error"
	}
	var opErr *net.OpError
	if errors.As(err, &opErr) {
		return "network_error"
	}
	return "request_failed"
}
