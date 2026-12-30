package server

import (
	"errors"
	"log/slog"
	"net/http"
	"strings"

	"github.com/jackc/pgx/v5"
)

const maxNote = 500

func (s *Server) updateNote(w http.ResponseWriter, r *request) error {
	id, gameID, err := s.ownSnapshot(r)
	if err != nil {
		return err
	}
	var in struct{ Note *string }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	// 漏填不可當成清空
	if in.Note == nil {
		return invalid("缺少 note；清空請傳入空字串")
	}
	note := strings.TrimSpace(*in.Note)
	if err := checkText("note", note, 0, maxNote); err != nil {
		return err
	}
	ctx := r.Context()
	err = s.tx(ctx, func(tx pgx.Tx) error {
		if _, err := lockGame(ctx, tx, r.userID, gameID); err != nil {
			return err
		}
		tag, err := tx.Exec(ctx, `UPDATE snapshots SET note = $2 WHERE id = $1 AND status IN ('completed', 'conflicted')`, id, note)
		if err != nil {
			return err
		}
		if tag.RowsAffected() == 0 {
			return fail(409, "snapshot_not_completed", "只能為已完成的版本加上備註")
		}
		return nil
	})
	if err != nil {
		return err
	}
	return s.writeSnapshot(w, r, id)
}

// 與延長上傳期限的操作依相同順序鎖定。救回遊戲時也要處理舊版伺服器留下的上傳。
const failGameUploads = `WITH p AS (SELECT id FROM snapshots WHERE game_id = $1 AND status = 'pending' ORDER BY id FOR UPDATE)
	UPDATE snapshots s SET status = 'failed', expires_at = GREATEST(s.expires_at, now()) FROM p WHERE s.id = p.id`

// archiveGame 讓遊戲唯讀並停止清理。上傳中的版本一併失敗，否則解封後仍能完成一份過時的上傳。
func (s *Server) archiveGame(w http.ResponseWriter, r *request) error {
	return s.changeArchive(w, r, true, "game_archived",
		`UPDATE games SET archived_at = now() WHERE id = $1`,
		failGameUploads)
}

// unarchiveGame 恢復同步與清理。封存期間不計寬限期，因此重新起算，才不會一解封就清除。
func (s *Server) unarchiveGame(w http.ResponseWriter, r *request) error {
	return s.changeArchive(w, r, false, "game_unarchived",
		`UPDATE games SET archived_at = NULL WHERE id = $1`,
		`UPDATE snapshots SET deleted_at = now() WHERE game_id = $1 AND deleted_at IS NOT NULL`)
}

// changeArchive 在遊戲鎖內切換封存狀態；已是目標狀態時不做任何事，因此可安全重送。
func (s *Server) changeArchive(w http.ResponseWriter, r *request, archive bool, event, gameSQL, snapshotSQL string) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	ctx := r.Context()
	changed := false
	err = s.tx(ctx, func(tx pgx.Tx) error {
		_, err := lockGame(ctx, tx, r.userID, id)
		archived := errors.Is(err, errGameArchived)
		if err != nil && !archived {
			return err // 不存在或已刪除；必須在此判定，提交後可能剛被救回
		}
		if archived == archive {
			return nil
		}
		changed = true
		if _, err := tx.Exec(ctx, gameSQL, id); err != nil {
			return err
		}
		_, err = tx.Exec(ctx, snapshotSQL, id)
		return err
	})
	if err != nil {
		return err
	}
	if changed {
		slog.Info("audit", "event", event, "user_id", r.userID, "device_id", r.deviceID, "game_id", id)
	}
	return s.writeGame(w, r, 200, id)
}
