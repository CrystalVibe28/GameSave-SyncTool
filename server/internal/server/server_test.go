package server

import (
	"bytes"
	"context"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"
	"uuid"

	"savehub/server/internal/blobstore"
)

// 契約與實作的端點必須一致。
func TestRoutesMatchOpenAPI(t *testing.T) {
	b, err := os.ReadFile("../../../api/openapi.yaml")
	if err != nil {
		t.Fatal(err)
	}
	var spec, impl []string
	path := ""
	for line := range strings.Lines(string(b)) {
		if m := regexp.MustCompile(`^  (/\S+):`).FindStringSubmatch(line); m != nil {
			path = m[1]
		} else if m := regexp.MustCompile(`^    (get|put|post|delete|head|patch):`).FindStringSubmatch(line); m != nil && path != "" {
			spec = append(spec, strings.ToUpper(m[1])+" "+path)
		} else if strings.HasPrefix(line, "components:") {
			break
		}
	}
	for _, r := range (&Server{}).routes() {
		impl = append(impl, r.pattern)
	}
	slices.Sort(spec)
	slices.Sort(impl)
	if !slices.Equal(spec, impl) {
		t.Fatalf("spec: %v\nimpl: %v", spec, impl)
	}
}

func TestCheckEntries(t *testing.T) {
	ok := [][]string{{"a.sav", "dir/b.sav", "dir/c/d"}, {"存檔 01.rpgsave", "console.txt", "com10", ".hidden"}, {"sub/.savehub/x"}, {"Dir/a", "Dir/b", "Dir/Sub/c"}, {"\u212aDir/a", "\u212aDir/b"}}
	bad := [][]string{
		{"../x"}, {"a/../b"}, {"/abs"}, {"a/"}, {"a//b"}, {"."}, {"./a"}, {""}, {`C:\x`}, {`a\b`}, {"C:/x"}, {"a:stream"},
		{"x\x00y"}, {"x\ny"}, {"a?"}, {"name."}, {"name "}, {"CON"}, {"nul.txt"}, {"a/Lpt1.sav"}, {"con .txt"},
		{".savehub/metadata.db"}, {".SaveHub/x"}, {strings.Repeat("a", 256)},
		{"Save.dat", "save.dat"}, {"a", "a"}, {"foo", "foo/bar"}, {"foo/bar", "Foo"},
		{"Dir/a", "dir/b"}, {"x/Dir/a", "x/dir/b"}, {"Dir/x/a", "dir/x/b"}, {"\u212adir/a", "kdir/b"},
	}
	check := func(paths []string) error {
		var list []fileEntry
		for _, p := range paths {
			list = append(list, fileEntry{Path: p})
		}
		slices.SortFunc(list, func(a, b fileEntry) int { return strings.Compare(a.Path, b.Path) })
		return checkEntries("directory", list)
	}
	for _, p := range ok {
		if err := check(p); err != nil {
			t.Errorf("%q rejected: %v", p, err)
		}
	}
	for _, p := range bad {
		if check(p) == nil {
			t.Errorf("%q accepted", p)
		}
	}
	if checkEntries("file", []fileEntry{{Path: "."}}) != nil || checkEntries("file", []fileEntry{{Path: "save.dat"}}) == nil {
		t.Error("kind=file must use path \".\"")
	}
}

// 契約的 pattern 必須與實作接受相同的規則。
func TestPortableGlob(t *testing.T) {
	b, err := os.ReadFile("../../../api/openapi.yaml")
	if err != nil {
		t.Fatal(err)
	}
	m := regexp.MustCompile(`    GlobPattern:\n(?:      .*\n)*?      pattern: '(.*)'\n`).FindSubmatch(b)
	if m == nil {
		t.Fatal("GlobPattern not found")
	}
	spec := regexp.MustCompile(string(m[1]))
	for _, p := range []string{"**/*", ".savehub/**", "*.sav", "**/*.tmp", "Save*.rvdata2", "www/save/*", "**/cache/**", "a*/b*", "存檔 01.dat"} {
		if !portableGlob(p) || !spec.MatchString(p) {
			t.Errorf("%q rejected", p)
		}
	}
	for _, p := range []string{"", "**", "/**", "**/", "**/**", "a/**/b", "a**", "*a*", "a?", "[ab]", "*.{a,b}", `a\b`, "/a", "a/", "a//b", "a\n//b", "a\n/"} {
		if portableGlob(p) || spec.MatchString(p) {
			t.Errorf("%q accepted", p)
		}
	}
}

// 既有的進階規則不強制移除，但不可新增，也不可搬到另一個欄位。
func TestStoredPatternsAreKept(t *testing.T) {
	e := newEnv(t)
	a, _, game, target := pair(e)
	a.do("POST", "/games/"+game+"/sync-targets", obj{"key": "bad", "kind": "directory", "includePatterns": []string{"*.{a,b}"}}).want(400, "validation_error")
	url := "/sync-targets/" + target
	a.do("PUT", url, obj{"excludePatterns": []string{"a?"}}).want(400, "validation_error")
	e.exec(`UPDATE sync_targets SET include_patterns = '{"*.[ab]"}' WHERE id = $1`, target)
	r := a.do("PUT", url, obj{"includePatterns": []string{"*.[ab]"}, "excludePatterns": []string{"*.log"}}).want(200)
	if got := r.get("includePatterns").([]any); len(got) != 1 || got[0] != "*.[ab]" {
		t.Fatalf("%s", r.raw)
	}
	a.do("PUT", url, obj{"excludePatterns": []string{"*.[ab]"}}).want(400, "validation_error")
	a.do("PUT", url, obj{"includePatterns": []string{"*.a", "*.b"}}).want(200)
	a.do("PUT", url, obj{"includePatterns": []string{"*.[ab]"}}).want(400, "validation_error")
}

func TestAuthLifecycle(t *testing.T) {
	e := newEnv(t)
	anon := &client{e: e}
	// 沒有任何使用者時也不開放註冊
	anon.do("POST", "/auth/register", obj{"username": "mallory", "password": password}).want(403, "registration_disabled")
	e.user("Alice")
	bad := obj{"username": "alice", "password": "wrong password", "installationId": uuid.New().String(), "deviceName": "pc", "platform": "windows"}
	anon.do("POST", "/auth/login", bad).want(401, "invalid_credentials")
	bad["username"] = "nobody"
	anon.do("POST", "/auth/login", bad).want(401, "invalid_credentials")

	pc, phone := e.login("alice", "DESKTOP"), e.login("alice", "DESKTOP") // 同名但不同安裝
	if pc.device == phone.device {
		t.Fatal("different installations merged into one device")
	}
	first := pc.device
	old := *pc
	pc.relogin("改名")
	if pc.device != first {
		t.Fatal("same installation became a new device")
	}
	old.do("GET", "/games", nil).want(401, "token_invalid")

	r := pc.do("POST", "/auth/refresh", obj{"refreshToken": pc.refresh}).want(200)
	pc.do("GET", "/games", nil).want(401, "token_invalid")
	pc.do("POST", "/auth/refresh", obj{"refreshToken": pc.refresh}).want(401, "token_invalid")
	pc.token, pc.refresh = r.str("accessToken"), r.str("refreshToken")
	pc.do("GET", "/games", nil).want(200)

	e.exec(`UPDATE sessions SET access_expires_at = now() - interval '1 second' WHERE device_id = $1`, pc.device)
	pc.do("GET", "/games", nil).want(401, "token_expired")
	// access token 過期後仍可登出
	pc.do("POST", "/auth/logout", obj{"refreshToken": pc.refresh}).want(204)
	pc.do("POST", "/auth/refresh", obj{"refreshToken": pc.refresh}).want(401)
	pc.relogin("pc")

	// 撤銷立即生效；重新登入成為新裝置
	pc.do("DELETE", "/devices/"+phone.device, nil).want(204)
	phone.do("GET", "/games", nil).want(401, "token_invalid")
	revoked := phone.device
	phone.relogin("phone")
	if phone.device == revoked {
		t.Fatal("revoked device came back")
	}

	pc.do("POST", "/auth/password", obj{"currentPassword": "nope nope", "newPassword": "another password"}).want(401, "invalid_credentials")
	pc.do("POST", "/auth/password", obj{"currentPassword": password, "newPassword": "another password"}).want(204)
	pc.do("GET", "/games", nil).want(200)
	phone.do("GET", "/games", nil).want(401)

	if _, err := e.ResetPassword(context.Background(), "ALICE"); err != nil {
		t.Fatal(err)
	}
	pc.do("GET", "/games", nil).want(401)
	if e.count(`SELECT count(*) FROM sessions WHERE octet_length(access_hash) <> 32`) != 0 {
		t.Fatal("token stored unhashed")
	}
}

func TestLoginRateLimit(t *testing.T) {
	e := newEnv(t)
	e.limiter.limit = 2
	anon := &client{e: e}
	in := obj{"username": "x", "password": "y", "installationId": uuid.New().String(), "deviceName": "pc", "platform": "linux"}
	anon.do("POST", "/auth/login", in).want(401)
	anon.do("POST", "/auth/login", in).want(401)
	if r := anon.do("POST", "/auth/login", in).want(429, "rate_limited"); r.header.Get("Retry-After") == "" {
		t.Fatal("missing Retry-After")
	}
	anon.send("POST", "/api/v1/auth/login", strings.NewReader("{}"), "X-Real-IP", "203.0.113.9").want(400)
}

// 其他使用者的資源在每個端點都必須是 404。
func TestOtherUsersResourcesAreHidden(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	e.user("mallory")
	a, a2, m := e.login("alice", "pc"), e.login("alice", "phone"), e.login("mallory", "evil")
	game := a.game("G")
	target := a.target(game, "save", "directory")
	a.bind(target)
	a2.bind(target)
	a.sync(game, map[string]files{"save": {"f": "secret"}}).want(200)
	a2.bind(target, true)
	conflict := a2.sync(game, map[string]files{"save": {"f": "other"}}).want(409, "snapshot_conflict").str("error.conflictId")
	latest, _ := a.latest(game)

	replace := strings.NewReplacer("{gameId}", game, "{targetId}", target, "{snapshotId}", latest,
		"{conflictId}", conflict, "{deviceId}", a.device, "{hash}", sum("secret"))
	body := obj{"name": "x", "key": "k", "kind": "file", "localPathHint": "x", "pinned": true, "maxSnapshots": 1, "keepDailyDays": 0,
		"resolution": "keep_local", "expectedLatestSnapshotId": latest, "operationId": uuid.New().String(), "baseSnapshotId": nil,
		"configVersion": 1, "targets": []obj{}}
	for _, r := range e.routes() {
		method, path, _ := strings.Cut(r.pattern, " ")
		if !strings.Contains(path, "{") || method == "PUT" && strings.Contains(path, "blobs") {
			continue
		}
		if got := m.do(method, strings.TrimPrefix(replace.Replace(path), "/api/v1"), body); got.status != 404 {
			t.Errorf("%s: %d %s", r.pattern, got.status, got.raw)
		}
	}
	if n := len(m.do("GET", "/conflicts?status=all", nil).want(200).get("conflicts").([]any)); n != 0 {
		t.Errorf("sees %d foreign conflicts", n)
	}
	a.do("GET", "/games/"+game, nil).want(200)
	(&client{e: e}).do("GET", "/blobs/"+sum("secret"), nil).want(401)
	(&client{e: e}).do("GET", "/nope", nil).want(404, "not_found")
}

func TestBlobTransfer(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	c := e.login("alice", "pc")
	data := bytes.Repeat([]byte("0123456789abcdef"), 150_000) // 2.4 MB，超過單次上限
	url := "/api/v1/blobs/" + sum(string(data))
	c.send("PUT", url, bytes.NewReader(data)).want(413, "upload_too_large")
	c.send("PUT", url, bytes.NewReader(data[:1<<20]), "Content-Range", "bytes 0-1048575/2400000").want(202)
	if off := c.send("HEAD", url, nil).want(404).header.Get("Upload-Offset"); off != "1048576" {
		t.Fatalf("Upload-Offset = %q", off)
	}
	// 回應遺失後重送同一段，要能得知正確位置
	if r := c.send("PUT", url, bytes.NewReader(data[:1<<20]), "Content-Range", "bytes 0-1048575/2400000").want(409, "upload_offset_mismatch"); r.header.Get("Upload-Offset") != "1048576" {
		t.Fatal("missing Upload-Offset")
	}
	c.send("PUT", url, bytes.NewReader(data[1<<20:2<<20]), "Content-Range", "bytes 1048576-2097151/2400000").want(202)
	c.send("PUT", url, bytes.NewReader(data[2<<20:]), "Content-Range", "bytes 2097152-2399999/2400000").want(204)
	c.send("PUT", url, bytes.NewReader(data[:10]), "Content-Range", "bytes 0-9/2400000").want(204) // 已存在
	if r := c.send("HEAD", url, nil).want(200); r.header.Get("Content-Length") != "2400000" ||
		r.header.Get("ETag") != `"`+sum(string(data))+`"` ||
		r.header.Get("Accept-Ranges") != "bytes" ||
		r.header.Get("Content-Type") != "application/octet-stream" {
		t.Fatalf("HEAD headers = %v", r.header)
	}
	if r := c.send("GET", url, nil).want(200); !bytes.Equal(r.raw, data) ||
		r.header.Get("ETag") != `"`+sum(string(data))+`"` ||
		r.header.Get("Accept-Ranges") != "bytes" {
		t.Fatal("content or headers differ")
	}
	r := c.send("GET", url, nil, "Range", "bytes=2399990-").want(206)
	if string(r.raw) != string(data[2399990:]) || r.header.Get("Content-Range") != "bytes 2399990-2399999/2400000" {
		t.Fatalf("range: %q %q", r.raw, r.header.Get("Content-Range"))
	}
	r = c.send("GET", url, nil, "Range", "bytes=-10").want(206)
	if string(r.raw) != string(data[2399990:]) || r.header.Get("Content-Range") != "bytes 2399990-2399999/2400000" {
		t.Fatalf("suffix range: %q %q", r.raw, r.header.Get("Content-Range"))
	}
	// multi-range 忽略 Range 回 200，不回傳 multipart/byteranges
	if r := c.send("GET", url, nil, "Range", "bytes=0-1, 2-3").want(200); !bytes.Equal(r.raw, data) {
		t.Fatal("multi-range did not return full content")
	}
	if r := c.send("GET", url, nil, "Range", "bytes=2400000-").want(416, "range_not_satisfiable"); r.header.Get("Content-Range") != "bytes */2400000" {
		t.Fatalf("416 Content-Range = %q", r.header.Get("Content-Range"))
	}

	c.send("PUT", "/api/v1/blobs/"+sum("a"), strings.NewReader("b")).want(400, "blob_hash_mismatch")
	c.send("PUT", "/api/v1/blobs/"+sum("a"), struct{ *strings.Reader }{strings.NewReader("a")}).want(411)
	c.send("PUT", url, strings.NewReader("abc"), "Content-Range", "bytes 0-9/10").want(400)
	c.send("PUT", "/api/v1/blobs/"+sum("z"), strings.NewReader("z"), "Content-Range", "bytes 0-0/99999999").want(413, "blob_too_large")
	c.put("").want(204)
	c.send("GET", "/api/v1/blobs/"+sum(""), nil).want(200)
	if r := c.send("GET", "/api/v1/blobs/"+sum(""), nil, "Range", "bytes=0-").want(416, "range_not_satisfiable"); r.header.Get("Content-Range") != "bytes */0" {
		t.Fatalf("empty blob 416 Content-Range = %q", r.header.Get("Content-Range"))
	}
	c.send("GET", "/api/v1/blobs/..%2f..%2fetc", nil).want(404)
}

func TestParseSingleByteRange(t *testing.T) {
	cases := []struct {
		header        string
		size          int64
		start, end    int64
		ok, unsatisfy bool
	}{
		{"", 100, 0, 0, false, false},
		{"bytes=0-9", 100, 0, 9, true, false},
		{"bytes=10-", 100, 10, 99, true, false},
		{"bytes=50-500", 100, 50, 99, true, false},
		{"bytes=-10", 100, 90, 99, true, false},
		{"bytes=-500", 100, 0, 99, true, false},
		{"bytes=100-", 100, 0, 0, false, true},
		{"bytes=100-120", 100, 0, 0, false, true},
		{"bytes=-0", 100, 0, 0, false, true},
		{"bytes=0-", 0, 0, 0, false, true},
		{"bytes=-1", 0, 0, 0, false, true},
		{"bytes=0-1, 2-3", 100, 0, 0, false, false},
		{"items=0-5", 100, 0, 0, false, false},
		{"bytes=10-5", 100, 0, 0, false, false},
		{"bytes=+0-5", 100, 0, 0, false, false},
		{"bytes=-", 100, 0, 0, false, false},
	}
	for _, tc := range cases {
		s, e, ok, unsat := parseSingleByteRange(tc.header, tc.size)
		if s != tc.start || e != tc.end || ok != tc.ok || unsat != tc.unsatisfy {
			t.Errorf("parseSingleByteRange(%q, %d) = (%d,%d,%v,%v), want (%d,%d,%v,%v)",
				tc.header, tc.size, s, e, ok, unsat, tc.start, tc.end, tc.ok, tc.unsatisfy)
		}
	}
}

func TestHeadAndGetDiskConsistency(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	c := e.login("alice", "pc")
	content := "hello-consistency"
	h := sum(content)
	c.put(content).want(204)

	// 刪除磁碟上的實體檔案：HEAD 與 GET 都必須回 404 並標記 missing，且 PUT 可補傳修復
	diskPath := filepath.Join(e.dir, e.userID("alice"), h[:2], h)
	if err := os.Remove(diskPath); err != nil {
		t.Fatal(err)
	}
	if r := c.send("HEAD", "/api/v1/blobs/"+h, nil).want(404); r.header.Get("Upload-Offset") != "0" {
		t.Fatalf("HEAD Upload-Offset = %q", r.header.Get("Upload-Offset"))
	}
	c.send("GET", "/api/v1/blobs/"+h, nil).want(404, "blob_not_found")
	if e.count(`SELECT count(*) FROM blobs WHERE hash = $1 AND missing`, h) != 1 {
		t.Fatal("missing flag not set")
	}
	c.put(content).want(204)
	c.send("HEAD", "/api/v1/blobs/"+h, nil).want(200)
	if r := c.send("GET", "/api/v1/blobs/"+h, nil).want(200); string(r.raw) != content {
		t.Fatalf("repaired content = %q", r.raw)
	}
}

// 讀取發現檔案異常時若有上傳持鎖，檔案可能即將或剛剛補好，不可標記遺失。
func TestReadDoesNotMarkBlobBeingRepaired(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	c := e.login("alice", "pc")
	content := "repair-race"
	h, uid := sum(content), e.userID("alice")
	c.put(content).want(204)
	path := filepath.Join(e.dir, uid, h[:2], h)

	for name, damage := range map[string]func() error{
		"missing":   func() error { return os.Remove(path) },
		"truncated": func() error { return os.Truncate(path, 1) },
	} {
		if err := damage(); err != nil {
			t.Fatal(err)
		}
		unlock, ok := e.blobs.TryLock(blobstore.Key{User: uid, Hash: h})
		if !ok {
			t.Fatal("blob unexpectedly locked")
		}
		c.send("GET", "/api/v1/blobs/"+h, nil).want(404, "blob_not_found")
		c.send("HEAD", "/api/v1/blobs/"+h, nil).want(404)
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
		unlock()
		if e.count(`SELECT count(*) FROM blobs WHERE missing`) != 0 {
			t.Fatalf("%s: read marked a blob that was being repaired", name)
		}
		c.send("GET", "/api/v1/blobs/"+h, nil).want(200)
	}
}

func TestStorageProtection(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	c := e.login("alice", "pc")
	c.put("x").want(204)
	c.do("GET", "/health/ready", nil).want(200)
	if r := c.do("GET", "/storage", nil).want(200); r.str("status") != "ok" || r.get("usedBytes") != 1.0 {
		t.Fatalf("%s", r.raw)
	}
	e.exec(`UPDATE blobs SET unreferenced_since = now() - interval '30 days'`)

	// NAS 沒掛載：標記檔不在，但目錄仍可寫入
	marker := filepath.Join(e.dir, ".savehub-storage")
	os.Rename(marker, marker+".bak")
	e.readyAt = e.readyAt.AddDate(0, 0, -1)
	c.do("GET", "/health/ready", nil).want(503)
	c.put("y").want(503, "storage_unavailable")
	c.do("GET", "/blobs/"+sum("x"), nil).want(503, "storage_unavailable")
	c.do("HEAD", "/blobs/"+sum("x"), nil).want(503)
	if r := c.do("GET", "/storage", nil).want(200); r.str("status") != "unavailable" {
		t.Fatalf("%s", r.raw)
	}
	if e.Cleanup(context.Background()) == nil || e.count(`SELECT count(*) FROM blobs`) != 1 {
		t.Fatal("cleanup ran against the wrong storage")
	}
	os.Rename(marker+".bak", marker)
	e.cleanup()
	if e.count(`SELECT count(*) FROM blobs`) != 0 {
		t.Fatal("expired blob kept")
	}
}

func TestVerifyMarksDamageAndClientRepairs(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	c := e.login("alice", "pc")
	game := c.game("G")
	c.bind(c.target(game, "save", "directory"))
	saves := map[string]files{"save": {"a": "one", "b": "two"}}
	c.sync(game, saves).want(200)

	path := filepath.Join(e.dir, e.userID("alice"), sum("one")[:2], sum("one"))
	if err := os.WriteFile(path, []byte("0ne"), 0o600); err != nil {
		t.Fatal(err)
	}
	if n, bad, err := e.Verify(context.Background(), false); n != 2 || bad != 0 || err != nil {
		t.Fatal(n, bad, err)
	}
	if _, bad, _ := e.Verify(context.Background(), true); bad != 1 {
		t.Fatal("corruption not detected")
	}
	e.Verify(context.Background(), false) // 快速檢查不可清除損壞標記
	c.do("GET", "/blobs/"+sum("one"), nil).want(404)
	c.do("POST", "/snapshots/"+c.base.(string)+"/publish", obj{"expectedLatestSnapshotId": c.base}).want(400, "snapshot_blobs_missing")
	c.sync(game, saves).want(200)
	c.do("GET", "/blobs/"+sum("one"), nil).want(200)
	if _, bad, _ := e.Verify(context.Background(), true); bad != 0 {
		t.Fatal("not repaired")
	}
}

func (e *env) userID(name string) (id string) {
	e.db.QueryRow(context.Background(), `SELECT id FROM users WHERE username = $1`, name).Scan(&id)
	return id
}
