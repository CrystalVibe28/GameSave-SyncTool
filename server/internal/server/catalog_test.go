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

func catalogTestPtr[T any](v T) *T { return &v }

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

func TestCheckCatalogPatternsIntersection(t *testing.T) {
	if err := checkCatalogPatterns("includePatterns", []string{"*.sav", "Save*.rvdata2", "**/*.tmp"}, false); err != nil {
		t.Fatalf("valid portable patterns rejected: %v", err)
	}
	if err := checkCatalogPatterns("excludePatterns", []string{}, true); err != nil {
		t.Fatalf("empty excludePatterns should be allowed: %v", err)
	}
	for _, list := range [][]string{
		{},              // includePatterns 不可為空陣列
		{"../*"},        // Rust 拒絕 .. 片段
		{"./save/*"},    // Rust 拒絕 ./ 開頭
		{"/etc/*"},      // 絕對路徑
		{"a//b"},        // 空片段
		{"*.{sav,dat}"}, // 超出 portable 子集
		{"a?b"},         // 超出 portable 子集
	} {
		if err := checkCatalogPatterns("includePatterns", list, false); err == nil {
			t.Errorf("pattern list %v accepted", list)
		}
	}
}

func TestCheckCatalogRelPath(t *testing.T) {
	if err := checkCatalogRelPath("", true); err != nil {
		t.Fatalf("empty anchorPath/relativePath should be allowed: %v", err)
	}
	if err := checkCatalogRelPath("", false); err == nil {
		t.Fatal("empty file path should be rejected")
	}
	for _, p := range []string{"www/save", "Save01.rvdata2", "Saved Games/Sample", ".factorio/saves"} {
		if err := checkCatalogRelPath(p, false); err != nil {
			t.Errorf("valid relative path %q rejected: %v", p, err)
		}
	}
	for _, p := range []string{".", "..", "a/./b", "a/../b", "/abs/save", `C:\Users\x`, "C:/Users/x", "~/save", "%APPDATA%/save", "$HOME/save", ".savehub/x", "sub/.SaveHub/y", "a/", "/a"} {
		if err := checkCatalogRelPath(p, true); err == nil {
			t.Errorf("unsafe path %q accepted", p)
		}
	}
}

func TestCatalogMetadataAndURLSecurity(t *testing.T) {
	for _, s := range []string{"The Witcher 3: Wild Hunt — Remastered", "自訂 C++ 引擎", "RPG Maker MV"} {
		if err := checkCatalogMetadataText("name", s, 128); err != nil {
			t.Errorf("valid name %q rejected: %v", s, err)
		}
	}
	for _, s := range []string{
		"/home/alice/save", `C:\Users\alice`, "~/save", "-----BEGIN PRIVATE KEY-----", "token=abc",
		"password=x", "`whoami`", "$(id)", "bad\x00null",
	} {
		if err := checkCatalogMetadataText("name", s, 128); err == nil {
			t.Errorf("unsafe text %q accepted", s)
		}
	}
	if err := checkCatalogURL("https://support.cdprojektred.com/en/cyberpunk/pc"); err != nil {
		t.Fatalf("valid https URL rejected: %v", err)
	}
	for _, u := range []string{
		"http://example.com/a", "https://user:pw@example.com/a", "https://example.com/a b", "ftp://example.com/x", "",
	} {
		if err := checkCatalogURL(u); err == nil {
			t.Errorf("bad URL %q accepted", u)
		}
	}
}

func TestCatalogParseValueFlags(t *testing.T) {
	pos, flags, err := parseCatalogValueFlags([]string{"import", "--on-conflict=skip", "-", "--note", "ok"}, "on-conflict", "note")
	if err != nil || len(pos) != 2 || pos[0] != "import" || pos[1] != "-" || flags["on-conflict"] != "skip" || flags["note"] != "ok" {
		t.Fatalf("unexpected parse: pos=%v flags=%v err=%v", pos, flags, err)
	}
	for _, args := range [][]string{
		{"--unknown", "x"}, {"--note"}, {"--note", "a", "--note", "b"}, {"--note", "--other"},
	} {
		if _, _, err := parseCatalogValueFlags(args, "note"); err == nil {
			t.Errorf("bad flags %v accepted", args)
		}
	}
}

func sampleCatalogGame() catalogGame {
	return catalogGame{
		ID:      "sample-save-game",
		Name:    "Sample Save Game",
		Aliases: []string{"SSG", "特別存檔遊戲"},
		Engine:  catalogTestPtr("RPG Maker MV"),
		Kind:    "game",
		Sources: []catalogSource{{
			URL: "https://wiki.example.com/sample-save", Title: "官方 Wiki 說明", Kind: "official_wiki", VerifiedAt: "2026-12-27",
		}},
		Profiles: []catalogProfile{
			{
				ID: "windows-native", Platforms: []string{"windows"}, Runtime: "native", Base: "game_root",
				Targets: []catalogTarget{
					{Key: "save", Kind: "directory", RelativePath: "www/save", IncludePatterns: []string{"*.rpgsave"}},
					{Key: "config", Kind: "file", RelativePath: "config.rpgsave"},
				},
			},
			{
				ID: "linux-native", Platforms: []string{"linux"}, Runtime: "native", Base: "game_root",
				Targets: []catalogTarget{
					{Key: "save", Kind: "directory", RelativePath: "www/save", IncludePatterns: []string{"*.rpgsave"}},
				},
			},
		},
	}
}

func TestValidateCatalogGame(t *testing.T) {
	ok := sampleCatalogGame()
	if err := validateCatalogGame(&ok); err != nil {
		t.Fatalf("valid sample rejected: %v", err)
	}
	// 預設值補齊且陣列非 nil，確保輸出 JSON 可直接被 Rust serde 載入
	if ok.Aliases == nil || ok.Profiles[0].Markers == nil || ok.Profiles[0].InstallDirNames == nil ||
		ok.Profiles[0].Targets[0].ExcludePatterns == nil {
		t.Fatalf("expected non-nil slices: %+v", ok)
	}
	if got := ok.Profiles[0].Targets[1].IncludePatterns; len(got) != 1 || got[0] != "**/*" {
		t.Fatalf("default includePatterns not applied: %v", got)
	}

	mutate := func(f func(g *catalogGame)) catalogGame {
		g := sampleCatalogGame()
		f(&g)
		return g
	}
	bad := []catalogGame{
		mutate(func(g *catalogGame) { g.ID = "Bad_ID" }),
		mutate(func(g *catalogGame) { g.ID = "-lead-hyphen" }),
		mutate(func(g *catalogGame) { g.Kind = "plugin" }),
		mutate(func(g *catalogGame) { g.Aliases = []string{"SSG", "ssg"} }),
		mutate(func(g *catalogGame) { g.Aliases = []string{"sample save game"} }),
		mutate(func(g *catalogGame) { g.SteamAppID = catalogTestPtr(int64(0)) }),
		mutate(func(g *catalogGame) { g.SteamAppID = catalogTestPtr(int64(5000000000)) }),
		mutate(func(g *catalogGame) { g.Sources = nil }),
		mutate(func(g *catalogGame) { g.Sources[0].URL = "http://wiki.example.com" }),
		mutate(func(g *catalogGame) { g.Sources[0].VerifiedAt = "2026-13-01" }),
		mutate(func(g *catalogGame) { g.Sources[0].VerifiedAt = "2026-02-32" }),
		mutate(func(g *catalogGame) { g.Sources[0].Kind = "blog" }),
		mutate(func(g *catalogGame) { g.Profiles[0].Platforms = []string{"android"} }),
		mutate(func(g *catalogGame) { g.Profiles[0].Platforms = []string{"windows", "windows"} }),
		mutate(func(g *catalogGame) {
			g.Profiles[0].Platforms = []string{"linux"}
			g.Profiles[0].Base = "documents"
		}),
		mutate(func(g *catalogGame) {
			g.Profiles[0].Base = "home"
			g.Profiles[0].Platforms = []string{"windows"}
		}),
		mutate(func(g *catalogGame) {
			g.Profiles[0].Runtime = "proton"
			g.Profiles[0].Base = "proton_user"
			g.Profiles[0].Platforms = []string{"linux"}
		}), // 缺少 steamAppId
		mutate(func(g *catalogGame) { g.Profiles[0].InstallDirNames = []string{"sub/dir"} }),
		mutate(func(g *catalogGame) {
			g.Profiles[0].Targets[1].RelativePath = "WWW/save/sub"
		}), // 與第一個 target relativePath 重疊
		mutate(func(g *catalogGame) { g.Profiles[0].Targets[0].RelativePath = "." }),
		mutate(func(g *catalogGame) { g.Profiles[0].Targets[1].RelativePath = "run.sh" }),
	}
	for i := range bad {
		if err := validateCatalogGame(&bad[i]); err == nil {
			t.Errorf("bad game %d accepted: id=%s", i, bad[i].ID)
		}
	}

	// 合法的 Proton profile（補上 steamAppId 與 game_root 以外的正確基底）
	protonGame := sampleCatalogGame()
	protonGame.SteamAppID = catalogTestPtr(int64(1091500))
	protonGame.Profiles[0].Runtime = "proton"
	protonGame.Profiles[0].Base = "proton_user"
	protonGame.Profiles[0].Platforms = []string{"linux"}
	protonGame.Profiles[0].AnchorPath = "Saved Games/Sample"
	if err := validateCatalogGame(&protonGame); err != nil {
		t.Fatalf("valid proton profile rejected: %v", err)
	}
}

func gameToObj(t *testing.T, g catalogGame) obj {
	t.Helper()
	b, err := json.Marshal(g)
	if err != nil {
		t.Fatal(err)
	}
	var out obj
	if err := json.Unmarshal(b, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func TestCatalogSubmissionLifecycle(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	e.user("bob")
	a := e.login("alice", "pc-a")
	b := e.login("bob", "pc-b")

	anon := &client{e: e}
	anon.do("GET", "/game-catalog/entries", nil).want(401)

	r := a.do("POST", "/game-catalog/submissions", sampleCatalogGame()).want(201)
	subID := r.str("id")
	if r.str("status") != "pending" || r.str("game.id") != "sample-save-game" || r.get("catalogEntryId") != nil {
		t.Fatalf("unexpected initial submission: %s", r.raw)
	}

	// 投稿不可指定 status、不可夾帶 script 未知欄位
	withStatus := gameToObj(t, sampleCatalogGame())
	withStatus["status"] = "approved"
	a.do("POST", "/game-catalog/submissions", withStatus).want(400, "validation_error")
	withScript := gameToObj(t, sampleCatalogGame())
	withScript["script"] = "echo pwned"
	a.do("POST", "/game-catalog/submissions", withScript).want(400, "validation_error")

	// 絕對路徑、個人路徑、憑證字串一律拒絕
	absRule := sampleCatalogGame()
	absRule.Profiles[0].AnchorPath = "/home/alice/saves"
	a.do("POST", "/game-catalog/submissions", absRule).want(400, "validation_error")
	absRule.Profiles[0].AnchorPath = `C:\Users\alice\Saved Games`
	a.do("POST", "/game-catalog/submissions", absRule).want(400, "validation_error")

	// 超大 body 拒絕
	a.send("POST", "/api/v1/game-catalog/submissions", strings.NewReader(strings.Repeat("a", maxCatalogBody+1))).want(400, "validation_error")

	// 同使用者重複 pending slug 拒絕
	a.do("POST", "/game-catalog/submissions", sampleCatalogGame()).want(409, "game_catalog_duplicate_submission")

	// 未審內容絕不進入一般搜尋；他人也看不到投稿內容
	if list := a.do("GET", "/game-catalog/entries?q=Sample", nil).want(200).get("entries").([]any); len(list) != 0 {
		t.Fatalf("unapproved submission appeared in general search: %v", list)
	}
	if e.count(`SELECT count(*) FROM game_catalog_entries`) != 0 {
		t.Fatal("pending submission must not write into game_catalog_entries")
	}
	if list := b.do("GET", "/game-catalog/submissions", nil).want(200).get("submissions").([]any); len(list) != 0 {
		t.Fatalf("bob saw alice submissions: %d", len(list))
	}
	b.do("GET", "/game-catalog/submissions/"+subID, nil).want(404, "game_catalog_submission_not_found")

	ctx := context.Background()
	var out bytes.Buffer
	if err := e.RunCatalogAdmin(ctx, []string{"list"}, strings.NewReader(""), &out); err != nil || !strings.Contains(out.String(), subID) {
		t.Fatalf("catalog list failed: err=%v out=%s", err, out.String())
	}
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"show", subID}, strings.NewReader(""), &out); err != nil || !strings.Contains(out.String(), `"existingEntryVersion": null`) {
		t.Fatalf("catalog show failed: err=%v out=%s", err, out.String())
	}

	// 管理員本機核准
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"approve", subID, "--note", "metadata 正確"}, strings.NewReader(""), &out); err != nil {
		t.Fatal(err)
	}
	got := a.do("GET", "/game-catalog/submissions/"+subID, nil).want(200)
	if got.str("status") != "approved" || got.str("reviewNote") != "metadata 正確" || got.str("catalogEntryId") == "" {
		t.Fatalf("approved submission mismatch: %s", got.raw)
	}
	entryID := got.str("catalogEntryId")

	// 重複核准失敗
	if err := e.RunCatalogAdmin(ctx, []string{"approve", subID}, strings.NewReader(""), &out); err == nil {
		t.Fatal("approving an already approved submission succeeded")
	}

	// 依名稱、別名、slug、引擎與平台搜尋
	for _, url := range []string{
		"/game-catalog/entries?q=sample+save",
		"/game-catalog/entries?q=%E7%89%B9%E5%88%A5%E5%AD%98%E6%AA%94&platform=windows", // q=特別存檔
		"/game-catalog/entries?q=SSG",
		"/game-catalog/entries?q=sample-save-game",
		"/game-catalog/entries?q=RPG%20Maker",
		"/game-catalog/entries?platform=linux&q=Sample",
	} {
		res := a.do("GET", url, nil).want(200)
		if list := res.get("entries").([]any); len(list) != 1 || res.get("revision") == nil {
			t.Fatalf("search %s failed: %s", url, res.raw)
		}
	}
	a.do("GET", "/game-catalog/entries?platform=windows", nil).want(200)
	a.do("GET", "/game-catalog/entries?platform=android", nil).want(400, "validation_error")
	a.do("GET", "/game-catalog/entries?platform=ios", nil).want(400, "validation_error")
	a.do("GET", "/game-catalog/entries/not-a-uuid", nil).want(404, "game_catalog_entry_not_found")
	a.do("GET", "/game-catalog/entries/00000000-0000-0000-0000-000000000000", nil).want(404, "game_catalog_entry_not_found")
	if e.count(`SELECT count(*) FROM game_catalog_entries WHERE id = $1::uuid AND version = 1`, entryID) != 1 {
		t.Fatal("entry version should still be 1")
	}

	// 駁回必須附原因，且駁回內容不進入已核准清單
	rejGame := sampleCatalogGame()
	rejGame.ID = "rejected-game"
	rejGame.Name = "Rejected Game"
	rejSub := a.do("POST", "/game-catalog/submissions", rejGame).want(201).str("id")
	if err := e.RunCatalogAdmin(ctx, []string{"reject", rejSub}, strings.NewReader(""), &out); err == nil {
		t.Fatal("reject without --reason succeeded")
	}
	if err := e.RunCatalogAdmin(ctx, []string{"reject", rejSub, "--reason", "缺少公開來源依據"}, strings.NewReader(""), &out); err != nil {
		t.Fatal(err)
	}
	rj := a.do("GET", "/game-catalog/submissions?status=rejected", nil).want(200)
	if list := rj.get("submissions").([]any); len(list) != 1 || list[0].(obj)["reviewNote"] != "缺少公開來源依據" {
		t.Fatalf("rejected list mismatch: %s", rj.raw)
	}
	if list := a.do("GET", "/game-catalog/entries?q=Rejected", nil).want(200).get("entries").([]any); len(list) != 0 {
		t.Fatalf("rejected submission appeared in entries: %v", list)
	}
}

func TestCatalogImportConflictPoliciesAndExport(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()

	// 空白已核准清單匯出應回錯（Rust Catalog 至少需 1 筆）
	var out bytes.Buffer
	if err := e.RunCatalogAdmin(ctx, []string{"export", "-"}, strings.NewReader(""), &out); err == nil {
		t.Fatal("export of empty catalog should fail")
	}

	alpha := sampleCatalogGame()
	alpha.ID, alpha.Name = "alpha-game", "Alpha Game"
	zeta := sampleCatalogGame()
	zeta.ID, zeta.Name = "zeta-game", "Zeta Game"
	zeta.Aliases = []string{"ZG"}
	bundle := catalogBundle{SchemaVersion: 1, Revision: 5, Games: []catalogGame{zeta, alpha}}
	bundleBytes, err := marshalCatalogIndent(bundle)
	if err != nil {
		t.Fatal(err)
	}

	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, bytes.NewReader(bundleBytes), &out); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(out.String(), "新增 2 筆") || e.count(`SELECT count(*) FROM game_catalog_entries`) != 2 {
		t.Fatalf("unexpected initial import: %s", out.String())
	}
	// 匯入屬於管理員本機核准動作，可直接在一般搜尋查到
	e.user("reader")
	if list := e.login("reader", "pc").do("GET", "/game-catalog/entries?platform=windows", nil).want(200).get("entries").([]any); len(list) != 2 {
		t.Fatalf("imported entries should be searchable: %d", len(list))
	}

	revisionBefore := e.catalogRevision(t)
	// 重複匯入同內容：全部未變更，revision 與 version 不變
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, bytes.NewReader(bundleBytes), &out); err != nil || !strings.Contains(out.String(), "未變更 2 筆") {
		t.Fatalf("idempotent import failed: err=%v out=%s", err, out.String())
	}
	if e.catalogRevision(t) != revisionBefore {
		t.Fatal("unchanged import must not bump catalog revision")
	}

	// 準備有內容差異的匯入檔
	alphaNew := alpha
	alphaNew.Aliases = []string{"ALPHA-NEW"}
	conflictBundle := catalogBundle{SchemaVersion: 1, Revision: 9, Games: []catalogGame{alphaNew}}
	conflictBytes, err := marshalCatalogIndent(conflictBundle)
	if err != nil {
		t.Fatal(err)
	}

	// skip：略過衝突，不覆寫既有已核准內容
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"import", "--on-conflict", "skip", "-"}, bytes.NewReader(conflictBytes), &out); err != nil || !strings.Contains(out.String(), "略過衝突 1 筆") {
		t.Fatalf("skip conflict import failed: err=%v out=%s", err, out.String())
	}
	if e.count(`SELECT count(*) FROM game_catalog_entries WHERE slug = 'alpha-game' AND version = 1`) != 1 || e.catalogRevision(t) != revisionBefore {
		t.Fatal("skip policy must not overwrite existing content or bump revision")
	}

	// error：遇不同內容衝突整批回滾
	if err := e.RunCatalogAdmin(ctx, []string{"import", "--on-conflict=error", "-"}, bytes.NewReader(conflictBytes), &out); err == nil {
		t.Fatal("error policy must fail on conflicting content")
	}

	// update（預設）：覆寫不同內容並遞增 version 與 catalog revision
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, bytes.NewReader(conflictBytes), &out); err != nil || !strings.Contains(out.String(), "更新 1 筆") {
		t.Fatalf("update policy import failed: err=%v out=%s", err, out.String())
	}
	if e.count(`SELECT count(*) FROM game_catalog_entries WHERE slug = 'alpha-game' AND version = 2`) != 1 {
		t.Fatal("alpha-game version should be 2 after update")
	}
	if e.catalogRevision(t) != revisionBefore+1 {
		t.Fatalf("catalog revision should increase by 1, before=%d now=%d", revisionBefore, e.catalogRevision(t))
	}

	// 批次內重複 id 整批拒絕
	dupBundle := catalogBundle{SchemaVersion: 1, Revision: 1, Games: []catalogGame{alpha, alpha}}
	dupBytes, _ := json.Marshal(dupBundle)
	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, bytes.NewReader(dupBytes), &out); err == nil {
		t.Fatal("duplicate game id in bundle accepted")
	}

	// 部分合法 + 部分含個人絕對路徑：整批不寫入
	validExtra := sampleCatalogGame()
	validExtra.ID, validExtra.Name = "extra-game", "Extra Game"
	badGame := sampleCatalogGame()
	badGame.ID = "bad-path-game"
	badGame.Profiles[0].AnchorPath = "/Users/someone/personal"
	mixedBytes, _ := json.Marshal(catalogBundle{SchemaVersion: 1, Revision: 1, Games: []catalogGame{validExtra, badGame}})
	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, bytes.NewReader(mixedBytes), &out); err == nil {
		t.Fatal("bundle with personal absolute path accepted")
	}
	if e.count(`SELECT count(*) FROM game_catalog_entries`) != 2 {
		t.Fatal("failed import partially modified database")
	}

	// 錯誤 schemaVersion / revision=0 / 空 games 拒絕
	for _, badJSON := range []string{
		`{"schemaVersion":2,"revision":1,"games":[{}]}`,
		`{"schemaVersion":1,"revision":0,"games":[{}]}`,
		`{"schemaVersion":1,"revision":1,"games":[]}`,
	} {
		if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, strings.NewReader(badJSON), &out); err == nil {
			t.Fatalf("bad bundle accepted: %s", badJSON)
		}
	}

	// 匯出 stdout 與檔案一致、按 slug 排序，且可原樣再匯入
	var stdoutExport bytes.Buffer
	if err := e.RunCatalogAdmin(ctx, []string{"export", "-"}, strings.NewReader(""), &stdoutExport); err != nil {
		t.Fatal(err)
	}
	var parsed catalogBundle
	if err := json.Unmarshal(stdoutExport.Bytes(), &parsed); err != nil {
		t.Fatalf("export is not valid Catalog JSON: %v", err)
	}
	if parsed.SchemaVersion != 1 || len(parsed.Games) != 2 || parsed.Games[0].ID != "alpha-game" || parsed.Games[1].ID != "zeta-game" {
		t.Fatalf("unexpected export games order/content: %+v", parsed)
	}
	out.Reset()
	if err := e.RunCatalogAdmin(ctx, []string{"import", "-"}, bytes.NewReader(stdoutExport.Bytes()), &out); err != nil || !strings.Contains(out.String(), "未變更 2 筆") {
		t.Fatalf("re-importing exported bundle should be unchanged: err=%v out=%s", err, out.String())
	}

	filePath := filepath.Join(t.TempDir(), "catalog.json")
	if err := e.RunCatalogAdmin(ctx, []string{"export", filePath}, strings.NewReader(""), &out); err != nil {
		t.Fatal(err)
	}
	fileData, err := os.ReadFile(filePath)
	if err != nil || !bytes.Equal(fileData, stdoutExport.Bytes()) {
		t.Fatalf("file export differs from stdout export: err=%v", err)
	}
}

func (e *env) catalogRevision(t *testing.T) int64 {
	t.Helper()
	var rev int64
	if err := e.db.QueryRow(context.Background(), `SELECT revision FROM game_catalog_state WHERE only_row`).Scan(&rev); err != nil {
		t.Fatal(err)
	}
	return rev
}
