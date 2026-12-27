package server

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

func int64Ptr(v int64) *int64 { return &v }
func boolPtr(v bool) *bool    { return &v }

func TestQuotaDeltaAndExceeds(t *testing.T) {
	if got := blobQuotaDelta(100, nil, nil); got != 100 {
		t.Fatalf("new blob delta = %d, want 100", got)
	}
	if got := blobQuotaDelta(100, int64Ptr(100), boolPtr(false)); got != 0 {
		t.Fatalf("healthy existing blob delta = %d, want 0", got)
	}
	if got := blobQuotaDelta(100, int64Ptr(100), boolPtr(true)); got != 0 {
		t.Fatalf("missing repair same-size delta = %d, want 0", got)
	}
	if got := blobQuotaDelta(120, int64Ptr(100), boolPtr(true)); got != 20 {
		t.Fatalf("missing repair larger-size delta = %d, want 20", got)
	}
	if got := blobQuotaDelta(0, nil, nil); got != 0 {
		t.Fatalf("empty blob delta = %d, want 0", got)
	}

	if exceedsQuota(nil, 1000, 500, 100) {
		t.Fatal("nil quota must be unlimited")
	}
	if exceedsQuota(int64Ptr(0), 0, 0, 0) {
		t.Fatal("zero delta must not exceed zero quota")
	}
	if !exceedsQuota(int64Ptr(0), 0, 0, 1) {
		t.Fatal("positive delta must exceed zero quota")
	}
	if exceedsQuota(int64Ptr(100), 40, 30, 30) {
		t.Fatal("exact fit must be allowed")
	}
	if !exceedsQuota(int64Ptr(100), 40, 30, 31) {
		t.Fatal("1 byte over quota must be rejected")
	}
	if exceedsQuota(int64Ptr(50), 100, 0, 0) {
		t.Fatal("zero delta when already over quota must be allowed")
	}
	if !exceedsQuota(int64Ptr(50), 100, 0, 1) {
		t.Fatal("positive delta when already over quota must be rejected")
	}
}

func wantStorageQuota(t *testing.T, r reply, wantQuota *int64, wantQuotaUsed, wantUsed int64) {
	t.Helper()
	rawQuota, ok := r.body["quotaBytes"]
	if !ok {
		t.Fatalf("missing quotaBytes in %s", r.raw)
	}
	if wantQuota == nil {
		if rawQuota != nil {
			t.Fatalf("quotaBytes = %v, want null (%s)", rawQuota, r.raw)
		}
	} else if rawQuota != float64(*wantQuota) {
		t.Fatalf("quotaBytes = %v, want %d (%s)", rawQuota, *wantQuota, r.raw)
	}
	if got := r.get("quotaUsedBytes"); got != float64(wantQuotaUsed) {
		t.Fatalf("quotaUsedBytes = %v, want %d (%s)", got, wantQuotaUsed, r.raw)
	}
	if got := r.get("usedBytes"); got != float64(wantUsed) {
		t.Fatalf("usedBytes = %v, want %d (%s)", got, wantUsed, r.raw)
	}
}

func TestQuotaDefaultUnlimitedAndAdminLifecycle(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	c := e.login("alice", "pc")

	// 預設無限制
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), nil, 0, 0)
	if _, err := e.SetUserQuota(ctx, "alice", -1); err == nil {
		t.Fatal("negative quota accepted")
	}
	if _, err := e.SetUserQuota(ctx, "nobody", 10); err == nil {
		t.Fatal("unknown user accepted")
	}
	if _, err := e.ClearUserQuota(ctx, "nobody"); err == nil {
		t.Fatal("unknown user clear accepted")
	}
	if _, err := e.GetUserQuota(ctx, "nobody"); err == nil {
		t.Fatal("unknown user get accepted")
	}

	// 設定配額（帳號不分大小寫）
	q, err := e.SetUserQuota(ctx, "ALICE", 10)
	if err != nil || q.QuotaBytes == nil || *q.QuotaBytes != 10 || q.QuotaUsedBytes != 0 {
		t.Fatalf("SetUserQuota = %+v, err=%v", q, err)
	}
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), int64Ptr(10), 0, 0)

	c.put("123456").want(204)
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), int64Ptr(10), 6, 6)

	// 超額回 403 quota_exceeded，且不可留下檔案或資料列
	over := "abcde" // 5 bytes -> 6 + 5 = 11 > 10
	c.put(over).want(403, "quota_exceeded")
	overPath := filepath.Join(e.dir, e.userID("alice"), sum(over)[:2], sum(over))
	if _, err := os.Stat(overPath); !os.IsNotExist(err) {
		t.Fatalf("over-quota blob file left behind: %v", err)
	}
	if n := e.count(`SELECT count(*) FROM blobs WHERE user_id = $1`, e.userID("alice")); n != 1 {
		t.Fatalf("blobs count = %d, want 1", n)
	}

	// 解除配額恢復無限制
	q, err = e.ClearUserQuota(ctx, "alice")
	if err != nil || q.QuotaBytes != nil || q.QuotaUsedBytes != 6 {
		t.Fatalf("ClearUserQuota = %+v, err=%v", q, err)
	}
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), nil, 6, 6)
	c.put(over).want(204)
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), nil, 11, 11)

	// 0 配額：空檔（0 bytes）仍允許，非空新檔被拒
	e.user("bob")
	bob := e.login("bob", "pc")
	if _, err := e.SetUserQuota(ctx, "bob", 0); err != nil {
		t.Fatal(err)
	}
	wantStorageQuota(t, bob.do("GET", "/storage", nil).want(200), int64Ptr(0), 0, 0)
	bob.put("").want(204)
	bob.put("x").want(403, "quota_exceeded")
}

func TestQuotaDeduplicationAndGracePeriodRelease(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 10); err != nil {
		t.Fatal(err)
	}
	a := e.login("alice", "pc")
	g1 := a.game("G1")
	t1 := a.target(g1, "save", "directory")
	a.bind(t1)

	// 同遊戲多檔相同內容（邏輯 12 bytes，去重後 6 bytes）應通過
	a.sync(g1, map[string]files{"save": {"a.sav": "abcdef", "b.sav": "abcdef"}}).want(200)
	wantStorageQuota(t, a.do("GET", "/storage", nil).want(200), int64Ptr(10), 6, 6)

	// 跨遊戲共用同一 blob 不重複扣算
	g2 := a.game("G2")
	t2 := a.target(g2, "save", "directory")
	a.bind(t2)
	bBase := a.base
	a.base = nil
	a.sync(g2, map[string]files{"save": {"c.sav": "abcdef"}}).want(200)
	wantStorageQuota(t, a.do("GET", "/storage", nil).want(200), int64Ptr(10), 6, 6)

	// 更新 G1 產生 4 bytes 新 blob，總去重 10 bytes 剛好達上限
	a.base = bBase
	a.sync(g1, map[string]files{"save": {"a.sav": "1234"}}).want(200)
	wantStorageQuota(t, a.do("GET", "/storage", nil).want(200), int64Ptr(10), 10, 10)

	// 淘汰舊版與軟刪除 G2：寬限期內仍計入配額
	a.do("PUT", "/games/"+g1+"/retention", obj{"maxSnapshots": 1, "keepDailyDays": 0}).want(200)
	a.do("DELETE", "/games/"+g2, nil).want(204)
	wantStorageQuota(t, a.do("GET", "/storage", nil).want(200), int64Ptr(10), 10, 10)

	// createSnapshot 預檢超額應直接回 403，不得留下 pending snapshot
	beforeSnaps := e.count(`SELECT count(*) FROM snapshots`)
	a.do("POST", "/games/"+g1+"/snapshots", a.snapshotBody(g1, map[string]files{"save": {"a.sav": "xy"}})).want(403, "quota_exceeded")
	if after := e.count(`SELECT count(*) FROM snapshots`); after != beforeSnaps {
		t.Fatalf("pending snapshot left behind: %d -> %d", beforeSnaps, after)
	}

	// 過 snapshot 與 game 寬限期後，blob 進入無引用寬限期仍未釋放
	e.exec(`UPDATE snapshots SET deleted_at = now() - interval '8 days' WHERE deleted_at IS NOT NULL`)
	e.exec(`UPDATE games SET deleted_at = now() - interval '8 days' WHERE deleted_at IS NOT NULL`)
	e.cleanup()
	wantStorageQuota(t, a.do("GET", "/storage", nil).want(200), int64Ptr(10), 10, 10)
	a.put("xy").want(403, "quota_exceeded")

	// 過 blob 寬限期並執行清理後釋放 6 bytes，可再上傳 6 bytes 新 blob
	e.exec(`UPDATE blobs SET unreferenced_since = unreferenced_since - interval '8 days' WHERE unreferenced_since IS NOT NULL`)
	e.cleanup()
	wantStorageQuota(t, a.do("GET", "/storage", nil).want(200), int64Ptr(10), 4, 4)
	a.put("zzzzzz").want(204)
	wantStorageQuota(t, a.do("GET", "/storage", nil).want(200), int64Ptr(10), 10, 10)
}

func TestQuotaChunkedUploadNoDoubleCountAndOverQuotaCleanup(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 10); err != nil {
		t.Fatal(err)
	}
	c := e.login("alice", "pc")
	c.put("1234").want(204) // 4 bytes

	// 分 3 段上傳 6 bytes（總計 4 + 6 = 10），不可因分段重複扣算
	blob6 := []byte("abcdef")
	url6 := "/api/v1/blobs/" + sum(string(blob6))
	c.send("PUT", url6, bytes.NewReader(blob6[0:2]), "Content-Range", "bytes 0-1/6").want(202)
	c.send("PUT", url6, bytes.NewReader(blob6[2:4]), "Content-Range", "bytes 2-3/6").want(202)
	c.send("PUT", url6, bytes.NewReader(blob6[4:6]), "Content-Range", "bytes 4-5/6").want(204)
	// 重送已存在的 blob 直接回 204
	c.send("PUT", url6, bytes.NewReader(blob6[0:2]), "Content-Range", "bytes 0-1/6").want(204)
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), int64Ptr(10), 10, 10)

	// 換新使用者測試分段超額與暫存清理
	e.user("bob")
	if _, err := e.SetUserQuota(ctx, "bob", 10); err != nil {
		t.Fatal(err)
	}
	b := e.login("bob", "pc")

	// 第一段宣告總大小 12 > 10，應立即拒絕且無暫存檔
	blob12 := []byte("0123456789ab")
	url12 := "/api/v1/blobs/" + sum(string(blob12))
	b.send("PUT", url12, bytes.NewReader(blob12[:4]), "Content-Range", "bytes 0-3/12").want(403, "quota_exceeded")
	if off := b.send("HEAD", url12, nil).want(404).header.Get("Upload-Offset"); off != "0" {
		t.Fatalf("Upload-Offset = %q, want 0", off)
	}

	// 第一段 8 bytes 通過（202），中途另一檔案吃掉 5 bytes，第二段應回 403 並清除暫存
	blob8 := []byte("12345678")
	url8 := "/api/v1/blobs/" + sum(string(blob8))
	b.send("PUT", url8, bytes.NewReader(blob8[:4]), "Content-Range", "bytes 0-3/8").want(202)
	b.put("xxxxx").want(204) // 5 bytes
	b.send("PUT", url8, bytes.NewReader(blob8[4:]), "Content-Range", "bytes 4-7/8").want(403, "quota_exceeded")
	if off := b.send("HEAD", url8, nil).want(404).header.Get("Upload-Offset"); off != "0" {
		t.Fatalf("partial temp not discarded, Upload-Offset = %q", off)
	}
	if entries, err := os.ReadDir(filepath.Join(e.dir, ".tmp")); err == nil && len(entries) != 0 {
		t.Fatalf("temp files left behind: %d", len(entries))
	}
	wantStorageQuota(t, b.do("GET", "/storage", nil).want(200), int64Ptr(10), 5, 5)
}

func TestQuotaConcurrentUploadsNeverExceed(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 100); err != nil {
		t.Fatal(err)
	}
	c := e.login("alice", "pc")

	// 6 個並發上傳（低於全域 8 個槽位，不觸發 server_busy），各 30 bytes；配額 100 最多只能成功 3 個
	const n = 6
	payloads := make([]string, n)
	for i := range n {
		payloads[i] = fmt.Sprintf("%02d-%s", i, strings.Repeat("a", 27)) // 30 bytes
	}
	replies := make([]reply, n)
	var wg sync.WaitGroup
	for i := range n {
		wg.Go(func() {
			replies[i] = c.put(payloads[i])
		})
	}
	wg.Wait()

	okCount, quotaCount := 0, 0
	uid := e.userID("alice")
	for i, r := range replies {
		switch r.status {
		case 204:
			okCount++
		case 403:
			if r.code() != "quota_exceeded" {
				t.Fatalf("upload %d got 403 %s", i, r.raw)
			}
			quotaCount++
			p := filepath.Join(e.dir, uid, sum(payloads[i])[:2], sum(payloads[i]))
			if _, err := os.Stat(p); !os.IsNotExist(err) {
				t.Fatalf("rejected concurrent upload %d left file behind: %v", i, err)
			}
		default:
			t.Fatalf("upload %d unexpected status %d: %s", i, r.status, r.raw)
		}
	}
	if okCount != 3 || quotaCount != 3 {
		t.Fatalf("ok=%d quota_exceeded=%d, want 3 and 3", okCount, quotaCount)
	}
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), int64Ptr(100), 90, 90)
}

type interruptedReader struct {
	data  []byte
	sent  bool
	cutAt int
}

func (r *interruptedReader) Read(p []byte) (int, error) {
	if !r.sent {
		r.sent = true
		n := copy(p, r.data[:r.cutAt])
		return n, nil
	}
	return 0, errors.New("connection reset")
}

func waitInFlight(t *testing.T, e *env, uid string, want int64) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		if e.quota.inFlightBytes(uid) == want {
			return
		}
		time.Sleep(2 * time.Millisecond)
	}
	t.Fatalf("inFlightBytes(%s) = %d, want %d", uid, e.quota.inFlightBytes(uid), want)
}

func TestQuotaInterruptedAndHashMismatchRelease(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 100); err != nil {
		t.Fatal(err)
	}
	c := e.login("alice", "pc")
	uid := e.userID("alice")

	// 1. 雜湊不符不佔配額
	wrongContent := strings.Repeat("w", 80)
	c.send("PUT", "/api/v1/blobs/"+sum(strings.Repeat("e", 80)), strings.NewReader(wrongContent)).want(400, "blob_hash_mismatch")

	// 2. 上傳途中斷線必須釋放記憶體預留，不永久鎖死配額
	aborted := bytes.Repeat([]byte("z"), 80)
	req, err := http.NewRequest("PUT", e.url+"/api/v1/blobs/"+sum(string(aborted)), &interruptedReader{data: aborted, cutAt: 20})
	if err != nil {
		t.Fatal(err)
	}
	req.ContentLength = int64(len(aborted))
	req.Header.Set("Authorization", "Bearer "+c.token)
	if res, err := http.DefaultClient.Do(req); err == nil {
		res.Body.Close()
	}
	waitInFlight(t, e, uid, 0)

	// 3. 立即上傳另一個 100 bytes 的完整檔案必須成功
	full := strings.Repeat("k", 100)
	c.put(full).want(204)
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), int64Ptr(100), 100, 100)
}

func TestQuotaMissingBlobRepairAtOrOverLimit(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 10); err != nil {
		t.Fatal(err)
	}
	c := e.login("alice", "pc")
	game := c.game("G")
	c.bind(c.target(game, "save", "directory"))
	content := "0123456789" // 10 bytes
	saves := map[string]files{"save": {"a": content}}
	c.sync(game, saves).want(200)
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), int64Ptr(10), 10, 10)

	// 模擬磁碟檔案遺失並由 Verify 標記 missing = true
	blobPath := filepath.Join(e.dir, e.userID("alice"), sum(content)[:2], sum(content))
	if err := os.Remove(blobPath); err != nil {
		t.Fatal(err)
	}
	if _, bad, err := e.Verify(ctx, true); bad != 1 || err != nil {
		t.Fatalf("Verify bad=%d err=%v", bad, err)
	}
	// usedBytes 反映健康檔案（0），quotaUsedBytes 維持 10，防止趁 missing 偷塞新檔案
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), int64Ptr(10), 10, 0)
	c.put("x").want(403, "quota_exceeded")

	// 即使管理員事後調降配額低於目前用量，仍須允許修復既有遺失檔案（且不重複扣算）
	if _, err := e.SetUserQuota(ctx, "alice", 5); err != nil {
		t.Fatal(err)
	}
	// 先以分段方式修復遺失檔案
	url := "/api/v1/blobs/" + sum(content)
	c.send("PUT", url, strings.NewReader(content[:5]), "Content-Range", "bytes 0-4/10").want(202)
	c.send("PUT", url, strings.NewReader(content[5:]), "Content-Range", "bytes 5-9/10").want(204)
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), int64Ptr(5), 10, 10)
	if _, bad, err := e.Verify(ctx, true); bad != 0 || err != nil {
		t.Fatalf("after repair Verify bad=%d err=%v", bad, err)
	}

	// 再測一次透過完整 sync 流程修復 missing blob
	if err := os.Remove(blobPath); err != nil {
		t.Fatal(err)
	}
	if _, bad, err := e.Verify(ctx, true); bad != 1 || err != nil {
		t.Fatalf("Verify bad=%d err=%v", bad, err)
	}
	c.sync(game, saves).want(200)
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), int64Ptr(5), 10, 10)

	// 超額狀態下發布既有歷史版本（不新增 blob）仍應成功
	c.do("POST", "/snapshots/"+c.base.(string)+"/publish", obj{"expectedLatestSnapshotId": c.base}).want(200)
}

func TestQuotaUserIsolation(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	e.user("bob")
	e.user("charlie")
	if _, err := e.SetUserQuota(ctx, "alice", 10); err != nil {
		t.Fatal(err)
	}
	if _, err := e.SetUserQuota(ctx, "bob", 10); err != nil {
		t.Fatal(err)
	}

	alice := e.login("alice", "pc")
	bob := e.login("bob", "pc")
	charlie := e.login("charlie", "pc")

	same := "0123456789" // 10 bytes
	alice.put(same).want(204)
	alice.put("x").want(403, "quota_exceeded")

	// Bob 與 Charlie 不受 Alice 配額已滿影響，且同 hash 各自獨立計費
	wantStorageQuota(t, bob.do("GET", "/storage", nil).want(200), int64Ptr(10), 0, 0)
	bob.put(same).want(204)
	wantStorageQuota(t, bob.do("GET", "/storage", nil).want(200), int64Ptr(10), 10, 10)
	bob.put("y").want(403, "quota_exceeded")

	charlie.put(strings.Repeat("c", 20)).want(204)
	wantStorageQuota(t, charlie.do("GET", "/storage", nil).want(200), nil, 20, 20)

	// 解除 Alice 配額不影響 Bob
	if _, err := e.ClearUserQuota(ctx, "alice"); err != nil {
		t.Fatal(err)
	}
	wantStorageQuota(t, alice.do("GET", "/storage", nil).want(200), nil, 10, 10)
	wantStorageQuota(t, bob.do("GET", "/storage", nil).want(200), int64Ptr(10), 10, 10)
}

type pausedReader struct {
	data    []byte
	pos     int
	pauseAt int
	proceed chan struct{}
	once    sync.Once
}

func (r *pausedReader) Read(p []byte) (int, error) {
	if r.pos >= len(r.data) {
		return 0, io.EOF
	}
	if r.pos >= r.pauseAt {
		r.once.Do(func() { <-r.proceed })
	}
	end := len(r.data)
	if r.pos < r.pauseAt && end > r.pauseAt {
		end = r.pauseAt
	}
	n := copy(p, r.data[r.pos:end])
	r.pos += n
	return n, nil
}

func TestQuotaMidUploadLowerRejectsCommitWithoutResidue(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 100); err != nil {
		t.Fatal(err)
	}
	c := e.login("alice", "pc")
	uid := e.userID("alice")

	payload := bytes.Repeat([]byte("m"), 60)
	hash := sum(string(payload))
	pr := &pausedReader{data: payload, pauseAt: 10, proceed: make(chan struct{})}

	req, err := http.NewRequest("PUT", e.url+"/api/v1/blobs/"+hash, pr)
	if err != nil {
		t.Fatal(err)
	}
	req.ContentLength = int64(len(payload))
	req.Header.Set("Authorization", "Bearer "+c.token)

	var (
		status int
		raw    []byte
		reqErr error
	)
	var wg sync.WaitGroup
	wg.Go(func() {
		res, err := http.DefaultClient.Do(req)
		if err != nil {
			reqErr = err
			return
		}
		defer res.Body.Close()
		status = res.StatusCode
		raw, _ = io.ReadAll(res.Body)
	})

	// 等到 reserveBlobQuota 已成功預留 60 bytes，才在傳輸中途調降配額
	waitInFlight(t, e, uid, 60)
	if _, err := e.SetUserQuota(ctx, "alice", 20); err != nil {
		t.Fatal(err)
	}
	close(pr.proceed)
	wg.Wait()

	if reqErr != nil {
		t.Fatal(reqErr)
	}
	var body obj
	_ = json.Unmarshal(raw, &body)
	errObj, _ := body["error"].(obj)
	if status != 403 || errObj["code"] != "quota_exceeded" {
		t.Fatalf("got %d %s, want 403 quota_exceeded", status, raw)
	}

	// 提交複驗被拒後，不可殘留資料庫記錄、正式 blob 檔或暫存檔
	if n := e.count(`SELECT count(*) FROM blobs WHERE user_id = $1`, uid); n != 0 {
		t.Fatalf("blobs count = %d, want 0", n)
	}
	blobPath := filepath.Join(e.dir, uid, hash[:2], hash)
	if _, err := os.Stat(blobPath); !os.IsNotExist(err) {
		t.Fatalf("committed file not cleaned up: %v", err)
	}
	if entries, err := os.ReadDir(filepath.Join(e.dir, ".tmp")); err == nil && len(entries) != 0 {
		t.Fatalf("temp files left behind: %d", len(entries))
	}
	wantStorageQuota(t, c.do("GET", "/storage", nil).want(200), int64Ptr(20), 0, 0)
}
