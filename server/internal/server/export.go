package server

import (
	"archive/zip"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"io/fs"
	"log/slog"
	"net/http"
	"time"

	"savehub/server/internal/blobstore"
)

// exportManifest 是 ZIP 第一個項目 manifest.json 的內容。
type exportManifest struct {
	FormatVersion int       `json:"formatVersion"`
	ExportedAt    time.Time `json:"exportedAt"`
	Game          struct {
		ID   string `json:"id"`
		Name string `json:"name"`
	} `json:"game"`
	Snapshot   summary      `json:"snapshot"`
	TargetKeys []string     `json:"targetKeys"`
	Files      []exportFile `json:"files"`
}

type exportFile struct {
	ArchivePath string `json:"archivePath"`
	manifestEntry
}

// exportFiles 決定每個檔案在 ZIP 內的路徑，並重新檢查路徑，避免解壓縮時跳脫目錄或互相覆蓋。
// 前綴讓單檔與目錄目標不會相撞，也避開剛好是 Windows 保留名稱的 key（例如 con）。
func exportFiles(entries []manifestEntry) ([]exportFile, error) {
	targets := map[string][]fileEntry{}
	files := make([]exportFile, 0, len(entries))
	for _, e := range entries {
		targets[e.TargetKey] = append(targets[e.TargetKey], e.fileEntry)
		path := "dir-" + e.TargetKey + "/" + e.Path
		if e.Path == "." {
			path = "file-" + e.TargetKey
		}
		files = append(files, exportFile{path, e})
	}
	for key, list := range targets {
		if !targetKeyRE.MatchString(key) {
			return nil, invalid("同步目標 %q 的 key 無效", key)
		}
		kind := "directory"
		if list[0].Path == "." {
			kind = "file"
		}
		if err := checkEntries(kind, list); err != nil {
			return nil, err
		}
	}
	return files, nil
}

// exportSnapshot 把一個版本的所有檔案串流成 ZIP。只讀取，不改變最新版、綁定或任何裝置的 base。
func (s *Server) exportSnapshot(w http.ResponseWriter, r *request) error {
	id, gameID, err := s.ownSnapshot(r)
	if err != nil {
		return err
	}
	ctx := r.Context()
	snap, err := s.loadSnapshot(ctx, id)
	if err != nil {
		return err
	}
	if snap.Status != "completed" && snap.Status != "conflicted" {
		return fail(409, "snapshot_not_completed", "只能匯出已完成的版本")
	}
	// 摘要與檔案清單分兩次讀取；版本若在中間被清除，不可匯出成空的 ZIP
	if len(snap.Manifest.Entries) != snap.FileCount {
		return errSnapshotNotFound
	}
	m := exportManifest{FormatVersion: 1, ExportedAt: time.Now().UTC(), Snapshot: snap.summary, TargetKeys: snap.TargetKeys}
	m.Game.ID = gameID
	if err := s.db.QueryRow(ctx, `SELECT name FROM games WHERE id = $1`, gameID).Scan(&m.Game.Name); err != nil {
		return err
	}
	if m.Files, err = exportFiles(snap.Manifest.Entries); err != nil {
		return err
	}

	// 開始傳送後就無法再回報錯誤，因此先找出能預知的問題
	if missing, err := missingBlobs(ctx, s.db, r.userID, id); err != nil {
		return err
	} else if len(missing) > 0 {
		return errBlobsMissing
	}
	if err := s.checkStorage(); err != nil {
		return err
	}
	// 讀取期限若在匯出途中到期，net/http 會中斷連線
	_ = http.NewResponseController(w).SetReadDeadline(time.Time{})
	for _, f := range m.Files {
		k := blobstore.Key{User: r.userID, Hash: f.Hash}
		if err := s.blobs.Verify(k, f.Size, false); err != nil {
			return s.markDamaged(ctx, k, err)
		}
	}

	w.Header().Set("Content-Type", "application/zip")
	w.Header().Set("Content-Disposition", `attachment; filename="savehub-`+id+`.zip"`)
	if err := s.writeExport(ctx, slowWriter{w}, r.userID, m); err != nil {
		slog.Error("export aborted", "request_id", r.id, "user_id", r.userID, "snapshot_id", id, "error", err)
		// 正常返回會讓 client 收到完整結束的 200，必須中斷連線
		panic(http.ErrAbortHandler)
	}
	slog.Info("audit", "event", "snapshot_exported", "user_id", r.userID, "device_id", r.deviceID, "game_id", gameID, "snapshot_id", id)
	return nil
}

// writeExport 寫出整個 ZIP。中央目錄只在全部檔案都通過校驗後寫入，失敗時不可呼叫 Close，否則會留下看似完整的 ZIP。
func (s *Server) writeExport(ctx context.Context, w io.Writer, userID string, m exportManifest) error {
	zw := zip.NewWriter(w)
	dst, err := zw.Create("manifest.json")
	if err != nil {
		return err
	}
	if err := json.NewEncoder(dst).Encode(m); err != nil {
		return err
	}
	for _, f := range m.Files {
		if err := s.exportBlob(ctx, zw, blobstore.Key{User: userID, Hash: f.Hash}, f); err != nil {
			return err
		}
	}
	return zw.Close()
}

func (s *Server) exportBlob(ctx context.Context, zw *zip.Writer, k blobstore.Key, f exportFile) error {
	src, err := s.blobs.Open(k)
	if err != nil {
		return s.markDamaged(ctx, k, err)
	}
	defer src.Close()
	// Deflate 而非 Store：長度寫在內容之後時，Java 的 ZipInputStream 只接受 Deflate
	header := &zip.FileHeader{Name: f.ArchivePath, Method: zip.Deflate}
	// ZIP 的時間欄位只能表示這段範圍；準確時間在 manifest.json
	if t := f.ModifiedAt.UTC(); t.Year() >= 1980 && t.Year() < 2038 {
		header.Modified = t
	}
	dst, err := zw.CreateHeader(header)
	if err != nil {
		return err
	}
	h := sha256.New()
	if _, err := io.Copy(io.MultiWriter(dst, h), src); err != nil {
		return err
	}
	if hex.EncodeToString(h.Sum(nil)) != f.Hash {
		return s.markDamaged(ctx, k, blobstore.ErrHashMismatch)
	}
	return nil
}

// markDamaged 標記遺失或損壞的 blob，讓仍持有相同檔案的 client 補傳；儲存區離線或暫時的讀取錯誤不標記。
func (s *Server) markDamaged(ctx context.Context, k blobstore.Key, cause error) error {
	if !errors.Is(cause, fs.ErrNotExist) && !errors.Is(cause, blobstore.ErrHashMismatch) {
		return cause
	}
	if err := s.checkStorage(); err != nil {
		return err
	}
	slog.Error("blob damaged", "user_id", k.User, "hash", k.Hash, "error", cause)
	if _, err := s.db.Exec(ctx, `UPDATE blobs SET missing = true WHERE user_id = $1 AND hash = $2`, k.User, k.Hash); err != nil {
		return err
	}
	return errBlobsMissing
}
