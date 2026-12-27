// Package blobstore 把 blob 存放在本機磁碟，支援分段續傳上傳。
package blobstore

import (
	"crypto/sha256"
	"encoding"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"hash"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"
)

const markerName = ".savehub-storage"

var (
	ErrHashMismatch = errors.New("content does not match hash")
	ErrSizeMismatch = errors.New("content does not match recorded size")
	ErrNoSpace      = errors.New("not enough free space")
	ErrUnavailable  = errors.New("blob directory is not the expected storage")
)

// OffsetError 表示上傳起點或總長度與已收到的部分不符。
type OffsetError struct{ Offset int64 }

func (e *OffsetError) Error() string { return fmt.Sprintf("expected upload offset %d", e.Offset) }

// DamageError 表示已確認 blob 不存在，或大小、雜湊不符。
// Verify 的其他錯誤（I/O、權限等）只代表這次沒讀成功，不可據此判定 blob 遺失。
type DamageError struct{ Err error }

func (e *DamageError) Error() string { return e.Err.Error() }
func (e *DamageError) Unwrap() error { return e.Err }

// Key 識別一個 blob。呼叫端必須先驗證 User 是 UUID、Hash 是 64 位小寫 hex。
type Key struct{ User, Hash string }

type Store struct {
	dir     string
	id      string
	minFree int64

	// shortcut: 鎖只在程序內有效，要跑多個 API 實例時改用 PostgreSQL advisory lock（手動 verify 只改標記，已用 xmin 條件更新）
	mu   sync.Mutex
	busy map[Key]struct{}
}

func New(dir string, minFree int64) *Store {
	return &Store{dir: dir, minFree: minFree, busy: map[Key]struct{}{}}
}

// Attach 設定預期的儲存區 ID；expected 為空表示首次啟動，沿用既有標記或以 newID 建立。
func (s *Store) Attach(expected, newID string) (string, error) {
	s.id = expected
	if expected != "" {
		return expected, nil
	}
	path := filepath.Join(s.dir, markerName)
	b, err := os.ReadFile(path)
	if errors.Is(err, fs.ErrNotExist) {
		b = []byte(newID)
		err = writeSync(path, b)
	}
	if err != nil {
		return "", err
	}
	s.id = strings.TrimSpace(string(b))
	return s.id, nil
}

// Check 確認目錄仍是原本的儲存區，避免 NAS 沒掛載時寫進系統碟。
func (s *Store) Check() error {
	b, err := os.ReadFile(filepath.Join(s.dir, markerName))
	if err != nil {
		return fmt.Errorf("%w: %v", ErrUnavailable, err)
	}
	if s.id == "" || strings.TrimSpace(string(b)) != s.id {
		return ErrUnavailable
	}
	return nil
}

// CheckWritable 在 Check 之外實際寫入一個暫存檔。
func (s *Store) CheckWritable() error {
	if err := s.Check(); err != nil {
		return err
	}
	f, err := os.CreateTemp(s.dir, ".ready-*")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	return f.Close()
}

// Space 回傳可用與總空間。
func (s *Store) Space() (free, total int64, err error) {
	var st syscall.Statfs_t
	if err := syscall.Statfs(s.dir, &st); err != nil {
		return 0, 0, err
	}
	return int64(st.Bavail) * int64(st.Bsize), int64(st.Blocks) * int64(st.Bsize), nil
}

// LowSpace 回報剩餘空間在寫入 need 之後是否會低於保留值。
func (s *Store) LowSpace(need int64) (bool, error) {
	free, _, err := s.Space()
	return free-need < s.minFree, err
}

// TryLock 讓同一個 blob 的上傳與清理互斥；忙碌時回傳 false。
func (s *Store) TryLock(k Key) (unlock func(), ok bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if _, taken := s.busy[k]; taken {
		return nil, false
	}
	s.busy[k] = struct{}{}
	return func() {
		s.mu.Lock()
		delete(s.busy, k)
		s.mu.Unlock()
	}, true
}

func (s *Store) path(k Key) string { return filepath.Join(s.dir, k.User, k.Hash[:2], k.Hash) }
func (s *Store) tmp(k Key, ext string) string {
	return filepath.Join(s.dir, ".tmp", k.User+"-"+k.Hash+ext)
}

func (s *Store) Open(k Key) (*os.File, error) { return os.Open(s.path(k)) }

// Remove 刪除檔案並同步上層目錄；回傳 nil 才代表刪除已落盤，呼叫端可以忘記這個 blob。
func (s *Store) Remove(k Key) error {
	if err := s.Check(); err != nil {
		return err
	}
	err := os.Remove(s.path(k))
	if err == nil || errors.Is(err, fs.ErrNotExist) {
		// 檔案不存在時也要同步：上次可能已刪除但同步失敗。目錄本身不存在時改同步最近的上層
		d := filepath.Dir(s.path(k))
		err = syncDir(d)
		for errors.Is(err, fs.ErrNotExist) && d != filepath.Clean(s.dir) {
			d = filepath.Dir(d)
			err = syncDir(d)
		}
	}
	// 再次確認儲存區標記存在，避免在卸載瞬間把空目錄當成已刪除
	if cerr := s.Check(); cerr != nil {
		return cerr
	}
	return err
}

// partial 是上傳進度。保存雜湊的中間狀態，最後一段才不必重讀整個檔案。
type partial struct {
	Offset int64  `json:"offset"`
	Total  int64  `json:"total"`
	Hash   []byte `json:"hash"`
}

func (s *Store) loadPartial(k Key) partial {
	var p partial
	b, err := os.ReadFile(s.tmp(k, ".state"))
	if err != nil || json.Unmarshal(b, &p) != nil {
		return partial{}
	}
	// 進度必須嚴格小於總長度，避免殘留的 offset == total 導致續傳卡死
	if p.Offset <= 0 || p.Total <= 0 || p.Offset >= p.Total || len(p.Hash) == 0 {
		return partial{}
	}
	if fi, err := os.Stat(s.tmp(k, ".part")); err != nil || !fi.Mode().IsRegular() || fi.Size() < p.Offset {
		return partial{}
	}
	return p
}

// Offset 回傳已收到的位元組數。
func (s *Store) Offset(k Key) int64 { return s.loadPartial(k).Offset }

func (s *Store) discard(k Key) {
	os.Remove(s.tmp(k, ".state"))
	os.Remove(s.tmp(k, ".part"))
}

// Append 從 start 寫入 n 位元組；restart 為 true 時捨棄先前的部分內容。
// 收滿 total 且雜湊相符時才成為正式檔案並回傳 done。呼叫端必須持有 TryLock。
func (s *Store) Append(k Key, start, n, total int64, restart bool, r io.Reader) (offset int64, done bool, err error) {
	if start < 0 || n < 0 || total < 0 || start+n > total {
		return 0, false, fmt.Errorf("invalid range: start=%d n=%d total=%d", start, n, total)
	}
	p := s.loadPartial(k)
	if restart {
		p = partial{}
	}
	if start != p.Offset || (p.Offset > 0 && p.Total != total) {
		return p.Offset, false, &OffsetError{p.Offset}
	}
	if low, err := s.LowSpace(total - start); err != nil {
		return p.Offset, false, err
	} else if low {
		return p.Offset, false, ErrNoSpace
	}

	h := sha256.New()
	if p.Offset > 0 {
		if err := h.(encoding.BinaryUnmarshaler).UnmarshalBinary(p.Hash); err != nil {
			s.discard(k)
			return 0, false, &OffsetError{0}
		}
	}
	if err := os.MkdirAll(filepath.Join(s.dir, ".tmp"), 0o700); err != nil {
		return p.Offset, false, err
	}
	if restart {
		os.Remove(s.tmp(k, ".state"))
	}
	f, err := os.OpenFile(s.tmp(k, ".part"), os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return p.Offset, false, err
	}
	closed := false
	defer func() {
		if !closed {
			f.Close()
		}
	}()
	// 上次中斷可能多寫了未記入進度的內容
	if err := f.Truncate(p.Offset); err != nil {
		return p.Offset, false, err
	}
	if _, err := f.Seek(p.Offset, io.SeekStart); err != nil {
		return p.Offset, false, err
	}

	written, copyErr := copyHashed(f, h, r, n)
	p.Offset, p.Total = p.Offset+written, total
	if errors.Is(copyErr, syscall.ENOSPC) {
		s.discard(k)
		return 0, false, ErrNoSpace
	}
	// 必須先落盤再記錄進度，否則斷電後雜湊會與磁碟內容不一致
	if err := f.Sync(); err != nil {
		s.discard(k)
		return 0, false, err
	}
	if p.Offset < total {
		if p.Offset > 0 {
			if err := s.savePartial(k, p, h); err != nil {
				return start, false, err
			}
		} else {
			s.discard(k)
		}
		return p.Offset, false, copyErr
	}

	// 已收滿 total 位元組並落盤：即使最後一次 Read 伴隨錯誤，也不得把 offset == total 寫入 .state 卡死，
	// 直接依 SHA-256 結果完成落盤或捨棄。
	if hex.EncodeToString(h.Sum(nil)) != k.Hash {
		s.discard(k)
		return 0, false, ErrHashMismatch
	}
	closed = true
	if err := f.Close(); err != nil {
		return start, false, err
	}
	dst := s.path(k)
	if err := os.MkdirAll(filepath.Dir(dst), 0o700); err != nil {
		return start, false, err
	}
	if err := s.Check(); err != nil {
		return start, false, err
	}
	if err := os.Rename(f.Name(), dst); err != nil {
		return start, false, err
	}
	os.Remove(s.tmp(k, ".state"))
	for d := filepath.Dir(dst); ; d = filepath.Dir(d) {
		if err := syncDir(d); err != nil {
			return total, false, err
		}
		if d == filepath.Clean(s.dir) {
			return total, true, nil
		}
	}
}

type countWriter int64

func (c *countWriter) Write(b []byte) (int, error) {
	*c += countWriter(len(b))
	return len(b), nil
}

// copyHashed 複製 n 位元組，回傳完整寫入 dst 且已納入 h 的位元組數。
// 不可採用 io.Copy 的計數：dst 短寫時它會計入尚未雜湊的部分；多寫的尾端由下次 Append 截掉。
func copyHashed(dst io.Writer, h hash.Hash, r io.Reader, n int64) (int64, error) {
	var done countWriter
	_, err := io.Copy(io.MultiWriter(dst, h, &done), io.LimitReader(r, n))
	if err == nil && int64(done) < n {
		err = io.ErrUnexpectedEOF
	}
	return int64(done), err
}

func (s *Store) savePartial(k Key, p partial, h hash.Hash) (err error) {
	if p.Offset <= 0 || p.Offset >= p.Total {
		return nil
	}
	if p.Hash, err = h.(encoding.BinaryMarshaler).MarshalBinary(); err != nil {
		return err
	}
	b, err := json.Marshal(p)
	if err != nil {
		return err
	}
	tmp := s.tmp(k, ".state.new")
	f, err := os.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, 0o600)
	if err != nil {
		return err
	}
	if _, err = f.Write(b); err == nil {
		err = f.Sync()
	}
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err != nil {
		os.Remove(tmp)
		return err
	}
	return os.Rename(tmp, s.tmp(k, ".state"))
}

// CleanTemp 移除超過 maxAge 沒有進展的上傳。
func (s *Store) CleanTemp(maxAge time.Duration) error {
	if err := s.Check(); err != nil {
		return err
	}
	tmpDir := filepath.Join(s.dir, ".tmp")
	entries, err := os.ReadDir(tmpDir)
	if errors.Is(err, fs.ErrNotExist) {
		return s.Check()
	}
	if err != nil {
		return err
	}
	grouped := map[Key][]string{}
	for _, e := range entries {
		name, _, _ := strings.Cut(e.Name(), ".")
		if len(name) != 36+1+64 || name[36] != '-' {
			continue
		}
		k := Key{name[:36], name[37:]}
		grouped[k] = append(grouped[k], e.Name())
	}
	for k, names := range grouped {
		unlock, ok := s.TryLock(k)
		if !ok {
			continue
		}
		var latest time.Time
		hasFile := false
		for _, name := range names {
			fi, serr := os.Stat(filepath.Join(tmpDir, name))
			if serr != nil {
				continue
			}
			if !hasFile || fi.ModTime().After(latest) {
				latest = fi.ModTime()
				hasFile = true
			}
		}
		if hasFile && time.Since(latest) > maxAge {
			if cerr := s.Check(); cerr != nil {
				unlock()
				return cerr
			}
			for _, name := range names {
				os.Remove(filepath.Join(tmpDir, name))
			}
		}
		unlock()
	}
	return nil
}

// Verify 確認檔案存在且大小相符；checksum 為 true 時另外重算雜湊。確認遺失或損壞時回傳 *DamageError。
func (s *Store) Verify(k Key, size int64, checksum bool) error {
	f, err := s.Open(k)
	if errors.Is(err, fs.ErrNotExist) {
		return &DamageError{err}
	}
	if err != nil {
		return err
	}
	defer f.Close()
	fi, err := f.Stat()
	if err != nil {
		return err
	}
	if fi.Size() != size {
		return &DamageError{fmt.Errorf("%w: size is %d, expected %d", ErrSizeMismatch, fi.Size(), size)}
	}
	if !checksum {
		return nil
	}
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return err
	}
	if hex.EncodeToString(h.Sum(nil)) != k.Hash {
		return &DamageError{ErrHashMismatch}
	}
	return nil
}

func writeSync(path string, b []byte) error {
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	defer f.Close()
	if _, err := f.Write(b); err != nil {
		return err
	}
	if err := f.Sync(); err != nil {
		return err
	}
	return syncDir(filepath.Dir(path))
}

func syncDir(dir string) error {
	d, err := os.Open(dir)
	if err != nil {
		return err
	}
	defer d.Close()
	return d.Sync()
}
