package server

import (
	"bytes"
	"context"
	_ "embed"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/url"
	"regexp"
	"slices"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/jackc/pgx/v5"
)

// 遊戲規則清單只存 metadata，結構對齊 t3/game-catalog-detection 的 Rust savehub-core catalog 模組
// （catalog::Catalog / CatalogGame / RuleProfile / TargetTemplate / SourceReference）。
// 不包含腳本或指令欄位（未知欄位一律拒絕），也不接受個人絕對路徑、憑證或真實存檔內容。
const (
	maxCatalogBody               = 256 << 10 // 單筆 CatalogGame 投稿請求上限 256 KiB
	maxCatalogBundleBytes        = 4 << 20   // 與 Rust MAX_CATALOG_BYTES 一致：4 MiB
	maxCatalogGames              = 10000     // 與 Rust Catalog.validate 上限一致
	maxCatalogAliases            = 32
	maxCatalogSources            = 16
	maxCatalogProfiles           = 16
	maxCatalogTargets            = 32
	maxCatalogPatterns           = 100
	maxCatalogPatternRunes       = 256
	maxCatalogReviewNoteRunes    = 500
	maxCatalogQueryRunes         = 128
	maxCatalogSubmissionsPerHour = 60
)

var (
	errCatalogEntryNotFound      = fail(404, "game_catalog_entry_not_found", "遊戲清單規則不存在")
	errCatalogSubmissionNotFound = fail(404, "game_catalog_submission_not_found", "投稿不存在")

	catalogDriveRE = regexp.MustCompile(`^[A-Za-z]:/`)
	// 明顯的可執行或腳本副檔名不應作為存檔檔案目標。
	catalogExecutableSuffixes = []string{".exe", ".bat", ".cmd", ".ps1", ".sh", ".bash", ".msi", ".dll", ".com", ".scr"}
	catalogSecretMarkers      = []string{
		"-----begin ", "password=", "passwd=", "pwd=", "token=", "secret=",
		"api_key=", "apikey=", "authorization:",
	}
	catalogSourceKinds = []string{
		"official_support", "official_wiki", "official_forum", "official_store", "runtime_source", "community_reference",
	}
	catalogLocationBases = []string{
		"user_profile", "documents", "app_data", "local_app_data", "home", "xdg_data_home", "game_root", "proton_user",
	}
)

// catalogSource 對應 Rust SourceReference；URL 僅作公開來源引用顯示，server 從不連線擷取。
type catalogSource struct {
	URL        string `json:"url"`
	Title      string `json:"title"`
	Kind       string `json:"kind"`
	VerifiedAt string `json:"verifiedAt"`
}

// catalogTarget 對應 Rust TargetTemplate；RelativePath 空字串代表 anchor 本身（僅 directory 允許）。
type catalogTarget struct {
	Key             string   `json:"key"`
	Kind            string   `json:"kind"`
	RelativePath    string   `json:"relativePath"`
	IncludePatterns []string `json:"includePatterns"`
	ExcludePatterns []string `json:"excludePatterns"`
}

// catalogProfile 對應 Rust RuleProfile。
type catalogProfile struct {
	ID              string          `json:"id"`
	Platforms       []string        `json:"platforms"`
	Runtime         string          `json:"runtime"`
	Base            string          `json:"base"`
	AnchorPath      string          `json:"anchorPath"`
	Markers         []string        `json:"markers"`
	InstallDirNames []string        `json:"installDirNames"`
	Targets         []catalogTarget `json:"targets"`
	Note            *string         `json:"note,omitempty"`
}

// catalogGame 對應 Rust CatalogGame；欄位順序與 serde 結構一致。
type catalogGame struct {
	ID         string           `json:"id"`
	Name       string           `json:"name"`
	Aliases    []string         `json:"aliases"`
	Engine     *string          `json:"engine,omitempty"`
	Kind       string           `json:"kind"`
	SteamAppID *int64           `json:"steamAppId,omitempty"`
	Sources    []catalogSource  `json:"sources"`
	Profiles   []catalogProfile `json:"profiles"`
}

// catalogBundle 對應 Rust Catalog，供本機匯入與匯出使用（可直接交給 Rust Catalog::from_json_str 載入）。
type catalogBundle struct {
	SchemaVersion int           `json:"schemaVersion"`
	Revision      int64         `json:"revision"`
	Games         []catalogGame `json:"games"`
}

// catalogEntry 是 HTTP 回傳的已核准規則包裝：Game 為完整 CatalogGame，可直接放進 Rust Catalog.games。
type catalogEntry struct {
	ID        string      `json:"id"`
	Version   int         `json:"version"`
	Game      catalogGame `json:"game"`
	CreatedAt time.Time   `json:"createdAt"`
	UpdatedAt time.Time   `json:"updatedAt"`
}

const catalogEntrySelect = `SELECT e.id, e.data, e.version, e.created_at, e.updated_at FROM game_catalog_entries e `

// catalogSubmission 是 HTTP 回傳的本人投稿狀態（不含 user_id，也不向他人揭露投稿者身分）。
type catalogSubmission struct {
	ID             string      `json:"id"`
	Game           catalogGame `json:"game"`
	Status         string      `json:"status"`
	ReviewNote     string      `json:"reviewNote"`
	CatalogEntryID *string     `json:"catalogEntryId"`
	CreatedAt      time.Time   `json:"createdAt"`
	ReviewedAt     *time.Time  `json:"reviewedAt"`
}

const catalogSubmissionSelect = `SELECT id, data, status, review_note, catalog_entry_id, created_at, reviewed_at FROM game_catalog_submissions `

func (s *Server) catalogRoutes() []route {
	return []route{
		{"GET /api/v1/game-catalog/entries", false, s.listCatalogEntries},
		{"GET /api/v1/game-catalog/bundle", false, s.getCatalogBundle},
		{"GET /api/v1/game-catalog/entries/{entryId}", false, s.getCatalogEntry},
		{"POST /api/v1/game-catalog/submissions", false, s.createCatalogSubmission},
		{"GET /api/v1/game-catalog/submissions", false, s.listMyCatalogSubmissions},
		{"GET /api/v1/game-catalog/submissions/{submissionId}", false, s.getMyCatalogSubmission},
	}
}

// validCatalogPlatform 對齊 Rust catalog::Platform（目前只有 windows 與 linux）。
func validCatalogPlatform(p string) bool {
	return p == "windows" || p == "linux"
}

func validCatalogStatus(s string) bool {
	return s == "pending" || s == "approved" || s == "rejected"
}

// readCatalogJSON 拒絕未知欄位（避免夾帶 script、command 等未定義資料）並限制 body 大小。
func readCatalogJSON(w http.ResponseWriter, r *request, limit int64, v any) error {
	d := json.NewDecoder(http.MaxBytesReader(w, r.Body, limit))
	d.DisallowUnknownFields()
	if err := d.Decode(v); err != nil {
		var tooBig *http.MaxBytesError
		if errors.As(err, &tooBig) {
			return invalid("請求內容超過 %d 位元組", limit)
		}
		return invalid("JSON 格式或欄位錯誤：%v", err)
	}
	if _, err := d.Token(); err != io.EOF {
		return invalid("JSON 之後有多餘內容")
	}
	return nil
}

func marshalCatalogIndent(v any) ([]byte, error) {
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", "  ")
	if err := enc.Encode(v); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

// validateCatalogSlug 與 Rust catalog::validate_slug 一致：1 到 64 bytes，小寫英數字開頭，其餘為小寫英數字或連字號。
func validateCatalogSlug(v, field string) error {
	b := []byte(v)
	ok := len(b) >= 1 && len(b) <= 64 && (b[0] >= 'a' && b[0] <= 'z' || b[0] >= '0' && b[0] <= '9')
	if ok {
		for _, c := range b {
			if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '-') {
				ok = false
				break
			}
		}
	}
	if !ok {
		return invalid("%s %q 格式錯誤（需為 1 到 64 字元的小寫英數字與連字號 slug）", field, v)
	}
	return nil
}

// validateCatalogText 與 Rust catalog::validate_text 一致：rune 長度上限、trim 後字數下限，且不含控制字元。
func validateCatalogText(v string, minRunes, maxRunes int, field string) error {
	if !utf8.ValidString(v) || utf8.RuneCountInString(v) > maxRunes ||
		utf8.RuneCountInString(strings.TrimSpace(v)) < minRunes || strings.ContainsFunc(v, unicode.IsControl) {
		return invalid("%s 長度或字元不符合要求（%d 到 %d 字，且不可含控制字元）", field, minRunes, maxRunes)
	}
	return nil
}

// checkCatalogMetadataText 在 Rust validate_text 之上加強拒絕路徑樣式、指令替換與憑證標記。
func checkCatalogMetadataText(field, v string, maxRunes int) error {
	if err := validateCatalogText(v, 1, maxRunes, field); err != nil {
		return err
	}
	lower := strings.ToLower(v)
	switch {
	case strings.ContainsRune(v, '\\') || strings.HasPrefix(v, "/") || strings.HasPrefix(v, "~"):
		return invalid("%s 不可為絕對路徑或含反斜線", field)
	case catalogDriveRE.MatchString(v):
		return invalid("%s 不可為磁碟機路徑", field)
	case strings.Contains(v, "`") || strings.Contains(v, "$("):
		return invalid("%s 不可包含指令替換語法", field)
	}
	for _, marker := range catalogSecretMarkers {
		if strings.Contains(lower, marker) {
			return invalid("%s 疑似包含憑證或密鑰內容", field)
		}
	}
	return nil
}

// checkCatalogURL 驗證公開來源引用網址；拒絕內嵌帳密（userinfo）與非 https 網址，且 server 永不主動連線。
func checkCatalogURL(raw string) error {
	if !strings.HasPrefix(raw, "https://") {
		return invalid("sources.url 必須以 https:// 開頭")
	}
	if len(raw) > 2048 || validateCatalogText(raw, 9, 2048, "sources.url") != nil {
		return invalid("sources.url 必須是 9 到 2048 字元的 https 網址且不含控制字元")
	}
	if strings.IndexFunc(raw, unicode.IsSpace) >= 0 {
		return invalid("sources.url 不可含空白字元")
	}
	u, err := url.Parse(raw)
	if err != nil || u.Scheme != "https" || u.Hostname() == "" || u.User != nil {
		return invalid("sources.url 必須是有效的 https 網址且不可包含帳號密碼")
	}
	return nil
}

// validCatalogDate 與 Rust catalog.rs 的 valid_date 完全一致（格式檢查，YYYY-MM-DD，月份 1..12、日 1..31）。
func validCatalogDate(v string) bool {
	b := []byte(v)
	if len(b) != 10 || b[4] != '-' || b[7] != '-' {
		return false
	}
	for i, c := range b {
		if i != 4 && i != 7 && (c < '0' || c > '9') {
			return false
		}
	}
	month := int(b[5]-'0')*10 + int(b[6]-'0')
	day := int(b[8]-'0')*10 + int(b[9]-'0')
	return month >= 1 && month <= 12 && day >= 1 && day <= 31
}

// checkCatalogRelPath 與 Rust catalog.rs 的 validate_rel_path 對齊（空字串代表 anchor 本身，不可用 "."），
// 並額外拒絕 ~、環境變數 $ 與 % 字元，確保不接受任何個人絕對或家目錄路徑。
func checkCatalogRelPath(p string, allowEmpty bool) error {
	if p == "" {
		if allowEmpty {
			return nil
		}
		return errors.New("路徑不可為空")
	}
	if strings.HasPrefix(p, "/") || strings.HasSuffix(p, "/") || len(p) > 1024 || strings.Contains(p, "\\") {
		return invalid("路徑 %q 必須是正規化相對路徑", p)
	}
	for _, seg := range strings.Split(p, "/") {
		switch {
		case seg == "" || seg == "." || seg == "..":
			return invalid("路徑 %q 含空片段、. 或 ..", p)
		case len(seg) > 255 || strings.ContainsFunc(seg, unicode.IsControl) || strings.HasSuffix(seg, " ") || strings.HasSuffix(seg, "."):
			return invalid("路徑 %q 的片段過長、以空白或 . 結尾，或含控制字元", p)
		case strings.ContainsAny(seg, "\\<>:\"|?*"):
			return invalid("路徑 %q 含有無法跨平台使用的字元", p)
		case strings.ToLower(seg) == ".savehub":
			return invalid("路徑 %q 不可指向 .savehub", p)
		}
	}
	if strings.HasPrefix(p, "~") || strings.ContainsAny(p, "$%") {
		return invalid("路徑 %q 不可使用家目錄或環境變數", p)
	}
	return nil
}

// checkCatalogPatterns 與 Rust catalog::validate_patterns 一致；通過的規則一定能寫入同步目標。
func checkCatalogPatterns(field string, list []string, allowEmpty bool) error {
	if !allowEmpty && len(list) == 0 {
		return invalid("%s 不可為空；若要全部涵蓋請明確填 [\"**/*\"]", field)
	}
	if len(list) > maxCatalogPatterns {
		return invalid("%s 最多 %d 筆", field, maxCatalogPatterns)
	}
	for _, p := range list {
		if err := validateCatalogText(p, 1, maxCatalogPatternRunes, field); err != nil {
			return err
		}
		if !portableGlob(p) || strings.HasPrefix(p, "./") || slices.Contains(strings.Split(p, "/"), "..") {
			return invalid("%s 的規則 %q 無法使用；只支援相對名稱、每段最多一個 *、開頭的 **/ 與結尾的 /**，且不可含 ..", field, p)
		}
	}
	return nil
}

func relativeTargetsOverlap(a, b string) bool {
	foldSegs := func(s string) []string {
		out := []string{}
		for _, seg := range strings.Split(s, "/") {
			if seg != "" {
				out = append(out, strings.ToLower(seg))
			}
		}
		return out
	}
	left, right := foldSegs(a), foldSegs(b)
	common := min(len(left), len(right))
	return slices.Equal(left[:common], right[:common])
}

func hasPlatform(platforms []string, p string) bool {
	return slices.Contains(platforms, p)
}

// validateCatalogGame 驗證並原地正規化一筆 CatalogGame；所有通過的值保證能被 Rust Catalog::validate 接受。
func validateCatalogGame(g *catalogGame) error {
	if err := validateCatalogSlug(g.ID, "id"); err != nil {
		return err
	}
	g.Name = strings.TrimSpace(g.Name)
	if err := checkCatalogMetadataText("name", g.Name, 128); err != nil {
		return err
	}
	if g.Kind != "game" && g.Kind != "engine" {
		return invalid("kind 必須為 game 或 engine")
	}
	if len(g.Aliases) > maxCatalogAliases {
		return invalid("aliases 最多 %d 筆", maxCatalogAliases)
	}
	aliases := make([]string, 0, len(g.Aliases))
	seenName := map[string]bool{strings.ToLower(g.Name): true}
	for _, a := range g.Aliases {
		a = strings.TrimSpace(a)
		if err := checkCatalogMetadataText("aliases", a, 128); err != nil {
			return err
		}
		folded := strings.ToLower(a)
		if seenName[folded] {
			return invalid("aliases 含有與遊戲名稱或其他別名重複的項目 %q（不分大小寫）", a)
		}
		seenName[folded] = true
		aliases = append(aliases, a)
	}
	g.Aliases = aliases
	if g.Engine != nil {
		e := strings.TrimSpace(*g.Engine)
		if err := checkCatalogMetadataText("engine", e, 64); err != nil {
			return err
		}
		g.Engine = &e
	}
	if g.SteamAppID != nil && (*g.SteamAppID < 1 || *g.SteamAppID > 4294967295) {
		return invalid("steamAppId 必須是 1 到 4294967295 的整數")
	}

	if len(g.Sources) < 1 || len(g.Sources) > maxCatalogSources {
		return invalid("sources 必須有 1 到 %d 筆公開來源", maxCatalogSources)
	}
	for i := range g.Sources {
		s := &g.Sources[i]
		if err := checkCatalogURL(s.URL); err != nil {
			return err
		}
		if err := checkCatalogMetadataText("sources.title", s.Title, 200); err != nil {
			return err
		}
		if !slices.Contains(catalogSourceKinds, s.Kind) {
			return invalid("sources.kind %q 不支援", s.Kind)
		}
		if !validCatalogDate(s.VerifiedAt) {
			return invalid("sources.verifiedAt 必須為 YYYY-MM-DD 格式：%q", s.VerifiedAt)
		}
	}

	if len(g.Profiles) < 1 || len(g.Profiles) > maxCatalogProfiles {
		return invalid("profiles 必須有 1 到 %d 個 profile", maxCatalogProfiles)
	}
	seenProfile := map[string]bool{}
	for i := range g.Profiles {
		p := &g.Profiles[i]
		if err := validateCatalogSlug(p.ID, "profiles.id"); err != nil {
			return err
		}
		if seenProfile[p.ID] {
			return invalid("profiles.id %q 在同一遊戲內重複", p.ID)
		}
		seenProfile[p.ID] = true
		if len(p.Platforms) < 1 || len(p.Platforms) > 2 {
			return invalid("profiles.platforms 不可為空且最多 2 個平台")
		}
		for _, pf := range p.Platforms {
			if !validCatalogPlatform(pf) {
				return invalid("profiles.platforms 只支援 windows 或 linux")
			}
		}
		if len(p.Platforms) == 2 && p.Platforms[0] == p.Platforms[1] {
			return invalid("profiles.platforms 不可重複")
		}
		if p.Runtime == "" {
			p.Runtime = "native"
		}
		if p.Runtime != "native" && p.Runtime != "proton" {
			return invalid("profiles.runtime 必須為 native 或 proton")
		}
		if !slices.Contains(catalogLocationBases, p.Base) {
			return invalid("profiles.base %q 不支援", p.Base)
		}
		if p.Runtime == "proton" {
			if p.Base != "proton_user" || len(p.Platforms) != 1 || p.Platforms[0] != "linux" || g.SteamAppID == nil {
				return invalid("Proton profile 必須只用於 Linux proton_user 基底，且遊戲須有 steamAppId")
			}
		} else if p.Base == "proton_user" {
			return invalid("native profile 不可使用 proton_user 基底")
		}
		switch p.Base {
		case "user_profile", "documents", "app_data", "local_app_data":
			if hasPlatform(p.Platforms, "linux") {
				return invalid("Windows 基底目錄 %q 不可配對 Linux", p.Base)
			}
		case "home", "xdg_data_home":
			if hasPlatform(p.Platforms, "windows") {
				return invalid("Linux 基底目錄 %q 不可配對 Windows", p.Base)
			}
		}
		if err := checkCatalogRelPath(p.AnchorPath, true); err != nil {
			return invalid("anchorPath：%v", err)
		}
		if p.Markers == nil {
			p.Markers = []string{}
		}
		if len(p.Markers) > 16 {
			return invalid("markers 最多 16 筆")
		}
		for _, m := range p.Markers {
			if err := checkCatalogRelPath(m, false); err != nil {
				return invalid("marker %q 不合法", m)
			}
		}
		if p.InstallDirNames == nil {
			p.InstallDirNames = []string{}
		}
		if len(p.InstallDirNames) > 8 {
			return invalid("installDirNames 最多 8 筆")
		}
		for _, n := range p.InstallDirNames {
			if err := checkCatalogRelPath(n, false); err != nil || strings.Contains(n, "/") || p.Base != "game_root" {
				return invalid("installDirNames 只能是單一資料夾名稱，且 base 必須為 game_root（%q）", n)
			}
		}
		if p.Note != nil {
			note := strings.TrimSpace(*p.Note)
			if err := checkCatalogMetadataText("profiles.note", note, 512); err != nil {
				return err
			}
			p.Note = &note
		}

		if len(p.Targets) < 1 || len(p.Targets) > maxCatalogTargets {
			return invalid("targets 必須介於 1 到 %d 筆", maxCatalogTargets)
		}
		seenKey := map[string]bool{}
		for j := range p.Targets {
			t := &p.Targets[j]
			if !targetKeyRE.MatchString(t.Key) {
				return invalid("同步目標 key %q 格式錯誤", t.Key)
			}
			if seenKey[t.Key] {
				return invalid("targets 有重複 key %q", t.Key)
			}
			seenKey[t.Key] = true
			if t.Kind != "file" && t.Kind != "directory" {
				return invalid("targets.kind 必須為 file 或 directory")
			}
			if err := checkCatalogRelPath(t.RelativePath, t.Kind == "directory"); err != nil {
				return invalid("relativePath %q 不合法", t.RelativePath)
			}
			if t.Kind == "file" {
				lower := strings.ToLower(t.RelativePath)
				for _, ext := range catalogExecutableSuffixes {
					if strings.HasSuffix(lower, ext) {
						return invalid("relativePath %q 是腳本或可執行檔，不是存檔 metadata", t.RelativePath)
					}
				}
			}
			if t.IncludePatterns == nil {
				t.IncludePatterns = []string{"**/*"}
			}
			if t.ExcludePatterns == nil {
				t.ExcludePatterns = []string{}
			}
			if err := checkCatalogPatterns("includePatterns", t.IncludePatterns, false); err != nil {
				return err
			}
			if err := checkCatalogPatterns("excludePatterns", t.ExcludePatterns, true); err != nil {
				return err
			}
		}
		for a := range p.Targets {
			for b := a + 1; b < len(p.Targets); b++ {
				if relativeTargetsOverlap(p.Targets[a].RelativePath, p.Targets[b].RelativePath) {
					return invalid("目標 %s 與 %s 的 relativePath 重疊", p.Targets[a].Key, p.Targets[b].Key)
				}
			}
		}
	}
	return nil
}

func queryCatalogEntries(ctx context.Context, q querier, where string, args ...any) ([]catalogEntry, error) {
	rows, err := q.Query(ctx, catalogEntrySelect+where, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []catalogEntry{}
	for rows.Next() {
		var e catalogEntry
		if err := rows.Scan(&e.ID, &e.Game, &e.Version, &e.CreatedAt, &e.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, e)
	}
	return out, rows.Err()
}

func queryCatalogSubmissions(ctx context.Context, q querier, where string, args ...any) ([]catalogSubmission, error) {
	rows, err := q.Query(ctx, catalogSubmissionSelect+where, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []catalogSubmission{}
	for rows.Next() {
		var s catalogSubmission
		if err := rows.Scan(&s.ID, &s.Game, &s.Status, &s.ReviewNote, &s.CatalogEntryID, &s.CreatedAt, &s.ReviewedAt); err != nil {
			return nil, err
		}
		out = append(out, s)
	}
	return out, rows.Err()
}

func (s *Server) listCatalogEntries(w http.ResponseWriter, r *request) error {
	p, err := r.page()
	if err != nil {
		return err
	}
	platform := r.URL.Query().Get("platform")
	if platform != "" && !validCatalogPlatform(platform) {
		return invalid("platform 必須為 windows 或 linux")
	}
	q := strings.TrimSpace(r.URL.Query().Get("q"))
	if utf8.RuneCountInString(q) > maxCatalogQueryRunes || !utf8.ValidString(q) || strings.ContainsFunc(q, unicode.IsControl) {
		return invalid("q 最多 %d 字且不可包含無效字元", maxCatalogQueryRunes)
	}
	where := `WHERE ($1 = '' OR EXISTS (
			SELECT 1 FROM jsonb_array_elements(e.data->'profiles') p, jsonb_array_elements_text(p->'platforms') pf WHERE pf = $1))
		AND ($2 = '' OR strpos(lower(e.name), lower($2)) > 0 OR strpos(lower(e.slug), lower($2)) > 0
			OR strpos(lower(coalesce(e.data->>'engine', '')), lower($2)) > 0
			OR EXISTS (SELECT 1 FROM unnest(e.aliases) a WHERE strpos(lower(a), lower($2)) > 0))`
	// revision 必須先於內容讀取：讀到較新的內容只會多抓一次，反過來則會把舊內容當成新 revision 快取
	var total int
	var revision int64
	if err := s.db.QueryRow(r.Context(), `SELECT count(*), (SELECT revision FROM game_catalog_state WHERE only_row)
		FROM game_catalog_entries e `+where, platform, q).Scan(&total, &revision); err != nil {
		return err
	}
	list, err := queryCatalogEntries(r.Context(), s.db, where+` ORDER BY lower(e.name), e.slug LIMIT $3 OFFSET $4`, platform, q, p.PerPage, p.offset())
	if err != nil {
		return err
	}
	return writeJSON(w, 200, map[string]any{"entries": list, "revision": revision, "meta": p.withTotal(total)})
}

// catalogBundleJSON 輸出全部已核准規則。revision 與內容由同一個 SQL 讀出，必定屬於同一個時間點。
func catalogBundleJSON(ctx context.Context, q querier) (data []byte, games int, err error) {
	b := catalogBundle{SchemaVersion: 1}
	err = q.QueryRow(ctx, `SELECT revision, (SELECT coalesce(jsonb_agg(data ORDER BY slug), '[]') FROM game_catalog_entries)
		FROM game_catalog_state WHERE only_row`).Scan(&b.Revision, &b.Games)
	if err != nil {
		return nil, 0, err
	}
	data, err = marshalCatalogIndent(b)
	return data, len(b.Games), err
}

// getCatalogBundle 的 body 就是 Rust Catalog，不加外層；多餘欄位會被 Rust 端拒絕。
func (s *Server) getCatalogBundle(w http.ResponseWriter, r *request) error {
	data, _, err := catalogBundleJSON(r.Context(), s.db)
	if err != nil {
		return err
	}
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(200)
	_, _ = w.Write(data)
	return nil
}

func (s *Server) getCatalogEntry(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("entryId", errCatalogEntryNotFound)
	if err != nil {
		return err
	}
	list, err := queryCatalogEntries(r.Context(), s.db, `WHERE e.id = $1`, id)
	if err != nil {
		return err
	}
	if len(list) == 0 {
		return errCatalogEntryNotFound
	}
	return writeJSON(w, 200, list[0])
}

func (s *Server) writeCatalogSubmission(w http.ResponseWriter, r *request, status int, id string) error {
	list, err := queryCatalogSubmissions(r.Context(), s.db, `WHERE id = $1 AND user_id = $2`, id, r.userID)
	if err != nil {
		return err
	}
	if len(list) == 0 {
		return errCatalogSubmissionNotFound
	}
	return writeJSON(w, status, list[0])
}

func (s *Server) createCatalogSubmission(w http.ResponseWriter, r *request) error {
	var in catalogGame
	if err := readCatalogJSON(w, r, maxCatalogBody, &in); err != nil {
		return err
	}
	if err := validateCatalogGame(&in); err != nil {
		return err
	}
	data, err := json.Marshal(in)
	if err != nil {
		return err
	}
	ctx := r.Context()
	var recent int
	if err := s.db.QueryRow(ctx, `SELECT count(*) FROM game_catalog_submissions
		WHERE user_id = $1 AND created_at > now() - interval '1 hour'`, r.userID).Scan(&recent); err != nil {
		return err
	}
	if recent >= maxCatalogSubmissionsPerHour {
		return fail(429, "rate_limited", "投稿次數過多，請稍後再試")
	}
	var id string
	err = s.db.QueryRow(ctx, `INSERT INTO game_catalog_submissions (user_id, slug, data)
		VALUES ($1, $2, $3::jsonb) RETURNING id`, r.userID, in.ID, string(data)).Scan(&id)
	if isUnique(err) {
		return fail(409, "game_catalog_duplicate_submission", "你已有相同清單 ID（slug）的待審核投稿")
	}
	if err != nil {
		return err
	}
	slog.Info("audit", "event", "game_catalog_submitted", "user_id", r.userID, "device_id", r.deviceID, "submission_id", id)
	return s.writeCatalogSubmission(w, r, 201, id)
}

func (s *Server) listMyCatalogSubmissions(w http.ResponseWriter, r *request) error {
	p, err := r.page()
	if err != nil {
		return err
	}
	status := r.URL.Query().Get("status")
	if status != "" && !validCatalogStatus(status) {
		return invalid("status 必須為 pending、approved 或 rejected")
	}
	where := `WHERE user_id = $1 AND ($2 = '' OR status = $2)`
	var total int
	if err := s.db.QueryRow(r.Context(), `SELECT count(*) FROM game_catalog_submissions `+where, r.userID, status).Scan(&total); err != nil {
		return err
	}
	list, err := queryCatalogSubmissions(r.Context(), s.db, where+` ORDER BY created_at DESC, id DESC LIMIT $3 OFFSET $4`,
		r.userID, status, p.PerPage, p.offset())
	if err != nil {
		return err
	}
	return writeJSON(w, 200, map[string]any{"submissions": list, "meta": p.withTotal(total)})
}

func (s *Server) getMyCatalogSubmission(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("submissionId", errCatalogSubmissionNotFound)
	if err != nil {
		return err
	}
	list, err := queryCatalogSubmissions(r.Context(), s.db, `WHERE id = $1 AND user_id = $2`, id, r.userID)
	if err != nil {
		return err
	}
	if len(list) == 0 {
		return errCatalogSubmissionNotFound
	}
	return writeJSON(w, 200, list[0])
}

// upsertCatalogEntry 在交易內以 slug（即 CatalogGame.id）為準識別已核准規則。
// 衝突策略 conflictPolicy：update（覆寫不同內容）、skip（保留既有已核准內容，回報 skipped）、error（遇到不同內容即回錯並整批回滾）。
// 回傳 entry ID 與結果類型（inserted、updated、skipped、unchanged）；內容未變或被 skip 時不遞增 version。
func upsertCatalogEntry(ctx context.Context, tx pgx.Tx, g catalogGame, conflictPolicy string) (id, outcome string, err error) {
	data, err := json.Marshal(g)
	if err != nil {
		return "", "", err
	}
	var existingData catalogGame
	err = tx.QueryRow(ctx, `SELECT id, data FROM game_catalog_entries WHERE slug = $1 FOR UPDATE`, g.ID).
		Scan(&id, &existingData)
	if errors.Is(err, pgx.ErrNoRows) {
		err = tx.QueryRow(ctx, `INSERT INTO game_catalog_entries (slug, name, aliases, data)
			VALUES ($1, $2, $3, $4::jsonb) RETURNING id`, g.ID, g.Name, g.Aliases, string(data)).Scan(&id)
		return id, "inserted", err
	}
	if err != nil {
		return "", "", err
	}
	if catalogGamesEqual(existingData, g) {
		return id, "unchanged", nil
	}
	switch conflictPolicy {
	case "update":
	case "skip":
		return id, "skipped", nil
	case "error":
		return "", "", fmt.Errorf("清單已有 %q 且內容不同；確定要覆寫請加 --on-conflict update", g.ID)
	default:
		return "", "", fmt.Errorf("未知的衝突策略 %q", conflictPolicy)
	}
	_, err = tx.Exec(ctx, `UPDATE game_catalog_entries SET name = $2, aliases = $3, data = $4::jsonb,
		version = version + 1, updated_at = now() WHERE id = $1`, id, g.Name, g.Aliases, string(data))
	if err != nil {
		return "", "", err
	}
	return id, "updated", nil
}

func catalogGamesEqual(a, b catalogGame) bool {
	ab, err1 := json.Marshal(a)
	bb, err2 := json.Marshal(b)
	return err1 == nil && err2 == nil && bytes.Equal(ab, bb)
}

// applyCatalog 在交易內逐筆寫入已驗證的規則，回傳各結果的 slug；有實際變更時 revision 只遞增一次。
func applyCatalog(ctx context.Context, tx pgx.Tx, games []catalogGame, conflictPolicy string) (map[string][]string, error) {
	out := map[string][]string{}
	for _, g := range games {
		_, outcome, err := upsertCatalogEntry(ctx, tx, g, conflictPolicy)
		if err != nil {
			return nil, err
		}
		out[outcome] = append(out[outcome], g.ID)
	}
	if len(out["inserted"])+len(out["updated"]) > 0 {
		return out, bumpCatalogRevision(ctx, tx)
	}
	return out, nil
}

// bumpCatalogRevision 遞增 revision，並確認整份清單仍在 Rust 端可載入的範圍內；超出時由呼叫端回滾。
func bumpCatalogRevision(ctx context.Context, tx pgx.Tx) error {
	if _, err := tx.Exec(ctx, `UPDATE game_catalog_state SET revision = revision + 1 WHERE only_row`); err != nil {
		return err
	}
	data, games, err := catalogBundleJSON(ctx, tx)
	if err != nil {
		return err
	}
	if games > maxCatalogGames || len(data) > maxCatalogBundleBytes {
		return fmt.Errorf("清單會超過 %d 筆或 4 MiB，各端將無法載入", maxCatalogGames)
	}
	return nil
}

// parseCatalogBundle 解析並驗證整份清單；任何一筆錯誤都整份拒絕。
func parseCatalogBundle(data []byte) (catalogBundle, error) {
	var b catalogBundle
	dec := json.NewDecoder(bytes.NewReader(data))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&b); err != nil {
		return b, fmt.Errorf("清單 JSON 格式或欄位錯誤：%w", err)
	}
	if _, err := dec.Token(); err != io.EOF {
		return b, errors.New("清單 JSON 之後有多餘內容")
	}
	if b.SchemaVersion != 1 {
		return b, fmt.Errorf("不支援的 schemaVersion %d（目前支援 1）", b.SchemaVersion)
	}
	if b.Revision < 1 {
		return b, errors.New("清單 revision 必須大於 0")
	}
	if len(b.Games) < 1 || len(b.Games) > maxCatalogGames {
		return b, fmt.Errorf("清單 games 數量必須介於 1 到 %d", maxCatalogGames)
	}
	seen := make(map[string]bool, len(b.Games))
	for i := range b.Games {
		g := &b.Games[i]
		if err := validateCatalogGame(g); err != nil {
			return b, fmt.Errorf("第 %d 筆規則驗證失敗：%w", i+1, err)
		}
		if seen[g.ID] {
			return b, fmt.Errorf("清單含重複的遊戲 id %q", g.ID)
		}
		seen[g.ID] = true
	}
	return b, nil
}

// catalogSeed 必須與 crates/savehub-core/data/game-catalog.json 逐位元組相同；go:embed 無法引用 module 外的檔案。
//
//go:embed seed/game-catalog.json
var catalogSeed []byte

// seedCatalog 補入隨程式內建的清單。同一個種子 revision 只處理一次，且只新增、不覆寫管理員已核准的內容。
func seedCatalog(ctx context.Context, tx pgx.Tx) error {
	b, err := parseCatalogBundle(catalogSeed)
	if err != nil {
		return err
	}
	tag, err := tx.Exec(ctx, `UPDATE game_catalog_state SET seed_revision = $1 WHERE only_row AND seed_revision < $1`, b.Revision)
	if err != nil || tag.RowsAffected() == 0 {
		return err
	}
	result, err := applyCatalog(ctx, tx, b.Games, "skip")
	if err == nil {
		slog.Info("game catalog seeded", "seed_revision", b.Revision, "inserted", result["inserted"], "skipped", result["skipped"])
	}
	return err
}
