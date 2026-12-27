package blobstore

import (
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
)

// Discard 移除尚未完成的上傳暫存檔（.part、.state 與 .state.new）。呼叫端必須持有 TryLock。
func (s *Store) Discard(k Key) {
	if s.Check() != nil {
		return
	}
	s.discard(k)
	os.Remove(s.tmp(k, ".state.new"))
}

// PartSizes 回傳指定使用者在 .tmp 目錄下各 hash 目前的 .part 檔案實際大小（bytes）。
// 不取得 TryLock，僅供配額檢查計入磁碟已佔用的部分檔。
func (s *Store) PartSizes(userID string) (map[string]int64, error) {
	if err := s.Check(); err != nil {
		return nil, err
	}
	tmpDir := filepath.Join(s.dir, ".tmp")
	entries, err := os.ReadDir(tmpDir)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, s.Check()
	}
	if err != nil {
		return nil, err
	}
	prefix := userID + "-"
	sizes := map[string]int64{}
	for _, e := range entries {
		name := e.Name()
		if !strings.HasPrefix(name, prefix) || !strings.HasSuffix(name, ".part") {
			continue
		}
		hash := name[len(prefix) : len(name)-len(".part")]
		if len(hash) != 64 {
			continue
		}
		fi, serr := os.Stat(filepath.Join(tmpDir, name))
		if errors.Is(serr, fs.ErrNotExist) {
			continue
		}
		if serr != nil {
			return nil, serr
		}
		if fi.Mode().IsRegular() && fi.Size() > 0 {
			sizes[hash] = fi.Size()
		}
	}
	if err := s.Check(); err != nil {
		return nil, err
	}
	return sizes, nil
}

// EvictIdlePartials 以 TryLock 清除指定使用者除 keepHash 外所有閒置中的部分上傳暫存檔，
// 避免未完成或中斷的舊暫存檔長期佔用配額而阻擋正常上傳。正在上傳中（無法取得 TryLock）的項目不會被移除。
func (s *Store) EvictIdlePartials(userID, keepHash string) (int64, error) {
	return s.evictIdlePartials(userID, keepHash, nil)
}

// EvictIdlePartialHashes 僅對指定 hashes 集合以 TryLock 清除閒置中的部分上傳暫存檔，
// 避免在釋放配額時誤刪已計入 blobs 的 missing 修復進度。
func (s *Store) EvictIdlePartialHashes(userID string, hashes []string) (int64, error) {
	if len(hashes) == 0 {
		return 0, s.Check()
	}
	allow := make(map[string]struct{}, len(hashes))
	for _, h := range hashes {
		allow[h] = struct{}{}
	}
	return s.evictIdlePartials(userID, "", allow)
}

func (s *Store) evictIdlePartials(userID, keepHash string, allow map[string]struct{}) (int64, error) {
	if err := s.Check(); err != nil {
		return 0, err
	}
	tmpDir := filepath.Join(s.dir, ".tmp")
	entries, err := os.ReadDir(tmpDir)
	if errors.Is(err, fs.ErrNotExist) {
		return 0, s.Check()
	}
	if err != nil {
		return 0, err
	}
	prefix := userID + "-"
	grouped := map[string][]string{}
	for _, e := range entries {
		base, _, ok := strings.Cut(e.Name(), ".")
		if !ok || !strings.HasPrefix(base, prefix) {
			continue
		}
		hash := base[len(prefix):]
		if len(hash) != 64 || hash == keepHash {
			continue
		}
		if allow != nil {
			if _, ok := allow[hash]; !ok {
				continue
			}
		}
		grouped[hash] = append(grouped[hash], e.Name())
	}
	var freed int64
	for hash, names := range grouped {
		unlock, ok := s.TryLock(Key{User: userID, Hash: hash})
		if !ok {
			continue
		}
		if cerr := s.Check(); cerr != nil {
			unlock()
			return freed, cerr
		}
		for _, name := range names {
			p := filepath.Join(tmpDir, name)
			var partSize int64
			if strings.HasSuffix(name, ".part") {
				if fi, serr := os.Stat(p); serr == nil && fi.Mode().IsRegular() && fi.Size() > 0 {
					partSize = fi.Size()
				}
			}
			if rerr := os.Remove(p); rerr == nil {
				freed += partSize
			}
		}
		unlock()
	}
	return freed, nil
}
