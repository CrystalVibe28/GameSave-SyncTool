package server

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"
	"uuid"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"savehub/server/internal/blobstore"
)

func TestMain(m *testing.M) {
	slog.SetDefault(slog.New(slog.DiscardHandler))
	os.Exit(m.Run())
}

type env struct {
	*Server
	t   *testing.T
	url string
	dir string
}

// newEnv 為每個測試建立獨立的 schema 與 blob 目錄。
func newEnv(t *testing.T) *env {
	t.Helper()
	admin := os.Getenv("TEST_DATABASE_URL")
	if admin == "" {
		t.Skip("未設定 TEST_DATABASE_URL")
	}
	t.Parallel()
	ctx := context.Background()
	conn, err := pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	name := "savehub_test_" + strings.ReplaceAll(uuid.New().String(), "-", "")
	if _, err := conn.Exec(ctx, "CREATE SCHEMA "+name); err != nil {
		t.Fatal(err)
	}
	cfg, err := pgxpool.ParseConfig(admin)
	if err != nil {
		t.Fatal(err)
	}
	cfg.ConnConfig.RuntimeParams["search_path"] = name
	cfg.MaxConns = 8
	db, err := pgxpool.NewWithConfig(ctx, cfg)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		db.Close()
		conn.Exec(ctx, "DROP SCHEMA "+name+" CASCADE")
		conn.Close(ctx)
	})
	for range 2 { // 重複執行 migration 必須無害
		if err := Migrate(ctx, db); err != nil {
			t.Fatal(err)
		}
	}
	dir := t.TempDir()
	blobs := blobstore.New(dir, 0)
	if err := AttachStorage(ctx, db, blobs); err != nil {
		t.Fatal(err)
	}
	s := New(Config{MaxUploadBytes: 1 << 20, MaxBlobBytes: 8 << 20, GraceDays: 7, LoginPerMinute: 1000}, db, blobs)
	ts := httptest.NewServer(s.Handler())
	t.Cleanup(ts.Close)
	return &env{s, t, ts.URL, dir}
}

func (e *env) exec(sql string, args ...any) {
	e.t.Helper()
	if _, err := e.db.Exec(context.Background(), sql, args...); err != nil {
		e.t.Fatal(err)
	}
}

func (e *env) count(sql string, args ...any) (n int) {
	e.t.Helper()
	if err := e.db.QueryRow(context.Background(), sql, args...).Scan(&n); err != nil {
		e.t.Fatal(err)
	}
	return n
}

func (e *env) cleanup() {
	e.t.Helper()
	if err := e.Cleanup(context.Background()); err != nil {
		e.t.Fatal(err)
	}
}

type obj = map[string]any

type reply struct {
	t      *testing.T
	status int
	header http.Header
	raw    []byte
	body   obj
}

func (r reply) want(status int, code ...string) reply {
	r.t.Helper()
	if r.status != status || (len(code) > 0 && r.code() != code[0]) {
		r.t.Fatalf("got %d %s, want %d %v", r.status, r.raw, status, code)
	}
	return r
}

func (r reply) code() string {
	e, _ := r.body["error"].(obj)
	c, _ := e["code"].(string)
	return c
}

// get 以 a.b.c 形式取值。
func (r reply) get(path string) any {
	var v any = r.body
	for _, k := range strings.Split(path, ".") {
		m, _ := v.(obj)
		v = m[k]
	}
	return v
}
func (r reply) str(path string) string { s, _ := r.get(path).(string); return s }

type client struct {
	e                      *env
	token, refresh, device string
	username, installation string
	base                   any
}

func (c *client) send(method, path string, body io.Reader, header ...string) reply {
	c.e.t.Helper()
	req, err := http.NewRequest(method, c.e.url+path, body)
	if err != nil {
		c.e.t.Fatal(err)
	}
	if c.token != "" {
		req.Header.Set("Authorization", "Bearer "+c.token)
	}
	for i := 0; i < len(header); i += 2 {
		req.Header.Set(header[i], header[i+1])
	}
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		c.e.t.Fatal(err)
	}
	defer res.Body.Close()
	out := reply{t: c.e.t, status: res.StatusCode, header: res.Header}
	out.raw, _ = io.ReadAll(res.Body)
	json.Unmarshal(out.raw, &out.body)
	return out
}

func (c *client) do(method, path string, body any) reply {
	c.e.t.Helper()
	b, err := json.Marshal(body)
	if err != nil {
		c.e.t.Fatal(err)
	}
	return c.send(method, "/api/v1"+path, bytes.NewReader(b))
}

const password = "correct horse"

func (e *env) user(name string) {
	e.t.Helper()
	if _, err := e.createUser(context.Background(), name, password); err != nil {
		e.t.Fatal(err)
	}
}

// login 以新的安裝 ID 登入，相當於一台新裝置。
func (e *env) login(name, deviceName string) *client {
	e.t.Helper()
	c := &client{e: e, username: name, installation: uuid.New().String()}
	c.relogin(deviceName)
	return c
}

func (c *client) relogin(deviceName string) {
	c.e.t.Helper()
	r := c.do("POST", "/auth/login", obj{"username": c.username, "password": password, "installationId": c.installation,
		"deviceName": deviceName, "platform": "windows"}).want(200)
	c.token, c.refresh, c.device = r.str("accessToken"), r.str("refreshToken"), r.str("device.id")
}

func (c *client) game(name string) string {
	c.e.t.Helper()
	return c.do("POST", "/games", obj{"name": name}).want(201).str("id")
}

func (c *client) target(game, key, kind string) string {
	c.e.t.Helper()
	return c.do("POST", "/games/"+game+"/sync-targets", obj{"key": key, "kind": kind}).want(201).str("id")
}

func (c *client) bind(target string, linked ...bool) {
	c.e.t.Helper()
	in := obj{"localPathHint": "/saves/" + target}
	if len(linked) > 0 {
		in["linked"] = linked[0]
	}
	c.do("PUT", "/sync-targets/"+target+"/binding", in).want(200)
}

type files map[string]string // path -> 內容

func sum(content string) string {
	h := sha256.Sum256([]byte(content))
	return hex.EncodeToString(h[:])
}

func (c *client) snapshotBody(game string, targets map[string]files) obj {
	c.e.t.Helper()
	list := []obj{}
	for key, fs := range targets {
		entries := []obj{}
		for p, content := range fs {
			entries = append(entries, obj{"path": p, "hash": sum(content), "size": len(content), "modifiedAt": "2026-06-27T19:36:40Z"})
		}
		list = append(list, obj{"key": key, "entries": entries})
	}
	version := c.do("GET", "/games/"+game, nil).want(200).get("configVersion")
	return obj{"operationId": uuid.New().String(), "baseSnapshotId": c.base, "configVersion": version, "targets": list}
}

func (c *client) put(content string) reply {
	c.e.t.Helper()
	return c.send("PUT", "/api/v1/blobs/"+sum(content), strings.NewReader(content))
}

func (c *client) uploadMissing(created reply, targets map[string]files) {
	c.e.t.Helper()
	missing := map[string]bool{}
	for _, h := range created.get("missingBlobHashes").([]any) {
		missing[h.(string)] = true
	}
	for _, fs := range targets {
		for _, content := range fs {
			if missing[sum(content)] {
				c.put(content).want(204)
				delete(missing, sum(content))
			}
		}
	}
}

// begin 建立 snapshot 並上傳所有 blob，但不 complete。
func (c *client) begin(game string, targets map[string]files) string {
	c.e.t.Helper()
	r := c.do("POST", "/games/"+game+"/snapshots", c.snapshotBody(game, targets)).want(201)
	c.uploadMissing(r, targets)
	return r.str("snapshotId")
}

// sync 完成一次上傳；成功時推進 base。
func (c *client) sync(game string, targets map[string]files) reply {
	c.e.t.Helper()
	r := c.do("POST", "/snapshots/"+c.begin(game, targets)+"/complete", nil)
	if r.status == 200 {
		c.base = r.str("id")
	}
	return r
}

func (c *client) latest(game string) (string, map[string]string) {
	c.e.t.Helper()
	r := c.do("GET", "/games/"+game+"/latest", nil).want(200)
	return r.str("id"), manifest(r, "manifest")
}

// manifest 轉成 "key/path" -> hash。
func manifest(r reply, path string) map[string]string {
	out := map[string]string{}
	for _, v := range r.get(path + ".entries").([]any) {
		m := v.(obj)
		out[m["targetKey"].(string)+"/"+m["path"].(string)] = m["hash"].(string)
	}
	return out
}

func wantFiles(t *testing.T, got map[string]string, want map[string]string) {
	t.Helper()
	ok := len(got) == len(want)
	for p, content := range want {
		ok = ok && got[p] == sum(content)
	}
	if !ok {
		t.Fatalf("files = %v, want %v", got, want)
	}
}

func (c *client) history(game, status string) []string {
	c.e.t.Helper()
	ids := []string{}
	for _, v := range c.do("GET", "/games/"+game+"/snapshots?perPage=100&status="+status, nil).want(200).get("snapshots").([]any) {
		ids = append(ids, v.(obj)["id"].(string))
	}
	return ids
}

func daysAgo(n int) time.Time { return time.Now().AddDate(0, 0, -n) }
