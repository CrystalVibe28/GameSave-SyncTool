package server

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"savehub/server/internal/blobstore"
)

func attachTestAlerts(t *testing.T, s *Server) (getEvents func() []alertPayload, wait func()) {
	t.Helper()
	var (
		mu     sync.Mutex
		events []alertPayload
	)
	ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		defer r.Body.Close()
		b, _ := io.ReadAll(r.Body)
		var p alertPayload
		_ = json.Unmarshal(b, &p)
		mu.Lock()
		events = append(events, p)
		mu.Unlock()
		w.WriteHeader(http.StatusNoContent)
	}))
	t.Cleanup(ts.Close)

	n := newAlertNotifier(ts.URL+"/hook", "test-token", time.Hour, 5*time.Second, s.metrics.recordAlert)
	n.client.Transport = ts.Client().Transport
	s.alerts = n
	return func() []alertPayload {
		n.wait()
		mu.Lock()
		defer mu.Unlock()
		out := make([]alertPayload, len(events))
		copy(out, events)
		return out
	}, n.wait
}

func TestIntegrityPatrolDisabledWhenIntervalNonPositive(t *testing.T) {
	s := New(Config{IntegrityInterval: 0, LoginPerMinute: 10}, nil, nil)
	done := make(chan struct{})
	go func() {
		s.RunIntegrityPatrol(context.Background())
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(time.Second):
		t.Fatal("disabled integrity patrol did not return immediately")
	}
}

func TestIntegrityCheckDetectsCorruptionAndRecovers(t *testing.T) {
	e := newEnv(t)
	getAlerts, _ := attachTestAlerts(t, e.Server)
	e.user("alice")
	c := e.login("alice", "pc")
	c.put("good-content").want(204)
	c.put("bad-content").want(204)

	uid := e.userID("alice")
	badHash := sum("bad-content")
	badPath := filepath.Join(e.dir, uid, badHash[:2], badHash)
	if err := os.WriteFile(badPath, []byte("BAD-content"), 0o600); err != nil {
		t.Fatal(err)
	}

	report, err := e.RunIntegrityCheck(context.Background())
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if report.Checked != 2 || report.Bad != 1 || report.NewlyMarked != 1 || report.Skipped != 0 {
		t.Fatalf("unexpected report: %+v", report)
	}
	if got := e.count(`SELECT count(*) FROM blobs WHERE missing`); got != 1 {
		t.Fatalf("missing count = %d, want 1", got)
	}

	alerts := getAlerts()
	if len(alerts) != 1 || alerts[0].Event != AlertBlobCorruption {
		t.Fatalf("expected 1 blob_corruption alert, got %+v", alerts)
	}

	// 還原正確內容後再巡檢，應自動清除 missing 標記
	if err := os.WriteFile(badPath, []byte("bad-content"), 0o600); err != nil {
		t.Fatal(err)
	}
	report, err = e.RunIntegrityCheck(context.Background())
	if err != nil {
		t.Fatalf("unexpected error after repair: %v", err)
	}
	if report.Checked != 2 || report.Bad != 0 || report.Recovered != 1 {
		t.Fatalf("unexpected recovery report: %+v", report)
	}
	if got := e.count(`SELECT count(*) FROM blobs WHERE missing`); got != 0 {
		t.Fatalf("missing count after recovery = %d, want 0", got)
	}
}

// 讀取失敗代表狀態未知：不可標記遺失，也不可清除既有標記，且要繼續檢查其他 blob。
func TestIntegrityCheckKeepsMarksOnReadError(t *testing.T) {
	e := newEnv(t)
	getAlerts, _ := attachTestAlerts(t, e.Server)
	e.user("alice")
	c := e.login("alice", "pc")
	uid := e.userID("alice")
	for _, content := range []string{"healthy", "unreadable", "already-missing"} {
		c.put(content).want(204)
	}
	// 指向自己的連結讓開檔固定失敗（ELOOP），用來模擬 I/O 錯誤
	for _, content := range []string{"unreadable", "already-missing"} {
		path := filepath.Join(e.dir, uid, sum(content)[:2], sum(content))
		if err := os.Remove(path); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink(path, path); err != nil {
			t.Fatal(err)
		}
	}
	e.exec(`UPDATE blobs SET missing = true WHERE hash = $1`, sum("already-missing"))

	report, err := e.RunIntegrityCheck(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if report.Checked != 1 || report.Unreadable != 2 || report.Bad != 0 || report.NewlyMarked != 0 || report.Recovered != 0 {
		t.Fatalf("unexpected report: %+v", report)
	}
	// 手動 verify 必須遵守相同規則，並以錯誤回報
	if checked, bad, err := e.Verify(context.Background(), true); checked != 1 || bad != 0 || err == nil {
		t.Fatalf("verify: checked=%d bad=%d err=%v", checked, bad, err)
	}
	if got := e.count(`SELECT count(*) FROM blobs WHERE missing AND hash = $1`, sum("already-missing")); got != 1 {
		t.Fatal("read error cleared the missing mark")
	}
	if got := e.count(`SELECT count(*) FROM blobs WHERE missing`); got != 1 {
		t.Fatalf("missing count = %d, want 1", got)
	}
	if alerts := getAlerts(); len(alerts) != 1 || alerts[0].Event != AlertBlobUnreadable {
		t.Fatalf("expected 1 blob_unreadable alert, got %+v", alerts)
	}
}

func TestIntegrityCheckAbortsWithoutMassMarkingOnUnmount(t *testing.T) {
	e := newEnv(t)
	getAlerts, _ := attachTestAlerts(t, e.Server)
	e.user("alice")
	c := e.login("alice", "pc")
	c.put("blob-1").want(204)
	c.put("blob-2").want(204)
	c.put("blob-3").want(204)

	marker := filepath.Join(e.dir, ".savehub-storage")
	uid := e.userID("alice")

	// 情境一：巡檢開始前儲存區即已卸載（標記遺失）
	if err := os.Rename(marker, marker+".bak"); err != nil {
		t.Fatal(err)
	}
	report, err := e.RunIntegrityCheck(context.Background())
	if !errors.Is(err, blobstore.ErrUnavailable) {
		t.Fatalf("err = %v, want ErrUnavailable", err)
	}
	if report.Checked != 0 || report.NewlyMarked != 0 {
		t.Fatalf("unexpected pre-unmount report: %+v", report)
	}
	if got := e.count(`SELECT count(*) FROM blobs WHERE missing`); got != 0 {
		t.Fatalf("pre-unmount marked %d blobs missing", got)
	}
	if err := os.Rename(marker+".bak", marker); err != nil {
		t.Fatal(err)
	}

	// 情境二：巡檢中途儲存區突然卸載（標記與剩餘檔案消失），不得大批誤標
	seen := 0
	userDir := filepath.Join(e.dir, uid)
	unmount := func(blobstore.Key) {
		seen++
		if seen == 2 {
			_ = os.Rename(marker, marker+".bak")
			_ = os.Rename(userDir, userDir+".bak")
		}
	}
	remount := func() {
		e.onPatrolBeforeBlob = nil
		_ = os.Rename(marker+".bak", marker)
		_ = os.Rename(userDir+".bak", userDir)
	}
	e.onPatrolBeforeBlob = unmount
	report, err = e.RunIntegrityCheck(context.Background())
	remount()

	if !errors.Is(err, blobstore.ErrUnavailable) {
		t.Fatalf("mid-scan unmount err = %v, want ErrUnavailable", err)
	}
	if report.Checked != 1 || report.Bad != 0 || report.NewlyMarked != 0 {
		t.Fatalf("mid-scan unmount must not mark blobs bad: %+v", report)
	}
	if got := e.count(`SELECT count(*) FROM blobs WHERE missing`); got != 0 {
		t.Fatalf("mid-scan unmount falsely marked %d blobs missing", got)
	}

	// 情境三：手動 verify 途中卸載，同樣必須中止且不得誤標
	seen = 0
	e.onPatrolBeforeBlob = unmount
	checked, bad, err := e.Verify(context.Background(), true)
	remount()
	if !errors.Is(err, blobstore.ErrUnavailable) || checked != 1 || bad != 0 {
		t.Fatalf("verify during unmount: checked=%d bad=%d err=%v", checked, bad, err)
	}
	if got := e.count(`SELECT count(*) FROM blobs WHERE missing`); got != 0 {
		t.Fatalf("verify during unmount falsely marked %d blobs missing", got)
	}

	alerts := getAlerts()
	if len(alerts) != 1 || alerts[0].Event != AlertStorageUnavailable {
		t.Fatalf("expected 1 deduped storage_unavailable alert, got %+v", alerts)
	}
}

func TestIntegrityCheckNonOverlappingAndMutuallyExclusive(t *testing.T) {
	e := newEnv(t)
	e.user("alice")
	c := e.login("alice", "pc")
	c.put("alpha").want(204)
	c.put("beta").want(204)

	uid := e.userID("alice")
	alphaKey := blobstore.Key{User: uid, Hash: sum("alpha")}
	betaKey := blobstore.Key{User: uid, Hash: sum("beta")}

	// 1. 模擬上傳或清理正持有 alpha 的鎖：巡檢必須跳過該 blob 且不誤標
	unlock, ok := e.blobs.TryLock(alphaKey)
	if !ok {
		t.Fatal("failed to lock alpha")
	}
	report, err := e.RunIntegrityCheck(context.Background())
	unlock()
	if err != nil {
		t.Fatalf("unexpected error while blob locked: %v", err)
	}
	if report.Checked != 1 || report.Skipped != 1 || report.Bad != 0 {
		t.Fatalf("expected 1 checked and 1 skipped, got %+v", report)
	}

	// 2. 模擬重疊觸發：第一次尚未完成時，第二次必須立即略過
	entered := make(chan struct{})
	release := make(chan struct{})
	var once sync.Once
	e.onPatrolBeforeBlob = func(blobstore.Key) {
		once.Do(func() {
			close(entered)
			<-release
		})
	}
	firstErr := make(chan error, 1)
	go func() {
		_, err := e.RunIntegrityCheck(context.Background())
		firstErr <- err
	}()
	<-entered

	overlapReport, overlapErr := e.RunIntegrityCheck(context.Background())
	close(release)
	if err := <-firstErr; err != nil {
		t.Fatalf("first run failed: %v", err)
	}
	e.onPatrolBeforeBlob = nil

	if !errors.Is(overlapErr, ErrIntegrityCheckRunning) || !overlapReport.SkippedOverlap {
		t.Fatalf("expected ErrIntegrityCheckRunning, got report=%+v err=%v", overlapReport, overlapErr)
	}

	// 3. 模擬清理在巡檢列出清單後、取得鎖前已刪除 beta：巡檢不可誤報損壞
	e.onPatrolBeforeBlob = func(k blobstore.Key) {
		if k == betaKey {
			e.exec(`DELETE FROM blobs WHERE user_id = $1 AND hash = $2`, k.User, k.Hash)
			_ = e.blobs.Remove(k)
		}
	}
	report, err = e.RunIntegrityCheck(context.Background())
	e.onPatrolBeforeBlob = nil
	if err != nil {
		t.Fatalf("unexpected error when blob cleaned concurrently: %v", err)
	}
	if report.Checked != 1 || report.Skipped != 1 || report.Bad != 0 {
		t.Fatalf("concurrently cleaned blob should be skipped, got %+v", report)
	}
}

// 手動 verify 是另一個程序，不共用 API 的 TryLock；讀檔後才發生的補傳、巡檢與清理必須讓舊判定作廢。
func TestVerifyDiscardsStaleVerdictFromAnotherProcess(t *testing.T) {
	const content = "content"
	hash := sum(content)
	for name, tc := range map[string]struct {
		damaged, missing      bool // verify 讀檔時的狀態
		between               func(t *testing.T, e *env, c *client, path string)
		checked, bad, flagged int
	}{
		"補傳已標記的 blob": {
			damaged: true, missing: true,
			between: func(_ *testing.T, _ *env, c *client, _ string) { c.put(content).want(204) },
			checked: 1,
		},
		"標記後補傳回到相同狀態": {
			damaged: true,
			between: func(t *testing.T, e *env, c *client, _ string) {
				if report, err := e.RunIntegrityCheck(context.Background()); err != nil || report.NewlyMarked != 1 {
					t.Fatalf("patrol: %+v %v", report, err)
				}
				c.put(content).want(204)
			},
			checked: 1,
		},
		"完好判定不可清除之後的標記": {
			missing: true,
			between: func(t *testing.T, e *env, c *client, path string) {
				if report, err := e.RunIntegrityCheck(context.Background()); err != nil || report.Recovered != 1 {
					t.Fatalf("patrol: %+v %v", report, err)
				}
				if err := os.Remove(path); err != nil {
					t.Fatal(err)
				}
				c.do("GET", "/blobs/"+hash, nil).want(404)
			},
			checked: 1, bad: 1, flagged: 1,
		},
		"清理已移除": {
			damaged: true,
			between: func(t *testing.T, e *env, _ *client, _ string) {
				e.exec(`UPDATE blobs SET unreferenced_since = now() - interval '30 days'`)
				e.cleanup()
				if n := e.count(`SELECT count(*) FROM blobs`); n != 0 {
					t.Fatalf("cleanup kept %d blobs", n)
				}
			},
		},
		"無關的寫入不可遺漏損壞": {
			damaged: true,
			between: func(_ *testing.T, e *env, _ *client, _ string) {
				e.exec(`UPDATE blobs SET unreferenced_since = now()`)
			},
			checked: 1, bad: 1, flagged: 1,
		},
	} {
		t.Run(name, func(t *testing.T) {
			e := newEnv(t)
			e.user("alice")
			c := e.login("alice", "pc")
			c.put(content).want(204)
			path := filepath.Join(e.dir, e.userID("alice"), hash[:2], hash)
			if tc.damaged {
				if err := os.WriteFile(path, []byte("CONTENT"), 0o600); err != nil {
					t.Fatal(err)
				}
			}
			e.exec(`UPDATE blobs SET missing = $1`, tc.missing)

			blobs := blobstore.New(e.dir, 0)
			if err := AttachStorage(context.Background(), e.db, blobs); err != nil {
				t.Fatal(err)
			}
			cli := New(Config{}, e.db, blobs)
			calls := 0
			cli.onVerifyBeforeMark = func(blobstore.Key) {
				if calls++; calls > 1 {
					return
				}
				if n := e.db.Stat().AcquiredConns(); n != 0 {
					t.Errorf("verify held %d connections while reading the file", n)
				}
				tc.between(t, e, c, path)
			}
			checked, bad, err := cli.Verify(context.Background(), true)
			if err != nil || checked != tc.checked || bad != tc.bad {
				t.Fatalf("checked=%d bad=%d err=%v, want %d %d", checked, bad, err, tc.checked, tc.bad)
			}
			if got := e.count(`SELECT count(*) FROM blobs WHERE missing`); got != tc.flagged {
				t.Fatalf("missing = %d, want %d", got, tc.flagged)
			}
		})
	}
}
