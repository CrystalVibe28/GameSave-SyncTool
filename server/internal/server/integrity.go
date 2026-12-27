package server

import (
	"context"
	"errors"
	"io/fs"
	"log/slog"
	"net/http"
	"time"

	"github.com/jackc/pgx/v5"

	"savehub/server/internal/blobstore"
)

const storageMetricsTTL = 10 * time.Second

// ErrIntegrityCheckRunning 表示前一次背景完整性巡檢尚未結束，本次略過以避免重疊。
var ErrIntegrityCheckRunning = errors.New("integrity check already running")

// IntegrityReport 記錄單次背景完整性巡檢的摘要統計。
type IntegrityReport struct {
	Checked        int
	Bad            int
	NewlyMarked    int
	Recovered      int
	Skipped        int
	Unreadable     int // 讀取失敗、狀態未知；不變更 missing 標記
	SkippedOverlap bool
	Duration       time.Duration
}

// RunIntegrityPatrol 依設定週期在背景執行不重疊的 checksum 完整性巡檢。
// IntegrityInterval <= 0 時視為關閉並立即返回。
func (s *Server) RunIntegrityPatrol(ctx context.Context) {
	interval := s.cfg.IntegrityInterval
	if interval <= 0 {
		slog.Info("integrity patrol disabled")
		return
	}
	slog.Info("integrity patrol started", "interval", interval.String())
	timer := time.NewTimer(interval)
	defer timer.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-timer.C:
		}
		if _, err := s.RunIntegrityCheck(ctx); err != nil && ctx.Err() == nil && !errors.Is(err, ErrIntegrityCheckRunning) {
			slog.Error("integrity patrol failed", "reason", classifyIntegrityError(err))
		}
		timer.Reset(interval)
	}
}

// RunIntegrityCheck 執行一次完整 SHA-256 checksum 巡檢：
// - 以 atomic guard 確保不會重疊執行。
// - 巡檢前與標記損壞前皆驗證儲存區標記，避免 NAS 卸載或權限異常造成大批誤標。
// - 逐一取得 blobstore.TryLock，與並發上傳與清理互斥，不阻塞其他檔案傳輸。
func (s *Server) RunIntegrityCheck(ctx context.Context) (report IntegrityReport, err error) {
	if !s.integrityRunning.CompareAndSwap(false, true) {
		report.SkippedOverlap = true
		return report, ErrIntegrityCheckRunning
	}
	defer s.integrityRunning.Store(false)

	start := time.Now()
	finish := func(result string) {
		report.Duration = time.Since(start)
		s.metrics.recordIntegrityRun(result, report.Duration, report.Checked, report.Bad, time.Now())
	}

	if s.blobs == nil || s.db == nil {
		finish("error")
		return report, errors.New("server dependencies not initialized")
	}

	// 開始巡檢前先確認儲存區已正確掛載且標記相符
	if err := s.blobs.Check(); err != nil {
		s.reportStorageUnavailable("integrity_check")
		finish("error")
		return report, err
	}

	// 順帶檢查儲存區剩餘空間並更新指標
	if free, total, serr := s.blobs.Space(); serr == nil {
		s.metrics.setStorageSpace(true, free, total)
		if low, lerr := s.blobs.LowSpace(0); lerr == nil && low {
			s.reportStorageLowSpaceWithStats("integrity_check", free, total)
		}
	}

	qStart := time.Now()
	rows, err := s.db.Query(ctx, `SELECT user_id, hash FROM blobs ORDER BY user_id, hash`)
	s.metrics.observeDBQuery(time.Since(qStart))
	if err != nil {
		finish("error")
		return report, err
	}
	keys, err := pgx.CollectRows(rows, pgx.RowToStructByPos[blobstore.Key])
	if err != nil {
		finish("error")
		return report, err
	}

	for _, k := range keys {
		if err := ctx.Err(); err != nil {
			finish("error")
			return report, err
		}
		if err := s.patrolBlob(ctx, k, &report); err != nil {
			finish("error")
			return report, err
		}
	}

	result := "ok"
	if report.Unreadable > 0 {
		result = "error"
	}
	if report.Bad > 0 {
		result = "damaged"
	}
	finish(result)
	if report.Unreadable > 0 {
		s.alerts.notify(
			AlertBlobUnreadable,
			"warning",
			"背景完整性巡檢有存檔區塊讀取失敗，尚未判定遺失，請檢查 NAS 磁碟與檔案系統",
			map[string]any{"checkedBlobs": report.Checked, "unreadableBlobs": report.Unreadable},
		)
	}

	if report.Bad > 0 {
		slog.Warn("audit",
			"event", "integrity_check_completed",
			"status", result,
			"checked", report.Checked,
			"bad", report.Bad,
			"newly_marked", report.NewlyMarked,
			"recovered", report.Recovered,
			"skipped", report.Skipped,
			"unreadable", report.Unreadable,
			"duration_ms", report.Duration.Milliseconds(),
		)
		s.alerts.notify(
			AlertBlobCorruption,
			"critical",
			"背景完整性巡檢發現遺失或損壞的存檔區塊，持有相同檔案的裝置下次同步時將自動補傳",
			map[string]any{
				"checkedBlobs":     report.Checked,
				"badBlobs":         report.Bad,
				"newlyMarkedBlobs": report.NewlyMarked,
				"skippedBlobs":     report.Skipped,
			},
		)
	} else {
		slog.Info("audit",
			"event", "integrity_check_completed",
			"status", result,
			"checked", report.Checked,
			"bad", 0,
			"recovered", report.Recovered,
			"skipped", report.Skipped,
			"unreadable", report.Unreadable,
			"duration_ms", report.Duration.Milliseconds(),
		)
	}
	return report, nil
}

func (s *Server) patrolBlob(ctx context.Context, k blobstore.Key, report *IntegrityReport) error {
	if s.onPatrolBeforeBlob != nil {
		s.onPatrolBeforeBlob(k)
	}
	unlock, ok := s.blobs.TryLock(k)
	if !ok {
		// 與上傳或清理互斥：該 blob 正在處理中，略過本次檢查
		report.Skipped++
		return nil
	}
	defer unlock()

	var size int64
	var wasMissing bool
	qStart := time.Now()
	err := s.db.QueryRow(ctx, `SELECT size, missing FROM blobs WHERE user_id = $1 AND hash = $2`, k.User, k.Hash).Scan(&size, &wasMissing)
	s.metrics.observeDBQuery(time.Since(qStart))
	if errors.Is(err, pgx.ErrNoRows) {
		// 已被清理程序移除，不視為損壞
		report.Skipped++
		return nil
	}
	if err != nil {
		return err
	}

	verr := s.blobs.Verify(k, size, true)
	if verr != nil {
		// 巡檢途中若儲存區卸載、標記異常或權限錯誤，立刻中止且不得標記任何 blob 遺失
		if cerr := s.blobs.Check(); cerr != nil {
			s.reportStorageUnavailable("integrity_check")
			return cerr
		}
		if errors.Is(verr, fs.ErrPermission) {
			s.reportStorageUnavailable("integrity_check")
			return blobstore.ErrUnavailable
		}
		var damage *blobstore.DamageError
		if !errors.As(verr, &damage) {
			// 暫時的 I/O 錯誤不代表檔案遺失；保留原標記，下次巡檢再判定
			report.Unreadable++
			slog.Error("blob unreadable", "user_id", k.User, "hash", k.Hash, "reason", classifyBlobVerifyError(verr))
			return nil
		}

		report.Checked++
		report.Bad++
		slog.Error("blob damaged", "user_id", k.User, "hash", k.Hash, "reason", classifyBlobVerifyError(verr))
		if !wasMissing {
			uStart := time.Now()
			_, err := s.db.Exec(ctx, `UPDATE blobs SET missing = true WHERE user_id = $1 AND hash = $2`, k.User, k.Hash)
			s.metrics.observeDBQuery(time.Since(uStart))
			if err != nil {
				return err
			}
			report.NewlyMarked++
		}
		return nil
	}

	report.Checked++
	if wasMissing {
		uStart := time.Now()
		_, err := s.db.Exec(ctx, `UPDATE blobs SET missing = false WHERE user_id = $1 AND hash = $2`, k.User, k.Hash)
		s.metrics.observeDBQuery(time.Since(uStart))
		if err != nil {
			return err
		}
		report.Recovered++
	}
	return nil
}

func (s *Server) reportStorageUnavailable(source string) {
	s.metrics.setStorageSpace(false, 0, 0)
	slog.Warn("audit", "event", "storage_unavailable", "source", source)
	s.alerts.notify(
		AlertStorageUnavailable,
		"critical",
		"NAS 儲存區無法存取或標記不符，已暫停 blob 讀寫、清理與巡檢",
		nil,
	)
}

func (s *Server) reportStorageLowSpace(source, userID string) {
	var (
		free, total int64
		hasSpace    bool
	)
	if s.blobs != nil {
		if f, t, err := s.blobs.Space(); err == nil {
			free, total, hasSpace = f, t, true
			s.metrics.setStorageSpace(true, free, total)
		}
	}
	attrs := []any{"event", "storage_low_space", "source", source}
	if userID != "" {
		attrs = append(attrs, "user_id", userID)
	}
	var details map[string]any
	if hasSpace {
		attrs = append(attrs, "free_bytes", free, "total_bytes", total)
		details = map[string]any{"freeBytes": free, "totalBytes": total}
	}
	slog.Warn("audit", attrs...)
	s.alerts.notify(
		AlertStorageLowSpace,
		"warning",
		"NAS 儲存區可用空間低於保留門檻，已拒絕新上傳",
		details,
	)
}

func (s *Server) reportStorageLowSpaceWithStats(source string, free, total int64) {
	slog.Warn("audit", "event", "storage_low_space", "source", source, "free_bytes", free, "total_bytes", total)
	s.alerts.notify(
		AlertStorageLowSpace,
		"warning",
		"NAS 儲存區可用空間低於保留門檻",
		map[string]any{"freeBytes": free, "totalBytes": total},
	)
}

// MetricsHandler 回傳專供內網監控使用的 Prometheus text exposition handler。
// 刻意不掛在公開 API 路由上，避免經由 Caddy 對外暴露。
func (s *Server) MetricsHandler() http.Handler {
	m := s.metrics
	if m == nil {
		m = newMetricsRegistry()
	}
	return m.handler(s.refreshStorageMetrics)
}

func (s *Server) refreshStorageMetrics(ctx context.Context) {
	if s.metrics == nil {
		return
	}
	now := time.Now()
	if !s.metrics.needsStorageRefresh(now, storageMetricsTTL) {
		return
	}
	var used int64
	hasUsed := false
	if s.db != nil {
		qctx, cancel := context.WithTimeout(ctx, 3*time.Second)
		defer cancel()
		start := time.Now()
		err := s.db.QueryRow(qctx, `SELECT coalesce(sum(size), 0)::bigint FROM blobs WHERE NOT missing`).Scan(&used)
		s.metrics.observeDBQuery(time.Since(start))
		if err == nil {
			hasUsed = true
		}
	}
	avail := false
	var free, total int64
	if s.blobs != nil && s.blobs.Check() == nil {
		if f, t, err := s.blobs.Space(); err == nil {
			avail, free, total = true, f, t
		}
	}
	s.metrics.setStorageSnapshot(used, hasUsed, avail, free, total, now)
}

func classifyBlobVerifyError(err error) string {
	switch {
	case errors.Is(err, fs.ErrNotExist):
		return "missing"
	case errors.Is(err, blobstore.ErrHashMismatch):
		return "hash_mismatch"
	case errors.Is(err, blobstore.ErrSizeMismatch):
		return "size_mismatch"
	default:
		return "read_error"
	}
}

func classifyIntegrityError(err error) string {
	switch {
	case errors.Is(err, blobstore.ErrUnavailable):
		return "storage_unavailable"
	case errors.Is(err, context.Canceled):
		return "canceled"
	case errors.Is(err, context.DeadlineExceeded):
		return "timeout"
	default:
		return "internal_error"
	}
}
