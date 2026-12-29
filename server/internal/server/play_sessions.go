package server

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"time"

	"github.com/jackc/pgx/v5"
)

var errPlayChanged = fail(409, "play_session_changed", "遊玩階段已變更或逾時，請重新確認")

type playSession struct {
	ID         string    `json:"sessionId"`
	DeviceID   string    `json:"deviceId"`
	DeviceName string    `json:"deviceName"`
	ExpiresAt  time.Time `json:"expiresAt"`
}

type playState struct {
	Revision int64        `json:"revision"`
	Session  *playSession `json:"session"`
	// 即使已結束或逾時，也要能辨識重送及延遲到達的請求。
	lastID, lastDevice string
	ended              bool
}

func readPlayState(ctx context.Context, q querier, userID, gameID string) (playState, error) {
	var state playState
	var name string
	var expires *time.Time
	var active bool
	err := q.QueryRow(ctx, `SELECT coalesce(p.revision, 0), coalesce(p.session_id::text, ''),
		coalesce(p.device_id::text, ''), coalesce(d.name, ''), p.expires_at,
		coalesce(p.expires_at > clock_timestamp() AND d.revoked_at IS NULL, false)
		FROM games g LEFT JOIN play_sessions p ON p.game_id = g.id LEFT JOIN devices d ON d.id = p.device_id
		WHERE g.id = $1 AND g.user_id = $2 AND g.deleted_at IS NULL`, gameID, userID).
		Scan(&state.Revision, &state.lastID, &state.lastDevice, &name, &expires, &active)
	if errors.Is(err, pgx.ErrNoRows) {
		return state, errGameNotFound
	}
	if err != nil {
		return state, err
	}
	state.ended = expires == nil
	if active {
		state.Session = &playSession{state.lastID, state.lastDevice, name, *expires}
	}
	return state, nil
}

func (s *Server) getPlaySession(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	state, err := readPlayState(r.Context(), s.db, r.userID, id)
	if err != nil {
		return err
	}
	return writeJSON(w, 200, state)
}

type playRequest struct {
	Action, SessionID        string
	ExpectedRevision         *int64
	ExpectedSessionID        *string
	ExpectedLatestSnapshotID json.RawMessage
}

func (in *playRequest) validate() (latest *string, err error) {
	if in.ExpectedRevision == nil || *in.ExpectedRevision < 0 {
		return nil, invalid("expectedRevision 必須是非負整數")
	}
	if in.SessionID, err = parseUUID("sessionId", in.SessionID); err != nil {
		return nil, err
	}
	switch in.Action {
	case "start":
		if err = json.Unmarshal(in.ExpectedLatestSnapshotID, &latest); err != nil {
			return nil, invalid("開始遊玩時須明確傳入 expectedLatestSnapshotId（UUID 或 null）")
		}
		if latest != nil {
			if *latest, err = parseUUID("expectedLatestSnapshotId", *latest); err != nil {
				return nil, err
			}
		}
		if in.ExpectedSessionID != nil {
			*in.ExpectedSessionID, err = parseUUID("expectedSessionId", *in.ExpectedSessionID)
		}
	case "renew", "end":
		if in.ExpectedSessionID != nil || in.ExpectedLatestSnapshotID != nil {
			return nil, invalid("只有開始遊玩時可指定 expectedSessionId 或 expectedLatestSnapshotId")
		}
	default:
		return nil, invalid("action 必須是 start、renew 或 end")
	}
	return latest, err
}

// 租約只協調遊玩裝置。上傳、發布及衝突仍走原有協議，接管或逾時不會替任何裝置更新同步基準。
func (s *Server) updatePlaySession(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("gameId", errGameNotFound)
	if err != nil {
		return err
	}
	var in playRequest
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	ctx := r.Context()
	var state playState
	err = s.tx(ctx, func(tx pgx.Tx) error {
		game, err := lockGame(ctx, tx, r.userID, id)
		if err != nil {
			return err
		}
		latest, err := in.validate()
		if err != nil {
			return err
		}
		state, err = readPlayState(ctx, tx, r.userID, id)
		if err != nil {
			return err
		}
		own := state.lastID == in.SessionID && state.lastDevice == r.deviceID
		// 已成功的開始或結束重送只讀取原狀態，不能藉此替過期階段續期。
		if own && *in.ExpectedRevision == state.Revision-1 &&
			((in.Action == "start" && state.Session != nil) || (in.Action == "end" && state.ended)) {
			return nil
		}
		if *in.ExpectedRevision != state.Revision {
			return errPlayChanged
		}
		switch in.Action {
		case "start":
			if (latest == nil) != (game.latest == nil) || (latest != nil && *latest != *game.latest) {
				return errLatestChanged
			}
			if state.lastID == in.SessionID {
				return errPlayChanged
			}
			if in.ExpectedSessionID != nil {
				if state.Session == nil || *in.ExpectedSessionID != state.Session.ID {
					return errPlayChanged
				}
			} else if state.Session != nil {
				return fail(409, "play_session_active", "已有裝置在遊玩，請先確認是否接管")
			}
			_, err = tx.Exec(ctx, `INSERT INTO play_sessions (game_id, revision, session_id, device_id, expires_at)
				VALUES ($1, $2, $3, $4, clock_timestamp() + interval '15 minutes')
				ON CONFLICT (game_id) DO UPDATE SET revision = excluded.revision, session_id = excluded.session_id,
				device_id = excluded.device_id, expires_at = excluded.expires_at`, id, state.Revision+1, in.SessionID, r.deviceID)
		case "renew", "end":
			if !own || state.Session == nil {
				return errPlayChanged
			}
			// 再次檢查伺服器時間，避免交易中途到期的租約復活。
			query := `UPDATE play_sessions SET expires_at = clock_timestamp() + interval '15 minutes'
				WHERE game_id = $1 AND expires_at > clock_timestamp()`
			if in.Action == "end" {
				query = `UPDATE play_sessions SET expires_at = NULL, revision = revision + 1 WHERE game_id = $1`
			}
			tag, err := tx.Exec(ctx, query, id)
			if err != nil {
				return err
			}
			if tag.RowsAffected() != 1 {
				return errPlayChanged
			}
		}
		if err != nil {
			return err
		}
		state, err = readPlayState(ctx, tx, r.userID, id)
		return err
	})
	if err != nil {
		return err
	}
	return writeJSON(w, 200, state)
}
