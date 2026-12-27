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

const catalogAdminUsage = `用法（在 NAS 本機執行）：
  savehub-api catalog list [--status pending|approved|rejected|all] [--limit N]
  savehub-api catalog show <submissionId>
  savehub-api catalog approve <submissionId> [--note <文字>]
  savehub-api catalog reject <submissionId> --reason <文字>
  savehub-api catalog import [--on-conflict update|skip|error] <Catalog JSON 路徑或 ->
      匯入更新（全有或全無），預設 --on-conflict update，- 表示 stdin
  savehub-api catalog export [Catalog JSON 路徑或 -]  匯出 Rust Catalog JSON（預設 stdout）`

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
	rows, err := s.db.Query(ctx, `SELECT s.id, s.status, s.slug, s.data->>'name', u.username, s.created_at
		FROM game_catalog_submissions s JOIN users u ON u.id = s.user_id
		WHERE ($1 = 'all' OR s.status = $1) ORDER BY s.created_at DESC LIMIT $2`, status, limit)
	if err != nil {
		return err
	}
	defer rows.Close()

	fmt.Fprintln(out, "ID\tSTATUS\tSLUG\tNAME\tUSER\tCREATED_AT")
	count := 0
	for rows.Next() {
		var id, st, slug, name, username string
		var createdAt time.Time
		if err := rows.Scan(&id, &st, &slug, &name, &username, &createdAt); err != nil {
			return err
		}
		fmt.Fprintf(out, "%s\t%s\t%s\t%s\t%s\t%s\n", id, st, slug, name, username, createdAt.Format(time.RFC3339))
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
	list, err := queryCatalogSubmissions(ctx, s.db, `WHERE id = $1`, id)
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
	var existingVersion *int
	var v int
	err = s.db.QueryRow(ctx, `SELECT version FROM game_catalog_entries WHERE slug = $1`, list[0].Game.ID).Scan(&v)
	if err == nil {
		existingVersion = &v
	} else if !errors.Is(err, pgx.ErrNoRows) {
		return err
	}
	b, err := marshalCatalogIndent(struct {
		Username             string             `json:"username"`
		ExistingEntryVersion *int               `json:"existingEntryVersion"`
		Submission           catalogSubmission `json:"submission"`
	}{username, existingVersion, list[0]})
	if err != nil {
		return err
	}
	_, err = out.Write(b)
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
			game   catalogGame
		)
		err := tx.QueryRow(ctx, `SELECT status, data FROM game_catalog_submissions WHERE id = $1 FOR UPDATE`, id).
			Scan(&status, &game)
		if errors.Is(err, pgx.ErrNoRows) {
			return fmt.Errorf("找不到投稿 %s", id)
		}
		if err != nil {
			return err
		}
		if status != "pending" {
			return fmt.Errorf("投稿 %s 目前狀態為 %s，只有 pending 可以核准", id, status)
		}
		// 投稿在寫入前已驗證；仍再檢查一次，確保只核准符合 CatalogGame 與 metadata 限制的規則。
		if err := validateCatalogGame(&game); err != nil {
			return fmt.Errorf("投稿內容不符合規則格式，無法核准：%w", err)
		}
		entryID, outcome, err = upsertCatalogEntry(ctx, tx, game, "update")
		if err != nil {
			return err
		}
		if _, err := tx.Exec(ctx, `UPDATE game_catalog_submissions SET status = 'approved', review_note = $2,
			catalog_entry_id = $3, reviewed_at = now() WHERE id = $1`, id, note, entryID); err != nil {
			return err
		}
		if outcome != "unchanged" {
			_, err = tx.Exec(ctx, `UPDATE game_catalog_state SET revision = revision + 1 WHERE only_row`)
			if err != nil {
				return err
			}
		}
		return nil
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
	pos, flags, err := parseCatalogValueFlags(args, "on-conflict")
	if err != nil {
		return err
	}
	if len(pos) != 1 {
		return errors.New("catalog import 需要一個 Catalog JSON 檔案路徑（或 - 表示 stdin）")
	}
	onConflict := "update"
	if v, ok := flags["on-conflict"]; ok {
		onConflict = v
	}
	if onConflict != "update" && onConflict != "skip" && onConflict != "error" {
		return errors.New("--on-conflict 必須為 update、skip 或 error")
	}
	var data []byte
	if pos[0] == "-" {
		data, err = io.ReadAll(io.LimitReader(in, maxCatalogBundleBytes+1))
	} else {
		var f *os.File
		f, err = os.Open(pos[0])
		if err != nil {
			return err
		}
		data, err = io.ReadAll(io.LimitReader(f, maxCatalogBundleBytes+1))
		f.Close()
	}
	if err != nil {
		return err
	}
	if len(data) > maxCatalogBundleBytes {
		return fmt.Errorf("匯入內容超過 %d 位元組（4 MiB）上限", maxCatalogBundleBytes)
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
	if b.Revision < 1 {
		return errors.New("清單 revision 必須大於 0")
	}
	if len(b.Games) < 1 || len(b.Games) > maxCatalogGames {
		return fmt.Errorf("清單 games 數量必須介於 1 到 %d", maxCatalogGames)
	}
	// 先全部驗證再進交易；任何一筆錯誤都不會寫入資料庫。
	seenIDs := make(map[string]bool, len(b.Games))
	for i := range b.Games {
		if err := validateCatalogGame(&b.Games[i]); err != nil {
			return fmt.Errorf("第 %d 筆規則驗證失敗：%w", i+1, err)
		}
		if seenIDs[b.Games[i].ID] {
			return fmt.Errorf("匯入清單含重複的遊戲 id %q", b.Games[i].ID)
		}
		seenIDs[b.Games[i].ID] = true
	}

	var inserted, updated, unchanged, skipped int
	err = s.tx(ctx, func(tx pgx.Tx) error {
		for _, game := range b.Games {
			_, outcome, err := upsertCatalogEntry(ctx, tx, game, onConflict)
			if err != nil {
				return err
			}
			switch outcome {
			case "inserted":
				inserted++
			case "updated":
				updated++
			case "skipped":
				skipped++
			default:
				unchanged++
			}
		}
		if inserted+updated > 0 {
			_, err := tx.Exec(ctx, `UPDATE game_catalog_state SET revision = revision + 1 WHERE only_row`)
			return err
		}
		return nil
	})
	if err != nil {
		return fmt.Errorf("匯入失敗（已整批回滾）：%w", err)
	}
	slog.Info("audit", "event", "game_catalog_imported", "on_conflict", onConflict,
		"inserted", inserted, "updated", updated, "unchanged", unchanged, "skipped", skipped)
	fmt.Fprintf(out, "匯入完成（on-conflict=%s）：新增 %d 筆、更新 %d 筆、未變更 %d 筆、略過衝突 %d 筆\n",
		onConflict, inserted, updated, unchanged, skipped)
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
	var data []byte
	var count int
	err = s.tx(ctx, func(tx pgx.Tx) error {
		list, err := queryCatalogEntries(ctx, tx, `ORDER BY e.slug`)
		if err != nil {
			return err
		}
		if len(list) == 0 {
			return errors.New("目前沒有已核准規則可匯出（Rust Catalog 要求至少 1 筆遊戲）")
		}
		var revision int64
		if err := tx.QueryRow(ctx, `SELECT revision FROM game_catalog_state WHERE only_row`).Scan(&revision); err != nil {
			return err
		}
		games := make([]catalogGame, 0, len(list))
		for _, e := range list {
			games = append(games, e.Game)
		}
		count = len(games)
		data, err = marshalCatalogIndent(catalogBundle{SchemaVersion: 1, Revision: revision, Games: games})
		return err
	})
	if err != nil {
		return err
	}
	if path == "-" {
		_, err = out.Write(data)
		return err
	}
	if err := writeCatalogFileAtomic(path, data); err != nil {
		return err
	}
	fmt.Fprintf(out, "已匯出 %d 筆已核准規則到 %s\n", count, path)
	return nil
}

func catalogOutcomeText(outcome string) string {
	switch outcome {
	case "inserted":
		return "新增"
	case "updated":
		return "更新"
	case "skipped":
		return "略過衝突"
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
