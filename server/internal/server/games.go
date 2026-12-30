package server

import (
	"context"
	"errors"
	"log/slog"
	"net/http"
	"regexp"
	"slices"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
)

var (
	errGameNotFound   = fail(404, "game_not_found", "遊戲不存在")
	errGameArchived   = fail(409, "game_archived", "遊戲已封存，請先解除封存")
	errTargetNotFound = fail(404, "sync_target_not_found", "同步目標不存在")
	targetKeyRE       = regexp.MustCompile(`^[a-z0-9][a-z0-9_-]{0,63}$`)
)

type game struct {
	ID                string     `json:"id"`
	Name              string     `json:"name"`
	ArchivedAt        *time.Time `json:"archivedAt"`
	ConfigVersion     int        `json:"configVersion"`
	OpenConflictCount int        `json:"openConflictCount"`
	HasMissingBlobs   bool       `json:"hasMissingBlobs"`
	CreatedAt         time.Time  `json:"createdAt"`
	UpdatedAt         time.Time  `json:"updatedAt"`
	DeletedAt         *time.Time `json:"deletedAt"`
	LatestID          *string    `json:"-"`
	LatestRevision    int64      `json:"latestRevision"`
	ServerGeneration  string     `json:"serverGeneration"`
	RescueID          string     `json:"rescueId"`

	Latest *summary `json:"latest" db:"-"`
}

const gameSelect = `SELECT g.id, g.name, g.archived_at, g.config_version,
	(SELECT count(*) FROM conflicts c WHERE c.game_id = g.id AND c.resolved_at IS NULL)::int,
	EXISTS (SELECT 1 FROM snapshot_files f LEFT JOIN blobs b ON b.user_id = g.user_id AND b.hash = f.hash AND NOT b.missing
		WHERE f.snapshot_id = g.latest_snapshot_id AND b.hash IS NULL),
	g.created_at, g.updated_at, g.deleted_at, g.latest_snapshot_id, g.latest_revision, (SELECT generation FROM instance), g.rescue_id FROM games g `

func (s *Server) games(ctx context.Context, where string, args ...any) ([]game, error) {
	list, err := collect[game](ctx, s.db, gameSelect+where, args...)
	if err != nil {
		return nil, err
	}
	var ids []string
	for _, g := range list {
		if g.LatestID != nil {
			ids = append(ids, *g.LatestID)
		}
	}
	latest, err := s.summaries(ctx, s.db, `WHERE s.id = ANY($1)`, ids)
	if err != nil {
		return nil, err
	}
	for i := range list {
		for j := range latest {
			if latest[j].GameID == list[i].ID {
				list[i].Latest = &latest[j]
			}
		}
	}
	return list, nil
}

func (s *Server) writeGame(w http.ResponseWriter, r *request, status int, id string) error {
	list, err := s.games(r.Context(), `WHERE g.id = $1 AND g.user_id = $2 AND g.deleted_at IS NULL`, id, r.userID)
	if err != nil {
		return err
	}
	if len(list) == 0 {
		return errGameNotFound
	}
	return writeJSON(w, status, list[0])
}

func readGameName(w http.ResponseWriter, r *request) (string, error) {
	var in struct{ Name string }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return "", err
	}
	return in.Name, checkText("name", in.Name, 1, 128)
}

func (s *Server) createGame(w http.ResponseWriter, r *request) error {
	name, err := readGameName(w, r)
	if err != nil {
		return err
	}
	var id string
	if err := s.db.QueryRow(r.Context(), `INSERT INTO games (user_id, name) VALUES ($1, $2) RETURNING id`, r.userID, name).Scan(&id); err != nil {
		return err
	}
	return s.writeGame(w, r, 201, id)
}

func (s *Server) listGames(w http.ResponseWriter, r *request) error {
	p, err := r.page()
	if err != nil {
		return err
	}
	where := `WHERE g.user_id = $1 AND g.deleted_at IS NULL`
	switch r.URL.Query().Get("deleted") {
	case "", "false":
	case "true":
		where = `WHERE g.user_id = $1 AND g.deleted_at IS NOT NULL`
	default:
		return invalid("deleted 必須為 true 或 false")
	}
	var total int
	if err := s.db.QueryRow(r.Context(), `SELECT count(*) FROM games g `+where, r.userID).Scan(&total); err != nil {
		return err
	}
	list, err := s.games(r.Context(), where+` ORDER BY g.name, g.id LIMIT $2 OFFSET $3`, r.userID, p.PerPage, p.offset())
	if err != nil {
		return err
	}
	return writeJSON(w, 200, map[string]any{"games": list, "meta": p.withTotal(total)})
}

func (s *Server) getGame(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	return s.writeGame(w, r, 200, id)
}

func (s *Server) updateGame(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	name, err := readGameName(w, r)
	if err != nil {
		return err
	}
	ctx := r.Context()
	err = s.tx(ctx, func(tx pgx.Tx) error {
		if _, err := lockGame(ctx, tx, r.userID, id); err != nil {
			return err
		}
		_, err := tx.Exec(ctx, `UPDATE games SET name = $2, updated_at = now() WHERE id = $1`, id, name)
		return err
	})
	if err != nil {
		return err
	}
	return s.writeGame(w, r, 200, id)
}

func (s *Server) deleteGame(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	ctx := r.Context()
	err = s.tx(ctx, func(tx pgx.Tx) error {
		if _, err := lockGame(ctx, tx, r.userID, id); err != nil {
			return err
		}
		_, err := tx.Exec(ctx, `UPDATE games SET deleted_at = now() WHERE id = $1`, id)
		return err
	})
	if err != nil {
		return err
	}
	slog.Info("audit", "event", "game_deleted", "user_id", r.userID, "device_id", r.deviceID, "game_id", id)
	return noContent(w)
}

func (s *Server) restoreGame(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	ctx := r.Context()
	err = s.tx(ctx, func(tx pgx.Tx) error {
		tag, err := tx.Exec(ctx, `UPDATE games SET deleted_at = NULL, rescue_id = gen_random_uuid() WHERE id = $1 AND user_id = $2 AND deleted_at IS NOT NULL`, id, r.userID)
		if err != nil {
			return err
		}
		if tag.RowsAffected() == 0 {
			return errGameNotFound
		}
		_, err = tx.Exec(ctx, failGameUploads, id)
		return err
	})
	if err != nil {
		return err
	}
	return s.writeGame(w, r, 200, id)
}

type gameLock struct {
	configVersion int
	latest        *string
}

// lockGame 鎖定遊戲列，並拒絕已封存的遊戲。所有會改變 snapshot 狀態的 transaction 都必須先取得此鎖。
func lockGame(ctx context.Context, tx pgx.Tx, userID, gameID string) (g gameLock, err error) {
	var archived bool
	err = tx.QueryRow(ctx, `SELECT config_version, latest_snapshot_id, archived_at IS NOT NULL FROM games
		WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL FOR UPDATE`, gameID, userID).Scan(&g.configVersion, &g.latest, &archived)
	if errors.Is(err, pgx.ErrNoRows) {
		err = errGameNotFound
	} else if err == nil && archived {
		err = errGameArchived
	}
	return g, err
}

type retentionSettings struct {
	GameID        string `json:"gameId"`
	MaxSnapshots  int    `json:"maxSnapshots"`
	KeepDailyDays int    `json:"keepDailyDays"`
}

func (s *Server) getRetention(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	out := retentionSettings{GameID: id}
	err = s.db.QueryRow(r.Context(), `SELECT max_snapshots, keep_daily_days FROM games WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL`,
		id, r.userID).Scan(&out.MaxSnapshots, &out.KeepDailyDays)
	if errors.Is(err, pgx.ErrNoRows) {
		return errGameNotFound
	}
	if err != nil {
		return err
	}
	return writeJSON(w, 200, out)
}

func (s *Server) updateRetention(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	var in struct{ MaxSnapshots, KeepDailyDays *int }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	if in.MaxSnapshots == nil || *in.MaxSnapshots < 1 || *in.MaxSnapshots > 1000 {
		return invalid("maxSnapshots 必須為 1 到 1000")
	}
	if in.KeepDailyDays == nil || *in.KeepDailyDays < 0 || *in.KeepDailyDays > 365 {
		return invalid("keepDailyDays 必須為 0 到 365")
	}
	ctx := r.Context()
	var trashed []deletedSnapshot
	err = s.tx(ctx, func(tx pgx.Tx) error {
		if _, err := lockGame(ctx, tx, r.userID, id); err != nil {
			return err
		}
		if _, err := tx.Exec(ctx, `UPDATE games SET max_snapshots = $2, keep_daily_days = $3 WHERE id = $1`,
			id, *in.MaxSnapshots, *in.KeepDailyDays); err != nil {
			return err
		}
		trashed, err = applyRetention(ctx, tx, id)
		return err
	})
	if err != nil {
		return err
	}
	s.recordSnapshotsDeleted("trashed", trashed)
	return writeJSON(w, 200, retentionSettings{id, *in.MaxSnapshots, *in.KeepDailyDays})
}

// ── 同步目標 ──

type binding struct {
	DeviceID      string `json:"deviceId"`
	LocalPathHint string `json:"localPathHint"`
	Linked        bool   `json:"linked"`
}

type syncTarget struct {
	ID              string    `json:"id"`
	GameID          string    `json:"gameId"`
	Key             string    `json:"key"`
	Kind            string    `json:"kind"`
	IncludePatterns []string  `json:"includePatterns"`
	ExcludePatterns []string  `json:"excludePatterns"`
	Bindings        []binding `json:"bindings"`
	CreatedAt       time.Time `json:"createdAt"`
}

const targetSelect = `SELECT t.id, t.game_id, t.key, t.kind, t.include_patterns, t.exclude_patterns,
	coalesce((SELECT jsonb_agg(jsonb_build_object('deviceId', b.device_id, 'localPathHint', b.local_path_hint, 'linked', b.linked) ORDER BY b.device_id)
		FROM target_bindings b WHERE b.target_id = t.id), '[]'),
	t.created_at FROM sync_targets t `

// checkPatterns 檢查過濾規則。stored 是目標原有的規則：舊版 server 沒有限制 glob 語法，原樣送回的既有規則仍予保留。
func checkPatterns(field string, list, stored []string) error {
	if len(list) > 100 {
		return invalid("%s 最多 100 筆", field)
	}
	for _, p := range list {
		if err := checkText(field, p, 1, 256); err != nil {
			return err
		}
		if !portableGlob(p) && !slices.Contains(stored, p) {
			return invalid("%s 的規則 %q 無法在所有平台使用；只支援名稱、每段最多一個 *、開頭的 **/ 與結尾的 /**", field, p)
		}
	}
	return nil
}

// portableGlob 回報規則是否屬於各平台解讀一致的子集，須與 Android 的 Scanner.kt 相同。
func portableGlob(p string) bool {
	body := strings.TrimSuffix(strings.TrimPrefix(p, "**/"), "/**")
	if strings.ContainsAny(body, `?[]{}\`) {
		return false
	}
	for _, seg := range strings.Split(body, "/") {
		if seg == "" || strings.Count(seg, "*") > 1 {
			return false
		}
	}
	return true
}

func (s *Server) writeTarget(w http.ResponseWriter, r *request, status int, id string) error {
	list, err := collect[syncTarget](r.Context(), s.db, targetSelect+`WHERE t.id = $1`, id)
	if err != nil {
		return err
	}
	if len(list) == 0 {
		return errTargetNotFound
	}
	return writeJSON(w, status, list[0])
}

func (s *Server) createTarget(w http.ResponseWriter, r *request) error {
	gameID, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	var in struct {
		Key, Kind                        string
		IncludePatterns, ExcludePatterns []string
	}
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	if !targetKeyRE.MatchString(in.Key) {
		return invalid("key 格式錯誤")
	}
	if in.Kind != "file" && in.Kind != "directory" {
		return invalid("kind 必須為 file 或 directory")
	}
	if in.IncludePatterns == nil {
		in.IncludePatterns = []string{"**/*"}
	}
	if in.ExcludePatterns == nil {
		in.ExcludePatterns = []string{".savehub/**"}
	}
	if err := errors.Join(checkPatterns("includePatterns", in.IncludePatterns, nil), checkPatterns("excludePatterns", in.ExcludePatterns, nil)); err != nil {
		return err
	}
	ctx := r.Context()
	var id string
	err = s.tx(ctx, func(tx pgx.Tx) error {
		if _, err := lockGame(ctx, tx, r.userID, gameID); err != nil {
			return err
		}
		err := tx.QueryRow(ctx, `INSERT INTO sync_targets (game_id, key, kind, include_patterns, exclude_patterns)
			VALUES ($1, $2, $3, $4, $5) RETURNING id`, gameID, in.Key, in.Kind, in.IncludePatterns, in.ExcludePatterns).Scan(&id)
		if isUnique(err) {
			return fail(409, "duplicate_sync_target", "此遊戲已有同步目標 %s", in.Key)
		}
		if err != nil {
			return err
		}
		return bumpConfig(ctx, tx, gameID)
	})
	if err != nil {
		return err
	}
	return s.writeTarget(w, r, 201, id)
}

// bumpConfig 遞增設定版本。遊戲已封存時失敗，讓呼叫端的 transaction 整個復原。
func bumpConfig(ctx context.Context, tx pgx.Tx, gameID string) error {
	tag, err := tx.Exec(ctx, `UPDATE games SET config_version = config_version + 1, updated_at = now() WHERE id = $1 AND archived_at IS NULL`, gameID)
	if err == nil && tag.RowsAffected() == 0 {
		return errGameArchived
	}
	return err
}

func (s *Server) listTargets(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	ctx := r.Context()
	var exists bool
	if err := s.db.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM games WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL)`, id, r.userID).Scan(&exists); err != nil {
		return err
	}
	if !exists {
		return errGameNotFound
	}
	list, err := collect[syncTarget](ctx, s.db, targetSelect+`WHERE t.game_id = $1 ORDER BY t.key`, id)
	if err != nil {
		return err
	}
	return writeJSON(w, 200, map[string]any{"syncTargets": list})
}

// withTarget 在鎖定目標所屬遊戲的 transaction 內執行 f。
func (s *Server) withTarget(r *request, f func(tx pgx.Tx, targetID, gameID string) error) (string, error) {
	id, err := r.pathID("targetId", errTargetNotFound)
	if err != nil {
		return "", err
	}
	ctx := r.Context()
	return id, s.tx(ctx, func(tx pgx.Tx) error {
		var gameID string
		err := tx.QueryRow(ctx, `SELECT g.id FROM sync_targets t JOIN games g ON g.id = t.game_id
			WHERE t.id = $1 AND g.user_id = $2 AND g.deleted_at IS NULL FOR UPDATE OF g`, id, r.userID).Scan(&gameID)
		if errors.Is(err, pgx.ErrNoRows) {
			return errTargetNotFound
		}
		if err != nil {
			return err
		}
		return f(tx, id, gameID)
	})
}

func (s *Server) updateTarget(w http.ResponseWriter, r *request) error {
	var in struct{ IncludePatterns, ExcludePatterns []string }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	id, err := s.withTarget(r, func(tx pgx.Tx, id, gameID string) error {
		var include, exclude []string
		if err := tx.QueryRow(r.Context(), `SELECT include_patterns, exclude_patterns FROM sync_targets WHERE id = $1`, id).Scan(&include, &exclude); err != nil {
			return err
		}
		if err := errors.Join(checkPatterns("includePatterns", in.IncludePatterns, include), checkPatterns("excludePatterns", in.ExcludePatterns, exclude)); err != nil {
			return err
		}
		_, err := tx.Exec(r.Context(), `UPDATE sync_targets SET include_patterns = coalesce($2, include_patterns),
			exclude_patterns = coalesce($3, exclude_patterns) WHERE id = $1`, id, in.IncludePatterns, in.ExcludePatterns)
		if err != nil {
			return err
		}
		return bumpConfig(r.Context(), tx, gameID)
	})
	if err != nil {
		return err
	}
	return s.writeTarget(w, r, 200, id)
}

func (s *Server) deleteTarget(w http.ResponseWriter, r *request) error {
	_, err := s.withTarget(r, func(tx pgx.Tx, id, gameID string) error {
		if _, err := tx.Exec(r.Context(), `DELETE FROM sync_targets WHERE id = $1`, id); err != nil {
			return err
		}
		return bumpConfig(r.Context(), tx, gameID)
	})
	if err != nil {
		return err
	}
	return noContent(w)
}

func (s *Server) bindTarget(w http.ResponseWriter, r *request) error {
	var in struct {
		LocalPathHint string
		Linked        *bool
	}
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	if err := checkText("localPathHint", in.LocalPathHint, 1, 1024); err != nil {
		return err
	}
	id, err := s.withTarget(r, func(tx pgx.Tx, id, _ string) error {
		// 換了路徑就是另一份本機內容，必須重新處理遠端既有檔案
		_, err := tx.Exec(r.Context(), `
			INSERT INTO target_bindings (target_id, device_id, local_path_hint, linked) VALUES ($1, $2, $3, coalesce($4, false))
			ON CONFLICT (target_id, device_id) DO UPDATE SET local_path_hint = excluded.local_path_hint,
				linked = coalesce($4, target_bindings.linked AND target_bindings.local_path_hint = excluded.local_path_hint),
				revision = CASE WHEN target_bindings.local_path_hint = excluded.local_path_hint AND $4 IS DISTINCT FROM false
					THEN target_bindings.revision ELSE excluded.revision END`,
			id, r.deviceID, in.LocalPathHint, in.Linked)
		return err
	})
	if err != nil {
		return err
	}
	return s.writeTarget(w, r, 200, id)
}

func (s *Server) unbindTarget(w http.ResponseWriter, r *request) error {
	_, err := s.withTarget(r, func(tx pgx.Tx, id, _ string) error {
		_, err := tx.Exec(r.Context(), `DELETE FROM target_bindings WHERE target_id = $1 AND device_id = $2`, id, r.deviceID)
		return err
	})
	if err != nil {
		return err
	}
	return noContent(w)
}
