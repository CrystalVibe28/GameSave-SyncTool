package server

import (
	"context"
	"fmt"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

var dbDurationBucketsMs = [...]float64{1, 5, 25, 100, 500, 2500}

type apiErrorKey struct {
	route string
	class string
}

type alertMetricKey struct {
	event  string
	result string
}

// metricsRegistry 以 Go 標準庫實作 Prometheus text exposition 格式的維運指標。
// 所有指標與標籤皆不包含個資、路徑、網址、權杖、使用者 ID 或檔案名稱。
type metricsRegistry struct {
	blobUploadBytes   atomic.Int64
	blobDownloadBytes atomic.Int64
	snapshotCreated   atomic.Uint64
	snapshotConflict  atomic.Uint64
	syncJobFailed     atomic.Uint64

	reqMu           sync.Mutex
	apiRequests     map[string]uint64
	apiErrors       map[apiErrorKey]uint64
	snapshotDeleted map[string]uint64
	alertEvents     map[alertMetricKey]uint64

	dbMu      sync.Mutex
	dbBuckets [len(dbDurationBucketsMs) + 1]uint64
	dbSumMs   float64
	dbCount   uint64

	storageMu        sync.Mutex
	storageRefreshed time.Time
	storageUsed      int64
	storageFree      int64
	storageTotal     int64
	storageAvailable int64

	integrityMu          sync.Mutex
	integrityRuns        map[string]uint64
	integrityLastAt      time.Time
	integrityLastDur     time.Duration
	integrityLastChecked int
	integrityLastBad     int
}

func newMetricsRegistry() *metricsRegistry {
	return &metricsRegistry{
		apiRequests:     map[string]uint64{},
		apiErrors:       map[apiErrorKey]uint64{},
		snapshotDeleted: map[string]uint64{},
		alertEvents:     map[alertMetricKey]uint64{},
		integrityRuns:   map[string]uint64{},
	}
}

func normalizeRouteLabel(pattern string) string {
	if pattern == "" {
		return "unmatched"
	}
	return pattern
}

func (m *metricsRegistry) observeRequest(pattern string, status int) {
	if m == nil {
		return
	}
	route := normalizeRouteLabel(pattern)
	m.reqMu.Lock()
	m.apiRequests[route]++
	if status >= 400 {
		class := "4xx"
		if status >= 500 {
			class = "5xx"
		}
		m.apiErrors[apiErrorKey{route: route, class: class}]++
	}
	m.reqMu.Unlock()
}

func (m *metricsRegistry) addBlobUploadBytes(n int64) {
	if m != nil && n > 0 {
		m.blobUploadBytes.Add(n)
	}
}

func (m *metricsRegistry) addBlobDownloadBytes(n int64) {
	if m != nil && n > 0 {
		m.blobDownloadBytes.Add(n)
	}
}

func (m *metricsRegistry) incSnapshotCreated() {
	if m != nil {
		m.snapshotCreated.Add(1)
	}
}

func (m *metricsRegistry) addSnapshotDeleted(stage string, n uint64) {
	if m == nil || n == 0 {
		return
	}
	if stage != "trashed" && stage != "purged" {
		stage = "other"
	}
	m.reqMu.Lock()
	m.snapshotDeleted[stage] += n
	m.reqMu.Unlock()
}

func (m *metricsRegistry) incSnapshotConflict() {
	if m != nil {
		m.snapshotConflict.Add(1)
	}
}

func (m *metricsRegistry) addSyncJobFailed(n uint64) {
	if m != nil && n > 0 {
		m.syncJobFailed.Add(n)
	}
}

func (m *metricsRegistry) observeDBQuery(d time.Duration) {
	if m == nil {
		return
	}
	ms := float64(d) / float64(time.Millisecond)
	if ms < 0 {
		ms = 0
	}
	m.dbMu.Lock()
	for i, bound := range dbDurationBucketsMs {
		if ms <= bound {
			m.dbBuckets[i]++
		}
	}
	m.dbBuckets[len(dbDurationBucketsMs)]++
	m.dbSumMs += ms
	m.dbCount++
	m.dbMu.Unlock()
}

func (m *metricsRegistry) setStorageSpace(available bool, free, total int64) {
	if m == nil {
		return
	}
	m.storageMu.Lock()
	if available {
		m.storageAvailable = 1
		m.storageFree = free
		m.storageTotal = total
	} else {
		m.storageAvailable = 0
		m.storageFree = 0
		m.storageTotal = 0
	}
	m.storageMu.Unlock()
}

func (m *metricsRegistry) setStorageSnapshot(used int64, hasUsed bool, available bool, free, total int64, now time.Time) {
	if m == nil {
		return
	}
	m.storageMu.Lock()
	if hasUsed {
		m.storageUsed = used
	}
	if available {
		m.storageAvailable = 1
		m.storageFree = free
		m.storageTotal = total
	} else {
		m.storageAvailable = 0
		m.storageFree = 0
		m.storageTotal = 0
	}
	m.storageRefreshed = now
	m.storageMu.Unlock()
}

func (m *metricsRegistry) needsStorageRefresh(now time.Time, ttl time.Duration) bool {
	if m == nil {
		return false
	}
	m.storageMu.Lock()
	defer m.storageMu.Unlock()
	return m.storageRefreshed.IsZero() || now.Sub(m.storageRefreshed) >= ttl
}

func (m *metricsRegistry) recordIntegrityRun(result string, d time.Duration, checked, bad int, finishedAt time.Time) {
	if m == nil {
		return
	}
	if result != "ok" && result != "damaged" && result != "error" {
		result = "error"
	}
	m.integrityMu.Lock()
	m.integrityRuns[result]++
	m.integrityLastAt = finishedAt
	m.integrityLastDur = d
	m.integrityLastChecked = checked
	m.integrityLastBad = bad
	m.integrityMu.Unlock()
}

func (m *metricsRegistry) recordAlert(event, result string) {
	if m == nil {
		return
	}
	m.reqMu.Lock()
	m.alertEvents[alertMetricKey{event: event, result: result}]++
	m.reqMu.Unlock()
}

func promEscape(v string) string {
	r := strings.NewReplacer(`\`, `\\`, `"`, `\"`, "\n", `\n`)
	return r.Replace(v)
}

func (m *metricsRegistry) render() string {
	if m == nil {
		return ""
	}
	var b strings.Builder

	m.reqMu.Lock()
	reqKeys := make([]string, 0, len(m.apiRequests))
	for k := range m.apiRequests {
		reqKeys = append(reqKeys, k)
	}
	slices.Sort(reqKeys)
	reqCounts := make([]uint64, len(reqKeys))
	for i, k := range reqKeys {
		reqCounts[i] = m.apiRequests[k]
	}

	errKeys := make([]apiErrorKey, 0, len(m.apiErrors))
	for k := range m.apiErrors {
		errKeys = append(errKeys, k)
	}
	slices.SortFunc(errKeys, func(a, b apiErrorKey) int {
		if c := strings.Compare(a.route, b.route); c != 0 {
			return c
		}
		return strings.Compare(a.class, b.class)
	})
	errCounts := make([]uint64, len(errKeys))
	for i, k := range errKeys {
		errCounts[i] = m.apiErrors[k]
	}

	delStages := make([]string, 0, len(m.snapshotDeleted))
	for k := range m.snapshotDeleted {
		delStages = append(delStages, k)
	}
	slices.Sort(delStages)
	delCounts := make([]uint64, len(delStages))
	for i, k := range delStages {
		delCounts[i] = m.snapshotDeleted[k]
	}

	alertKeys := make([]alertMetricKey, 0, len(m.alertEvents))
	for k := range m.alertEvents {
		alertKeys = append(alertKeys, k)
	}
	slices.SortFunc(alertKeys, func(a, b alertMetricKey) int {
		if c := strings.Compare(a.event, b.event); c != 0 {
			return c
		}
		return strings.Compare(a.result, b.result)
	})
	alertCounts := make([]uint64, len(alertKeys))
	for i, k := range alertKeys {
		alertCounts[i] = m.alertEvents[k]
	}
	m.reqMu.Unlock()

	b.WriteString("# HELP api_request_total Total HTTP API requests by route template.\n")
	b.WriteString("# TYPE api_request_total counter\n")
	for i, k := range reqKeys {
		fmt.Fprintf(&b, "api_request_total{route=\"%s\"} %d\n", promEscape(k), reqCounts[i])
	}

	b.WriteString("# HELP api_error_total Total HTTP API error responses by route template and status class.\n")
	b.WriteString("# TYPE api_error_total counter\n")
	for i, k := range errKeys {
		fmt.Fprintf(&b, "api_error_total{route=\"%s\",class=\"%s\"} %d\n", promEscape(k.route), promEscape(k.class), errCounts[i])
	}

	b.WriteString("# HELP blob_upload_bytes_total Total bytes written by blob uploads.\n")
	b.WriteString("# TYPE blob_upload_bytes_total counter\n")
	fmt.Fprintf(&b, "blob_upload_bytes_total %d\n", m.blobUploadBytes.Load())

	b.WriteString("# HELP blob_download_bytes_total Total bytes sent by blob downloads.\n")
	b.WriteString("# TYPE blob_download_bytes_total counter\n")
	fmt.Fprintf(&b, "blob_download_bytes_total %d\n", m.blobDownloadBytes.Load())

	b.WriteString("# HELP snapshot_created_total Total snapshots created.\n")
	b.WriteString("# TYPE snapshot_created_total counter\n")
	fmt.Fprintf(&b, "snapshot_created_total %d\n", m.snapshotCreated.Load())

	b.WriteString("# HELP snapshot_deleted_total Total snapshots soft-deleted or purged by stage.\n")
	b.WriteString("# TYPE snapshot_deleted_total counter\n")
	for i, stage := range delStages {
		fmt.Fprintf(&b, "snapshot_deleted_total{stage=\"%s\"} %d\n", promEscape(stage), delCounts[i])
	}

	b.WriteString("# HELP snapshot_conflict_total Total snapshot conflicts detected.\n")
	b.WriteString("# TYPE snapshot_conflict_total counter\n")
	fmt.Fprintf(&b, "snapshot_conflict_total %d\n", m.snapshotConflict.Load())

	b.WriteString("# HELP sync_job_failed_total Total failed or expired snapshot sync jobs.\n")
	b.WriteString("# TYPE sync_job_failed_total counter\n")
	fmt.Fprintf(&b, "sync_job_failed_total %d\n", m.syncJobFailed.Load())

	m.storageMu.Lock()
	used := m.storageUsed
	free := m.storageFree
	total := m.storageTotal
	avail := m.storageAvailable
	m.storageMu.Unlock()

	b.WriteString("# HELP storage_used_bytes Total size in bytes of non-missing blobs tracked in the database.\n")
	b.WriteString("# TYPE storage_used_bytes gauge\n")
	fmt.Fprintf(&b, "storage_used_bytes %d\n", used)

	b.WriteString("# HELP storage_free_bytes Available free bytes on the NAS blob storage filesystem.\n")
	b.WriteString("# TYPE storage_free_bytes gauge\n")
	fmt.Fprintf(&b, "storage_free_bytes %d\n", free)

	b.WriteString("# HELP storage_total_bytes Total capacity in bytes of the NAS blob storage filesystem.\n")
	b.WriteString("# TYPE storage_total_bytes gauge\n")
	fmt.Fprintf(&b, "storage_total_bytes %d\n", total)

	b.WriteString("# HELP storage_available Whether NAS blob storage passed marker verification (1=ok, 0=unavailable).\n")
	b.WriteString("# TYPE storage_available gauge\n")
	fmt.Fprintf(&b, "storage_available %d\n", avail)

	m.dbMu.Lock()
	buckets := m.dbBuckets
	dbSum := m.dbSumMs
	dbCount := m.dbCount
	m.dbMu.Unlock()

	b.WriteString("# HELP db_query_duration_ms Observed database operation duration in milliseconds.\n")
	b.WriteString("# TYPE db_query_duration_ms histogram\n")
	for i, bound := range dbDurationBucketsMs {
		fmt.Fprintf(&b, "db_query_duration_ms_bucket{le=\"%s\"} %d\n", strconv.FormatFloat(bound, 'f', -1, 64), buckets[i])
	}
	fmt.Fprintf(&b, "db_query_duration_ms_bucket{le=\"+Inf\"} %d\n", buckets[len(dbDurationBucketsMs)])
	fmt.Fprintf(&b, "db_query_duration_ms_sum %.3f\n", dbSum)
	fmt.Fprintf(&b, "db_query_duration_ms_count %d\n", dbCount)

	m.integrityMu.Lock()
	intResults := make([]string, 0, len(m.integrityRuns))
	for k := range m.integrityRuns {
		intResults = append(intResults, k)
	}
	slices.Sort(intResults)
	intCounts := make([]uint64, len(intResults))
	for i, k := range intResults {
		intCounts[i] = m.integrityRuns[k]
	}
	lastAt := m.integrityLastAt
	lastDur := m.integrityLastDur
	lastChecked := m.integrityLastChecked
	lastBad := m.integrityLastBad
	m.integrityMu.Unlock()

	b.WriteString("# HELP integrity_check_runs_total Total background integrity patrol runs by result.\n")
	b.WriteString("# TYPE integrity_check_runs_total counter\n")
	for i, res := range intResults {
		fmt.Fprintf(&b, "integrity_check_runs_total{result=\"%s\"} %d\n", promEscape(res), intCounts[i])
	}

	b.WriteString("# HELP integrity_check_last_timestamp_seconds Unix timestamp of the last completed integrity patrol.\n")
	b.WriteString("# TYPE integrity_check_last_timestamp_seconds gauge\n")
	if lastAt.IsZero() {
		b.WriteString("integrity_check_last_timestamp_seconds 0\n")
	} else {
		fmt.Fprintf(&b, "integrity_check_last_timestamp_seconds %d\n", lastAt.Unix())
	}

	b.WriteString("# HELP integrity_check_last_duration_seconds Duration in seconds of the last integrity patrol.\n")
	b.WriteString("# TYPE integrity_check_last_duration_seconds gauge\n")
	fmt.Fprintf(&b, "integrity_check_last_duration_seconds %.3f\n", lastDur.Seconds())

	b.WriteString("# HELP integrity_check_last_checked_blobs Number of blobs checked in the last integrity patrol.\n")
	b.WriteString("# TYPE integrity_check_last_checked_blobs gauge\n")
	fmt.Fprintf(&b, "integrity_check_last_checked_blobs %d\n", lastChecked)

	b.WriteString("# HELP integrity_check_last_bad_blobs Number of damaged or missing blobs detected in the last integrity patrol.\n")
	b.WriteString("# TYPE integrity_check_last_bad_blobs gauge\n")
	fmt.Fprintf(&b, "integrity_check_last_bad_blobs %d\n", lastBad)

	b.WriteString("# HELP alert_webhook_total Total NAS webhook alert attempts by event and outcome.\n")
	b.WriteString("# TYPE alert_webhook_total counter\n")
	for i, k := range alertKeys {
		fmt.Fprintf(&b, "alert_webhook_total{event=\"%s\",result=\"%s\"} %d\n", promEscape(k.event), promEscape(k.result), alertCounts[i])
	}

	return b.String()
}

func (m *metricsRegistry) handler(refresh func(context.Context)) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet && r.Method != http.MethodHead {
			w.Header().Set("Allow", "GET, HEAD")
			w.WriteHeader(http.StatusMethodNotAllowed)
			return
		}
		if refresh != nil {
			refresh(r.Context())
		}
		w.Header().Set("Content-Type", "text/plain; version=0.0.4; charset=utf-8")
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Cache-Control", "no-store")
		w.WriteHeader(http.StatusOK)
		if r.Method == http.MethodHead {
			return
		}
		_, _ = w.Write([]byte(m.render()))
	})
}
