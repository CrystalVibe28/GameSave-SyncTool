package server

import (
	"context"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"log/slog"
	"net/http"
	"regexp"
	"strconv"
	"time"

	"github.com/jackc/pgx/v5"

	"savehub/server/internal/blobstore"
)

var (
	errBlobNotFound       = fail(404, "blob_not_found", "blob 不存在")
	errStorageUnavailable = fail(503, "storage_unavailable", "儲存區無法使用，請檢查 NAS 是否已掛載")
	contentRangeRE        = regexp.MustCompile(`^bytes (\d{1,18})-(\d{1,18})/(\d{1,18})$`)
)

func (s *Server) checkStorage() error {
	if err := s.blobs.Check(); err != nil {
		slog.Error("storage unavailable", "error", err)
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

func (s *Server) headBlob(w http.ResponseWriter, r *request) error {
	hash, err := validHash(r)
	if err != nil {
		return err
	}
	if err := s.checkStorage(); err != nil {
		return err
	}
	k := blobstore.Key{User: r.userID, Hash: hash}
	size, ok, err := s.hasBlob(r.Context(), k)
	if err != nil {
		return err
	}
	if !ok {
		w.Header().Set("Upload-Offset", strconv.FormatInt(s.blobs.Offset(k), 10))
		return errBlobNotFound
	}
	w.Header().Set("Content-Length", strconv.FormatInt(size, 10))
	w.WriteHeader(200)
	return nil
}

func (s *Server) getBlob(w http.ResponseWriter, r *request) error {
	hash, err := validHash(r)
	if err != nil {
		return err
	}
	if err := s.checkStorage(); err != nil {
		return err
	}
	k := blobstore.Key{User: r.userID, Hash: hash}
	if _, ok, err := s.hasBlob(r.Context(), k); err != nil {
		return err
	} else if !ok {
		return errBlobNotFound
	}
	f, err := s.blobs.Open(k)
	if errors.Is(err, fs.ErrNotExist) {
		// 標記遺失後，持有此檔案的 client 下次同步會補傳
		slog.Error("blob file missing", "user_id", k.User, "hash", k.Hash)
		if _, err := s.db.Exec(r.Context(), `UPDATE blobs SET missing = true WHERE user_id = $1 AND hash = $2`, k.User, k.Hash); err != nil {
			return err
		}
		return errBlobNotFound
	}
	if err != nil {
		return err
	}
	defer f.Close()
	// 讀取期限若在下載途中到期，net/http 會中斷連線
	_ = http.NewResponseController(w).SetReadDeadline(time.Time{})
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("ETag", `"`+hash+`"`)
	http.ServeContent(slowWriter{w}, r.Request, "", time.Time{}, f)
	return nil
}

// slowWriter 每次寫入都延長期限，只中斷停滯的下載。
type slowWriter struct{ http.ResponseWriter }

func (w slowWriter) Write(b []byte) (int, error) {
	_ = http.NewResponseController(w.ResponseWriter).SetWriteDeadline(time.Now().Add(ioTimeout))
	return w.ResponseWriter.Write(b)
}

type slowReader struct {
	io.Reader
	w http.ResponseWriter
}

func (r slowReader) Read(b []byte) (int, error) {
	extendDeadlines(r.w)
	return r.Reader.Read(b)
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
	body := slowReader{r.Body, w}
	// 提前回應時仍讀完內容，否則 client 可能只看到連線中斷而收不到 Upload-Offset
	defer io.Copy(io.Discard, body)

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
	defer unlock()
	if _, ok, err := s.hasBlob(r.Context(), k); err != nil {
		return err
	} else if ok {
		return noContent(w)
	}
	select {
	case s.uploads <- struct{}{}:
		defer func() { <-s.uploads }()
	default:
		return fail(503, "server_busy", "同時上傳數已滿，請稍後再試")
	}

	quotaRes, err := s.reserveBlobQuota(r.Context(), k, total)
	if err != nil {
		if errors.Is(err, errQuotaExceeded) {
			s.blobs.Discard(k)
		}
		return err
	}
	defer quotaRes.release()

	offset, done, err := s.blobs.Append(k, start, r.ContentLength, total, whole, body)
	var wrong *blobstore.OffsetError
	switch {
	case errors.As(err, &wrong):
		w.Header().Set("Upload-Offset", strconv.FormatInt(wrong.Offset, 10))
		return fail(409, "upload_offset_mismatch", "請從 %d 繼續上傳", wrong.Offset)
	case errors.Is(err, blobstore.ErrHashMismatch):
		return fail(400, "blob_hash_mismatch", "內容與 hash 不符")
	case errors.Is(err, blobstore.ErrNoSpace):
		slog.Error("storage full", "user_id", r.userID)
		return fail(507, "storage_full", "NAS 剩餘空間不足")
	}

	// 檔案已落盤；即使 client 斷線也要記錄，否則要等下次重傳才會補上
	ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 10*time.Second)
	defer cancel()
	if done {
		if err := s.commitBlobWithQuota(ctx, k, total, quotaRes); err != nil {
			if errors.Is(err, errQuotaExceeded) {
				_ = s.blobs.Remove(k)
			}
			return err
		}
	}
	// 有進展就延長等待此 blob 的 snapshot。不可與上一句同一個 transaction，否則會與建立 snapshot 互相死結
	if _, dbErr := s.db.Exec(ctx, `UPDATE snapshots s SET expires_at = $3 WHERE s.user_id = $1 AND s.status = 'pending'
		AND EXISTS (SELECT 1 FROM snapshot_files f WHERE f.snapshot_id = s.id AND f.hash = $2)`, k.User, k.Hash, time.Now().Add(pendingTTL)); dbErr != nil {
		slog.Error("extend pending snapshot", "error", dbErr)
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
