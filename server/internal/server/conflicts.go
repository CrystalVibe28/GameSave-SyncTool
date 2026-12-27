package server

import (
	"context"
	"errors"
	"log/slog"
	"net/http"
	"time"

	"github.com/jackc/pgx/v5"
)

var errConflictNotFound = fail(404, "conflict_not_found", "衝突不存在")

type conflict struct {
	ID               string     `json:"id"`
	GameID           string     `json:"gameId"`
	DeviceID         string     `json:"deviceId"`
	LocalSnapshotID  string     `json:"localSnapshotId"`
	RemoteSnapshotID string     `json:"remoteSnapshotId"`
	Status           string     `json:"status"`
	Resolution       *string    `json:"resolution"`
	ResultSnapshotID *string    `json:"resultSnapshotId"`
	ResolvedAt       *time.Time `json:"resolvedAt"`
	CreatedAt        time.Time  `json:"createdAt"`
}

const (
	conflictCols = `SELECT c.id, c.game_id, c.device_id, c.local_snapshot_id, c.remote_snapshot_id,
		CASE WHEN c.resolved_at IS NULL THEN 'open' ELSE 'resolved' END, c.resolution, c.result_snapshot_id, c.resolved_at, c.created_at `
	conflictFrom = `FROM conflicts c JOIN games g ON g.id = c.game_id WHERE g.user_id = $1 AND g.deleted_at IS NULL `
)

func (s *Server) listConflicts(w http.ResponseWriter, r *request) error {
	p, err := r.page()
	if err != nil {
		return err
	}
	where := conflictFrom + `AND ($2::uuid IS NULL OR c.game_id = $2) `
	switch r.URL.Query().Get("status") {
	case "", "open":
		where += `AND c.resolved_at IS NULL `
	case "resolved":
		where += `AND c.resolved_at IS NOT NULL `
	case "all":
	default:
		return invalid("status 必須為 open、resolved 或 all")
	}
	var gameID *string
	if v := r.URL.Query().Get("gameId"); v != "" {
		if v, err = parseUUID("gameId", v); err != nil {
			return err
		}
		gameID = &v
	}
	ctx := r.Context()
	var total int
	if err := s.db.QueryRow(ctx, `SELECT count(*) `+where, r.userID, gameID).Scan(&total); err != nil {
		return err
	}
	list, err := collect[conflict](ctx, s.db, conflictCols+where+`ORDER BY c.created_at DESC, c.id LIMIT $3 OFFSET $4`, r.userID, gameID, p.PerPage, p.offset())
	if err != nil {
		return err
	}
	return writeJSON(w, 200, map[string]any{"conflicts": list, "meta": p.withTotal(total)})
}

func loadConflict(ctx context.Context, q querier, r *request) (conflict, error) {
	id, err := r.pathID("conflictId", errConflictNotFound)
	if err != nil {
		return conflict{}, err
	}
	list, err := collect[conflict](ctx, q, conflictCols+conflictFrom+`AND c.id = $2`, r.userID, id)
	if err != nil {
		return conflict{}, err
	}
	if len(list) == 0 {
		return conflict{}, errConflictNotFound
	}
	return list[0], nil
}

func (s *Server) getConflict(w http.ResponseWriter, r *request) error {
	ctx := r.Context()
	c, err := loadConflict(ctx, s.db, r)
	if err != nil {
		return err
	}
	var latest string
	if err := s.db.QueryRow(ctx, `SELECT latest_snapshot_id FROM games WHERE id = $1`, c.GameID).Scan(&latest); err != nil {
		return err
	}
	local, err := s.loadSnapshot(ctx, c.LocalSnapshotID)
	if err != nil {
		return err
	}
	remote, err := s.loadSnapshot(ctx, latest)
	if err != nil {
		return err
	}
	return writeJSON(w, 200, map[string]any{"conflict": c, "localSnapshot": local, "latestSnapshot": remote})
}

func (s *Server) resolveConflict(w http.ResponseWriter, r *request) error {
	var in struct{ Resolution, ExpectedLatestSnapshotID string }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	if in.Resolution != "keep_local" && in.Resolution != "keep_remote" {
		return invalid("resolution 必須為 keep_local 或 keep_remote")
	}
	expected, err := parseUUID("expectedLatestSnapshotId", in.ExpectedLatestSnapshotID)
	if err != nil {
		return err
	}
	ctx := r.Context()
	c, err := loadConflict(ctx, s.db, r)
	if err != nil {
		return err
	}
	var trashed []deletedSnapshot
	err = s.tx(ctx, func(tx pgx.Tx) error {
		g, err := lockGame(ctx, tx, r.userID, c.GameID)
		if err != nil {
			return err
		}
		// 取得鎖後重讀，另一個請求可能剛解決它
		if c, err = loadConflict(ctx, tx, r); err != nil {
			return err
		}
		if c.Resolution != nil {
			if *c.Resolution != in.Resolution {
				return fail(409, "conflict_already_resolved", "衝突已用另一種方式解決")
			}
			return nil
		}
		if g.latest == nil || *g.latest != expected {
			return errLatestChanged
		}
		result := expected
		if in.Resolution == "keep_local" {
			if result, err = publish(ctx, tx, r, c.GameID, c.LocalSnapshotID, expected); err != nil {
				return err
			}
		}
		if _, err := tx.Exec(ctx, `UPDATE conflicts SET resolution = $2, result_snapshot_id = $3, resolved_at = now() WHERE id = $1`,
			c.ID, in.Resolution, result); err != nil {
			return err
		}
		if c, err = loadConflict(ctx, tx, r); err != nil {
			return err
		}
		trashed, err = applyRetention(ctx, tx, c.GameID)
		return err
	})
	if errors.Is(err, errGameNotFound) {
		return errConflictNotFound
	}
	if err != nil {
		return err
	}
	s.recordSnapshotsDeleted("trashed", trashed)
	slog.Info("audit", "event", "conflict_resolved", "user_id", r.userID, "device_id", r.deviceID, "conflict_id", c.ID, "resolution", in.Resolution)
	return writeJSON(w, 200, c)
}
