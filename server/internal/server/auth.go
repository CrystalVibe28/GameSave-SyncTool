package server

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"net/http"
	"regexp"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"golang.org/x/crypto/argon2"
)

const (
	accessTTL  = 15 * time.Minute
	refreshTTL = 90 * 24 * time.Hour
)

var usernameRE = regexp.MustCompile(`^[A-Za-z0-9_.-]{3,32}$`)

type user struct {
	ID        string    `json:"id"`
	Username  string    `json:"username"`
	CreatedAt time.Time `json:"createdAt"`
}

type device struct {
	ID         string    `json:"id"`
	Name       string    `json:"name"`
	Platform   string    `json:"platform"`
	LastSeenAt time.Time `json:"lastSeenAt"`
	CreatedAt  time.Time `json:"createdAt"`
}

type tokens struct {
	AccessToken  string `json:"accessToken"`
	RefreshToken string `json:"refreshToken"`
	ExpiresIn    int    `json:"expiresIn"`
}

func newTokens() tokens { return tokens{rand.Text(), rand.Text(), int(accessTTL.Seconds())} }

func tokenHash(t string) []byte {
	h := sha256.Sum256([]byte(t))
	return h[:]
}

func (s *Server) authenticate(rt route, r *request) error {
	if rt.public {
		return nil
	}
	token, ok := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer ")
	if !ok {
		return fail(401, "token_invalid", "缺少 access token")
	}
	var valid bool
	err := s.db.QueryRow(r.Context(), `
		SELECT d.user_id, d.id, s.access_expires_at > now()
		FROM sessions s JOIN devices d ON d.id = s.device_id
		WHERE s.access_hash = $1 AND d.revoked_at IS NULL`, tokenHash(token)).Scan(&r.userID, &r.deviceID, &valid)
	if errors.Is(err, pgx.ErrNoRows) {
		return fail(401, "token_invalid", "access token 無效")
	}
	if err == nil && !valid {
		return fail(401, "token_expired", "access token 已過期")
	}
	return err
}

// 每次計算使用 19 MiB 記憶體；限制並發，避免大量登入耗盡 NAS 記憶體。
var argonSlots = make(chan struct{}, 2)

func argon(ctx context.Context, password string, salt []byte) ([]byte, error) {
	select {
	case argonSlots <- struct{}{}:
	case <-ctx.Done():
		return nil, ctx.Err()
	}
	defer func() { <-argonSlots }()
	return argon2.IDKey([]byte(password), salt, 2, 19*1024, 1, 32), nil
}

const argonPrefix = "$argon2id$v=19$m=19456,t=2,p=1$"

func hashPassword(ctx context.Context, password string) (string, error) {
	salt := make([]byte, 16)
	rand.Read(salt)
	key, err := argon(ctx, password, salt)
	enc := base64.RawStdEncoding
	return argonPrefix + enc.EncodeToString(salt) + "$" + enc.EncodeToString(key), err
}

func verifyPassword(ctx context.Context, encoded, password string) (bool, error) {
	rest, ok := strings.CutPrefix(encoded, argonPrefix)
	saltB64, keyB64, ok2 := strings.Cut(rest, "$")
	if !ok || !ok2 {
		return false, errors.New("unsupported password hash")
	}
	salt, err := base64.RawStdEncoding.DecodeString(saltB64)
	if err != nil {
		return false, err
	}
	want, err := base64.RawStdEncoding.DecodeString(keyB64)
	if err != nil {
		return false, err
	}
	got, err := argon(ctx, password, salt)
	return err == nil && subtle.ConstantTimeCompare(got, want) == 1, err
}

// 帳號不存在時仍計算一次雜湊，避免從回應時間判斷帳號是否存在。
var dummyHash = argonPrefix + "AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"

func checkPassword(p string) error {
	if n := utf8.RuneCountInString(p); n < 8 || n > 128 {
		return invalid("密碼長度必須為 8 到 128")
	}
	return nil
}

func (s *Server) limitAuth(r *request) error {
	// API 不直接對外；X-Real-IP 由 Caddy 依 TRUSTED_PROXIES 覆寫
	ip := r.Header.Get("X-Real-IP")
	if ip == "" {
		ip, _, _ = net.SplitHostPort(r.RemoteAddr)
	}
	if !s.limiter.allow(ip) {
		return fail(429, "rate_limited", "嘗試次數過多，請稍後再試")
	}
	return nil
}

func isUnique(err error) bool {
	var pe *pgconn.PgError
	return errors.As(err, &pe) && pe.Code == "23505"
}

func (s *Server) createUser(ctx context.Context, username, password string) (user, error) {
	u := user{}
	if !usernameRE.MatchString(username) {
		return u, invalid("使用者名稱必須為 3 到 32 個英數字、底線、點或連字號")
	}
	if err := checkPassword(password); err != nil {
		return u, err
	}
	hash, err := hashPassword(ctx, password)
	if err != nil {
		return u, err
	}
	err = s.db.QueryRow(ctx, `INSERT INTO users (username, password_hash) VALUES ($1, $2) RETURNING id, username, created_at`,
		username, hash).Scan(&u.ID, &u.Username, &u.CreatedAt)
	if isUnique(err) {
		return u, fail(409, "username_taken", "使用者名稱已被使用")
	}
	return u, err
}

// CreateUser 供本機管理指令使用，回傳隨機密碼。
func (s *Server) CreateUser(ctx context.Context, username string) (string, error) {
	password := rand.Text()
	u, err := s.createUser(ctx, username, password)
	if err == nil {
		slog.Info("audit", "event", "user_created", "user_id", u.ID)
	}
	return password, err
}

// ResetPassword 供本機管理指令使用，重設密碼並登出所有裝置。
func (s *Server) ResetPassword(ctx context.Context, username string) (string, error) {
	password := rand.Text()
	hash, err := hashPassword(ctx, password)
	if err != nil {
		return "", err
	}
	return password, s.tx(ctx, func(tx pgx.Tx) error {
		var id string
		err := tx.QueryRow(ctx, `UPDATE users SET password_hash = $2 WHERE lower(username) = lower($1) RETURNING id`, username, hash).Scan(&id)
		if errors.Is(err, pgx.ErrNoRows) {
			return fmt.Errorf("找不到使用者 %q", username)
		}
		if err != nil {
			return err
		}
		slog.Info("audit", "event", "password_reset", "user_id", id)
		return dropSessions(ctx, tx, id, "")
	})
}

// dropSessions 登出使用者除 exceptDevice 外的所有裝置。
func dropSessions(ctx context.Context, tx pgx.Tx, userID, exceptDevice string) error {
	_, err := tx.Exec(ctx, `DELETE FROM sessions s USING devices d
		WHERE d.id = s.device_id AND d.user_id = $1 AND d.id::text <> $2`, userID, exceptDevice)
	return err
}

func (s *Server) register(w http.ResponseWriter, r *request) error {
	if !s.cfg.AllowRegistration {
		return fail(403, "registration_disabled", "註冊已關閉")
	}
	if err := s.limitAuth(r); err != nil {
		return err
	}
	var in struct{ Username, Password string }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	u, err := s.createUser(r.Context(), in.Username, in.Password)
	if err != nil {
		return err
	}
	return writeJSON(w, 201, u)
}

func (s *Server) login(w http.ResponseWriter, r *request) error {
	if err := s.limitAuth(r); err != nil {
		return err
	}
	var in struct{ Username, Password, InstallationID, DeviceName, Platform string }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	installation, err := parseUUID("installationId", in.InstallationID)
	if err != nil {
		return err
	}
	if err := checkText("deviceName", in.DeviceName, 1, 64); err != nil {
		return err
	}
	if in.Platform != "windows" && in.Platform != "linux" && in.Platform != "android" {
		return invalid("platform 必須為 windows、linux 或 android")
	}

	ctx := r.Context()
	var out struct {
		tokens
		User   user   `json:"user"`
		Device device `json:"device"`
	}
	hash := dummyHash
	if usernameRE.MatchString(in.Username) {
		err = s.db.QueryRow(ctx, `SELECT id, username, created_at, password_hash FROM users WHERE lower(username) = lower($1)`, in.Username).
			Scan(&out.User.ID, &out.User.Username, &out.User.CreatedAt, &hash)
		if err != nil && !errors.Is(err, pgx.ErrNoRows) {
			return err
		}
	}
	ok, err := verifyPassword(ctx, hash, in.Password)
	if err != nil {
		return err
	}
	if !ok || out.User.ID == "" {
		return fail(401, "invalid_credentials", "帳號或密碼錯誤")
	}

	out.tokens = newTokens()
	var deviceCreated bool
	err = s.tx(ctx, func(tx pgx.Tx) error {
		d := &out.Device
		err := tx.QueryRow(ctx, `
			INSERT INTO devices (user_id, installation_id, name, platform) VALUES ($1, $2, $3, $4)
			ON CONFLICT (user_id, installation_id) WHERE revoked_at IS NULL
			DO UPDATE SET name = excluded.name, platform = excluded.platform, last_seen_at = now()
			RETURNING id, name, platform, last_seen_at, created_at, (xmax = 0)`,
			out.User.ID, installation, in.DeviceName, in.Platform).
			Scan(&d.ID, &d.Name, &d.Platform, &d.LastSeenAt, &d.CreatedAt, &deviceCreated)
		if err != nil {
			return err
		}
		_, err = tx.Exec(ctx, `
			INSERT INTO sessions VALUES ($1, $2, $3, $4, $5)
			ON CONFLICT (device_id) DO UPDATE SET access_hash = excluded.access_hash, access_expires_at = excluded.access_expires_at,
				refresh_hash = excluded.refresh_hash, refresh_expires_at = excluded.refresh_expires_at`,
			d.ID, tokenHash(out.AccessToken), time.Now().Add(accessTTL), tokenHash(out.RefreshToken), time.Now().Add(refreshTTL))
		return err
	})
	if err != nil {
		return err
	}
	if deviceCreated {
		slog.Info("audit", "event", "device_registered", "user_id", out.User.ID, "device_id", out.Device.ID, "platform", out.Device.Platform)
	}
	slog.Info("audit", "event", "login", "user_id", out.User.ID, "device_id", out.Device.ID)
	return writeJSON(w, 200, out)
}

func (s *Server) refresh(w http.ResponseWriter, r *request) error {
	var in struct{ RefreshToken string }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	t := newTokens()
	tag, err := s.db.Exec(r.Context(), `
		WITH renewed AS (
			UPDATE sessions SET access_hash = $2, access_expires_at = $3, refresh_hash = $4, refresh_expires_at = $5
			WHERE refresh_hash = $1 AND refresh_expires_at > now() RETURNING device_id)
		UPDATE devices SET last_seen_at = now() WHERE id IN (SELECT device_id FROM renewed)`,
		tokenHash(in.RefreshToken), tokenHash(t.AccessToken), time.Now().Add(accessTTL), tokenHash(t.RefreshToken), time.Now().Add(refreshTTL))
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return fail(401, "token_invalid", "refresh token 無效、過期或已撤銷")
	}
	return writeJSON(w, 200, t)
}

func (s *Server) logout(w http.ResponseWriter, r *request) error {
	var in struct{ RefreshToken string }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	if _, err := s.db.Exec(r.Context(), `DELETE FROM sessions WHERE refresh_hash = $1`, tokenHash(in.RefreshToken)); err != nil {
		return err
	}
	return noContent(w)
}

func (s *Server) changePassword(w http.ResponseWriter, r *request) error {
	if err := s.limitAuth(r); err != nil {
		return err
	}
	var in struct{ CurrentPassword, NewPassword string }
	if err := readJSON(w, r, maxBody, &in); err != nil {
		return err
	}
	if err := checkPassword(in.NewPassword); err != nil {
		return err
	}
	ctx := r.Context()
	var current string
	if err := s.db.QueryRow(ctx, `SELECT password_hash FROM users WHERE id = $1`, r.userID).Scan(&current); err != nil {
		return err
	}
	if ok, err := verifyPassword(ctx, current, in.CurrentPassword); err != nil {
		return err
	} else if !ok {
		return fail(401, "invalid_credentials", "目前密碼錯誤")
	}
	hash, err := hashPassword(ctx, in.NewPassword)
	if err != nil {
		return err
	}
	err = s.tx(ctx, func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, `UPDATE users SET password_hash = $2 WHERE id = $1`, r.userID, hash); err != nil {
			return err
		}
		return dropSessions(ctx, tx, r.userID, r.deviceID)
	})
	if err != nil {
		return err
	}
	slog.Info("audit", "event", "password_changed", "user_id", r.userID, "device_id", r.deviceID)
	return noContent(w)
}

func (s *Server) listDevices(w http.ResponseWriter, r *request) error {
	list, err := collect[device](r.Context(), s.db, `SELECT id, name, platform, last_seen_at, created_at
		FROM devices WHERE user_id = $1 AND revoked_at IS NULL ORDER BY created_at`, r.userID)
	if err != nil {
		return err
	}
	return writeJSON(w, 200, map[string]any{"devices": list})
}

func (s *Server) revokeDevice(w http.ResponseWriter, r *request) error {
	notFound := fail(404, "device_not_found", "裝置不存在")
	id, err := r.pathID("deviceId", notFound)
	if err != nil {
		return err
	}
	ctx := r.Context()
	err = s.tx(ctx, func(tx pgx.Tx) error {
		tag, err := tx.Exec(ctx, `UPDATE devices SET revoked_at = now() WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL`, id, r.userID)
		if err != nil {
			return err
		}
		if tag.RowsAffected() == 0 {
			return notFound
		}
		if _, err := tx.Exec(ctx, `DELETE FROM target_bindings WHERE device_id = $1`, id); err != nil {
			return err
		}
		_, err = tx.Exec(ctx, `DELETE FROM sessions WHERE device_id = $1`, id)
		return err
	})
	if err != nil {
		return err
	}
	slog.Info("audit", "event", "device_revoked", "user_id", r.userID, "device_id", id)
	return noContent(w)
}
