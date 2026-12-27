package blobstore

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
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
