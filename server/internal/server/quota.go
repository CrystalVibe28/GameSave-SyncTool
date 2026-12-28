package server

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"math"
	"sync"

	"github.com/jackc/pgx/v5"

	"savehub/server/internal/blobstore"
)

var errQuotaExceeded = fail(403, "quota_exceeded", "已超過使用者儲存配額")

// UserQuota 表示指定使用者的儲存配額與目前已計入配額的去重容量。
type UserQuota struct {
	UserID         string
	Username       string
	QuotaBytes     *int64
	QuotaUsedBytes int64
}

// quotaTracker 追蹤每位使用者進行中的上傳預留量，防止並行上傳在落盤前同時通過配額檢查。
// 零值即可使用；不同使用者持有各自鎖，彼此隔離不互相阻塞。
type quotaTracker struct {
	mu    sync.Mutex
	users map[string]*userQuotaState
}

type userQuotaState struct {
	mu       sync.Mutex
	inFlight map[string]int64             // hash -> 這次上傳預計新增的位元組數
	holders  map[string]*quotaReservation // hash -> 目前持有該預留的物件
}

func (q *quotaTracker) user(userID string) *userQuotaState {
	q.mu.Lock()
	defer q.mu.Unlock()
	if q.users == nil {
		q.users = map[string]*userQuotaState{}
	}
	u, ok := q.users[userID]
	if !ok {
		u = &userQuotaState{inFlight: map[string]int64{}, holders: map[string]*quotaReservation{}}
		q.users[userID] = u
	}
	return u
}

func (u *userQuotaState) reservedOtherLocked(excludeHash string) int64 {
	var total int64
	for h, n := range u.inFlight {
		if h == excludeHash {
			continue
		}
		if total > math.MaxInt64-n {
			return math.MaxInt64
		}
		total += n
	}
	return total
}

// pendingOtherLocked 合併計算同使用者除 excludeHash 外所有其他 hash 的暫時配額佔用：
// 進行中的 hash 取預留量與磁碟 .part 實際大小的較大值（避免重複扣算），
// 閒置但尚未清理的 .part 則計入其實際大小。
func (u *userQuotaState) pendingOtherLocked(excludeHash string, partSizes map[string]int64) int64 {
	var total int64
	seen := make(map[string]struct{}, len(u.inFlight))
	for h, reserved := range u.inFlight {
		if h == excludeHash {
			continue
		}
		seen[h] = struct{}{}
		sz := reserved
		if ps := partSizes[h]; ps > sz {
			sz = ps
		}
		if total > math.MaxInt64-sz {
			return math.MaxInt64
		}
		total += sz
	}
	for h, ps := range partSizes {
		if h == excludeHash || ps <= 0 {
			continue
		}
		if _, ok := seen[h]; ok {
			continue
		}
		if total > math.MaxInt64-ps {
			return math.MaxInt64
		}
		total += ps
	}
	return total
}

func (q *quotaTracker) inFlightBytes(userID string) int64 {
	u := q.user(userID)
	u.mu.Lock()
	defer u.mu.Unlock()
	return u.reservedOtherLocked("")
}

type quotaReservation struct {
	user     *userQuotaState
	hash     string
	released bool
}

func (r *quotaReservation) releaseLocked() {
	if r == nil || r.released {
		return
	}
	r.released = true
	if holder, ok := r.user.holders[r.hash]; ok && holder != r {
		return
	}
	delete(r.user.inFlight, r.hash)
	delete(r.user.holders, r.hash)
}

func (r *quotaReservation) release() {
	if r == nil {
		return
	}
	r.user.mu.Lock()
	r.releaseLocked()
	r.user.mu.Unlock()
}

func exceedsQuota(quotaBytes *int64, usedBytes, inFlightBytes, delta int64) bool {
	if quotaBytes == nil || delta <= 0 {
		return false
	}
	if usedBytes > *quotaBytes {
		return true
	}
	remaining := *quotaBytes - usedBytes
	if inFlightBytes > remaining {
		return true
	}
	return delta > remaining-inFlightBytes
}

func blobQuotaDelta(total int64, existingSize *int64, existingMissing *bool) int64 {
	if total < 0 {
		total = 0
	}
	if existingSize == nil {
		return total
	}
	if existingMissing != nil && !*existingMissing {
		return 0
	}
	// 既有 missing = true 的 blob 記錄原大小已計入 quotaUsedBytes，修復不重複扣算。
	if total > *existingSize {
		return total - *existingSize
	}
	return 0
}

// excessPartSizes 針對 .tmp 中的部分檔扣除 blobs 已登記的既有大小（避免修復 missing blob 時重複計費），
// 並排除當前上傳自身的 excludeHash；僅保留實際額外佔用 > 0 的項目。
func excessPartSizes(excludeHash string, partSizes, registered map[string]int64) map[string]int64 {
	if len(partSizes) == 0 {
		return nil
	}
	out := make(map[string]int64, len(partSizes))
	for h, ps := range partSizes {
		if h == excludeHash || ps <= 0 {
			continue
		}
		if reg, ok := registered[h]; ok {
			if ps <= reg {
				continue
			}
			ps -= reg
		}
		out[h] = ps
	}
	if len(out) == 0 {
		return nil
	}
	return out
}

func (s *Server) effectivePartSizes(ctx context.Context, userID, excludeHash string) (map[string]int64, error) {
	partSizes, err := s.blobs.PartSizes(userID)
	if err != nil {
		if errors.Is(err, blobstore.ErrUnavailable) {
			return nil, errStorageUnavailable
		}
		return nil, err
	}
	hashes := make([]string, 0, len(partSizes))
	for h, ps := range partSizes {
		if h != excludeHash && ps > 0 {
			hashes = append(hashes, h)
		}
	}
	if len(hashes) == 0 {
		return nil, nil
	}
	rows, err := s.db.Query(ctx, `SELECT hash, size FROM blobs WHERE user_id = $1 AND hash = ANY($2)`, userID, hashes)
	if err != nil {
		return nil, err
	}
	type regBlob struct {
		Hash string
		Size int64
	}
	list, err := pgx.CollectRows(rows, pgx.RowToStructByPos[regBlob])
	if err != nil {
		return nil, err
	}
	registered := make(map[string]int64, len(list))
	for _, b := range list {
		registered[b.Hash] = b.Size
	}
	return excessPartSizes(excludeHash, partSizes, registered), nil
}

// userQuotaStatus 查詢使用者的儲存配額上限與計入配額的實際去重容量。
// 計入範圍包含該使用者在 blobs 表中的所有去重記錄（含現行版本、歷史版本、衝突版本、
// 軟刪除遊戲與 trashed snapshot 寬限期內的 blob、未過寬限期的無引用 blob，以及待修復的 missing blob）。
func (s *Server) userQuotaStatus(ctx context.Context, q querier, userID string) (quotaBytes *int64, quotaUsedBytes int64, err error) {
	err = q.QueryRow(ctx, `
		SELECT u.quota_bytes,
		       coalesce((SELECT sum(b.size) FROM blobs b WHERE b.user_id = u.id), 0)::bigint
		FROM users u
		WHERE u.id = $1`, userID).Scan(&quotaBytes, &quotaUsedBytes)
	return quotaBytes, quotaUsedBytes, err
}

// GetUserQuota 供本機管理指令查詢指定使用者的儲存配額與計入配額的去重容量。
func (s *Server) GetUserQuota(ctx context.Context, username string) (UserQuota, error) {
	var q UserQuota
	err := s.db.QueryRow(ctx, `
		SELECT u.id, u.username, u.quota_bytes,
		       coalesce((SELECT sum(b.size) FROM blobs b WHERE b.user_id = u.id), 0)::bigint
		FROM users u
		WHERE lower(u.username) = lower($1)`, username).
		Scan(&q.UserID, &q.Username, &q.QuotaBytes, &q.QuotaUsedBytes)
	if errors.Is(err, pgx.ErrNoRows) {
		return q, fmt.Errorf("找不到使用者 %q", username)
	}
	return q, err
}

// SetUserQuota 供本機管理指令設定指定使用者的儲存配額（bytes，不可為負數）。
func (s *Server) SetUserQuota(ctx context.Context, username string, quotaBytes int64) (UserQuota, error) {
	if quotaBytes < 0 {
		return UserQuota{}, errors.New("儲存配額不可為負數")
	}
	return s.updateUserQuota(ctx, username, &quotaBytes)
}

// ClearUserQuota 供本機管理指令解除指定使用者的儲存配額（設為無限制）。
func (s *Server) ClearUserQuota(ctx context.Context, username string) (UserQuota, error) {
	return s.updateUserQuota(ctx, username, nil)
}

func (s *Server) updateUserQuota(ctx context.Context, username string, quotaBytes *int64) (UserQuota, error) {
	var q UserQuota
	err := s.tx(ctx, func(tx pgx.Tx) error {
		err := tx.QueryRow(ctx, `
			UPDATE users SET quota_bytes = $2
			WHERE lower(username) = lower($1)
			RETURNING id, username, quota_bytes`, username, quotaBytes).
			Scan(&q.UserID, &q.Username, &q.QuotaBytes)
		if errors.Is(err, pgx.ErrNoRows) {
			return fmt.Errorf("找不到使用者 %q", username)
		}
		if err != nil {
			return err
		}
		return tx.QueryRow(ctx, `SELECT coalesce(sum(size), 0)::bigint FROM blobs WHERE user_id = $1`, q.UserID).
			Scan(&q.QuotaUsedBytes)
	})
	if err != nil {
		return q, err
	}
	if q.QuotaBytes == nil {
		slog.Info("audit", "event", "user_quota_cleared", "user_id", q.UserID)
	} else {
		slog.Info("audit", "event", "user_quota_updated", "user_id", q.UserID, "quota_bytes", *q.QuotaBytes)
	}
	return q, nil
}

// reserveBlobQuota 在寫入暫存檔前檢查並預留此次 blob 上傳所需的新增配額。
// 呼叫端必須持有 s.blobs.TryLock(k)，並在請求結束前呼叫回傳預留物件的 release()。
func (s *Server) reserveBlobQuota(ctx context.Context, k blobstore.Key, total int64) (*quotaReservation, error) {
	u := s.quota.user(k.User)
	u.mu.Lock()
	defer u.mu.Unlock()

	var quotaBytes *int64
	var usedBytes int64
	var existingSize *int64
	var existingMissing *bool
	err := s.db.QueryRow(ctx, `
		SELECT u.quota_bytes,
		       coalesce((SELECT sum(b.size) FROM blobs b WHERE b.user_id = u.id), 0)::bigint,
		       eb.size,
		       eb.missing
		FROM users u
		LEFT JOIN blobs eb ON eb.user_id = u.id AND eb.hash = $2
		WHERE u.id = $1`, k.User, k.Hash).Scan(&quotaBytes, &usedBytes, &existingSize, &existingMissing)
	if err != nil {
		return nil, err
	}

	delta := blobQuotaDelta(total, existingSize, existingMissing)
	if quotaBytes != nil && delta > 0 {
		partSizes, err := s.effectivePartSizes(ctx, k.User, k.Hash)
		if err != nil {
			return nil, err
		}
		inFlightOther := u.reservedOtherLocked(k.Hash)
		pendingOther := u.pendingOtherLocked(k.Hash, partSizes)
		if exceedsQuota(quotaBytes, usedBytes, pendingOther, delta) {
			if pendingOther > inFlightOther && !exceedsQuota(quotaBytes, usedBytes, inFlightOther, delta) {
				evictable := make([]string, 0, len(partSizes))
				for h := range partSizes {
					evictable = append(evictable, h)
				}
				if _, err := s.blobs.EvictIdlePartialHashes(k.User, evictable); err != nil {
					if errors.Is(err, blobstore.ErrUnavailable) {
						return nil, errStorageUnavailable
					}
					return nil, err
				}
				partSizes, err = s.effectivePartSizes(ctx, k.User, k.Hash)
				if err != nil {
					return nil, err
				}
				pendingOther = u.pendingOtherLocked(k.Hash, partSizes)
			}
			if exceedsQuota(quotaBytes, usedBytes, pendingOther, delta) {
				return nil, errQuotaExceeded
			}
		}
	}
	res := &quotaReservation{user: u, hash: k.Hash}
	if delta > 0 {
		if u.holders == nil {
			u.holders = map[string]*quotaReservation{}
		}
		u.inFlight[k.Hash] = delta
		u.holders[k.Hash] = res
	} else {
		res.released = true
	}
	return res, nil
}

// commitBlobWithQuota 在同一把 per-user 配額鎖與 users FOR NO KEY UPDATE 交易內複驗配額、
// 原子登記 blobs（重設 missing 與 unreferenced_since）、清除 blob_deletions，並釋放進行中預留，
// 消除重複扣算與並發超額視窗。
func (s *Server) commitBlobWithQuota(ctx context.Context, k blobstore.Key, total int64, res *quotaReservation) error {
	u := s.quota.user(k.User)
	u.mu.Lock()
	defer u.mu.Unlock()

	err := s.tx(ctx, func(tx pgx.Tx) error {
		var quotaBytes *int64
		if err := tx.QueryRow(ctx, `SELECT quota_bytes FROM users WHERE id = $1 FOR NO KEY UPDATE`, k.User).Scan(&quotaBytes); err != nil {
			return err
		}
		var usedBytes int64
		var existingSize *int64
		var existingMissing *bool
		if err := tx.QueryRow(ctx, `
			SELECT coalesce((SELECT sum(b.size) FROM blobs b WHERE b.user_id = u.id), 0)::bigint,
			       eb.size,
			       eb.missing
			FROM users u
			LEFT JOIN blobs eb ON eb.user_id = u.id AND eb.hash = $2
			WHERE u.id = $1`, k.User, k.Hash).
			Scan(&usedBytes, &existingSize, &existingMissing); err != nil {
			return err
		}
		delta := blobQuotaDelta(total, existingSize, existingMissing)
		if exceedsQuota(quotaBytes, usedBytes, 0, delta) {
			return errQuotaExceeded
		}
		if _, err := tx.Exec(ctx, `INSERT INTO blobs (user_id, hash, size, missing, unreferenced_since)
			VALUES ($1, $2, $3, false, NULL)
			ON CONFLICT (user_id, hash) DO UPDATE
				SET size = excluded.size, missing = false, unreferenced_since = NULL`, k.User, k.Hash, total); err != nil {
			return err
		}
		// 清除上傳前記下的（或先前 GC 殘留的）待刪記錄，避免新檔案被回收
		_, err := tx.Exec(ctx, `DELETE FROM blob_deletions WHERE user_id = $1 AND hash = $2`, k.User, k.Hash)
		return err
	})
	res.releaseLocked()
	return err
}

func collectSnapshotBlobSizes(targets []snapshotTarget) ([]string, map[string]int64) {
	hashes := make([]string, 0)
	sizes := make(map[string]int64)
	for _, t := range targets {
		for _, e := range t.Entries {
			if prev, ok := sizes[e.Hash]; !ok {
				hashes = append(hashes, e.Hash)
				sizes[e.Hash] = e.Size
			} else if e.Size > prev {
				sizes[e.Hash] = e.Size
			}
		}
	}
	return hashes, sizes
}

// checkSnapshotQuota 在建立 pending snapshot 前預檢所有去重新增 blob 是否會超過配額。
// 已存在於 blobs 的 hash（含 missing = true 待修復）不重複扣算；新增為 0 時直接放行。
// 預檢僅依交易內已入庫的 usedBytes 判斷，不加計可能過期的記憶體 inFlight（也不取得 u.mu），
// 避免與 DB 連線池互等，或因其他上傳於等待鎖期間完成而重複扣算誤回 403；並發上傳由 PUT 預留與提交複驗把關。
func (s *Server) checkSnapshotQuota(ctx context.Context, tx pgx.Tx, userID string, targets []snapshotTarget) error {
	hashes, sizes := collectSnapshotBlobSizes(targets)
	if len(hashes) == 0 {
		return nil
	}

	quotaBytes, usedBytes, err := s.userQuotaStatus(ctx, tx, userID)
	if err != nil {
		return err
	}
	if quotaBytes == nil {
		return nil
	}

	rows, err := tx.Query(ctx, `SELECT hash, size, missing FROM blobs WHERE user_id = $1 AND hash = ANY($2)`, userID, hashes)
	if err != nil {
		return err
	}
	type existingBlob struct {
		Hash    string
		Size    int64
		Missing bool
	}
	existing, err := pgx.CollectRows(rows, pgx.RowToStructByPos[existingBlob])
	if err != nil {
		return err
	}
	existingMap := make(map[string]existingBlob, len(existing))
	for _, b := range existing {
		existingMap[b.Hash] = b
	}

	var needed int64
	for _, h := range hashes {
		sz := sizes[h]
		if eb, ok := existingMap[h]; ok {
			if eb.Missing && sz > eb.Size {
				diff := sz - eb.Size
				if needed > math.MaxInt64-diff {
					return errQuotaExceeded
				}
				needed += diff
			}
			continue
		}
		if needed > math.MaxInt64-sz {
			return errQuotaExceeded
		}
		needed += sz
	}
	if needed == 0 {
		return nil
	}
	if exceedsQuota(quotaBytes, usedBytes, 0, needed) {
		return errQuotaExceeded
	}
	return nil
}
