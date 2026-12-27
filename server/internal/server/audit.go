package server

import (
	"context"
	"log/slog"
	"time"

	"github.com/jackc/pgx/v5"
)

func (s *Server) recordSnapshotCreated(r *request, gameID, snapshotID string) {
	s.metrics.incSnapshotCreated()
	slog.Info("audit",
		"event", "snapshot_created",
		"user_id", r.userID,
		"device_id", r.deviceID,
		"game_id", gameID,
		"snapshot_id", snapshotID,
	)
}

func (s *Server) recordSnapshotFailed(r *request, gameID, snapshotID string) {
	s.metrics.addSyncJobFailed(1)
	slog.Info("audit",
		"event", "snapshot_failed",
		"user_id", r.userID,
		"device_id", r.deviceID,
		"game_id", gameID,
		"snapshot_id", snapshotID,
	)
}

func (s *Server) recordSnapshotsExpired(n int64) {
	if n <= 0 {
		return
	}
	s.metrics.addSyncJobFailed(uint64(n))
	slog.Info("audit", "event", "snapshot_expired", "count", n)
}

// trashSnapshots 執行將 snapshot 移入寬限期的 UPDATE ... RETURNING s.id, s.user_id 並寫入稽核日誌。
func trashSnapshots(ctx context.Context, tx pgx.Tx, gameID, reason, sql string) error {
	rows, err := tx.Query(ctx, sql, gameID)
	if err != nil {
		return err
	}
	type trashedSnap struct {
		ID     string
		UserID string
	}
	list, err := pgx.CollectRows(rows, pgx.RowToStructByPos[trashedSnap])
	if err != nil {
		return err
	}
	for _, snap := range list {
		slog.Info("audit",
			"event", "snapshot_deleted",
			"stage", "trashed",
			"reason", reason,
			"user_id", snap.UserID,
			"game_id", gameID,
			"snapshot_id", snap.ID,
		)
	}
	return nil
}

// purgeExpiredSnapshots 永久刪除已過寬限期的 snapshot，並記錄稽核日誌與維運指標。
func (s *Server) purgeExpiredSnapshots(ctx context.Context) error {
	qStart := time.Now()
	rows, err := s.db.Query(ctx,
		`DELETE FROM snapshots WHERE deleted_at < now() - make_interval(days => $1) RETURNING id, user_id, game_id`,
		s.cfg.GraceDays,
	)
	s.metrics.observeDBQuery(time.Since(qStart))
	if err != nil {
		return err
	}
	type purgedSnap struct {
		ID     string
		UserID string
		GameID string
	}
	purged, err := pgx.CollectRows(rows, pgx.RowToStructByPos[purgedSnap])
	if err != nil {
		return err
	}
	if len(purged) > 0 {
		s.metrics.addSnapshotDeleted("purged", uint64(len(purged)))
		for _, snap := range purged {
			slog.Info("audit",
				"event", "snapshot_deleted",
				"stage", "purged",
				"reason", "grace_expired",
				"user_id", snap.UserID,
				"game_id", snap.GameID,
				"snapshot_id", snap.ID,
			)
		}
	}
	return nil
}
