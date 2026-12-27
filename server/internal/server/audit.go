package server

import (
	"context"
	"log/slog"
	"time"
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

// deletedSnapshot 是一筆移入寬限期或永久刪除的 snapshot；欄位順序須與 SQL 的 RETURNING 一致。
type deletedSnapshot struct{ ID, UserID, GameID, Reason string }

// recordSnapshotsDeleted 記錄稽核日誌與指標。只能在刪除已提交後呼叫，否則回滾時會留下不存在的刪除記錄。
func (s *Server) recordSnapshotsDeleted(stage string, list []deletedSnapshot) {
	s.metrics.addSnapshotDeleted(stage, uint64(len(list)))
	for _, snap := range list {
		slog.Info("audit",
			"event", "snapshot_deleted",
			"stage", stage,
			"reason", snap.Reason,
			"user_id", snap.UserID,
			"game_id", snap.GameID,
			"snapshot_id", snap.ID,
		)
	}
}

// purgeExpiredSnapshots 永久刪除已過寬限期的 snapshot，並記錄稽核日誌與維運指標。
func (s *Server) purgeExpiredSnapshots(ctx context.Context) error {
	qStart := time.Now()
	purged, err := collect[deletedSnapshot](ctx, s.db,
		`DELETE FROM snapshots WHERE deleted_at < now() - make_interval(days => $1) RETURNING id, user_id, game_id, 'grace_expired'::text`,
		s.cfg.GraceDays,
	)
	s.metrics.observeDBQuery(time.Since(qStart))
	if err != nil {
		return err
	}
	s.recordSnapshotsDeleted("purged", purged)
	return nil
}
