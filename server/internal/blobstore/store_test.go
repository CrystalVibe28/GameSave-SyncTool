package blobstore

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"syscall"
	"testing"
	"testing/iotest"
	"time"
)

const user = "00000000-0000-0000-0000-000000000001"

func newStore(t *testing.T) *Store {
	t.Helper()
	s := New(t.TempDir(), 0)
	if _, err := s.Attach("", "storage-1"); err != nil {
		t.Fatal(err)
	}
	return s
}

func keyOf(b []byte) Key {
	h := sha256.Sum256(b)
	return Key{user, hex.EncodeToString(h[:])}
}

func read(t *testing.T, s *Store, k Key) []byte {
	t.Helper()
	f, err := s.Open(k)
	if err != nil {
		t.Fatal(err)
	}
	defer f.Close()
	b, _ := io.ReadAll(f)
	return b
}

func TestResumeAfterInterruptionAndRestart(t *testing.T) {
	s := newStore(t)
	data := bytes.Repeat([]byte("save-data"), 50_000)
	k, total := keyOf(data), int64(len(data))

	// 第一段在途中斷線，只收到 1000 位元組
	broken := io.MultiReader(bytes.NewReader(data[:1000]), iotest.ErrReader(errors.New("connection reset")))
	if off, done, err := s.Append(k, 0, 100_000, total, false, broken); off != 1000 || done || err == nil {
		t.Fatalf("interrupted: off=%d done=%v err=%v", off, done, err)
	}
	// 崩潰時可能多寫了未記錄的內容
	f, _ := os.OpenFile(s.tmp(k, ".part"), os.O_APPEND|os.O_WRONLY, 0)
	f.WriteString("garbage")
	f.Close()

	s2 := New(s.dir, 0) // 模擬重啟
	s2.Attach("storage-1", "")
	if got := s2.Offset(k); got != 1000 {
		t.Fatalf("offset after restart = %d", got)
	}
	var oe *OffsetError
	if _, _, err := s2.Append(k, 0, 10, total, false, bytes.NewReader(data)); !errors.As(err, &oe) || oe.Offset != 1000 {
		t.Fatalf("wrong start: %v", err)
	}
	if off, done, err := s2.Append(k, 1000, 200_000, total, false, bytes.NewReader(data[1000:])); off != 201_000 || done || err != nil {
		t.Fatalf("middle: off=%d done=%v err=%v", off, done, err)
	}
	if _, done, err := s2.Append(k, 201_000, total-201_000, total, false, bytes.NewReader(data[201_000:])); !done || err != nil {
		t.Fatalf("last: done=%v err=%v", done, err)
	}
	if !bytes.Equal(read(t, s2, k), data) {
		t.Fatal("content differs")
	}
	if left, _ := os.ReadDir(filepath.Join(s.dir, ".tmp")); len(left) != 0 {
		t.Fatalf("temp files left: %v", left)
	}
}

func TestHashMismatchLeavesNothing(t *testing.T) {
	s := newStore(t)
	k := keyOf([]byte("expected"))
	if _, _, err := s.Append(k, 0, 5, 5, true, bytes.NewReader([]byte("wrong"))); !errors.Is(err, ErrHashMismatch) {
		t.Fatal(err)
	}
	if _, err := s.Open(k); !os.IsNotExist(err) || s.Offset(k) != 0 {
		t.Fatalf("mismatched upload left data: %v", err)
	}
}

func TestEmptyBlob(t *testing.T) {
	s := newStore(t)
	k := keyOf(nil)
	if _, done, err := s.Append(k, 0, 0, 0, true, bytes.NewReader(nil)); !done || err != nil {
		t.Fatal(done, err)
	}
	if err := s.Verify(k, 0, true); err != nil {
		t.Fatal(err)
	}
}

func TestWrongDirectoryIsUnavailable(t *testing.T) {
	s := newStore(t)
	if err := s.CheckWritable(); err != nil {
		t.Fatal(err)
	}
	// NAS 沒掛載時，Docker 會給一個可寫入的空目錄
	unmounted := New(t.TempDir(), 0)
	unmounted.Attach("storage-1", "")
	if err := unmounted.CheckWritable(); !errors.Is(err, ErrUnavailable) {
		t.Fatalf("empty directory accepted: %v", err)
	}
	other := newStore(t)
	other.Attach("storage-2", "")
	if err := other.Check(); !errors.Is(err, ErrUnavailable) {
		t.Fatalf("other storage accepted: %v", err)
	}
}

func TestLowSpaceRejected(t *testing.T) {
	s := newStore(t)
	s.minFree = 1 << 62
	data := []byte("x")
	if _, _, err := s.Append(keyOf(data), 0, 1, 1, true, bytes.NewReader(data)); !errors.Is(err, ErrNoSpace) {
		t.Fatal(err)
	}
}

func TestVerifyDetectsCorruption(t *testing.T) {
	s := newStore(t)
	data := []byte("good")
	k := keyOf(data)
	s.Append(k, 0, 4, 4, true, bytes.NewReader(data))
	if err := os.WriteFile(s.path(k), []byte("evil"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := s.Verify(k, 4, false); err != nil {
		t.Fatal(err)
	}
	var damage *DamageError
	if err := s.Verify(k, 4, true); !errors.Is(err, ErrHashMismatch) || !errors.As(err, &damage) {
		t.Fatal(err)
	}
	if err := s.Verify(k, 5, false); !errors.Is(err, ErrSizeMismatch) || !errors.As(err, &damage) {
		t.Fatal(err)
	}
	if err := os.Remove(s.path(k)); err != nil {
		t.Fatal(err)
	}
	if err := s.Verify(k, 4, true); !errors.Is(err, fs.ErrNotExist) || !errors.As(err, &damage) {
		t.Fatal(err)
	}
	// 指向自己的連結會讓開檔失敗（ELOOP），代表檔案狀態未知的 I/O 錯誤
	if err := os.Symlink(s.path(k), s.path(k)); err != nil {
		t.Fatal(err)
	}
	if err := s.Verify(k, 4, true); err == nil || errors.As(err, &damage) {
		t.Fatalf("I/O error treated as damage: %v", err)
	}
}

func TestCleanTempKeepsActiveUploads(t *testing.T) {
	s := newStore(t)
	data := []byte("0123456789")
	k := keyOf(data)
	s.Append(k, 0, 5, 10, false, bytes.NewReader(data[:5]))
	s.CleanTemp(time.Hour)
	if s.Offset(k) != 5 {
		t.Fatal("recent upload removed")
	}
	unlock, _ := s.TryLock(k)
	s.CleanTemp(0)
	if s.Offset(k) != 5 {
		t.Fatal("locked upload removed")
	}
	unlock()
	s.CleanTemp(0)
	if s.Offset(k) != 0 {
		t.Fatal("stale upload kept")
	}
}

// shortWriter 在寫滿 left 位元組後短寫並回傳 err。
type shortWriter struct {
	w    io.Writer
	left int
	err  error
}

func (w *shortWriter) Write(b []byte) (int, error) {
	if len(b) <= w.left {
		w.left -= len(b)
		return w.w.Write(b)
	}
	n, err := w.w.Write(b[:w.left])
	w.left -= n
	if err == nil {
		err = w.err
	}
	return n, err
}

func TestShortWriteKeepsOffsetAndHashConsistent(t *testing.T) {
	for name, writeErr := range map[string]error{"error": syscall.EIO, "short without error": nil} {
		t.Run(name, func(t *testing.T) {
			s := newStore(t)
			data := bytes.Repeat([]byte("save-data"), 20_000)
			k, total := keyOf(data), int64(len(data))
			if err := os.MkdirAll(filepath.Join(s.dir, ".tmp"), 0o700); err != nil {
				t.Fatal(err)
			}
			f, err := os.Create(s.tmp(k, ".part"))
			if err != nil {
				t.Fatal(err)
			}
			defer f.Close()

			// 寫入端在某個區塊中途失敗，磁碟上會多出未雜湊的尾端
			const onDisk = 100_000
			want := writeErr
			if want == nil {
				want = io.ErrShortWrite
			}
			h := sha256.New()
			n, err := copyHashed(&shortWriter{f, onDisk, writeErr}, h, bytes.NewReader(data), total)
			if !errors.Is(err, want) || n <= 0 || n >= onDisk {
				t.Fatalf("n=%d err=%v", n, err)
			}
			if fi, err := f.Stat(); err != nil || fi.Size() != onDisk {
				t.Fatalf("part file: %v %v", fi, err)
			}
			if sum := sha256.Sum256(data[:n]); !bytes.Equal(h.Sum(nil), sum[:]) {
				t.Fatalf("hash does not cover exactly %d bytes", n)
			}

			if err := s.savePartial(k, partial{Offset: n, Total: total}, h); err != nil {
				t.Fatal(err)
			}
			if got := s.Offset(k); got != n {
				t.Fatalf("offset = %d, want %d", got, n)
			}
			if _, done, err := s.Append(k, n, total-n, total, false, bytes.NewReader(data[n:])); !done || err != nil {
				t.Fatalf("resume: done=%v err=%v", done, err)
			}
			if !bytes.Equal(read(t, s, k), data) {
				t.Fatal("content differs")
			}
		})
	}
}

type lastByteErrReader struct {
	data []byte
	err  error
}

func (r *lastByteErrReader) Read(p []byte) (int, error) {
	n := copy(p, r.data)
	r.data = r.data[n:]
	if len(r.data) == 0 {
		return n, r.err
	}
	return n, nil
}

func TestLastByteReceivedWithErrorFinalizesInsteadOfStuckAtTotal(t *testing.T) {
	s := newStore(t)
	data := []byte("0123456789abcdef")
	k, total := keyOf(data), int64(len(data))

	if off, done, err := s.Append(k, 0, 8, total, false, bytes.NewReader(data[:8])); off != 8 || done || err != nil {
		t.Fatalf("first chunk: off=%d done=%v err=%v", off, done, err)
	}
	r := &lastByteErrReader{data: data[8:], err: errors.New("connection reset after last byte")}
	off, done, err := s.Append(k, 8, 8, total, false, r)
	if off != total || !done || err != nil {
		t.Fatalf("last chunk: off=%d done=%v err=%v", off, done, err)
	}
	if !bytes.Equal(read(t, s, k), data) {
		t.Fatal("finalized content differs")
	}
	if s.Offset(k) != 0 {
		t.Fatalf("leftover partial offset = %d", s.Offset(k))
	}
}

func TestLastByteReceivedWithErrorAndBadHashDiscards(t *testing.T) {
	s := newStore(t)
	data := []byte("0123456789abcdef")
	k, total := keyOf(data), int64(len(data))

	if off, done, err := s.Append(k, 0, 8, total, false, bytes.NewReader(data[:8])); off != 8 || done || err != nil {
		t.Fatalf("first chunk: off=%d done=%v err=%v", off, done, err)
	}
	r := &lastByteErrReader{data: []byte("XXXXXXXX"), err: errors.New("reset")}
	if off, done, err := s.Append(k, 8, 8, total, false, r); off != 0 || done || !errors.Is(err, ErrHashMismatch) {
		t.Fatalf("bad last chunk: off=%d done=%v err=%v", off, done, err)
	}
	if s.Offset(k) != 0 {
		t.Fatalf("stuck offset = %d", s.Offset(k))
	}
}

func TestLoadPartialIgnoresStuckOffsetEqualTotal(t *testing.T) {
	s := newStore(t)
	data := []byte("hello world")
	k, total := keyOf(data), int64(len(data))

	if err := os.MkdirAll(filepath.Join(s.dir, ".tmp"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(s.tmp(k, ".part"), data, 0o600); err != nil {
		t.Fatal(err)
	}
	b, _ := json.Marshal(partial{Offset: total, Total: total, Hash: []byte("dummy")})
	if err := os.WriteFile(s.tmp(k, ".state"), b, 0o600); err != nil {
		t.Fatal(err)
	}
	if got := s.Offset(k); got != 0 {
		t.Fatalf("stuck state returned offset = %d, want 0", got)
	}
	if _, done, err := s.Append(k, 0, total, total, false, bytes.NewReader(data)); !done || err != nil {
		t.Fatalf("restart after stuck state: done=%v err=%v", done, err)
	}
}

func TestRemoveAndCleanTempRejectMissingMountMarker(t *testing.T) {
	s := newStore(t)
	data := []byte("keep-me")
	k := keyOf(data)
	if _, done, err := s.Append(k, 0, int64(len(data)), int64(len(data)), true, bytes.NewReader(data)); !done || err != nil {
		t.Fatalf("append: done=%v err=%v", done, err)
	}
	partKey := keyOf([]byte("in-progress"))
	if _, _, err := s.Append(partKey, 0, 4, 11, false, bytes.NewReader([]byte("in-p"))); err != nil {
		t.Fatalf("partial: %v", err)
	}

	marker := filepath.Join(s.dir, markerName)
	if err := os.Rename(marker, marker+".bak"); err != nil {
		t.Fatal(err)
	}
	if err := s.Remove(k); !errors.Is(err, ErrUnavailable) {
		t.Fatalf("Remove without marker = %v, want ErrUnavailable", err)
	}
	if err := s.Remove(keyOf([]byte("nonexistent"))); !errors.Is(err, ErrUnavailable) {
		t.Fatalf("Remove missing file without marker = %v, want ErrUnavailable", err)
	}
	if err := s.CleanTemp(0); !errors.Is(err, ErrUnavailable) {
		t.Fatalf("CleanTemp without marker = %v, want ErrUnavailable", err)
	}

	if err := os.Rename(marker+".bak", marker); err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(read(t, s, k), data) {
		t.Fatal("blob removed when marker was missing")
	}
	if s.Offset(partKey) != 4 {
		t.Fatal("temp file removed when marker was missing")
	}
	if err := s.Remove(k); err != nil {
		t.Fatalf("Remove with marker: %v", err)
	}
	if _, err := s.Open(k); !os.IsNotExist(err) {
		t.Fatalf("blob still exists: %v", err)
	}
}

func TestRemoveReportsDirectorySyncFailureUntilRetried(t *testing.T) {
	s := newStore(t)
	// 上層目錄從未建立時，沒有東西要刪也視為成功
	if err := s.Remove(keyOf([]byte("never-stored"))); err != nil {
		t.Fatal(err)
	}
	if os.Geteuid() == 0 {
		t.Skip("root 不受目錄權限限制，無法模擬同步失敗")
	}
	data := []byte("delete-me")
	k, total := keyOf(data), int64(len(data))
	if _, done, err := s.Append(k, 0, total, total, true, bytes.NewReader(data)); !done || err != nil {
		t.Fatalf("append: done=%v err=%v", done, err)
	}

	// 只有寫入與進入權限的目錄可以刪檔，但無法開啟來 fsync
	dir := filepath.Dir(s.path(k))
	if err := os.Chmod(dir, 0o300); err != nil {
		t.Fatal(err)
	}
	defer os.Chmod(dir, 0o700)
	if err := s.Remove(k); err == nil {
		t.Fatal("Remove hid a directory sync failure")
	}
	if _, err := os.Stat(s.path(k)); !os.IsNotExist(err) {
		t.Fatalf("file still exists: %v", err)
	}
	if err := s.Remove(k); err == nil {
		t.Fatal("retry on a missing file skipped the directory sync")
	}
	if err := os.Chmod(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := s.Remove(k); err != nil {
		t.Fatalf("retry: %v", err)
	}
}
