package server

import (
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
