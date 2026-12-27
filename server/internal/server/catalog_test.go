package server

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestCatalogPortableGlob(t *testing.T) {
	for _, p := range []string{"**/*", ".savehub/**", "*.sav", "**/*.tmp", "Save*.rvdata2", "www/save/*", "**/cache/**", "a*/b*", "存檔 01.dat"} {
		if !catalogPortableGlob(p) {
			t.Errorf("%q rejected", p)
		}
	}
	for _, p := range []string{"", "**", "/**", "**/", "**/**", "a/**/b", "a**", "*a*", "a?", "[ab]", "*.{a,b}", `a\b`, "/a", "a/", "a//b"} {
		if catalogPortableGlob(p) {
			t.Errorf("%q accepted", p)
		}
	}
}

func TestCatalogSafeTextAndPath(t *testing.T) {
	for _, s := range []string{"RPG Maker 遊戲", "Final Fantasy VII", "Save 01"} {
		if err := checkCatalogSafeText("name", s, 128); err != nil {
			t.Errorf("safe text %q rejected: %v", s, err)
		}
	}
	for _, s := range []string{
		"", "/home/alice/save", `C:\Users\alice\save`, "C:Users", "~/save", `\\nas\share\save`,
		"https://example.com/game", "file:///etc/passwd", "-----BEGIN PRIVATE KEY-----", "api_key=12345",
		"token=abcdef", "password=hunter2", "`id`", "$(whoami)", "line1\nline2", "tab\there",
	} {
		if err := checkCatalogSafeText("name", s, 128); err == nil {
			t.Errorf("unsafe text %q accepted", s)
		}
	}

	if err := checkCatalogPath(".", "directory"); err != nil {
		t.Errorf("directory . rejected: %v", err)
	}
	for _, p := range []string{"www/save", "Save", "sub/.savehub/x", "存檔 01"} {
		if err := checkCatalogPath(p, "directory"); err != nil {
			t.Errorf("relative directory path %q rejected: %v", p, err)
		}
	}
	for _, p := range []string{"Save01.rvdata2", "www/save/config.rpgsave"} {
		if err := checkCatalogPath(p, "file"); err != nil {
			t.Errorf("relative file path %q rejected: %v", p, err)
		}
	}
	for _, tc := range [][2]string{
		{".", "file"}, {"..", "directory"}, {"a/../b", "directory"}, {"/abs/save", "directory"},
		{"C:/Users/x/save", "directory"}, {`C:\Users\x`, "directory"}, {"~/save", "directory"},
		{"%APPDATA%/save", "directory"}, {"$HOME/save", "directory"}, {".savehub/x", "directory"},
		{"save.sh", "file"}, {"evil.exe", "file"}, {"run.PS1", "file"},
	} {
		if err := checkCatalogPath(tc[0], tc[1]); err == nil {
			t.Errorf("bad catalog path (%q, %s) accepted", tc[0], tc[1])
		}
	}
}

func TestCatalogParseValueFlags(t *testing.T) {
	pos, flags, err := parseCatalogValueFlags([]string{"approve", "--note=ok", "abc", "--status", "pending"}, "note", "status")
	if err != nil || len(pos) != 2 || pos[0] != "approve" || pos[1] != "abc" || flags["note"] != "ok" || flags["status"] != "pending" {
		t.Fatalf("unexpected parse: pos=%v flags=%v err=%v", pos, flags, err)
	}
	for _, args := range [][]string{
		{"--unknown", "x"}, {"--note"}, {"--note", "a", "--note", "b"},
	} {
		if _, _, err := parseCatalogValueFlags(args, "note"); err == nil {
			t.Errorf("bad flags %v accepted", args)
		}
	}
}

func TestValidateCatalogRule(t *testing.T) {
	in := catalogRuleInput{
		Name:     "  某 RPG 遊戲 ",
		Platform: "windows",
		Targets:  []catalogTarget{{Key: "save", Kind: "directory", Path: "www/save"}},
	}
	if err := validateCatalogRule(&in); err != nil {
		t.Fatal(err)
	}
	if in.Name != "某 RPG 遊戲" || in.Aliases == nil || len(in.Aliases) != 0 {
		t.Fatalf("normalization failed: %+v", in)
	}
	tgt := in.Targets[0]
	if len(tgt.IncludePatterns) != 1 || tgt.IncludePatterns[0] != "**/*" ||
		len(tgt.ExcludePatterns) != 1 || tgt.ExcludePatterns[0] != ".savehub/**" {
		t.Fatalf("default patterns not applied: %+v", tgt)
	}

	bad := []catalogRuleInput{
		{Name: "A", Platform: "ios", Targets: []catalogTarget{{Key: "s", Kind: "directory", Path: "."}}},
		{Name: "A", Platform: "windows", Aliases: []string{"Alias", "alias"}, Targets: []catalogTarget{{Key: "s", Kind: "directory", Path: "."}}},
		{Name: "A", Platform: "windows", Targets: []catalogTarget{
			{Key: "s", Kind: "directory", Path: "a"}, {Key: "s", Kind: "directory", Path: "b"},
		}},
		{Name: "A", Platform: "windows", Targets: []catalogTarget{
			{Key: "s", Kind: "directory", Path: "a", IncludePatterns: []string{"*.{sav,dat}"}},
		}},
		{Name: "A", Platform: "windows", Targets: []catalogTarget{{Key: "BadKey", Kind: "file", Path: "x.sav"}}},
		{Name: "A", Platform: "windows", Targets: nil},
	}
	for i := range bad {
		if err := validateCatalogRule(&bad[i]); err == nil {
			t.Errorf("bad rule %d accepted: %+v", i, bad[i])
		}
	}
}

func sampleCatalogRuleBody() obj {
	return obj{
		"name":     "Sample Save Game",
		"aliases":  []string{"SSG", "特別存檔遊戲"},
		"platform": "windows",
		"engine":   "rpgmaker_mv",
		"targets": []obj{
			{"key": "save", "kind": "directory", "path": "www/save", "includePatterns": []string{"*.rpgsave"}, "excludePatterns": []string{".savehub/**"}},
			{"key": "config", "kind": "file", "path": "config.rpgsave"},
		},
	}
}

func TestCatalogSubmitQueryAndReview(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	e.user("bob")
	a := e.login("alice", "pc-a")
	b := e.login("bob", "pc-b")

	a.send("GET", "/api/v1/game-catalog/entries", nil).want(401, "token_invalid")

	r := a.do("POST", "/game-catalog/submissions", sampleCatalogRuleBody()).want(201)
	subID := r.str("id")
	if r.str("status") != "pending" || r.get("catalogEntryId") != nil || r.get("reviewedAt") != nil {
		t.Fatalf("unexpected initial submission: %s", r.raw)
	}

	// 拒絕未知欄位（script/command）與過大 body
	badField := sampleCatalogRuleBody()
	badField["script"] = "rm -rf /"
	a.do("POST", "/game-catalog/submissions", badField).want(400, "validation_error")
	a.send("POST", "/api/v1/game-catalog/submissions", strings.NewReader(strings.Repeat("a", maxCatalogBody+1))).want(400, "validation_error")

	// 拒絕個人絕對路徑與憑證字串
	absPath := sampleCatalogRuleBody()
	absPath["targets"] = []obj{{"key": "save", "kind": "directory", "path": "/home/alice/saves"}}
	a.do("POST", "/game-catalog/submissions", absPath).want(400, "validation_error")
	credName := sampleCatalogRuleBody()
	credName["name"] = "test token=secretvalue"
	a.do("POST", "/game-catalog/submissions", credName).want(400, "validation_error")

	// 同使用者同平台同名稱不可重複 pending
	a.do("POST", "/game-catalog/submissions", sampleCatalogRuleBody()).want(409, "game_catalog_duplicate_submission")

	// 尚未核准前查不到已核准規則；他人看不到本人投稿
	if got := len(a.do("GET", "/game-catalog/entries?q=Sample", nil).want(200).get("entries").([]any)); got != 0 {
		t.Fatalf("unapproved rule appeared in entries: %d", got)
	}
	if got := len(b.do("GET", "/game-catalog/submissions", nil).want(200).get("submissions").([]any)); got != 0 {
		t.Fatalf("bob saw alice submissions: %d", got)
	}
	b.do("GET", "/game-catalog/submissions/"+subID, nil).want(404, "game_catalog_submission_not_found")
	b.do("GET", "/game-catalog/submissions?status=invalid", nil).want(400, "validation_error")

	ctx := context.Background()
	var out bytes.Buffer
	if err := e.RunCatalogAdmin(ctx, []string{"list"}, strings.NewReader(""), &out); err != nil || !strings.Contains(out.String(), subID) {
		t.Fatalf("catalog list failed: err=%v out=%s", err, out.String())
	}
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"show", subID}, strings.NewReader(""), &out); err != nil || !strings.Contains(out.String(), "alice") {
		t.Fatalf("catalog show failed: err=%v out=%s", err, out.String())
	}

	// 核准
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"approve", subID, "--note", "格式正確"}, strings.NewReader(""), &out); err != nil {
		t.Fatal(err)
	}
	got := a.do("GET", "/game-catalog/submissions/"+subID, nil).want(200)
	if got.str("status") != "approved" || got.str("reviewNote") != "格式正確" || got.str("catalogEntryId") == "" {
		t.Fatalf("approved submission mismatch: %s", got.raw)
	}
	entryID := got.str("catalogEntryId")

	// 重複核准必須失敗（不可重複遞增版本）
	if err := e.RunCatalogAdmin(ctx, []string{"approve", subID}, strings.NewReader(""), &out); err == nil {
		t.Fatal("approving an already approved submission succeeded")
	}

	// 以名稱、別名、平台查詢
	if list := a.do("GET", "/game-catalog/entries?q=sample+save", nil).want(200).get("entries").([]any); len(list) != 1 {
		t.Fatalf("search by name failed: %v", list)
	}
	if list := a.do("GET", "/game-catalog/entries?q=特別存檔&platform=windows", nil).want(200).get("entries").([]any); len(list) != 1 {
		t.Fatalf("search by alias failed: %v", list)
	}
	if list := a.do("GET", "/game-catalog/entries?platform=android&q=SSG", nil).want(200).get("entries").([]any); len(list) != 0 {
		t.Fatalf("platform filter leaked android entries: %v", list)
	}
	a.do("GET", "/game-catalog/entries/"+entryID, nil).want(200)
	a.do("GET", "/game-catalog/entries/00000000-0000-0000-0000-000000000000", nil).want(404, "game_catalog_entry_not_found")
	a.do("GET", "/game-catalog/entries?platform=bogus", nil).want(400, "validation_error")

	// 拒絕流程必須帶 reason，拒絕後不進入已核准清單
	rejBody := sampleCatalogRuleBody()
	rejBody["name"] = "Another Game"
	rej := a.do("POST", "/game-catalog/submissions", rejBody).want(201).str("id")
	if err := e.RunCatalogAdmin(ctx, []string{"reject", rej}, strings.NewReader(""), &out); err == nil {
		t.Fatal("reject without --reason succeeded")
	}
	if err := e.RunCatalogAdmin(ctx, []string{"reject", rej, "--reason", "缺少具體目標"}, strings.NewReader(""), &out); err != nil {
		t.Fatal(err)
	}
	rj := a.do("GET", "/game-catalog/submissions?status=rejected", nil).want(200)
	if list := rj.get("submissions").([]any); len(list) != 1 || list[0].(obj)["reviewNote"] != "缺少具體目標" {
		t.Fatalf("rejected status list mismatch: %s", rj.raw)
	}
}

func TestCatalogImportExport(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()

	bundle := `{
  "schemaVersion": 1,
  "entries": [
    {
      "name": "Zeta Game",
      "aliases": ["ZG"],
      "platform": "linux",
      "targets": [{"key": "save", "kind": "directory", "path": "save"}]
    },
    {
      "name": "Alpha Game",
      "platform": "windows",
      "engine": "rpgmaker_vx_ace",
      "targets": [{"key": "save", "kind": "directory", "path": ".", "includePatterns": ["Save*.rvdata2"]}]
    }
  ]
}`
	var out bytes.Buffer
	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, strings.NewReader(bundle), &out); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(out.String(), "新增 2 筆") {
		t.Fatalf("unexpected import output: %s", out.String())
	}
	if e.count(`SELECT count(*) FROM game_catalog_entries`) != 2 {
		t.Fatal("expected 2 imported entries")
	}

	// 重複匯入同內容不遞增 version
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, strings.NewReader(bundle), &out); err != nil || !strings.Contains(out.String(), "未變更 2 筆") {
		t.Fatalf("idempotent import failed: err=%v out=%s", err, out.String())
	}

	// 修改一筆內容後版本遞增
	updated := strings.Replace(bundle, `"aliases": ["ZG"]`, `"aliases": ["ZG", "Zeta"]`, 1)
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, strings.NewReader(updated), &out); err != nil || !strings.Contains(out.String(), "更新 1 筆") {
		t.Fatalf("update import failed: err=%v out=%s", err, out.String())
	}
	e.doSQLVersionCheck(t)

	// 含絕對路徑的批次必須整批拒絕（原有 2 筆不受影響）
	badBundle := strings.Replace(updated, `"path": "save"`, `"path": "/etc"`, 1)
	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, strings.NewReader(badBundle), &out); err == nil {
		t.Fatal("import with absolute path succeeded")
	}
	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, strings.NewReader(`{"schemaVersion":2,"entries":[]}`), &out); err == nil {
		t.Fatal("unsupported schemaVersion accepted")
	}
	if e.count(`SELECT count(*) FROM game_catalog_entries`) != 2 {
		t.Fatal("failed import mutated entries")
	}

	// export 到 stdout 與檔案的結果必須一致，且不含本機 DB UUID
	var stdoutExport bytes.Buffer
	if err := e.RunCatalogAdmin(ctx, []string{"export", "-"}, strings.NewReader(""), &stdoutExport); err != nil {
		t.Fatal(err)
	}
	var parsed catalogBundle
	if err := json.Unmarshal(stdoutExport.Bytes(), &parsed); err != nil {
		t.Fatalf("export is not valid bundle JSON: %v", err)
	}
	if parsed.SchemaVersion != 1 || len(parsed.Entries) != 2 || parsed.Entries[0].Name != "Alpha Game" || parsed.Entries[1].Name != "Zeta Game" {
		t.Fatalf("unexpected export content: %+v", parsed)
	}
	filePath := filepath.Join(t.TempDir(), "catalog.json")
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"export", filePath}, strings.NewReader(""), &out); err != nil {
		t.Fatal(err)
	}
	fileData, err := os.ReadFile(filePath)
	if err != nil || !bytes.Equal(fileData, stdoutExport.Bytes()) {
		t.Fatalf("file export differs from stdout export: err=%v", err)
	}
}
