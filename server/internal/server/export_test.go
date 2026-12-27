package server

import (
	"archive/zip"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"testing"

	"savehub/server/internal/blobstore"
)

func TestExportFiles(t *testing.T) {
	entry := func(key, path string) manifestEntry { return manifestEntry{key, fileEntry{Path: path}} }
	files, err := exportFiles([]manifestEntry{entry("con", "."), entry("save", "a/b/c.sav"), entry("save", "存檔 01")})
	if err != nil {
		t.Fatal(err)
	}
	for i, want := range []string{"file-con", "dir-save/a/b/c.sav", "dir-save/存檔 01"} {
		if files[i].ArchivePath != want {
			t.Errorf("path %q, want %q", files[i].ArchivePath, want)
		}
	}
	for _, bad := range [][]manifestEntry{
		{entry("save", "../x")}, {entry("save", "/x")}, {entry("save", `a\b`)}, {entry("../save", "x")}, {entry("save/x", ".")},
		{entry("save", "."), entry("save", "x")}, {entry("save", "!x"), entry("save", ".")},
		{entry("save", "A"), entry("save", "a")}, {entry("save", "a"), entry("save", "a/b")},
	} {
		if _, err := exportFiles(bad); err == nil {
			t.Errorf("%v accepted", bad)
		}
	}
}

// unzip 依文件規定的方式驗證匯出檔，回傳 "ZIP 內路徑" -> 內容。
func unzip(t *testing.T, r reply) (exportManifest, map[string]string) {
	t.Helper()
	r.want(200)
	zr, err := zip.NewReader(bytes.NewReader(r.raw), int64(len(r.raw)))
	if err != nil {
		t.Fatal(err)
	}
	if zr.File[0].Name != "manifest.json" {
		t.Fatalf("first entry is %q", zr.File[0].Name)
	}
	content := map[string]string{}
	for _, f := range zr.File {
		rc, err := f.Open()
		if err != nil {
			t.Fatal(err)
		}
		b, err := io.ReadAll(rc)
		if err != nil {
			t.Fatal(err)
		}
		if _, ok := content[f.Name]; ok {
			t.Fatalf("duplicate entry %q", f.Name)
		}
		content[f.Name] = string(b)
	}
	var m exportManifest
	if err := json.Unmarshal([]byte(content["manifest.json"]), &m); err != nil {
		t.Fatal(err)
	}
	delete(content, "manifest.json")
	if len(content) != len(m.Files) {
		t.Fatalf("%d entries, manifest lists %d", len(content), len(m.Files))
	}
	for _, f := range m.Files {
		if b, ok := content[f.ArchivePath]; !ok || int64(len(b)) != f.Size || sum(b) != f.Hash {
			t.Fatalf("entry %q does not match the manifest", f.ArchivePath)
		}
	}
	return m, content
}

func TestExportSnapshot(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	a.bind(a.target(game, "con", "file"))
	a.bind(a.target(game, "empty", "directory"))
	a.sync(game, map[string]files{
		"save":  {"f": "v2", "深/層/存檔 01.sav": "v2", "zero": ""},
		"con":   {".": "cfg"},
		"empty": {},
	}).want(200)
	v2 := a.base.(string)
	a.do("PUT", "/snapshots/"+v2+"/note", obj{"note": "通關"}).want(200)
	a.sync(game, map[string]files{"save": {"f": "v3"}, "con": {".": "cfg"}, "empty": {}}).want(200)

	// 任何裝置都能匯出指定的舊版本，且不影響最新版與綁定
	linked := e.count(`SELECT count(*) FROM target_bindings WHERE linked`)
	r := b.do("GET", "/snapshots/"+v2+"/export", nil)
	m, content := unzip(t, r)
	if r.header.Get("Content-Type") != "application/zip" {
		t.Fatalf("Content-Type = %q", r.header.Get("Content-Type"))
	}
	for path, want := range map[string]string{"dir-save/f": "v2", "dir-save/深/層/存檔 01.sav": "v2", "dir-save/zero": "", "file-con": "cfg"} {
		if got, ok := content[path]; !ok || got != want {
			t.Errorf("%s = %q (%v), want %q", path, got, ok, want)
		}
	}
	if m.FormatVersion != 1 || m.Game.ID != game || m.Game.Name != "G" || m.Snapshot.ID != v2 || m.Snapshot.Note != "通關" ||
		!equal(m.TargetKeys, []string{"con", "empty", "save"}) || len(m.Files) != 4 {
		t.Fatalf("manifest = %+v", m)
	}
	if id, _ := a.latest(game); id != a.base || e.count(`SELECT count(*) FROM target_bindings WHERE linked`) != linked {
		t.Fatal("export changed sync state")
	}

	// 衝突的本地版本只含該裝置提交的目標；上傳中的版本不能匯出
	id := b.sync(game, map[string]files{"save": {"f": "b"}}).want(409).str("error.conflictId")
	if m, _ := unzip(t, b.do("GET", "/snapshots/"+e.localSnapshot(id)+"/export", nil)); !equal(m.TargetKeys, []string{"save"}) {
		t.Fatalf("targetKeys = %v", m.TargetKeys)
	}
	pending := a.begin(game, map[string]files{"save": {"f": "v4"}, "con": {".": "cfg"}, "empty": {}})
	a.do("GET", "/snapshots/"+pending+"/export", nil).want(409, "snapshot_not_completed")
}

// 任何檔案有問題時，client 不可得到看似成功的匯出檔。
func TestExportNeverFakesSuccess(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	saves := map[string]files{"save": {"a": "good", "b": "evil"}}
	a.sync(game, saves).want(200)
	url := "/snapshots/" + a.base.(string) + "/export"
	blob := filepath.Join(e.dir, e.userID("alice"), sum("evil")[:2], sum("evil"))

	// 大小相同但內容損壞：串流途中才會發現，必須中斷連線
	if err := os.WriteFile(blob, []byte("EVIL"), 0o600); err != nil {
		t.Fatal(err)
	}
	req, err := http.NewRequest("GET", e.url+"/api/v1"+url, nil)
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Authorization", "Bearer "+a.token)
	// 中斷可能發生在標頭送出之前或之後；transport 也可能自動重送而得到 400
	if res, err := http.DefaultClient.Do(req); err == nil {
		_, err = io.ReadAll(res.Body)
		res.Body.Close()
		if res.StatusCode == 200 && err == nil {
			t.Fatal("corrupted export ended as a complete response")
		}
	}
	// 損壞已被記錄，之後在傳送前就拒絕；持有檔案的裝置同步後恢復
	a.do("GET", url, nil).want(400, "snapshot_blobs_missing")
	a.sync(game, saves).want(200)
	unzip(t, a.do("GET", url, nil))

	for _, damage := range []func() error{
		func() error { return os.WriteFile(blob, []byte("truncated?"), 0o600) },
		func() error { return os.Remove(blob) },
	} {
		if err := damage(); err != nil {
			t.Fatal(err)
		}
		a.do("GET", url, nil).want(400, "snapshot_blobs_missing")
		a.sync(game, saves).want(200)
	}

	// 儲存區離線不可誤標為遺失
	marker := filepath.Join(e.dir, ".savehub-storage")
	os.Rename(marker, marker+".bak")
	a.do("GET", url, nil).want(503, "storage_unavailable")
	os.Rename(marker+".bak", marker)
	unzip(t, a.do("GET", url, nil))
}

// 匯出讀到壞內容時，檔案可能已被補傳修好；只能依現行檔案標記。
func TestRecheckBlobTrustsCurrentFile(t *testing.T) {
	e := newEnv(t)
	a, _, _, _ := pair(e)
	k := blobstore.Key{User: e.userID("alice"), Hash: sum("v1")}
	missing := func() int { return e.count(`SELECT count(*) FROM blobs WHERE hash = $1 AND missing`, k.Hash) }
	// client 斷線不可影響標記
	ctx, cancel := context.WithCancel(context.Background())
	cancel()

	if err := e.recheckBlob(ctx, k, 2, true); err != nil || missing() != 0 {
		t.Fatalf("healthy blob: %v, missing = %d", err, missing())
	}
	if err := os.WriteFile(filepath.Join(e.dir, k.User, k.Hash[:2], k.Hash), []byte("V1"), 0o600); err != nil {
		t.Fatal(err)
	}
	unlock, _ := e.blobs.TryLock(k) // 正在補傳
	if err := e.recheckBlob(ctx, k, 2, true); !errors.Is(err, errBlobsMissing) || missing() != 0 {
		t.Fatalf("busy blob: %v, missing = %d", err, missing())
	}
	unlock()
	if err := e.recheckBlob(ctx, k, 2, true); !errors.Is(err, errBlobsMissing) || missing() != 1 {
		t.Fatalf("damaged blob: %v, missing = %d", err, missing())
	}
	a.put("v1").want(204)
	if err := e.recheckBlob(ctx, k, 2, true); err != nil || missing() != 0 {
		t.Fatalf("repaired blob: %v, missing = %d", err, missing())
	}
}

// 版本在讀取清單後被清除時，仍要依已載入的清單發現遺失的 blob。
func TestExportPreflightUsesLoadedFiles(t *testing.T) {
	e := newEnv(t)
	a, _, game, _ := pair(e)
	v1 := a.base.(string)
	a.sync(game, map[string]files{"save": {"f": "v2"}}).want(200)
	snap, err := e.loadSnapshot(context.Background(), v1)
	if err != nil {
		t.Fatal(err)
	}
	list, err := exportFiles(snap.Manifest.Entries)
	if err != nil {
		t.Fatal(err)
	}
	uid := e.userID("alice")
	e.exec(`DELETE FROM snapshots WHERE id = $1`, v1)
	if err := e.checkExportBlobs(context.Background(), uid, list); err != nil {
		t.Fatal(err)
	}
	// 只有資料庫知道的損壞：磁碟上大小仍相符
	e.exec(`UPDATE blobs SET missing = true WHERE hash = $1`, sum("v1"))
	if err := e.checkExportBlobs(context.Background(), uid, list); !errors.Is(err, errBlobsMissing) {
		t.Fatalf("missing blob not detected: %v", err)
	}
	if err := e.checkExportBlobs(context.Background(), uid, nil); err != nil {
		t.Fatalf("empty snapshot: %v", err)
	}
	a.do("GET", "/snapshots/"+v1+"/export", nil).want(404, "snapshot_not_found")
}
