package blobstore

import (
	"bytes"
	"errors"
	"os"
	"path/filepath"
	"testing"
)

const otherUser = "00000000-0000-0000-0000-000000000002"

func TestPartSizesAndEvictIdlePartials(t *testing.T) {
	s := newStore(t)
	d1 := bytes.Repeat([]byte("a"), 20)
	d2 := bytes.Repeat([]byte("b"), 20)
	d3 := bytes.Repeat([]byte("c"), 20)
	dOther := bytes.Repeat([]byte("d"), 20)

	k1 := keyOf(d1)
	k2 := keyOf(d2)
	k3 := keyOf(d3)
	kOther := Key{User: otherUser, Hash: keyOf(dOther).Hash}

	if off, done, err := s.Append(k1, 0, 5, 20, false, bytes.NewReader(d1[:5])); err != nil || done || off != 5 {
		t.Fatalf("k1 append: off=%d done=%v err=%v", off, done, err)
	}
	if off, done, err := s.Append(k2, 0, 7, 20, false, bytes.NewReader(d2[:7])); err != nil || done || off != 7 {
		t.Fatalf("k2 append: off=%d done=%v err=%v", off, done, err)
	}
	if off, done, err := s.Append(k3, 0, 3, 20, false, bytes.NewReader(d3[:3])); err != nil || done || off != 3 {
		t.Fatalf("k3 append: off=%d done=%v err=%v", off, done, err)
	}
	if off, done, err := s.Append(kOther, 0, 9, 20, false, bytes.NewReader(dOther[:9])); err != nil || done || off != 9 {
		t.Fatalf("kOther append: off=%d done=%v err=%v", off, done, err)
	}

	sizes, err := s.PartSizes(user)
	if err != nil {
		t.Fatal(err)
	}
	if len(sizes) != 3 || sizes[k1.Hash] != 5 || sizes[k2.Hash] != 7 || sizes[k3.Hash] != 3 {
		t.Fatalf("PartSizes(user) = %v", sizes)
	}

	// 模擬 k2 正在上傳（持有 TryLock），k3 為呼叫端自身 keepHash，僅應清除閒置的 k1
	unlockK2, ok := s.TryLock(k2)
	if !ok {
		t.Fatal("TryLock(k2) failed")
	}
	freed, err := s.EvictIdlePartials(user, k3.Hash)
	if err != nil {
		unlockK2()
		t.Fatal(err)
	}
	if freed != 5 {
		unlockK2()
		t.Fatalf("freed = %d, want 5", freed)
	}
	if s.Offset(k1) != 0 {
		unlockK2()
		t.Fatalf("idle k1 not evicted, offset = %d", s.Offset(k1))
	}
	if s.Offset(k2) != 7 {
		unlockK2()
		t.Fatalf("active k2 evicted, offset = %d", s.Offset(k2))
	}
	if s.Offset(k3) != 3 {
		unlockK2()
		t.Fatalf("keepHash k3 evicted, offset = %d", s.Offset(k3))
	}
	if s.Offset(kOther) != 9 {
		unlockK2()
		t.Fatalf("other user partial evicted, offset = %d", s.Offset(kOther))
	}

	// Discard 會清除持有鎖的暫存檔
	s.Discard(k2)
	unlockK2()
	if s.Offset(k2) != 0 {
		t.Fatalf("Discard(k2) failed, offset = %d", s.Offset(k2))
	}

	// 儲存區標記遺失時不可靜默誤判或刪檔
	marker := filepath.Join(s.dir, markerName)
	if err := os.Rename(marker, marker+".bak"); err != nil {
		t.Fatal(err)
	}
	if _, err := s.PartSizes(user); !errors.Is(err, ErrUnavailable) {
		t.Fatalf("PartSizes without marker err = %v, want ErrUnavailable", err)
	}
	if _, err := s.EvictIdlePartials(user, ""); !errors.Is(err, ErrUnavailable) {
		t.Fatalf("EvictIdlePartials without marker err = %v, want ErrUnavailable", err)
	}
	s.Discard(k3)
	if err := os.Rename(marker+".bak", marker); err != nil {
		t.Fatal(err)
	}
	if s.Offset(k3) != 3 {
		t.Fatalf("Discard removed file while storage unavailable, offset = %d", s.Offset(k3))
	}

	// EvictIdlePartialHashes 僅清除指定清單內的閒置部分檔，保留未列入者與鎖定者
	d4 := bytes.Repeat([]byte("e"), 20)
	k4 := keyOf(d4)
	if off, done, err := s.Append(k4, 0, 6, 20, false, bytes.NewReader(d4[:6])); err != nil || done || off != 6 {
		t.Fatalf("k4 append: off=%d done=%v err=%v", off, done, err)
	}
	freed, err = s.EvictIdlePartialHashes(user, []string{k4.Hash})
	if err != nil {
		t.Fatal(err)
	}
	if freed != 6 {
		t.Fatalf("EvictIdlePartialHashes freed = %d, want 6", freed)
	}
	if s.Offset(k4) != 0 {
		t.Fatalf("k4 not evicted, offset = %d", s.Offset(k4))
	}
	if s.Offset(k3) != 3 {
		t.Fatalf("unlisted k3 unexpectedly evicted, offset = %d", s.Offset(k3))
	}
}
