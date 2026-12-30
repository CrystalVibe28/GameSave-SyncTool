package server

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"log/slog"
	"net/http"
	"regexp"
	"slices"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
)

const (
	pendingTTL = 24 * time.Hour
	maxFiles   = 20000
)

var (
	errSnapshotNotFound = fail(404, "snapshot_not_found", "Snapshot 不存在")
	errLatestChanged    = fail(409, "latest_changed", "最新版已改變，請重新確認後再操作")
	errBlobsMissing     = fail(400, "snapshot_blobs_missing", "仍有 blob 未上傳或已遺失")
	hashRE              = regexp.MustCompile(`^[0-9a-f]{64}$`)
)

type summary struct {
	ID                   string     `json:"id"`
	GameID               string     `json:"gameId"`
	DeviceID             string     `json:"deviceId"`
	DeviceName           string     `json:"deviceName"`
	BaseSnapshotID       *string    `json:"baseSnapshotId"`
	SourceSnapshotID     *string    `json:"sourceSnapshotId"`
	Status               string     `json:"status"`
	Pinned               bool       `json:"pinned"`
	FileCount            int        `json:"fileCount"`
	TotalBytes           int64      `json:"totalBytes"`
	LatestFileModifiedAt *time.Time `json:"latestFileModifiedAt"`
	CreatedAt            time.Time  `json:"createdAt"`
	CompletedAt          *time.Time `json:"completedAt"`
	PurgeAt              *time.Time `json:"purgeAt"`
	TargetKeys           []string   `json:"-"`
	Note                 string     `json:"note"`
	Archived             bool       `json:"-"`
}

type fileEntry struct {
	Path       string    `json:"path"`
	Hash       string    `json:"hash"`
	Size       int64     `json:"size"`
	ModifiedAt time.Time `json:"modifiedAt"`
}

type manifestEntry struct {
	TargetKey string `json:"targetKey"`
	fileEntry
}

type snapshot struct {
	summary
	TargetKeys []string `json:"targetKeys"`
	Manifest   struct {
		Entries []manifestEntry `json:"entries"`
	} `json:"manifest"`
}

// rescued 是衝突解決後落選、但被釘選保留的版本。對外視為一般歷史版本；
// 資料庫仍存 conflicted，重送的 create 與 complete 才能得到原本的衝突，而不會誤以為上傳成功。
const rescued = `(s.status = 'conflicted' AND s.pinned AND NOT EXISTS (
	SELECT 1 FROM conflicts c WHERE c.local_snapshot_id = s.id AND c.resolved_at IS NULL))`

func (s *Server) summaries(ctx context.Context, q querier, tail string, args ...any) ([]summary, error) {
	list, err := collect[summary](ctx, q, `
		SELECT s.id, s.game_id, s.device_id, d.name, s.base_snapshot_id, s.source_snapshot_id,
			CASE WHEN `+rescued+` THEN 'completed' ELSE s.status END, s.pinned,
			f.n, f.bytes, f.modified, s.created_at, s.completed_at, s.deleted_at, s.target_keys
			, s.note, EXISTS (SELECT 1 FROM games g WHERE g.id = s.game_id AND g.archived_at IS NOT NULL)
		FROM snapshots s JOIN devices d ON d.id = s.device_id
		CROSS JOIN LATERAL (SELECT count(*)::int n, coalesce(sum(size), 0)::bigint bytes, max(modified_at) modified
			FROM snapshot_files WHERE snapshot_id = s.id) f `+tail, args...)
	for i := range list {
		if list[i].Archived {
			list[i].PurgeAt = nil // 封存期間不清除
		}
		if list[i].PurgeAt != nil {
			t := list[i].PurgeAt.AddDate(0, 0, s.cfg.GraceDays)
			list[i].PurgeAt = &t
		}
	}
	return list, err
}

func (s *Server) loadSnapshot(ctx context.Context, id string) (snapshot, error) {
	var out snapshot
	list, err := s.summaries(ctx, s.db, `WHERE s.id = $1`, id)
	if err != nil {
		return out, err
	}
	if len(list) == 0 {
		return out, errSnapshotNotFound
	}
	out.summary, out.TargetKeys = list[0], list[0].TargetKeys
	out.Manifest.Entries, err = collect[manifestEntry](ctx, s.db, `SELECT target_key, path, hash, size, modified_at
		FROM snapshot_files WHERE snapshot_id = $1 ORDER BY target_key, path`, id)
	return out, err
}

func (s *Server) writeSnapshot(w http.ResponseWriter, r *request, id string) error {
	out, err := s.loadSnapshot(r.Context(), id)
	if err != nil {
		return err
	}
	return writeJSON(w, 200, out)
}

func (s *Server) getLatest(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	var latest *string
	err = s.db.QueryRow(r.Context(), `SELECT latest_snapshot_id FROM games WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL`, id, r.userID).Scan(&latest)
	if errors.Is(err, pgx.ErrNoRows) {
		return errGameNotFound
	}
	if err != nil {
		return err
	}
	if latest == nil {
		return fail(404, "snapshot_not_found", "尚無任何版本")
	}
	return s.writeSnapshot(w, r, *latest)
}

func (s *Server) getSnapshot(w http.ResponseWriter, r *request) error {
	id, _, err := s.ownSnapshot(r)
	if err != nil {
		return err
	}
	return s.writeSnapshot(w, r, id)
}

// ownSnapshot 確認路徑中的 snapshot 屬於目前使用者且遊戲未刪除。
func (s *Server) ownSnapshot(r *request) (id, gameID string, err error) {
	if id, err = r.pathID("snapshotId", errSnapshotNotFound); err != nil {
		return
	}
	err = s.db.QueryRow(r.Context(), `SELECT g.id FROM snapshots s JOIN games g ON g.id = s.game_id
		WHERE s.id = $1 AND s.user_id = $2 AND g.deleted_at IS NULL`, id, r.userID).Scan(&gameID)
	if errors.Is(err, pgx.ErrNoRows) {
		err = errSnapshotNotFound
	}
	return
}

func (s *Server) listSnapshots(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	p, err := r.page()
	if err != nil {
		return err
	}
	where := `WHERE s.game_id = $1 AND `
	switch r.URL.Query().Get("status") {
	case "", "completed":
		where += `(s.status = 'completed' OR ` + rescued + `) AND s.deleted_at IS NULL`
	case "conflicted":
		where += `s.status = 'conflicted' AND NOT ` + rescued + ` AND s.deleted_at IS NULL`
	case "trashed":
		where += `s.deleted_at IS NOT NULL`
	default:
		return invalid("status 必須為 completed、conflicted 或 trashed")
	}
	ctx := r.Context()
	var total int
	err = s.db.QueryRow(ctx, `SELECT (SELECT count(*) FROM snapshots s `+where+`) FROM games g
		WHERE g.id = $1 AND g.user_id = $2 AND g.deleted_at IS NULL`, id, r.userID).Scan(&total)
	if errors.Is(err, pgx.ErrNoRows) {
		return errGameNotFound
	}
	if err != nil {
		return err
	}
	list, err := s.summaries(ctx, s.db, where+` ORDER BY s.seq DESC LIMIT $2 OFFSET $3`, id, p.PerPage, p.offset())
	if err != nil {
		return err
	}
	return writeJSON(w, 200, map[string]any{"snapshots": list, "meta": p.withTotal(total)})
}

// ── 建立 ──

type snapshotTarget struct {
	Key          string
	Entries      []fileEntry
	ConfirmEmpty bool
}

type createRequest struct {
	OperationID string
	// RawMessage 才能分辨明確的 null 與漏填；漏填若當成 null 會繞過衝突判斷
	BaseSnapshotID json.RawMessage
	ConfigVersion  int
	Targets        []snapshotTarget
}

type createResponse struct {
	SnapshotID        string   `json:"snapshotId"`
	Status            string   `json:"status"`
	MissingBlobHashes []string `json:"missingBlobHashes"`
	MaxUploadBytes    int64    `json:"maxUploadBytes"`
}

func (in *createRequest) validate() (base *string, err error) {
	if in.OperationID, err = parseUUID("operationId", in.OperationID); err != nil {
		return nil, err
	}
	if in.BaseSnapshotID == nil {
		return nil, invalid("缺少 baseSnapshotId；從未同步過請明確傳入 null")
	}
	if err := json.Unmarshal(in.BaseSnapshotID, &base); err != nil {
		return nil, invalid("baseSnapshotId 必須是 UUID 或 null")
	}
	if base != nil {
		if *base, err = parseUUID("baseSnapshotId", *base); err != nil {
			return nil, err
		}
	}
	files := 0
	for _, t := range in.Targets {
		if t.Entries == nil {
			return nil, invalid("目標 %s 缺少 entries", t.Key)
		}
		files += len(t.Entries)
		for _, e := range t.Entries {
			if !hashRE.MatchString(e.Hash) || e.Size < 0 {
				return nil, invalid("檔案 %q 的 hash 或 size 無效", e.Path)
			}
			if y := e.ModifiedAt.Year(); y < 1900 || y > 9999 {
				return nil, invalid("檔案 %q 的 modifiedAt 無效", e.Path)
			}
		}
		slices.SortFunc(t.Entries, func(a, b fileEntry) int { return strings.Compare(a.Path, b.Path) })
	}
	if files > maxFiles {
		return nil, invalid("檔案數超過上限 %d", maxFiles)
	}
	slices.SortFunc(in.Targets, func(a, b snapshotTarget) int { return strings.Compare(a.Key, b.Key) })
	return base, nil
}

func (s *Server) createSnapshot(w http.ResponseWriter, r *request) error {
	gameID, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	var in createRequest
	if err := readJSON(w, r, maxSnapshotReq, &in); err != nil {
		return err
	}
	base, err := in.validate()
	if err != nil {
		return err
	}
	canonical, err := json.Marshal(in)
	if err != nil {
		return err
	}
	digest := sha256.Sum256(canonical)

	ctx := r.Context()
	status := 200
	out := createResponse{MaxUploadBytes: s.cfg.MaxUploadBytes, MissingBlobHashes: []string{}}
	err = s.tx(ctx, func(tx pgx.Tx) error {
		g, err := lockGame(ctx, tx, r.userID, gameID)
		if err != nil {
			return err
		}

		// 遊戲鎖擋不住同一裝置對另一款遊戲重用 operationId，而兩張表的唯一約束互不相干。
		// 固定先鎖遊戲再取此鎖，之後不再鎖其他遊戲，因此不會死結；必須是獨立的一句，才看得到等待期間提交的結果
		if _, err := tx.Exec(ctx, `SELECT pg_advisory_xact_lock(hashtext($1), hashtext($2))`, r.deviceID, in.OperationID); err != nil {
			return err
		}
		// 重送：回傳原本的結果，即使最新版之後又推進
		var prevHash []byte
		var prevGame string
		err = tx.QueryRow(ctx, `SELECT id, game_id, status, request_hash FROM snapshots WHERE device_id = $1 AND operation_id = $2
			UNION ALL SELECT snapshot_id, game_id, 'completed', request_hash FROM unchanged_operations WHERE device_id = $1 AND operation_id = $2`,
			r.deviceID, in.OperationID).Scan(&out.SnapshotID, &prevGame, &out.Status, &prevHash)
		if err == nil {
			if prevGame != gameID || !slices.Equal(prevHash, digest[:]) {
				return fail(409, "operation_id_reused", "相同的 operationId 已用於不同內容")
			}
			if out.Status == "pending" {
				out.MissingBlobHashes, err = missingBlobs(ctx, tx, r.userID, out.SnapshotID)
			}
			return err
		}
		if !errors.Is(err, pgx.ErrNoRows) {
			return err
		}

		var conflictID string
		err = tx.QueryRow(ctx, `SELECT id FROM conflicts WHERE game_id = $1 AND device_id = $2 AND resolved_at IS NULL`, gameID, r.deviceID).Scan(&conflictID)
		if err == nil {
			e := fail(409, "conflict_open", "此裝置在此遊戲有未解決的衝突")
			e.conflictID = conflictID
			return e
		}
		if !errors.Is(err, pgx.ErrNoRows) {
			return err
		}
		if in.ConfigVersion != g.configVersion {
			return fail(409, "config_outdated", "同步目標設定已改變（目前為 %d），請重新取得後再掃描", g.configVersion)
		}
		if err := checkBase(ctx, tx, r.userID, gameID, base); err != nil {
			return err
		}
		same, missing, err := checkTargets(ctx, tx, gameID, r.deviceID, g.latest, in.Targets)
		if err != nil {
			return err
		}
		// 新操作即使沿用最新版，也取代此裝置先前的上傳。重送已在上方返回，後續失敗則一併回滾。
		if _, err := tx.Exec(ctx, `UPDATE snapshots SET status = 'failed' WHERE game_id = $1 AND device_id = $2 AND status = 'pending'`, gameID, r.deviceID); err != nil {
			return err
		}
		if same && !missing {
			out.SnapshotID, out.Status = *g.latest, "completed"
			if _, err := tx.Exec(ctx, `INSERT INTO unchanged_operations (device_id, operation_id, game_id, request_hash, snapshot_id)
				VALUES ($1, $2, $3, $4, $5)`, r.deviceID, in.OperationID, gameID, digest[:], *g.latest); err != nil {
				return err
			}
			return linkBindings(ctx, tx, gameID, r.deviceID)
		}
		if same {
			// 只為補傳遺失的 blob：裝置內容就是最新版，舊 base 不該讓修復變成衝突
			base = g.latest
		}
		if err := s.checkSnapshotQuota(ctx, tx, r.userID, in.Targets); err != nil {
			return err
		}

		keys := []string{}
		var rows [][]any
		for _, t := range in.Targets {
			keys = append(keys, t.Key)
		}
		status, out.Status = 201, "pending"
		err = tx.QueryRow(ctx, `INSERT INTO snapshots (user_id, game_id, device_id, base_snapshot_id, operation_id, request_hash, status, target_keys, expires_at, binding_revisions, target_ids)
			SELECT $1, $2, $3, $4, $5, $6, 'pending', $7, $8, array_agg(b.revision), array_agg(t.id)
			FROM target_bindings b JOIN sync_targets t ON t.id = b.target_id WHERE t.game_id = $2 AND b.device_id = $3 RETURNING id`,
			r.userID, gameID, r.deviceID, base, in.OperationID, digest[:], keys, time.Now().Add(pendingTTL)).Scan(&out.SnapshotID)
		if err != nil {
			return err
		}
		var id [16]byte
		if err := tx.QueryRow(ctx, `SELECT $1::uuid`, out.SnapshotID).Scan(&id); err != nil {
			return err
		}
		for _, t := range in.Targets {
			for _, e := range t.Entries {
				rows = append(rows, []any{id, t.Key, e.Path, e.Hash, e.Size, e.ModifiedAt})
			}
		}
		if _, err := tx.CopyFrom(ctx, pgx.Identifier{"snapshot_files"},
			[]string{"snapshot_id", "target_key", "path", "hash", "size", "modified_at"}, pgx.CopyFromRows(rows)); err != nil {
			return err
		}
		// 必須先寫入引用再鎖定 blob：清理程序拿到鎖之後會重新檢查引用
		if _, err := tx.Exec(ctx, `SELECT 1 FROM blobs WHERE user_id = $1 AND hash IN (SELECT hash FROM snapshot_files WHERE snapshot_id = $2)
			ORDER BY hash FOR UPDATE`, r.userID, out.SnapshotID); err != nil {
			return err
		}
		if _, err := tx.Exec(ctx, `UPDATE blobs SET unreferenced_since = NULL WHERE user_id = $1 AND unreferenced_since IS NOT NULL
			AND hash IN (SELECT hash FROM snapshot_files WHERE snapshot_id = $2)`, r.userID, out.SnapshotID); err != nil {
			return err
		}
		out.MissingBlobHashes, err = missingBlobs(ctx, tx, r.userID, out.SnapshotID)
		return err
	})
	if err != nil {
		return err
	}
	if status == 201 {
		s.recordSnapshotCreated(r, gameID, out.SnapshotID)
	}
	return writeJSON(w, status, out)
}

func missingBlobs(ctx context.Context, tx pgx.Tx, userID, snapshotID string) ([]string, error) {
	rows, err := tx.Query(ctx, `SELECT DISTINCT f.hash FROM snapshot_files f
		LEFT JOIN blobs b ON b.user_id = $1 AND b.hash = f.hash AND NOT b.missing
		WHERE f.snapshot_id = $2 AND b.hash IS NULL ORDER BY f.hash`, userID, snapshotID)
	if err != nil {
		return nil, err
	}
	list, err := pgx.CollectRows(rows, pgx.RowTo[string])
	if list == nil {
		list = []string{}
	}
	return list, err
}

// checkBase 只拒絕明顯用錯的 base；已被清除的 base 是合法的，之後會進入衝突。
func checkBase(ctx context.Context, tx pgx.Tx, userID, gameID string, base *string) error {
	if base == nil {
		return nil
	}
	var baseGame, status string
	err := tx.QueryRow(ctx, `SELECT game_id, status FROM snapshots WHERE id = $1 AND user_id = $2`, *base, userID).Scan(&baseGame, &status)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil
	}
	if err != nil {
		return err
	}
	if baseGame != gameID || status != "completed" {
		return invalid("baseSnapshotId 必須是此遊戲已完成的版本")
	}
	return nil
}

// checkTargets 驗證提交的目標，並回報內容是否與最新版相同，以及這些目標在最新版中是否有遺失的 blob。
func checkTargets(ctx context.Context, tx pgx.Tx, gameID, deviceID string, latest *string, targets []snapshotTarget) (same, missing bool, err error) {
	type bound struct {
		Key, Kind string
		Linked    bool
	}
	list, err := collect[bound](ctx, tx, `SELECT t.key, t.kind, b.linked FROM sync_targets t
		JOIN target_bindings b ON b.target_id = t.id AND b.device_id = $2 WHERE t.game_id = $1 ORDER BY t.key COLLATE "C"`, gameID, deviceID)
	if err != nil {
		return false, false, err
	}
	if len(list) == 0 {
		return false, false, invalid("此裝置尚未綁定任何同步目標")
	}
	if !slices.EqualFunc(list, targets, func(b bound, t snapshotTarget) bool { return b.Key == t.Key }) {
		return false, false, invalid("targets 必須剛好是此裝置所有已綁定的目標")
	}

	type remoteFile struct {
		Key, Path, Hash string
		Missing         bool
	}
	files, err := collect[remoteFile](ctx, tx, `SELECT f.target_key, f.path, f.hash, b.hash IS NULL
		FROM snapshot_files f JOIN snapshots s ON s.id = f.snapshot_id
		JOIN sync_targets t ON t.game_id = s.game_id AND t.key = f.target_key AND (t.kind = 'file') = (f.path = '.')
		LEFT JOIN blobs b ON b.user_id = s.user_id AND b.hash = f.hash AND NOT b.missing
		WHERE f.snapshot_id = $1`, latest)
	if err != nil {
		return false, false, err
	}
	remote := map[string]map[string]string{}
	lost := map[string]bool{}
	for _, f := range files {
		if remote[f.Key] == nil {
			remote[f.Key] = map[string]string{}
		}
		remote[f.Key][f.Path] = f.Hash
		lost[f.Key] = lost[f.Key] || f.Missing
	}

	same = latest != nil
	for i, t := range targets {
		if err := checkEntries(list[i].Kind, t.Entries); err != nil {
			return false, false, err
		}
		theirs := remote[t.Key]
		equal := len(theirs) == len(t.Entries)
		for _, e := range t.Entries {
			equal = equal && theirs[e.Path] == e.Hash
		}
		if !equal && len(theirs) > 0 {
			if !list[i].Linked {
				return false, false, fail(409, "target_link_required", "目標 %s 在遠端已有不同內容，請先選擇要保留哪一邊", t.Key)
			}
			if len(t.Entries) == 0 && !t.ConfirmEmpty {
				return false, false, fail(409, "empty_target_unconfirmed", "目標 %s 將被清空，請確認後再送出", t.Key)
			}
		}
		same = same && equal
		// 只看提交的目標；其他目標的檔案這台裝置無法補傳
		missing = missing || lost[t.Key]
	}
	return same, missing, nil
}

// linkBindings 在裝置目前所有綁定的內容都等於最新版時，標記它們已連結。
func linkBindings(ctx context.Context, tx pgx.Tx, gameID, deviceID string) error {
	_, err := tx.Exec(ctx, `UPDATE target_bindings b SET linked = true FROM sync_targets t
		WHERE t.id = b.target_id AND t.game_id = $1 AND b.device_id = $2 AND NOT b.linked`, gameID, deviceID)
	return err
}

// ── 完成、放棄 ──

func (s *Server) completeSnapshot(w http.ResponseWriter, r *request) error {
	id, gameID, err := s.ownSnapshot(r)
	if err != nil {
		return err
	}
	ctx := r.Context()
	var conflictID string
	var trashed []deletedSnapshot
	err = s.tx(ctx, func(tx pgx.Tx) error {
		g, err := lockGame(ctx, tx, r.userID, gameID)
		if err != nil {
			return err
		}
		var status, deviceID string
		var base *string
		err = tx.QueryRow(ctx, `SELECT status, device_id, base_snapshot_id FROM snapshots WHERE id = $1 FOR UPDATE`, id).Scan(&status, &deviceID, &base)
		if errors.Is(err, pgx.ErrNoRows) {
			return errSnapshotNotFound
		}
		if err != nil {
			return err
		}
		switch status {
		case "completed":
			return nil
		case "failed":
			return fail(409, "snapshot_already_failed", "Snapshot 已失敗或逾時，請以新的 operationId 重新建立")
		case "conflicted":
			return tx.QueryRow(ctx, `SELECT id FROM conflicts WHERE local_snapshot_id = $1`, id).Scan(&conflictID)
		}

		var missing, wrongSize int
		if err := tx.QueryRow(ctx, `SELECT count(*) FILTER (WHERE b.hash IS NULL OR b.missing), count(*) FILTER (WHERE b.size <> f.size)
			FROM snapshot_files f LEFT JOIN blobs b ON b.user_id = $2 AND b.hash = f.hash WHERE f.snapshot_id = $1`, id, r.userID).
			Scan(&missing, &wrongSize); err != nil {
			return err
		}
		if missing > 0 {
			return errBlobsMissing
		}
		if wrongSize > 0 {
			return invalid("有 %d 個檔案的 size 與實際內容不符", wrongSize)
		}

		if g.latest != nil && (base == nil || *base != *g.latest) {
			if _, err := tx.Exec(ctx, `UPDATE snapshots SET status = 'conflicted', completed_at = now(), seq = nextval('snapshot_seq'), expires_at = NULL WHERE id = $1`, id); err != nil {
				return err
			}
			return tx.QueryRow(ctx, `INSERT INTO conflicts (game_id, device_id, local_snapshot_id, remote_snapshot_id) VALUES ($1, $2, $3, $4) RETURNING id`,
				gameID, deviceID, id, *g.latest).Scan(&conflictID)
		}
		if err := makeLatest(ctx, tx, gameID, id, g.latest); err != nil {
			return err
		}
		// 只連結這次實際上傳的綁定；上傳途中新增或換路徑的綁定仍須處理遠端內容
		if _, err := tx.Exec(ctx, `UPDATE target_bindings b SET linked = true FROM snapshots s
			WHERE s.id = $1 AND b.device_id = s.device_id AND b.revision = ANY(s.binding_revisions) AND NOT b.linked`, id); err != nil {
			return err
		}
		trashed, err = applyRetention(ctx, tx, gameID)
		return err
	})
	if err != nil {
		return err
	}
	s.recordSnapshotsDeleted("trashed", trashed)
	if conflictID != "" {
		s.metrics.incSnapshotConflict()
		slog.Info("audit", "event", "conflict_created", "user_id", r.userID, "device_id", r.deviceID, "game_id", gameID, "conflict_id", conflictID)
		e := fail(409, "snapshot_conflict", "最新版已被其他裝置更新，本地版本已保存，請選擇要保留哪一版")
		e.conflictID = conflictID
		return e
	}
	slog.Info("audit", "event", "snapshot_completed", "user_id", r.userID, "device_id", r.deviceID, "game_id", gameID, "snapshot_id", id)
	return s.writeSnapshot(w, r, id)
}

// makeLatest 從原最新版補齊 id 未涵蓋的目標，並讓 id 成為最新版。
func makeLatest(ctx context.Context, tx pgx.Tx, gameID, id string, latest *string) error {
	// 目標可能已被移除，或以相同 key 重建成另一種 kind；這兩種情況都不採用 id 的內容
	var own []string
	err := tx.QueryRow(ctx, `SELECT coalesce(array_agg(t.key), '{}') FROM sync_targets t JOIN snapshots s ON s.id = $1 AND t.key = ANY(s.target_keys)
		WHERE t.game_id = $2 AND NOT EXISTS (SELECT 1 FROM snapshot_files f
			WHERE f.snapshot_id = $1 AND f.target_key = t.key AND (f.path = '.') <> (t.kind = 'file'))`, id, gameID).Scan(&own)
	if err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `DELETE FROM snapshot_files WHERE snapshot_id = $1 AND target_key <> ALL($2)`, id, own); err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `INSERT INTO snapshot_files (snapshot_id, target_key, path, hash, size, modified_at)
		SELECT $1, f.target_key, f.path, f.hash, f.size, f.modified_at FROM snapshot_files f
		JOIN sync_targets t ON t.game_id = $2 AND t.key = f.target_key AND (t.kind = 'file') = (f.path = '.')
		WHERE f.snapshot_id = $3 AND f.target_key <> ALL($4)`, id, gameID, latest, own); err != nil {
		return err
	}
	// 身分隨內容取自本次提交或舊最新版。同名重建時不可把新 ID 補到舊內容上。
	if _, err := tx.Exec(ctx, `UPDATE snapshots s SET status = 'completed', completed_at = now(), seq = nextval('snapshot_seq'), expires_at = NULL,
		(target_keys, target_ids) = (SELECT coalesce(array_agg(t.key ORDER BY t.key), '{}'),
			coalesce(array_agg(t.id) FILTER (WHERE t.id = ANY(CASE WHEN t.key = ANY($4) THEN s.target_ids ELSE l.target_ids END)), '{}')
			FROM sync_targets t LEFT JOIN snapshots l ON l.id = $3
			WHERE t.game_id = $2 AND (t.key = ANY($4) OR t.key = ANY(l.target_keys)))
		WHERE id = $1`, id, gameID, latest, own); err != nil {
		return err
	}
	_, err = tx.Exec(ctx, `UPDATE games SET latest_snapshot_id = $2, latest_revision = latest_revision + 1, updated_at = now() WHERE id = $1`, gameID, id)
	return err
}

func (s *Server) failSnapshot(w http.ResponseWriter, r *request) error {
	id, gameID, err := s.ownSnapshot(r)
	if err != nil {
		return err
	}
	ctx := r.Context()
	changed := false
	err = s.tx(ctx, func(tx pgx.Tx) error {
		if _, err := lockGame(ctx, tx, r.userID, gameID); err != nil {
			return err
		}
		var status string
		if err := tx.QueryRow(ctx, `SELECT status FROM snapshots WHERE id = $1 FOR UPDATE`, id).Scan(&status); err != nil {
			return err
		}
		switch status {
		case "completed":
			return fail(409, "snapshot_already_completed", "Snapshot 已完成")
		case "conflicted":
			return fail(409, "snapshot_already_conflicted", "Snapshot 已進入衝突")
		case "failed":
			return nil
		}
		changed = true
		_, err := tx.Exec(ctx, `UPDATE snapshots SET status = 'failed' WHERE id = $1`, id)
		return err
	})
	if err != nil {
		return err
	}
	if changed {
		s.recordSnapshotFailed(r, gameID, id)
	}
	return s.writeSnapshot(w, r, id)
}

func (s *Server) pinSnapshot(w http.ResponseWriter, r *request) error {
	id, gameID, err := s.ownSnapshot(r)
	if err != nil {
		return err
	}
	var in struct{ Pinned *bool }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	if in.Pinned == nil {
		return invalid("缺少 pinned")
	}
	ctx := r.Context()
	var trashed []deletedSnapshot
	err = s.tx(ctx, func(tx pgx.Tx) error {
		if _, err := lockGame(ctx, tx, r.userID, gameID); err != nil {
			return err
		}
		// 釘選寬限期內的版本等於救回；落選的衝突版本見 rescued
		tag, err := tx.Exec(ctx, `UPDATE snapshots SET pinned = $2, deleted_at = CASE WHEN $2 THEN NULL ELSE deleted_at END
			WHERE id = $1 AND status IN ('completed', 'conflicted')`, id, *in.Pinned)
		if err != nil {
			return err
		}
		if tag.RowsAffected() == 0 {
			return fail(409, "snapshot_not_completed", "只能釘選已完成的版本")
		}
		trashed, err = applyRetention(ctx, tx, gameID)
		return err
	})
	if err != nil {
		return err
	}
	s.recordSnapshotsDeleted("trashed", trashed)
	return s.writeSnapshot(w, r, id)
}

// ── 發布 ──

// publish 以 source 的內容建立新的最新版。呼叫端必須已鎖定遊戲並確認最新版符合預期。
func publish(ctx context.Context, tx pgx.Tx, r *request, gameID, source, latest string) (id string, err error) {
	var status string
	var missing bool
	// 鎖定來源，避免複製途中被清理
	err = tx.QueryRow(ctx, `SELECT status FROM snapshots WHERE id = $1 FOR UPDATE`, source).Scan(&status)
	if errors.Is(err, pgx.ErrNoRows) {
		return "", errSnapshotNotFound
	}
	if err != nil {
		return "", err
	}
	if status != "completed" && status != "conflicted" {
		return "", fail(409, "snapshot_not_completed", "只能發布已完成的版本")
	}
	// 空清單會清空同名目標。只有來源能證明它仍是原目標，才可直接發布或使用衝突的本機版。
	var unknownEmpty bool
	if err := tx.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM snapshots s, unnest(s.target_keys) AS k(key)
		WHERE s.id = $1 AND NOT EXISTS (SELECT 1 FROM snapshot_files f WHERE f.snapshot_id = s.id AND f.target_key = k.key)
		AND NOT EXISTS (SELECT 1 FROM sync_targets t WHERE t.game_id = s.game_id AND t.key = k.key AND t.id = ANY(s.target_ids)))`, source).Scan(&unknownEmpty); err != nil {
		return "", err
	}
	if unknownEmpty {
		return "", fail(409, "empty_target_identity_unknown", "無法確認空目標仍是原來的存檔位置，已停止發布。歷史版本仍可取回，請重新比對後選版")
	}
	if err := tx.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM snapshot_files f LEFT JOIN blobs b ON b.user_id = $2 AND b.hash = f.hash AND NOT b.missing
		WHERE f.snapshot_id = $1 AND b.hash IS NULL)`, source, r.userID).Scan(&missing); err != nil {
		return "", err
	}
	if missing {
		return "", errBlobsMissing
	}
	err = tx.QueryRow(ctx, `INSERT INTO snapshots (user_id, game_id, device_id, base_snapshot_id, source_snapshot_id, status, target_keys, target_ids)
		SELECT user_id, game_id, $2, $3, id, 'completed', target_keys, target_ids FROM snapshots WHERE id = $1 RETURNING id`, source, r.deviceID, latest).Scan(&id)
	if err != nil {
		return "", err
	}
	if _, err := tx.Exec(ctx, `INSERT INTO snapshot_files (snapshot_id, target_key, path, hash, size, modified_at)
		SELECT $2, target_key, path, hash, size, modified_at FROM snapshot_files WHERE snapshot_id = $1`, source, id); err != nil {
		return "", err
	}
	return id, makeLatest(ctx, tx, gameID, id, &latest)
}

func (s *Server) publishSnapshot(w http.ResponseWriter, r *request) error {
	id, gameID, err := s.ownSnapshot(r)
	if err != nil {
		return err
	}
	var in struct{ ExpectedLatestSnapshotID string }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	expected, err := parseUUID("expectedLatestSnapshotId", in.ExpectedLatestSnapshotID)
	if err != nil {
		return err
	}
	ctx := r.Context()
	var result string
	var trashed []deletedSnapshot
	err = s.tx(ctx, func(tx pgx.Tx) error {
		g, err := lockGame(ctx, tx, r.userID, gameID)
		if err != nil {
			return err
		}
		if g.latest == nil || *g.latest != expected {
			// 重送：前一次已成功。同一個 base 只會有一個後繼版本；最新版又推進後，只有原本發布的裝置算重送
			err := tx.QueryRow(ctx, `SELECT id FROM snapshots WHERE game_id = $1 AND source_snapshot_id = $2 AND base_snapshot_id = $3
				AND status = 'completed' AND (id = $4 OR device_id = $5)`, gameID, id, expected, g.latest, r.deviceID).Scan(&result)
			if errors.Is(err, pgx.ErrNoRows) {
				return errLatestChanged
			}
			return err
		}
		if result, err = publish(ctx, tx, r, gameID, id, expected); err != nil {
			return err
		}
		trashed, err = applyRetention(ctx, tx, gameID)
		return err
	})
	if err != nil {
		return err
	}
	s.recordSnapshotsDeleted("trashed", trashed)
	slog.Info("audit", "event", "snapshot_published", "user_id", r.userID, "device_id", r.deviceID, "game_id", gameID, "snapshot_id", result, "source_id", id)
	return s.writeSnapshot(w, r, result)
}

// applyRetention 把超出保留設定的版本移入寬限期並回傳它們。呼叫端必須已鎖定遊戲，並在提交成功後以 recordSnapshotsDeleted 記錄。
func applyRetention(ctx context.Context, tx pgx.Tx, gameID string) ([]deletedSnapshot, error) {
	const free = `s.game_id = $1 AND s.deleted_at IS NULL AND NOT s.pinned AND NOT EXISTS (
		SELECT 1 FROM conflicts c WHERE c.game_id = s.game_id AND c.resolved_at IS NULL AND s.id IN (c.local_snapshot_id, c.remote_snapshot_id))`
	// 以 UTC 分日
	trashed, err := collect[deletedSnapshot](ctx, tx, `
		WITH ranked AS (
			SELECT s.id, s.completed_at, row_number() OVER (ORDER BY s.seq DESC) AS n,
				row_number() OVER (PARTITION BY (s.completed_at AT TIME ZONE 'UTC')::date ORDER BY s.seq DESC) AS day_n
			FROM snapshots s WHERE s.status = 'completed' AND `+free+`)
		UPDATE snapshots s SET deleted_at = now() FROM ranked r, games g
		WHERE s.id = r.id AND g.id = $1 AND s.id <> g.latest_snapshot_id AND r.n > g.max_snapshots
			AND NOT (r.day_n = 1 AND r.completed_at > now() - make_interval(days => g.keep_daily_days))
		RETURNING s.id, s.user_id, s.game_id, 'retention'::text`, gameID)
	if err != nil {
		return nil, err
	}
	// 已解決衝突的落選版本
	superseded, err := collect[deletedSnapshot](ctx, tx, `UPDATE snapshots s SET deleted_at = now() WHERE s.status = 'conflicted' AND `+free+`
		RETURNING s.id, s.user_id, s.game_id, 'conflict_superseded'::text`, gameID)
	return append(trashed, superseded...), err
}

func validHash(r *request) (string, error) {
	h := r.PathValue("hash")
	if b, err := hex.DecodeString(h); err != nil || len(b) != 32 || !hashRE.MatchString(h) {
		return "", fail(404, "blob_not_found", "blob 不存在")
	}
	return h, nil
}
