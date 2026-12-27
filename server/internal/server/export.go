package server

import (
	"archive/zip"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"time"

	"github.com/jackc/pgx/v5"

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
	err = s.db.QueryRow(ctx, `SELECT name FROM games WHERE id = $1 AND deleted_at IS NULL`, gameID).Scan(&m.Game.Name)
	if errors.Is(err, pgx.ErrNoRows) {
		return errSnapshotNotFound
	}
	if err != nil {
		return err
	}
	if m.Files, err = exportFiles(snap.Manifest.Entries); err != nil {
		return err
	}

	// 開始傳送後就無法再回報錯誤，因此先找出能預知的問題
	if err := s.checkStorage(); err != nil {
		return err
	}
	if err := s.checkExportBlobs(ctx, r.userID, m.Files); err != nil {
		return err
	}
	// 讀取期限若在匯出途中到期，net/http 會中斷連線
	_ = http.NewResponseController(w).SetReadDeadline(time.Time{})
	for _, f := range m.Files {
		k := blobstore.Key{User: r.userID, Hash: f.Hash}
		if s.blobs.Verify(k, f.Size, false) != nil {
			if err := s.recheckBlob(ctx, k, f.Size, false); err != nil {
				return err
			}
		}
	}

	w.Header().Set("Content-Type", "application/zip")
	w.Header().Set("Content-Disposition", `attachment; filename="savehub-`+id+`.zip"`)
	if err := s.writeExport(ctx, slowWriter{ResponseWriter: w}, r.userID, m); err != nil {
		slog.Error("export aborted", "request_id", r.id, "user_id", r.userID, "snapshot_id", id, "error", err)
		// 正常返回會讓 client 收到完整結束的 200，必須中斷連線
		panic(http.ErrAbortHandler)
	}
	slog.Info("audit", "event", "snapshot_exported", "user_id", r.userID, "device_id", r.deviceID, "game_id", gameID, "snapshot_id", id)
	return nil
}

// checkExportBlobs 確認所有檔案都有紀錄且未標記遺失。以已載入的清單比對，不重讀 snapshot_files：版本可能已在途中被清除。
func (s *Server) checkExportBlobs(ctx context.Context, userID string, files []exportFile) error {
	hashes := make([]string, 0, len(files))
	for _, f := range files {
		hashes = append(hashes, f.Hash)
	}
	var missing bool
	err := s.db.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM unnest($2::text[]) h WHERE NOT EXISTS (
		SELECT 1 FROM blobs b WHERE b.user_id = $1 AND b.hash = h AND NOT b.missing))`, userID, hashes).Scan(&missing)
	if err != nil {
		return err
	}
	if missing {
		return errBlobsMissing
	}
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
		return errors.Join(err, s.recheckBlob(ctx, k, f.Size, false))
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
		// 壞內容已經送出，即使現行檔案完好也必須中斷
		return errors.Join(blobstore.ErrHashMismatch, s.recheckBlob(ctx, k, f.Size, true))
	}
	return nil
}

// recheckBlob 在讀取失敗後重驗磁碟上現行的檔案，確認遺失或損壞才標記，讓仍持有相同檔案的 client 補傳。
// 回傳 nil 代表現行檔案完好：匯出讀到的可能是已被補傳取代的舊檔，不可據此標記。
// 必須持有 TryLock，否則會把上傳剛修好的 blob 又標成遺失。
func (s *Server) recheckBlob(ctx context.Context, k blobstore.Key, size int64, checksum bool) error {
	unlock, ok := s.blobs.TryLock(k)
	if !ok {
		return errBlobsMissing // 正在補傳、清理或重驗，由對方決定標記
	}
	defer unlock()
	err := s.blobs.Verify(k, size, checksum)
	if err == nil {
		return nil
	}
	if cerr := s.checkStorage(); cerr != nil {
		return cerr
	}
	var damage *blobstore.DamageError
	if !errors.As(err, &damage) {
		return err // 暫時的讀取錯誤不代表檔案遺失
	}
	slog.Error("blob damaged", "user_id", k.User, "hash", k.Hash, "error", err)
	// client 可能已斷線；已確認的損壞仍要記錄
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
	defer cancel()
	if _, err := s.db.Exec(ctx, `UPDATE blobs SET missing = true WHERE user_id = $1 AND hash = $2`, k.User, k.Hash); err != nil {
		return err
	}
	return errBlobsMissing
}
