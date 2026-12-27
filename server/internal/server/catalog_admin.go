package server

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
)

// 本機管理指令的額外限制：匯入檔案上限 2 MiB、單次最多 1000 筆規則。
const (
	maxCatalogImportBytes   = 2 << 20
	maxCatalogImportEntries = 1000
)

const catalogAdminUsage = `用法（在 NAS 本機執行）：
  savehub-api catalog list [--status pending|approved|rejected|all] [--limit N]
  savehub-api catalog show <submissionId>
  savehub-api catalog approve <submissionId> [--note <文字>]
  savehub-api catalog reject <submissionId> --reason <文字>
  savehub-api catalog import <JSON 路徑或 ->     匯入更新（全有或全無），- 表示 stdin
  savehub-api catalog export [JSON 路徑或 -]     匯出已核准清單（預設 stdout）`

// catalogBundle 是匯入與匯出共用的可攜式 JSON 格式；不含本機 DB UUID 或使用者身分，可跨 NAS 匯入。
type catalogBundle struct {
	SchemaVersion int                `json:"schemaVersion"`
	Entries       []catalogRuleInput `json:"entries"`
}

// RunCatalogAdmin 執行 savehub-api catalog 本機管理子指令；in 供 import - 讀取，out 供結果輸出。
// 此方法只操作資料庫，不讀寫 blob 目錄，也不需要任何外網連線。
func (s *Server) RunCatalogAdmin(ctx context.Context, args []string, in io.Reader, out io.Writer) error {
	if len(args) == 0 {
		return errors.New(catalogAdminUsage)
	}
	sub, rest := args[0], args[1:]
	switch sub {
	case "list":
		return s.catalogAdminList(ctx, rest, out)
	case "show":
		return s.catalogAdminShow(ctx, rest, out)
	case "approve":
		return s.catalogAdminApprove(ctx, rest, out)
	case "reject":
		return s.catalogAdminReject(ctx, rest, out)
	case "import":
		return s.catalogAdminImport(ctx, rest, in, out)
	case "export":
		return s.catalogAdminExport(ctx, rest, out)
	default:
		return fmt.Errorf("未知的 catalog 子指令 %q\n%s", sub, catalogAdminUsage)
	}
}

// parseCatalogValueFlags 解析只接受帶值參數的 CLI 旗標，允許旗標放在位置參數之前或之後。
func parseCatalogValueFlags(args []string, valueFlags ...string) (pos []string, flags map[string]string, err error) {
	allowed := make(map[string]bool, len(valueFlags))
	for _, name := range valueFlags {
		allowed[name] = true
	}
	flags = map[string]string{}
	for i := 0; i < len(args); i++ {
		arg := args[i]
		if !strings.HasPrefix(arg, "--") || arg == "--" {
			pos = append(pos, arg)
			continue
		}
		name, val, hasEq := strings.Cut(arg[2:], "=")
		if !allowed[name] {
			return nil, nil, fmt.Errorf("不支援的旗標 --%s\n%s", name, catalogAdminUsage)
		}
		if _, dup := flags[name]; dup {
			return nil, nil, fmt.Errorf("旗標 --%s 不可重複", name)
		}
		if !hasEq {
			if i+1 >= len(args) || strings.HasPrefix(args[i+1], "--") {
				return nil, nil, fmt.Errorf("旗標 --%s 需要一個參數值", name)
			}
			i++
			val = args[i]
		}
		flags[name] = val
	}
	return pos, flags, nil
}

func (s *Server) catalogAdminList(ctx context.Context, args []string, out io.Writer) error {
	pos, flags, err := parseCatalogValueFlags(args, "status", "limit")
	if err != nil {
		return err
	}
	if len(pos) != 0 {
		return errors.New("catalog list 不接受位置參數")
	}
	status := "pending"
	if v, ok := flags["status"]; ok {
		status = v
	}
	if status != "all" && !validCatalogStatus(status) {
		return errors.New("--status 必須為 pending、approved、rejected 或 all")
	}
	limit := 50
	if v, ok := flags["limit"]; ok {
		limit, err = strconv.Atoi(v)
		if err != nil || limit < 1 || limit > 200 {
			return errors.New("--limit 必須為 1 到 200 的整數")
		}
	}
	rows, err := s.db.Query(ctx, `SELECT s.id, s.status, s.platform, s.name, u.username, s.created_at
		FROM game_catalog_submissions s JOIN users u ON u.id = s.user_id
		WHERE ($1 = 'all' OR s.status = $1) ORDER BY s.created_at DESC LIMIT $2`, status, limit)
	if err != nil {
		return err
	}
	defer rows.Close()

	fmt.Fprintln(out, "ID\tSTATUS\tPLATFORM\tNAME\tUSER\tCREATED_AT")
	count := 0
	for rows.Next() {
		var id, st, platform, name, username string
		var createdAt time.Time
		if err := rows.Scan(&id, &st, &platform, &name, &username, &createdAt); err != nil {
			return err
		}
		fmt.Fprintf(out, "%s\t%s\t%s\t%s\t%s\t%s\n", id, st, platform, name, username, createdAt.Format(time.RFC3339))
		count++
	}
	if err := rows.Err(); err != nil {
		return err
	}
	if count == 0 {
		fmt.Fprintln(out, "(無符合條件的投稿)")
	}
	return nil
}

func (s *Server) catalogAdminShow(ctx context.Context, args []string, out io.Writer) error {
	pos, _, err := parseCatalogValueFlags(args)
	if err != nil {
		return err
	}
	if len(pos) != 1 {
		return errors.New("catalog show 需要一個 submissionId")
	}
	id, err := parseUUID("submissionId", pos[0])
	if err != nil {
		return err
	}
	list, err := collect[catalogSubmission](ctx, s.db, catalogSubmissionSelect+`WHERE id = $1`, id)
	if err != nil {
		return err
	}
	if len(list) == 0 {
		return fmt.Errorf("找不到投稿 %s", id)
	}
	var username string
	if err := s.db.QueryRow(ctx, `SELECT u.username FROM users u
		JOIN game_catalog_submissions s ON s.user_id = u.id WHERE s.id = $1`, id).Scan(&username); err != nil {
		return err
	}
	b, err := json.MarshalIndent(struct {
		Username   string             `json:"username"`
		Submission catalogSubmission `json:"submission"`
	}{username, list[0]}, "", "  ")
	if err != nil {
		return err
	}
	_, err = fmt.Fprintln(out, string(b))
	return err
}

func (s *Server) catalogAdminApprove(ctx context.Context, args []string, out io.Writer) error {
	pos, flags, err := parseCatalogValueFlags(args, "note")
	if err != nil {
		return err
	}
	if len(pos) != 1 {
		return errors.New("catalog approve 需要一個 submissionId")
	}
	id, err := parseUUID("submissionId", pos[0])
	if err != nil {
		return err
	}
	note := strings.TrimSpace(flags["note"])
	if note != "" {
		if err := checkText("note", note, 1, maxCatalogReviewNoteRunes); err != nil {
			return err
		}
	}

	var entryID, outcome string
	err = s.tx(ctx, func(tx pgx.Tx) error {
		var (
			status string
			rule   catalogRuleInput
		)
		err := tx.QueryRow(ctx, `SELECT status, name, aliases, platform, engine, targets
			FROM game_catalog_submissions WHERE id = $1 FOR UPDATE`, id).
			Scan(&status, &rule.Name, &rule.Aliases, &rule.Platform, &rule.Engine, &rule.Targets)
		if errors.Is(err, pgx.ErrNoRows) {
			return fmt.Errorf("找不到投稿 %s", id)
		}
		if err != nil {
			return err
		}
		if status != "pending" {
			return fmt.Errorf("投稿 %s 目前狀態為 %s，只有 pending 可以核准", id, status)
		}
		// 投稿在寫入前已驗證；匯入或舊資料仍再檢查一次，確保只核准符合 metadata 限制的規則。
		if err := validateCatalogRule(&rule); err != nil {
			return fmt.Errorf("投稿內容不符合規則格式，無法核准：%w", err)
		}
		entryID, outcome, err = upsertCatalogEntry(ctx, tx, rule)
		if err != nil {
			return err
		}
		_, err = tx.Exec(ctx, `UPDATE game_catalog_submissions SET status = 'approved', review_note = $2,
			catalog_entry_id = $3, reviewed_at = now() WHERE id = $1`, id, note, entryID)
		return err
	})
	if err != nil {
		return err
	}
	slog.Info("audit", "event", "game_catalog_approved", "submission_id", id, "entry_id", entryID, "outcome", outcome)
	fmt.Fprintf(out, "已核准投稿 %s，已核准規則 ID：%s（%s）\n", id, entryID, catalogOutcomeText(outcome))
	return nil
}

func (s *Server) catalogAdminReject(ctx context.Context, args []string, out io.Writer) error {
	pos, flags, err := parseCatalogValueFlags(args, "reason")
	if err != nil {
		return err
	}
	if len(pos) != 1 {
		return errors.New("catalog reject 需要一個 submissionId")
	}
	id, err := parseUUID("submissionId", pos[0])
	if err != nil {
		return err
	}
	reason, ok := flags["reason"]
	if !ok {
		return errors.New("catalog reject 必須提供 --reason")
	}
	reason = strings.TrimSpace(reason)
	if err := checkText("reason", reason, 1, maxCatalogReviewNoteRunes); err != nil {
		return err
	}

	err = s.tx(ctx, func(tx pgx.Tx) error {
		var status string
		err := tx.QueryRow(ctx, `SELECT status FROM game_catalog_submissions WHERE id = $1 FOR UPDATE`, id).Scan(&status)
		if errors.Is(err, pgx.ErrNoRows) {
			return fmt.Errorf("找不到投稿 %s", id)
		}
		if err != nil {
			return err
		}
		if status != "pending" {
			return fmt.Errorf("投稿 %s 目前狀態為 %s，只有 pending 可以拒絕", id, status)
		}
		_, err = tx.Exec(ctx, `UPDATE game_catalog_submissions SET status = 'rejected', review_note = $2,
			reviewed_at = now() WHERE id = $1`, id, reason)
		return err
	})
	if err != nil {
		return err
	}
	slog.Info("audit", "event", "game_catalog_rejected", "submission_id", id)
	fmt.Fprintf(out, "已拒絕投稿 %s\n", id)
	return nil
}

func (s *Server) catalogAdminImport(ctx context.Context, args []string, in io.Reader, out io.Writer) error {
	pos, _, err := parseCatalogValueFlags(args)
	if err != nil {
		return err
	}
	if len(pos) != 1 {
		return errors.New("catalog import 需要一個 JSON 檔案路徑（或 - 表示 stdin）")
	}
	var data []byte
	if pos[0] == "-" {
		data, err = io.ReadAll(io.LimitReader(in, maxCatalogImportBytes+1))
	} else {
		var f *os.File
		f, err = os.Open(pos[0])
		if err != nil {
			return err
		}
		data, err = io.ReadAll(io.LimitReader(f, maxCatalogImportBytes+1))
		f.Close()
	}
	if err != nil {
		return err
	}
	if len(data) > maxCatalogImportBytes {
		return fmt.Errorf("匯入內容超過 %d 位元組上限", maxCatalogImportBytes)
	}

	dec := json.NewDecoder(bytes.NewReader(data))
	dec.DisallowUnknownFields()
	var b catalogBundle
	if err := dec.Decode(&b); err != nil {
		return fmt.Errorf("匯入 JSON 格式或欄位錯誤：%w", err)
	}
	if _, err := dec.Token(); err != io.EOF {
		return errors.New("匯入 JSON 之後有多餘內容")
	}
	if b.SchemaVersion != 1 {
		return fmt.Errorf("不支援的 schemaVersion %d（目前支援 1）", b.SchemaVersion)
	}
	if len(b.Entries) > maxCatalogImportEntries {
		return fmt.Errorf("單次匯入最多 %d 筆規則", maxCatalogImportEntries)
	}
	// 先全部驗證再進交易；任何一筆錯誤都不會寫入資料庫。
	for i := range b.Entries {
		if err := validateCatalogRule(&b.Entries[i]); err != nil {
			return fmt.Errorf("第 %d 筆規則驗證失敗：%w", i+1, err)
		}
	}

	var inserted, updated, unchanged int
	err = s.tx(ctx, func(tx pgx.Tx) error {
		for _, rule := range b.Entries {
			_, outcome, err := upsertCatalogEntry(ctx, tx, rule)
			if err != nil {
				return err
			}
			switch outcome {
			case "inserted":
				inserted++
			case "updated":
				updated++
			default:
				unchanged++
			}
		}
		return nil
	})
	if err != nil {
		return fmt.Errorf("匯入失敗（已整批回滾）：%w", err)
	}
	slog.Info("audit", "event", "game_catalog_imported", "inserted", inserted, "updated", updated, "unchanged", unchanged)
	fmt.Fprintf(out, "匯入完成：新增 %d 筆、更新 %d 筆、未變更 %d 筆\n", inserted, updated, unchanged)
	return nil
}

func (s *Server) catalogAdminExport(ctx context.Context, args []string, out io.Writer) error {
	pos, _, err := parseCatalogValueFlags(args)
	if err != nil {
		return err
	}
	if len(pos) > 1 {
		return errors.New("catalog export 最多接受一個 JSON 輸出檔路徑（預設 - 表示 stdout）")
	}
	path := "-"
	if len(pos) == 1 {
		path = pos[0]
	}
	list, err := collect[catalogEntry](ctx, s.db, catalogEntrySelect+`ORDER BY e.platform, lower(e.name), e.id`)
	if err != nil {
		return err
	}
	entries := make([]catalogRuleInput, 0, len(list))
	for _, e := range list {
		if e.Aliases == nil {
			e.Aliases = []string{}
		}
		entries = append(entries, catalogRuleInput{
			Name: e.Name, Aliases: e.Aliases, Platform: e.Platform, Engine: e.Engine, Targets: e.Targets,
		})
	}
	data, err := json.MarshalIndent(catalogBundle{SchemaVersion: 1, Entries: entries}, "", "  ")
	if err != nil {
		return err
	}
	data = append(data, '\n')
	if path == "-" {
		_, err = out.Write(data)
		return err
	}
	if err := writeCatalogFileAtomic(path, data); err != nil {
		return err
	}
	fmt.Fprintf(out, "已匯出 %d 筆已核准規則到 %s\n", len(entries), path)
	return nil
}

func catalogOutcomeText(outcome string) string {
	switch outcome {
	case "inserted":
		return "新增"
	case "updated":
		return "更新"
	default:
		return "未變更"
	}
}

// writeCatalogFileAtomic 先寫入同目錄暫存檔再改名，避免匯出中斷留下半個 JSON 檔。
func writeCatalogFileAtomic(path string, data []byte) (err error) {
	dir := filepath.Dir(path)
	tmp, err := os.CreateTemp(dir, ".game-catalog-export-*.tmp")
	if err != nil {
		return err
	}
	tmpName := tmp.Name()
	defer func() {
		if err != nil {
			os.Remove(tmpName)
		}
	}()
	if err = tmp.Chmod(0o600); err != nil {
		tmp.Close()
		return err
	}
	if _, err = tmp.Write(data); err != nil {
		tmp.Close()
		return err
	}
	if err = tmp.Close(); err != nil {
		return err
	}
	err = os.Rename(tmpName, path)
	return err
}
