package server

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"regexp"
	"slices"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/jackc/pgx/v5"
)

// 遊戲規則清單只接受 metadata：結構化名稱、別名、平台、引擎與同步目標規則，
// 沒有腳本或指令欄位，也不接受個人絕對路徑、憑證或真實存檔內容。
const (
	maxCatalogBody              = 64 << 10 // 單次投稿請求上限 64 KiB
	maxCatalogAliases           = 32
	maxCatalogTargets           = 32
	maxCatalogPatterns          = 100
	maxCatalogPatternLen        = 256
	maxCatalogPathRunes         = 512
	maxCatalogReviewNoteRunes   = 500
	maxCatalogQueryRunes        = 128
	maxCatalogSubmissionsPerHour = 60
)

var (
	errCatalogEntryNotFound      = fail(404, "game_catalog_entry_not_found", "遊戲清單規則不存在")
	errCatalogSubmissionNotFound = fail(404, "game_catalog_submission_not_found", "投稿不存在")

	catalogDriveRE = regexp.MustCompile(`^[A-Za-z]:`)
	// 明顯的可執行或腳本副檔名不應作為存檔檔案目標。
	catalogExecutableSuffixes = []string{".exe", ".bat", ".cmd", ".ps1", ".sh", ".bash", ".msi", ".dll", ".com", ".scr"}
	catalogSecretMarkers      = []string{
		"-----begin ", "password=", "passwd=", "pwd=", "token=", "secret=",
		"api_key=", "apikey=", "authorization:",
	}
)

type catalogTarget struct {
	Key             string   `json:"key"`
	Kind            string   `json:"kind"`
	Path            string   `json:"path"`
	IncludePatterns []string `json:"includePatterns"`
	ExcludePatterns []string `json:"excludePatterns"`
}

// catalogRuleInput 是投稿、匯入與匯出共用的純 metadata 結構。
type catalogRuleInput struct {
	Name     string          `json:"name"`
	Aliases  []string        `json:"aliases"`
	Platform string          `json:"platform"`
	Engine   string          `json:"engine,omitempty"`
	Targets  []catalogTarget `json:"targets"`
}

// 欄位順序須與 catalogEntrySelect 的 SELECT 欄位一致（pgx.RowToStructByPos）。
type catalogEntry struct {
	ID        string          `json:"id"`
	Name      string          `json:"name"`
	Aliases   []string        `json:"aliases"`
	Platform  string          `json:"platform"`
	Engine    string          `json:"engine,omitempty"`
	Targets   []catalogTarget `json:"targets"`
	Version   int             `json:"version"`
	CreatedAt time.Time       `json:"createdAt"`
	UpdatedAt time.Time       `json:"updatedAt"`
}

const catalogEntrySelect = `SELECT e.id, e.name, e.aliases, e.platform, e.engine, e.targets, e.version, e.created_at, e.updated_at FROM game_catalog_entries e `

// 欄位順序須與 catalogSubmissionSelect 的 SELECT 欄位一致。
// 不含 user_id：HTTP 只回傳投稿者本人的投稿，也不向其他使用者揭露投稿者身分。
type catalogSubmission struct {
	ID             string          `json:"id"`
	Name           string          `json:"name"`
	Aliases        []string        `json:"aliases"`
	Platform       string          `json:"platform"`
	Engine         string          `json:"engine,omitempty"`
	Targets        []catalogTarget `json:"targets"`
	Status         string          `json:"status"`
	ReviewNote     string          `json:"reviewNote"`
	CatalogEntryID *string         `json:"catalogEntryId"`
	CreatedAt      time.Time       `json:"createdAt"`
	ReviewedAt     *time.Time      `json:"reviewedAt"`
}

const catalogSubmissionSelect = `SELECT id, name, aliases, platform, engine, targets, status, review_note, catalog_entry_id, created_at, reviewed_at FROM game_catalog_submissions `

func (s *Server) catalogRoutes() []route {
	return []route{
		{"GET /api/v1/game-catalog/entries", false, s.listCatalogEntries},
		{"GET /api/v1/game-catalog/entries/{entryId}", false, s.getCatalogEntry},
		{"POST /api/v1/game-catalog/submissions", false, s.createCatalogSubmission},
		{"GET /api/v1/game-catalog/submissions", false, s.listMyCatalogSubmissions},
		{"GET /api/v1/game-catalog/submissions/{submissionId}", false, s.getMyCatalogSubmission},
	}
}

func validCatalogPlatform(p string) bool {
	return p == "windows" || p == "linux" || p == "android"
}

func validCatalogStatus(s string) bool {
	return s == "pending" || s == "approved" || s == "rejected"
}

// readCatalogJSON 拒絕未知欄位（避免夾帶 script、command、url 等未定義資料）並限制 body 大小。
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

// checkCatalogSafeText 檢查名稱、別名、引擎等純文字 metadata，拒絕路徑、網址、腳本片段與憑證樣式字串。
func checkCatalogSafeText(field, v string, maxRunes int) error {
	if err := checkText(field, v, 1, maxRunes); err != nil {
		return err
	}
	if strings.ContainsFunc(v, unicode.IsControl) {
		return invalid("%s 不可包含控制字元或換行", field)
	}
	lower := strings.ToLower(v)
	switch {
	case strings.ContainsRune(v, '\\') || strings.HasPrefix(v, "/") || strings.HasPrefix(v, "~"):
		return invalid("%s 不可為絕對路徑或含反斜線", field)
	case catalogDriveRE.MatchString(v):
		return invalid("%s 不可為磁碟機路徑", field)
	case strings.Contains(v, "://") || strings.HasPrefix(lower, "file:"):
		return invalid("%s 不可為網址或檔案 URI", field)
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

// checkCatalogPath 檢查相對於遊戲基準目錄的路徑；directory 目標可用 "." 表示基準目錄本身。
// 沿用 checkPath 的跨平台相對路徑規則，再額外限制長度、環境變數與可執行檔副檔名。
func checkCatalogPath(p, kind string) error {
	if kind == "directory" && p == "." {
		return nil
	}
	if kind == "file" && p == "." {
		return invalid("kind=file 的 path 必須是具體檔案相對路徑，不可為 .")
	}
	if err := checkPath(p); err != nil {
		return err
	}
	if utf8.RuneCountInString(p) > maxCatalogPathRunes {
		return invalid("path 長度不可超過 %d 字", maxCatalogPathRunes)
	}
	if strings.HasPrefix(p, "~") || strings.ContainsAny(p, "%$`") {
		return invalid("路徑 %q 不可使用家目錄、環境變數或指令替換", p)
	}
	if kind == "file" {
		lower := strings.ToLower(p)
		for _, ext := range catalogExecutableSuffixes {
			if strings.HasSuffix(lower, ext) {
				return invalid("路徑 %q 是腳本或可執行檔，不是存檔 metadata", p)
			}
		}
	}
	return nil
}

// catalogPortableGlob 與 fix/server-snapshot-integrity 的 portableGlob 約定一致：
// 每段最多一個 *、開頭的 **/、結尾的 /**，不可含 ? [ ] { } 與反斜線，也不可有空片段。
// 獨立實作以避免跨分支函式命名衝突；保證產出的規則同時符合 master 與該分支的 CreateSyncTargetRequest。
func catalogPortableGlob(p string) bool {
	body := strings.TrimSuffix(strings.TrimPrefix(p, "**/"), "/**")
	if strings.ContainsAny(body, `?[]{}\`) {
		return false
	}
	for _, seg := range strings.Split(body, "/") {
		if seg == "" || strings.Count(seg, "*") > 1 {
			return false
		}
	}
	return true
}

func checkCatalogPatterns(field string, list []string) error {
	if len(list) > maxCatalogPatterns {
		return invalid("%s 最多 %d 筆", field, maxCatalogPatterns)
	}
	for _, p := range list {
		if err := checkText(field, p, 1, maxCatalogPatternLen); err != nil {
			return err
		}
		if !catalogPortableGlob(p) {
			return invalid("%s 的規則 %q 超出跨平台 glob 子集；只支援名稱、每段最多一個 *、開頭的 **/ 與結尾的 /**", field, p)
		}
	}
	return nil
}

// validateCatalogRule 驗證並原地正規化一筆規則；正規化後的 Targets 與 patterns 保證非 nil。
func validateCatalogRule(in *catalogRuleInput) error {
	in.Name = strings.TrimSpace(in.Name)
	if err := checkCatalogSafeText("name", in.Name, 128); err != nil {
		return err
	}
	if !validCatalogPlatform(in.Platform) {
		return invalid("platform 必須為 windows、linux 或 android")
	}
	in.Engine = strings.TrimSpace(in.Engine)
	if in.Engine != "" {
		if err := checkCatalogSafeText("engine", in.Engine, 64); err != nil {
			return err
		}
	}

	if len(in.Aliases) > maxCatalogAliases {
		return invalid("aliases 最多 %d 筆", maxCatalogAliases)
	}
	aliases := make([]string, 0, len(in.Aliases))
	seenAlias := map[string]bool{}
	for _, a := range in.Aliases {
		a = strings.TrimSpace(a)
		if err := checkCatalogSafeText("aliases", a, 128); err != nil {
			return err
		}
		folded := strings.ToLower(a)
		if seenAlias[folded] {
			return invalid("aliases 含有重複別名 %q（不分大小寫）", a)
		}
		seenAlias[folded] = true
		aliases = append(aliases, a)
	}
	in.Aliases = aliases

	if len(in.Targets) < 1 || len(in.Targets) > maxCatalogTargets {
		return invalid("targets 必須為 1 到 %d 筆", maxCatalogTargets)
	}
	seenKey := make(map[string]bool, len(in.Targets))
	for i := range in.Targets {
		t := &in.Targets[i]
		t.Path = strings.TrimSpace(t.Path)
		if !targetKeyRE.MatchString(t.Key) {
			return invalid("targets.key %q 格式錯誤", t.Key)
		}
		if seenKey[t.Key] {
			return invalid("targets.key %q 在同一規則內重複", t.Key)
		}
		seenKey[t.Key] = true
		if t.Kind != "file" && t.Kind != "directory" {
			return invalid("targets.kind 必須為 file 或 directory")
		}
		if err := checkCatalogPath(t.Path, t.Kind); err != nil {
			return err
		}
		if t.IncludePatterns == nil {
			t.IncludePatterns = []string{"**/*"}
		}
		if t.ExcludePatterns == nil {
			t.ExcludePatterns = []string{".savehub/**"}
		}
		if err := checkCatalogPatterns("targets.includePatterns", t.IncludePatterns); err != nil {
			return err
		}
		if err := checkCatalogPatterns("targets.excludePatterns", t.ExcludePatterns); err != nil {
			return err
		}
	}
	return nil
}

func (in catalogRuleInput) targetsJSON() (string, error) {
	b, err := json.Marshal(in.Targets)
	return string(b), err
}

func (s *Server) listCatalogEntries(w http.ResponseWriter, r *request) error {
	p, err := r.page()
	if err != nil {
		return err
	}
	platform := r.URL.Query().Get("platform")
	if platform != "" && !validCatalogPlatform(platform) {
		return invalid("platform 必須為 windows、linux 或 android")
	}
	q := strings.TrimSpace(r.URL.Query().Get("q"))
	if utf8.RuneCountInString(q) > maxCatalogQueryRunes || !utf8.ValidString(q) || strings.ContainsRune(q, 0) {
		return invalid("q 最多 %d 字且不可包含無效字元", maxCatalogQueryRunes)
	}
	where := `WHERE ($1 = '' OR e.platform = $1) AND ($2 = '' OR strpos(lower(e.name), lower($2)) > 0
		OR EXISTS (SELECT 1 FROM unnest(e.aliases) a WHERE strpos(lower(a), lower($2)) > 0))`
	var total int
	if err := s.db.QueryRow(r.Context(), `SELECT count(*) FROM game_catalog_entries e `+where, platform, q).Scan(&total); err != nil {
		return err
	}
	list, err := collect[catalogEntry](r.Context(), s.db,
		catalogEntrySelect+where+` ORDER BY lower(e.name), e.id LIMIT $3 OFFSET $4`, platform, q, p.PerPage, p.offset())
	if err != nil {
		return err
	}
	return writeJSON(w, 200, map[string]any{"entries": list, "meta": p.withTotal(total)})
}

func (s *Server) getCatalogEntry(w http.ResponseWriter, r *request) error {
	id, err := r.pathID("entryId", errCatalogEntryNotFound)
	if err != nil {
		return err
	}
	list, err := collect[catalogEntry](r.Context(), s.db, catalogEntrySelect+`WHERE e.id = $1`, id)
	if err != nil {
		return err
	}
	if len(list) == 0 {
		return errCatalogEntryNotFound
	}
	return writeJSON(w, 200, list[0])
}

func (s *Server) writeCatalogSubmission(w http.ResponseWriter, r *request, status int, id string) error {
	list, err := collect[catalogSubmission](r.Context(), s.db,
		catalogSubmissionSelect+`WHERE id = $1 AND user_id = $2`, id, r.userID)
	if err != nil {
		return err
	}
	if len(list) == 0 {
		return errCatalogSubmissionNotFound
	}
	return writeJSON(w, status, list[0])
}

func (s *Server) createCatalogSubmission(w http.ResponseWriter, r *request) error {
	var in catalogRuleInput
	if err := readCatalogJSON(w, r, maxCatalogBody, &in); err != nil {
		return err
	}
	if err := validateCatalogRule(&in); err != nil {
		return err
	}
	targetsJSON, err := in.targetsJSON()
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
	var duplicate bool
	if err := s.db.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM game_catalog_submissions
		WHERE user_id = $1 AND platform = $2 AND lower(name) = lower($3) AND status = 'pending')`,
		r.userID, in.Platform, in.Name).Scan(&duplicate); err != nil {
		return err
	}
	if duplicate {
		return fail(409, "game_catalog_duplicate_submission", "你已有相同名稱與平台的待審核投稿")
	}
	var id string
	err = s.db.QueryRow(ctx, `INSERT INTO game_catalog_submissions (user_id, name, aliases, platform, engine, targets)
		VALUES ($1, $2, $3, $4, $5, $6::jsonb) RETURNING id`,
		r.userID, in.Name, in.Aliases, in.Platform, in.Engine, targetsJSON).Scan(&id)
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
	list, err := collect[catalogSubmission](r.Context(), s.db,
		catalogSubmissionSelect+where+` ORDER BY created_at DESC, id DESC LIMIT $3 OFFSET $4`, r.userID, status, p.PerPage, p.offset())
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
	list, err := collect[catalogSubmission](r.Context(), s.db,
		catalogSubmissionSelect+`WHERE id = $1 AND user_id = $2`, id, r.userID)
	if err != nil {
		return err
	}
	if len(list) == 0 {
		return errCatalogSubmissionNotFound
	}
	return writeJSON(w, 200, list[0])
}

// upsertCatalogEntry 在交易內以 (platform, lower(name)) 為準更新已核准規則。
// 回傳 entry ID 與結果類型（inserted、updated、unchanged）；內容未變時不遞增 version。
func upsertCatalogEntry(ctx context.Context, tx pgx.Tx, in catalogRuleInput) (id, outcome string, err error) {
	targetsJSON, err := in.targetsJSON()
	if err != nil {
		return "", "", err
	}
	var (
		existingAliases  []string
		existingTargets  []catalogTarget
		existingEngine   string
	)
	err = tx.QueryRow(ctx, `SELECT id, aliases, engine, targets FROM game_catalog_entries
		WHERE platform = $1 AND lower(name) = lower($2) FOR UPDATE`, in.Platform, in.Name).
		Scan(&id, &existingAliases, &existingEngine, &existingTargets)
	if errors.Is(err, pgx.ErrNoRows) {
		err = tx.QueryRow(ctx, `INSERT INTO game_catalog_entries (name, aliases, platform, engine, targets)
			VALUES ($1, $2, $3, $4, $5::jsonb) RETURNING id`,
			in.Name, in.Aliases, in.Platform, in.Engine, targetsJSON).Scan(&id)
		return id, "inserted", err
	}
	if err != nil {
		return "", "", err
	}
	if slices.Equal(existingAliases, in.Aliases) && existingEngine == in.Engine && slicesEqualCatalogTargets(existingTargets, in.Targets) {
		return id, "unchanged", nil
	}
	_, err = tx.Exec(ctx, `UPDATE game_catalog_entries SET name = $2, aliases = $3, engine = $4, targets = $5::jsonb,
		version = version + 1, updated_at = now() WHERE id = $1`,
		id, in.Name, in.Aliases, in.Engine, targetsJSON)
	if err != nil {
		return "", "", err
	}
	return id, "updated", nil
}

func slicesEqualCatalogTargets(a, b []catalogTarget) bool {
	ab, err1 := json.Marshal(a)
	bb, err2 := json.Marshal(b)
	return err1 == nil && err2 == nil && string(ab) == string(bb)
}
