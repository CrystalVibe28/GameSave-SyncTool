package server

import (
	"context"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"log/slog"
	"net/http"
	"os"
	"regexp"
	"strconv"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"

	"savehub/server/internal/blobstore"
)

var (
	errBlobNotFound       = fail(404, "blob_not_found", "blob 不存在")
	errStorageUnavailable = fail(503, "storage_unavailable", "儲存區無法使用，請檢查 NAS 是否已掛載")
	contentRangeRE        = regexp.MustCompile(`^bytes (\d{1,18})-(\d{1,18})/(\d{1,18})$`)
)

const pendingExtendInterval = time.Minute

func (s *Server) checkStorage() error {
	if err := s.blobs.Check(); err != nil {
		slog.Error("storage unavailable", "error", err)
		s.reportStorageUnavailable("storage_check")
		return errStorageUnavailable
	}
	return nil
}

func (s *Server) hasBlob(ctx context.Context, k blobstore.Key) (size int64, ok bool, err error) {
	err = s.db.QueryRow(ctx, `SELECT size FROM blobs WHERE user_id = $1 AND hash = $2 AND NOT missing`, k.User, k.Hash).Scan(&size)
	if errors.Is(err, pgx.ErrNoRows) {
		return 0, false, nil
	}
	return size, err == nil, err
}

// openBlob 驗證資料庫與磁碟狀態一致，並開啟 blob 檔案。
// 僅在儲存區掛載仍正常的情況下，才會把遺失或大小不符的 blob 標記為 missing。
// locked 表示呼叫端已持有 TryLock；未持鎖時，查詢與開檔之間可能剛好有上傳補好檔案，因此標記前會取得鎖並全部重查。
func (s *Server) openBlob(ctx context.Context, k blobstore.Key, locked bool) (*os.File, int64, error) {
	if err := s.checkStorage(); err != nil {
		return nil, 0, err
	}
	size, ok, err := s.hasBlob(ctx, k)
	if err != nil {
		return nil, 0, err
	}
	if !ok {
		return nil, 0, errBlobNotFound
	}
	f, err := s.blobs.Open(k)
	if errors.Is(err, fs.ErrNotExist) {
		if cerr := s.checkStorage(); cerr != nil {
			return nil, 0, cerr
		}
		if !locked {
			return s.reopenLocked(ctx, k)
		}
		slog.Error("blob file missing", "user_id", k.User, "hash", k.Hash)
		return nil, 0, s.markMissing(ctx, k)
	}
	if err != nil {
		if cerr := s.checkStorage(); cerr != nil {
			return nil, 0, cerr
		}
		return nil, 0, err
	}
	fi, err := f.Stat()
	if err != nil {
		f.Close()
		if cerr := s.checkStorage(); cerr != nil {
			return nil, 0, cerr
		}
		return nil, 0, err
	}
	if !fi.Mode().IsRegular() || fi.Size() != size {
		f.Close()
		if cerr := s.checkStorage(); cerr != nil {
			return nil, 0, cerr
		}
		if !locked {
			return s.reopenLocked(ctx, k)
		}
		slog.Error("blob file size mismatch", "user_id", k.User, "hash", k.Hash, "disk_size", fi.Size(), "db_size", size)
		return nil, 0, s.markMissing(ctx, k)
	}
	return f, size, nil
}

func (s *Server) reopenLocked(ctx context.Context, k blobstore.Key) (*os.File, int64, error) {
	unlock, ok := s.blobs.TryLock(k)
	if !ok {
		return nil, 0, errBlobNotFound // 正在上傳、清理或巡檢，由持鎖的一方決定標記
	}
	defer unlock()
	return s.openBlob(ctx, k, true)
}

// markMissing 標記遺失後，持有此檔案的 client 下次同步會補傳。呼叫端必須持有 TryLock。
func (s *Server) markMissing(ctx context.Context, k blobstore.Key) error {
	if _, err := s.db.Exec(ctx, `UPDATE blobs SET missing = true WHERE user_id = $1 AND hash = $2`, k.User, k.Hash); err != nil {
		return err
	}
	return errBlobNotFound
}

func setBlobHeaders(w http.ResponseWriter, hash string) {
	w.Header().Set("Cache-Control", "no-store, no-transform")
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("ETag", `"`+hash+`"`)
	w.Header().Set("Accept-Ranges", "bytes")
}

func (s *Server) headBlob(w http.ResponseWriter, r *request) error {
	hash, err := validHash(r)
	if err != nil {
		return err
	}
	k := blobstore.Key{User: r.userID, Hash: hash}
	f, size, err := s.openBlob(r.Context(), k, false)
	if errors.Is(err, errBlobNotFound) {
		w.Header().Set("Upload-Offset", strconv.FormatInt(s.blobs.Offset(k), 10))
		return errBlobNotFound
	}
	if err != nil {
		return err
	}
	f.Close()
	setBlobHeaders(w, hash)
	w.Header().Set("Content-Length", strconv.FormatInt(size, 10))
	w.WriteHeader(http.StatusOK)
	return nil
}

func parseNonNegInt64(s string) (int64, bool) {
	if s == "" {
		return 0, false
	}
	for i := range len(s) {
		if s[i] < '0' || s[i] > '9' {
			return 0, false
		}
	}
	v, err := strconv.ParseInt(s, 10, 64)
	return v, err == nil && v >= 0
}

// parseSingleByteRange 解析單一 bytes Range（不支援 multi-range，避免回應 multipart/byteranges）。
// ok 為 true 時表示可滿足的 [start, end]；unsatisfiable 為 true 時表示應回應 416；
// 兩者皆 false 表示忽略 Range 並回傳完整 200。
func parseSingleByteRange(header string, size int64) (start, end int64, ok, unsatisfiable bool) {
	if header == "" {
		return 0, 0, false, false
	}
	if len(header) < 6 || !strings.EqualFold(header[:6], "bytes=") {
		return 0, 0, false, false
	}
	spec := strings.TrimSpace(header[6:])
	if spec == "" || strings.Contains(spec, ",") {
		return 0, 0, false, false
	}
	startStr, endStr, found := strings.Cut(spec, "-")
	if !found {
		return 0, 0, false, false
	}
	startStr, endStr = strings.TrimSpace(startStr), strings.TrimSpace(endStr)
	switch {
	case startStr == "" && endStr == "":
		return 0, 0, false, false
	case startStr == "":
		suffix, valid := parseNonNegInt64(endStr)
		if !valid {
			return 0, 0, false, false
		}
		if size == 0 || suffix == 0 {
			return 0, 0, false, true
		}
		if suffix > size {
			suffix = size
		}
		return size - suffix, size - 1, true, false
	case endStr == "":
		s, valid := parseNonNegInt64(startStr)
		if !valid {
			return 0, 0, false, false
		}
		if s >= size {
			return 0, 0, false, true
		}
		return s, size - 1, true, false
	default:
		s, okS := parseNonNegInt64(startStr)
		e, okE := parseNonNegInt64(endStr)
		if !okS || !okE || s > e {
			return 0, 0, false, false
		}
		if s >= size {
			return 0, 0, false, true
		}
		if e >= size {
			e = size - 1
		}
		return s, e, true, false
	}
}

func (s *Server) getBlob(w http.ResponseWriter, r *request) error {
	hash, err := validHash(r)
	if err != nil {
		return err
	}
	k := blobstore.Key{User: r.userID, Hash: hash}
	f, size, err := s.openBlob(r.Context(), k, false)
	if err != nil {
		return err
	}
	defer f.Close()

	start, end, partial, unsatisfiable := parseSingleByteRange(r.Header.Get("Range"), size)
	if unsatisfiable {
		w.Header().Set("Content-Range", fmt.Sprintf("bytes */%d", size))
		w.Header().Set("Accept-Ranges", "bytes")
		w.Header().Set("ETag", `"`+hash+`"`)
		return fail(http.StatusRequestedRangeNotSatisfiable, "range_not_satisfiable", "請求的 Range 超出檔案大小")
	}

	// 讀取期限若在下載途中到期，net/http 會中斷連線
	_ = http.NewResponseController(w).SetReadDeadline(time.Time{})
	setBlobHeaders(w, hash)
	buf := make([]byte, 256*1024)
	if partial {
		if _, err := f.Seek(start, io.SeekStart); err != nil {
			return err
		}
		length := end - start + 1
		w.Header().Set("Content-Range", fmt.Sprintf("bytes %d-%d/%d", start, end, size))
		w.Header().Set("Content-Length", strconv.FormatInt(length, 10))
		w.WriteHeader(http.StatusPartialContent)
		_, _ = io.CopyBuffer(slowWriter{w, s.metrics}, io.LimitReader(f, length), buf)
		return nil
	}
	w.Header().Set("Content-Length", strconv.FormatInt(size, 10))
	w.WriteHeader(http.StatusOK)
	if size > 0 {
		_, _ = io.CopyBuffer(slowWriter{w, s.metrics}, io.LimitReader(f, size), buf)
	}
	return nil
}

// slowWriter 每次寫入都延長期限，只中斷停滯的下載。
type slowWriter struct {
	http.ResponseWriter
	metrics *metricsRegistry
}

func (w slowWriter) Write(b []byte) (int, error) {
	_ = http.NewResponseController(w.ResponseWriter).SetWriteDeadline(time.Now().Add(ioTimeout))
	n, err := w.ResponseWriter.Write(b)
	w.metrics.addBlobDownloadBytes(int64(n))
	return n, err
}

func (w slowWriter) Unwrap() http.ResponseWriter { return w.ResponseWriter }

type slowReader struct {
	io.Reader
	w          http.ResponseWriter
	onProgress func()
	lastExtend time.Time
}

func (r *slowReader) Read(b []byte) (int, error) {
	extendDeadlines(r.w)
	n, err := r.Reader.Read(b)
	if n > 0 && r.onProgress != nil && (r.lastExtend.IsZero() || time.Since(r.lastExtend) >= pendingExtendInterval) {
		r.lastExtend = time.Now()
		r.onProgress()
	}
	return n, err
}

// extendPendingSnapshots 延長等待此 blob 的 snapshot。固定依 ID 順序鎖定，否則會與其他上傳或封存互相死結。
func (s *Server) extendPendingSnapshots(ctx context.Context, k blobstore.Key) error {
	_, err := s.db.Exec(ctx, `WITH p AS (SELECT s.id FROM snapshots s WHERE s.user_id = $1 AND s.status = 'pending'
			AND EXISTS (SELECT 1 FROM snapshot_files f WHERE f.snapshot_id = s.id AND f.hash = $2) ORDER BY s.id FOR UPDATE)
		UPDATE snapshots s SET expires_at = GREATEST(coalesce(s.expires_at, now()), now() + $3::interval) FROM p WHERE s.id = p.id`,
		k.User, k.Hash, pendingTTL)
	return err
}

// uploadRange 解析這次上傳的範圍；沒有 Content-Range 時代表整個檔案。
func uploadRange(r *request) (start, total int64, whole bool, err error) {
	h := r.Header.Get("Content-Range")
	if h == "" {
		return 0, r.ContentLength, true, nil
	}
	m := contentRangeRE.FindStringSubmatch(h)
	if m == nil {
		return 0, 0, false, invalid("Content-Range 格式錯誤")
	}
	var end int64
	fmt.Sscan(m[1], &start)
	fmt.Sscan(m[2], &end)
	fmt.Sscan(m[3], &total)
	if end < start || end >= total || end-start+1 != r.ContentLength {
		return 0, 0, false, invalid("Content-Range 與內容長度不符")
	}
	return start, total, false, nil
}

func (s *Server) putBlob(w http.ResponseWriter, r *request) error {
	hash, err := validHash(r)
	if err != nil {
		return err
	}
	if r.ContentLength < 0 {
		return fail(411, "validation_error", "必須提供 Content-Length")
	}
	if r.ContentLength > s.cfg.MaxUploadBytes {
		return fail(413, "upload_too_large", "單次上傳不可超過 %d 位元組，請分段", s.cfg.MaxUploadBytes)
	}
	drainBody := &slowReader{Reader: r.Body, w: w}
	// 提前回應時仍讀完內容，否則 client 可能只看到連線中斷而收不到 Upload-Offset
	defer io.Copy(io.Discard, drainBody)

	start, total, whole, err := uploadRange(r)
	if err != nil {
		return err
	}
	if total > s.cfg.MaxBlobBytes {
		return fail(413, "blob_too_large", "單檔不可超過 %d 位元組", s.cfg.MaxBlobBytes)
	}
	if err := s.checkStorage(); err != nil {
		return err
	}
	k := blobstore.Key{User: r.userID, Hash: hash}
	unlock, ok := s.blobs.TryLock(k)
	if !ok {
		return fail(409, "upload_in_progress", "同一 blob 正在上傳")
	}
	var quotaRes *quotaReservation
	defer func() {
		// 先放開 TryLock 再釋放記憶體預留，避免觀察到 inFlight=0 時部分檔仍被鎖住而無法回收。
		unlock()
		quotaRes.release()
	}()
	f, _, err := s.openBlob(r.Context(), k, true)
	if err == nil {
		f.Close()
		// 既有 blob 命中（去重或重送完成段）也代表上傳流程有進度，延長等待它的 pending snapshot
		ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 10*time.Second)
		defer cancel()
		if dbErr := s.extendPendingSnapshots(ctx, k); dbErr != nil {
			slog.Error("extend pending snapshot", "error", dbErr)
		}
		return noContent(w)
	}
	if !errors.Is(err, errBlobNotFound) {
		return err
	}
	select {
	case s.uploads <- struct{}{}:
		defer func() { <-s.uploads }()
	default:
		return fail(503, "server_busy", "同時上傳數已滿，請稍後再試")
	}

	quotaRes, err = s.reserveBlobQuota(r.Context(), k, total)
	if err != nil {
		if errors.Is(err, errQuotaExceeded) {
			s.blobs.Discard(k)
		}
		return err
	}

	uploadBody := &slowReader{
		Reader: r.Body,
		w:      w,
		onProgress: func() {
			ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 5*time.Second)
			defer cancel()
			if dbErr := s.extendPendingSnapshots(ctx, k); dbErr != nil {
				slog.Error("extend pending snapshot during upload", "error", dbErr)
			}
		},
	}

	if start+r.ContentLength == total {
		// 這段收滿後檔案會先改名、才登記到 blobs。先記下待刪項目，登記前崩潰或失敗時由清理回收；
		// 登記成功會在同一個 transaction 移除它，期間持有 TryLock，清理不會碰到
		if _, err := s.db.Exec(r.Context(), `INSERT INTO blob_deletions (user_id, hash) VALUES ($1, $2) ON CONFLICT DO NOTHING`, k.User, k.Hash); err != nil {
			return err
		}
	}

	offset, done, err := s.blobs.Append(k, start, r.ContentLength, total, whole, uploadBody)
	var wrong *blobstore.OffsetError
	if !errors.As(err, &wrong) {
		s.metrics.addBlobUploadBytes(offset - start)
	}
	switch {
	case errors.As(err, &wrong):
		w.Header().Set("Upload-Offset", strconv.FormatInt(wrong.Offset, 10))
		return fail(409, "upload_offset_mismatch", "請從 %d 繼續上傳", wrong.Offset)
	case errors.Is(err, blobstore.ErrHashMismatch):
		return fail(400, "blob_hash_mismatch", "內容與 hash 不符")
	case errors.Is(err, blobstore.ErrNoSpace):
		slog.Error("storage full", "user_id", r.userID)
		s.reportStorageLowSpace("upload", r.userID)
		return fail(507, "storage_full", "NAS 剩餘空間不足")
	case errors.Is(err, blobstore.ErrUnavailable):
		slog.Error("storage unavailable", "error", err)
		s.reportStorageUnavailable("upload")
		return errStorageUnavailable
	}

	// 檔案已落盤或已有寫入進度；即使 client 斷線也要記錄，否則要等下次重傳才會補上
	ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 10*time.Second)
	defer cancel()
	if done {
		if dbErr := s.commitBlobWithQuota(ctx, k, total, quotaRes); dbErr != nil {
			if errors.Is(dbErr, errQuotaExceeded) {
				// 改名前已記下待刪項目（此處補寫防漏），交由 purgeBlobDeletionLocked 安全刪檔；
				// 若掛載中斷或刪檔暫時失敗，待刪記錄會保留，待清理任務安全回收，絕不留下無主孤兒檔
				if _, qErr := s.db.Exec(ctx, `INSERT INTO blob_deletions (user_id, hash) VALUES ($1, $2) ON CONFLICT DO NOTHING`, k.User, k.Hash); qErr != nil {
					slog.Error("queue quota-rejected blob deletion", "user_id", k.User, "hash", k.Hash, "error", qErr)
				} else if pErr := s.purgeBlobDeletionLocked(ctx, k); pErr != nil {
					slog.Error("purge quota-rejected blob", "user_id", k.User, "hash", k.Hash, "error", pErr)
				}
			}
			return dbErr
		}
	}
	// 有進展才延長等待此 blob 的 snapshot。不可與上一段同一個 transaction，否則會與建立 snapshot 互相死結
	if done || offset > start {
		if dbErr := s.extendPendingSnapshots(ctx, k); dbErr != nil {
			slog.Error("extend pending snapshot", "error", dbErr)
			if err == nil {
				return dbErr
			}
		}
	}
	if err != nil {
		return err
	}
	if done {
		return noContent(w)
	}
	w.Header().Set("Upload-Offset", strconv.FormatInt(offset, 10))
	w.WriteHeader(http.StatusAccepted)
	return nil
}

func (s *Server) getStorage(w http.ResponseWriter, r *request) error {
	out := struct {
		Status         string `json:"status"`
		UsedBytes      int64  `json:"usedBytes"`
		FreeBytes      int64  `json:"freeBytes"`
		TotalBytes     int64  `json:"totalBytes"`
		QuotaBytes     *int64 `json:"quotaBytes"`
		QuotaUsedBytes int64  `json:"quotaUsedBytes"`
	}{Status: "ok"}
	if err := s.db.QueryRow(r.Context(), `SELECT coalesce(sum(size), 0)::bigint FROM blobs WHERE user_id = $1 AND NOT missing`, r.userID).Scan(&out.UsedBytes); err != nil {
		return err
	}
	var err error
	if out.QuotaBytes, out.QuotaUsedBytes, err = s.userQuotaStatus(r.Context(), s.db, r.userID); err != nil {
		return err
	}
	if err := s.blobs.Check(); err != nil {
		out.Status = "unavailable"
		return writeJSON(w, 200, out)
	}
	if out.FreeBytes, out.TotalBytes, err = s.blobs.Space(); err != nil {
		return err
	}
	if low, err := s.blobs.LowSpace(0); err != nil {
		return err
	} else if low {
		out.Status = "low_space"
	}
	return writeJSON(w, 200, out)
}
