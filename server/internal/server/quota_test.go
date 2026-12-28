package server

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
	"uuid"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"savehub/server/internal/blobstore"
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

	// 進行中的 hash 取預留量與 .part 檔案大小的較大值，排除自身 hash 並計入閒置 .part
	st := &userQuotaState{inFlight: map[string]int64{
		"h1": 60,
		"h2": 30,
		"h3": 50,
	}}
	parts := map[string]int64{
		"h1": 25, // 小於 inFlight，不重複扣算 -> 取 60
		"h2": 45, // 大於 inFlight -> 取 45
		"h3": 40, // excludeHash -> 排除
		"h4": 20, // 閒置 .part -> 計 20
	}
	if got := st.pendingOtherLocked("h3", parts); got != 60+45+20 {
		t.Fatalf("pendingOtherLocked = %d, want %d", got, 60+45+20)
	}
	stOverflow := &userQuotaState{inFlight: map[string]int64{"a": math.MaxInt64 - 5}}
	if got := stOverflow.pendingOtherLocked("x", map[string]int64{"b": 100}); got != math.MaxInt64 {
		t.Fatalf("pendingOtherLocked overflow = %d, want MaxInt64", got)
	}

	// excessPartSizes：已在 blobs 登記的 hash 只計 max(0, part - 已登記大小)，並排除自身 hash
	excess := excessPartSizes("self", map[string]int64{
		"self":    40, // 自身 -> 排除
		"repair":  40, // 已登記 50 -> 0（排除）
		"oversz":  65, // 已登記 50 -> 15
		"newpart": 25, // 未登記 -> 25
	}, map[string]int64{
		"repair": 50,
		"oversz": 50,
	})
	if len(excess) != 2 || excess["oversz"] != 15 || excess["newpart"] != 25 {
		t.Fatalf("excessPartSizes = %v, want oversz:15 and newpart:25", excess)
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
	data       []byte
	sent       bool
	cutAt      int
	beforeFail <-chan struct{}
}

func (r *interruptedReader) Read(p []byte) (int, error) {
	if !r.sent {
		r.sent = true
		n := copy(p, r.data[:r.cutAt])
		return n, nil
	}
	if r.beforeFail != nil {
		<-r.beforeFail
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
	releaseBody := make(chan struct{})
	req, err := http.NewRequest("PUT", e.url+"/api/v1/blobs/"+sum(string(aborted)), &interruptedReader{data: aborted, cutAt: 20, beforeFail: releaseBody})
	if err != nil {
		t.Fatal(err)
	}
	req.ContentLength = int64(len(aborted))
	req.Header.Set("Authorization", "Bearer "+c.token)
	done := make(chan struct{})
	go func() {
		defer close(done)
		if res, err := http.DefaultClient.Do(req); err == nil {
			res.Body.Close()
		}
	}()
	// 先確認 server 已建立預留再觸發斷線，避免 client 因本機 body 錯誤提前返回而與下一個上傳並發。
	deadline := time.Now().Add(5 * time.Second)
	for e.quota.inFlightBytes(uid) == 0 {
		if time.Now().After(deadline) {
			close(releaseBody)
			<-done
			t.Fatal("server did not reserve quota before body failure")
		}
		time.Sleep(2 * time.Millisecond)
	}
	close(releaseBody)
	<-done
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

	// 提交複驗被拒後，不可殘留資料庫記錄、待刪記錄、正式 blob 檔或暫存檔
	if n := e.count(`SELECT count(*) FROM blobs WHERE user_id = $1`, uid); n != 0 {
		t.Fatalf("blobs count = %d, want 0", n)
	}
	if n := e.count(`SELECT count(*) FROM blob_deletions WHERE user_id = $1`, uid); n != 0 {
		t.Fatalf("blob_deletions count = %d, want 0", n)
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

// A1 回歸測試：極小 DB 連線池下，同時大量建立 snapshot 與上傳 blob 不可因 u.mu 與 pool 互等而卡死。
func TestQuotaSmallDBPoolNoDeadlock(t *testing.T) {
	admin := os.Getenv("TEST_DATABASE_URL")
	if admin == "" {
		t.Skip("未設定 TEST_DATABASE_URL")
	}
	t.Parallel()
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()

	conn, err := pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	name := "savehub_test_" + strings.ReplaceAll(uuid.New().String(), "-", "")
	if _, err := conn.Exec(ctx, "CREATE SCHEMA "+name); err != nil {
		conn.Close(ctx)
		t.Fatal(err)
	}
	cfg, err := pgxpool.ParseConfig(admin)
	if err != nil {
		t.Fatal(err)
	}
	cfg.ConnConfig.RuntimeParams["search_path"] = name
	cfg.MaxConns = 2 // 刻意壓小連線池，重現 pool 與 u.mu 鎖序反轉風險
	db, err := pgxpool.NewWithConfig(ctx, cfg)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		db.Close()
		cleanupCtx := context.Background()
		conn.Exec(cleanupCtx, "DROP SCHEMA "+name+" CASCADE")
		conn.Close(cleanupCtx)
	})
	if err := Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	blobs := blobstore.New(dir, 0)
	if err := AttachStorage(ctx, db, blobs); err != nil {
		t.Fatal(err)
	}
	s := New(Config{MaxUploadBytes: 1 << 20, MaxBlobBytes: 8 << 20, GraceDays: 7, LoginPerMinute: 1000}, db, blobs)
	ts := httptest.NewServer(s.Handler())
	t.Cleanup(ts.Close)
	e := &env{Server: s, t: t, url: ts.URL, dir: dir}

	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 2000); err != nil {
		t.Fatal(err)
	}
	c := e.login("alice", "pc")
	games := make([]string, 4)
	for i := range games {
		games[i] = c.game(fmt.Sprintf("G%d", i))
		c.bind(c.target(games[i], "save", "directory"))
	}

	var wg sync.WaitGroup
	// 4 個併發建立 snapshot + 4 個併發 PUT，連線池僅 2 條連線
	for i := range 4 {
		gameID := games[i]
		body := c.snapshotBody(gameID, map[string]files{"save": {"f": fmt.Sprintf("snap-%d-%s", i, strings.Repeat("s", 20))}})
		wg.Go(func() {
			for j := range 4 {
				reqBody := obj{
					"operationId":    uuid.New().String(),
					"baseSnapshotId": body["baseSnapshotId"],
					"configVersion":  body["configVersion"],
					"targets":        body["targets"],
				}
				r := c.do("POST", "/games/"+gameID+"/snapshots", reqBody)
				if r.status != 201 && r.status != 403 {
					t.Errorf("snap(%d,%d) unexpected status %d: %s", i, j, r.status, r.raw)
				}
			}
		})
	}
	for i := range 4 {
		idx := i
		wg.Go(func() {
			for j := range 4 {
				payload := fmt.Sprintf("put-%d-%d-%s", idx, j, strings.Repeat("p", 32))
				r := c.put(payload)
				if r.status != 204 && r.status != 403 && r.status != 503 {
					t.Errorf("put(%d,%d) unexpected status %d: %s", idx, j, r.status, r.raw)
				}
			}
		})
	}
	wg.Wait()
	if ctx.Err() != nil {
		t.Fatalf("small pool concurrency timed out (possible deadlock): %v", ctx.Err())
	}
}

// A2 回歸測試：部分暫存檔必須受配額限制（含重啟後），超額時自動清除閒置部分檔但不干擾進行中上傳。
func TestQuotaPartialFilesBoundedAndIdleEvicted(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 100); err != nil {
		t.Fatal(err)
	}
	c := e.login("alice", "pc")
	uid := e.userID("alice")

	// 連續對多個不同 hash 各宣告 90 bytes 並上傳 80 bytes 後中斷：
	// 舊的閒置 .part 必須被回收，磁碟 .tmp 總大小不可累積超過配額
	dA := bytes.Repeat([]byte("a"), 90)
	dB := bytes.Repeat([]byte("b"), 90)
	dC := bytes.Repeat([]byte("c"), 90)
	urlA := "/api/v1/blobs/" + sum(string(dA))
	urlB := "/api/v1/blobs/" + sum(string(dB))
	urlC := "/api/v1/blobs/" + sum(string(dC))

	c.send("PUT", urlA, bytes.NewReader(dA[:80]), "Content-Range", "bytes 0-79/90").want(202)
	c.send("PUT", urlB, bytes.NewReader(dB[:80]), "Content-Range", "bytes 0-79/90").want(202)
	if off := c.send("HEAD", urlA, nil).want(404).header.Get("Upload-Offset"); off != "0" {
		t.Fatalf("idle partial A not evicted, Upload-Offset = %q", off)
	}
	c.send("PUT", urlC, bytes.NewReader(dC[:80]), "Content-Range", "bytes 0-79/90").want(202)
	if off := c.send("HEAD", urlB, nil).want(404).header.Get("Upload-Offset"); off != "0" {
		t.Fatalf("idle partial B not evicted, Upload-Offset = %q", off)
	}
	parts, err := e.blobs.PartSizes(uid)
	if err != nil {
		t.Fatal(err)
	}
	var totalTmp int64
	for _, sz := range parts {
		totalTmp += sz
	}
	if totalTmp > 100 {
		t.Fatalf(".tmp partial bytes = %d, exceeded quota 100", totalTmp)
	}

	// 模擬 server 重啟（全新 Server 實例，記憶體 inFlight 為空）：磁碟上的 C.part (80 bytes) 仍須納入計算
	s2 := New(e.cfg, e.db, e.blobs)
	ts2 := httptest.NewServer(s2.Handler())
	t.Cleanup(ts2.Close)
	e2 := &env{Server: s2, t: t, url: ts2.URL, dir: e.dir}
	c2 := &client{e: e2, token: c.token, refresh: c.refresh, device: c.device, username: c.username, installation: c.installation}

	// 本身即超過配額（120 > 100）的請求應直接回 403，且不可無端清掉原本可續傳的 C.part
	c2.put(strings.Repeat("x", 120)).want(403, "quota_exceeded")
	if off := c2.send("HEAD", urlC, nil).want(404).header.Get("Upload-Offset"); off != "80" {
		t.Fatalf("C.part needlessly evicted by impossible upload, Upload-Offset = %q", off)
	}

	// 合法的 50 bytes 上傳（80 + 50 > 100）會清掉閒置的 C.part 並成功完成
	c2.put(strings.Repeat("e", 50)).want(204)
	if off := c2.send("HEAD", urlC, nil).want(404).header.Get("Upload-Offset"); off != "0" {
		t.Fatalf("C.part not evicted after restart, Upload-Offset = %q", off)
	}
	wantStorageQuota(t, c2.do("GET", "/storage", nil).want(200), int64Ptr(100), 50, 50)

	// 正在進行中的上傳不可被其他請求誤清，且計入 max(inFlight, partSize) 防止並發超額
	e.user("bob")
	if _, err := e.SetUserQuota(ctx, "bob", 100); err != nil {
		t.Fatal(err)
	}
	bob := e.login("bob", "pc")
	bobUID := e.userID("bob")

	activeData := bytes.Repeat([]byte("f"), 70)
	pr := &pausedReader{data: activeData, pauseAt: 30, proceed: make(chan struct{})}
	req, err := http.NewRequest("PUT", e.url+"/api/v1/blobs/"+sum(string(activeData)), pr)
	if err != nil {
		t.Fatal(err)
	}
	req.ContentLength = int64(len(activeData))
	req.Header.Set("Authorization", "Bearer "+bob.token)

	var activeStatus int
	var activeErr error
	var wg sync.WaitGroup
	wg.Go(func() {
		res, err := http.DefaultClient.Do(req)
		if err != nil {
			activeErr = err
			return
		}
		defer res.Body.Close()
		activeStatus = res.StatusCode
		_, _ = io.ReadAll(res.Body)
	})
	waitInFlight(t, e, bobUID, 70)

	// 併發送入 50 bytes（70 + 50 > 100）：必須被拒，且進行中的 F 不可受損
	bob.put(strings.Repeat("g", 50)).want(403, "quota_exceeded")
	close(pr.proceed)
	wg.Wait()
	if activeErr != nil || activeStatus != 204 {
		t.Fatalf("active upload disrupted: status=%d err=%v", activeStatus, activeErr)
	}
	wantStorageQuota(t, bob.do("GET", "/storage", nil).want(200), int64Ptr(100), 70, 70)
}

// A3 回歸測試：commitBlobWithQuota 原子重設 unreferenced_since 並清除 blob_deletions，
// 上傳中續期 pending snapshot，且掛載異常導致超額刪檔失敗時保留待刪記錄供後續清理回收。
func TestQuotaCommitIntegratesBlobDeletionsUnreferencedAndPending(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 100); err != nil {
		t.Fatal(err)
	}
	c := e.login("alice", "pc")
	uid := e.userID("alice")

	// 1. 既有 missing=true、unreferenced_since 非空且殘留 blob_deletions 的 blob 修復時，
	// commitBlobWithQuota 必須於同交易原子清除 unreferenced_since 與 blob_deletions
	content := "repair-me!" // 10 bytes
	h := sum(content)
	e.exec(`INSERT INTO blobs (user_id, hash, size, missing, unreferenced_since) VALUES ($1, $2, $3, true, now() - interval '10 days')`, uid, h, len(content))
	e.exec(`INSERT INTO blob_deletions (user_id, hash) VALUES ($1, $2)`, uid, h)

	// 同時驗證 pending snapshot 在上傳期間會續期
	game := c.game("G")
	c.bind(c.target(game, "save", "directory"))
	created := c.do("POST", "/games/"+game+"/snapshots", c.snapshotBody(game, map[string]files{"save": {"a": content}})).want(201)
	snapID := created.str("snapshotId")
	e.exec(`UPDATE snapshots SET expires_at = now() - interval '1 minute' WHERE id = $1`, snapID)

	c.put(content).want(204)

	var missing bool
	var unref *time.Time
	if err := e.db.QueryRow(ctx, `SELECT missing, unreferenced_since FROM blobs WHERE user_id = $1 AND hash = $2`, uid, h).Scan(&missing, &unref); err != nil {
		t.Fatal(err)
	}
	if missing || unref != nil {
		t.Fatalf("after commit: missing=%v unreferenced_since=%v, want false and nil", missing, unref)
	}
	if n := e.count(`SELECT count(*) FROM blob_deletions WHERE user_id = $1 AND hash = $2`, uid, h); n != 0 {
		t.Fatalf("blob_deletions not cleared: %d", n)
	}
	e.cleanup() // pending snapshot 已續期，不應過期失敗
	c.do("POST", "/snapshots/"+snapID+"/complete", nil).want(200)

	// 2. 模擬提交複驗因配額被拒，但刪檔瞬間掛載消失：
	// purgeBlobDeletionLocked 必須回報錯誤並保留 blob_deletions，待掛載恢復後由清理回收孤兒檔
	orphan := strings.Repeat("q", 50)
	okKey := blobstore.Key{User: uid, Hash: sum(orphan)}
	unlockOrphan, locked := e.blobs.TryLock(okKey)
	if !locked {
		t.Fatal("TryLock(okKey) failed")
	}
	if _, done, err := e.blobs.Append(okKey, 0, int64(len(orphan)), int64(len(orphan)), true, strings.NewReader(orphan)); err != nil || !done {
		unlockOrphan()
		t.Fatalf("append orphan: done=%v err=%v", done, err)
	}
	e.exec(`INSERT INTO blob_deletions (user_id, hash) VALUES ($1, $2) ON CONFLICT DO NOTHING`, uid, okKey.Hash)
	if _, err := e.SetUserQuota(ctx, "alice", 20); err != nil {
		unlockOrphan()
		t.Fatal(err)
	}
	if err := e.commitBlobWithQuota(ctx, okKey, int64(len(orphan)), nil); !errors.Is(err, errQuotaExceeded) {
		unlockOrphan()
		t.Fatalf("commitBlobWithQuota err = %v, want errQuotaExceeded", err)
	}

	marker := filepath.Join(e.dir, ".savehub-storage")
	if err := os.Rename(marker, marker+".bak"); err != nil {
		unlockOrphan()
		t.Fatal(err)
	}
	if err := e.purgeBlobDeletionLocked(ctx, okKey); !errors.Is(err, errStorageUnavailable) {
		os.Rename(marker+".bak", marker)
		unlockOrphan()
		t.Fatalf("purgeBlobDeletionLocked without marker err = %v, want errStorageUnavailable", err)
	}
	unlockOrphan()
	if n := e.count(`SELECT count(*) FROM blob_deletions WHERE user_id = $1 AND hash = $2`, uid, okKey.Hash); n != 1 {
		os.Rename(marker+".bak", marker)
		t.Fatalf("blob_deletions lost while storage unavailable: %d", n)
	}

	// 掛載恢復後執行清理：孤兒檔與待刪記錄皆應回收
	if err := os.Rename(marker+".bak", marker); err != nil {
		t.Fatal(err)
	}
	e.cleanup()
	if n := e.count(`SELECT count(*) FROM blob_deletions WHERE user_id = $1 AND hash = $2`, uid, okKey.Hash); n != 0 {
		t.Fatalf("blob_deletions not drained after mount restored: %d", n)
	}
	orphanPath := filepath.Join(e.dir, uid, okKey.Hash[:2], okKey.Hash)
	if _, err := os.Stat(orphanPath); !os.IsNotExist(err) {
		t.Fatalf("orphan file still on disk after cleanup: %v", err)
	}
}

func waitPartSizeAtLeast(t *testing.T, e *env, uid, hash string, want int64) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		parts, err := e.blobs.PartSizes(uid)
		if err == nil && parts[hash] >= want {
			return
		}
		time.Sleep(2 * time.Millisecond)
	}
	parts, _ := e.blobs.PartSizes(uid)
	t.Fatalf("PartSizes(%s)[%s] = %d, want >= %d", uid, hash, parts[hash], want)
}

// 修復中（分段或串流中）的 missing blob 其 .part 已含在 blobs 的原大小中，不可重複計費誤拒其他裝置上傳，
// 且清理無關閒置部分檔時不可誤刪修復進度。
func TestQuotaRepairingPartialNotDoubleCountedWithConcurrentUpload(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 100); err != nil {
		t.Fatal(err)
	}
	dev1 := e.login("alice", "pc")
	dev2 := e.login("alice", "laptop")
	uid := e.userID("alice")

	// 既有 30 bytes 健康 blob + 50 bytes 將遺失的 blob = 已用 80 bytes（配額 100 bytes）
	healthy := strings.Repeat("h", 30)
	repaired := strings.Repeat("r", 50)
	repairedHash := sum(repaired)
	dev1.put(healthy).want(204)
	dev1.put(repaired).want(204)
	wantStorageQuota(t, dev1.do("GET", "/storage", nil).want(200), int64Ptr(100), 80, 80)

	// 模擬 50 bytes 檔案遺失並標記 missing = true
	repairedPath := filepath.Join(e.dir, uid, repairedHash[:2], repairedHash)
	if err := os.Remove(repairedPath); err != nil {
		t.Fatal(err)
	}
	if _, bad, err := e.Verify(ctx, true); bad != 1 || err != nil {
		t.Fatalf("Verify bad=%d err=%v", bad, err)
	}

	// 1. 分段修復已傳 40 bytes（.part = 40）；同時另一裝置上傳 10 bytes 新檔：
	// 正確應計 80 + 10 = 90 <= 100（不可重複把 40 算成 130 而回 403），且不可清除修復中的 .part
	repairURL := "/api/v1/blobs/" + repairedHash
	dev1.send("PUT", repairURL, strings.NewReader(repaired[:40]), "Content-Range", "bytes 0-39/50").want(202)

	// 另外製造一個無關的 15 bytes 閒置部分檔：80 + 15 + 10 = 105 > 100，應只回收該閒置檔而保留修復進度
	idleBlob := strings.Repeat("i", 20)
	idleURL := "/api/v1/blobs/" + sum(idleBlob)
	dev2.send("PUT", idleURL, strings.NewReader(idleBlob[:15]), "Content-Range", "bytes 0-14/20").want(202)

	dev2.put(strings.Repeat("n", 10)).want(204)
	if off := dev2.send("HEAD", idleURL, nil).want(404).header.Get("Upload-Offset"); off != "0" {
		t.Fatalf("unrelated idle partial not evicted, Upload-Offset = %q", off)
	}
	if off := dev1.send("HEAD", repairURL, nil).want(404).header.Get("Upload-Offset"); off != "40" {
		t.Fatalf("repair partial unexpectedly evicted, Upload-Offset = %q", off)
	}
	wantStorageQuota(t, dev1.do("GET", "/storage", nil).want(200), int64Ptr(100), 90, 40)

	// 真實超額（90 + 20 = 110 > 100）仍必須被拒
	dev2.put(strings.Repeat("o", 20)).want(403, "quota_exceeded")

	// 完成修復最後一段
	dev1.send("PUT", repairURL, strings.NewReader(repaired[40:]), "Content-Range", "bytes 40-49/50").want(204)
	wantStorageQuota(t, dev1.do("GET", "/storage", nil).want(200), int64Ptr(100), 90, 90)

	// 2. 再次標記遺失，測試「修復正在串流寫入 .part」同時另一裝置上傳 10 bytes（90 + 10 = 100）
	if err := os.Remove(repairedPath); err != nil {
		t.Fatal(err)
	}
	if _, bad, err := e.Verify(ctx, true); bad != 1 || err != nil {
		t.Fatalf("Verify bad=%d err=%v", bad, err)
	}

	pr := &pausedReader{data: []byte(repaired), pauseAt: 40, proceed: make(chan struct{})}
	req, err := http.NewRequest("PUT", e.url+repairURL, pr)
	if err != nil {
		t.Fatal(err)
	}
	req.ContentLength = int64(len(repaired))
	req.Header.Set("Authorization", "Bearer "+dev1.token)

	var repairStatus int
	var repairErr error
	var wg sync.WaitGroup
	wg.Go(func() {
		res, err := http.DefaultClient.Do(req)
		if err != nil {
			repairErr = err
			return
		}
		defer res.Body.Close()
		repairStatus = res.StatusCode
		_, _ = io.ReadAll(res.Body)
	})

	waitPartSizeAtLeast(t, e, uid, repairedHash, 40)
	dev2.put(strings.Repeat("m", 10)).want(204)
	close(pr.proceed)
	wg.Wait()

	if repairErr != nil || repairStatus != 204 {
		t.Fatalf("concurrent repair failed: status=%d err=%v", repairStatus, repairErr)
	}
	wantStorageQuota(t, dev1.do("GET", "/storage", nil).want(200), int64Ptr(100), 100, 100)
	if _, bad, err := e.Verify(ctx, true); bad != 0 || err != nil {
		t.Fatalf("after concurrent repair Verify bad=%d err=%v", bad, err)
	}
}

// snapshot 預檢只看交易內已入庫用量，不加計過期的 inFlight，避免並發上傳完成時重複扣算誤回 403；
// 並發實際超額仍由 PUT 的預留與提交複驗嚴格把關。
func TestQuotaSnapshotPrecheckDoesNotDoubleCountInFlight(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	if _, err := e.SetUserQuota(ctx, "alice", 100); err != nil {
		t.Fatal(err)
	}
	dev1 := e.login("alice", "pc")
	dev2 := e.login("alice", "laptop")
	uid := e.userID("alice")

	g1 := dev1.game("G1")
	dev1.bind(dev1.target(g1, "save", "directory"))
	g2 := dev2.game("G2")
	dev2.bind(dev2.target(g2, "save", "directory"))

	// dev1 正在上傳 60 bytes（inFlight = 60）
	inFlightData := bytes.Repeat([]byte("a"), 60)
	pr := &pausedReader{data: inFlightData, pauseAt: 10, proceed: make(chan struct{})}
	req, err := http.NewRequest("PUT", e.url+"/api/v1/blobs/"+sum(string(inFlightData)), pr)
	if err != nil {
		t.Fatal(err)
	}
	req.ContentLength = int64(len(inFlightData))
	req.Header.Set("Authorization", "Bearer "+dev1.token)

	var putStatus int
	var putErr error
	var wg sync.WaitGroup
	wg.Go(func() {
		res, err := http.DefaultClient.Do(req)
		if err != nil {
			putErr = err
			return
		}
		defer res.Body.Close()
		putStatus = res.StatusCode
		_, _ = io.ReadAll(res.Body)
	})
	waitInFlight(t, e, uid, 60)

	// 1. 預檢不加計 inFlight：dev2 建立 50 bytes 的 snapshot 仍回 201，但 PUT 階段必須被配額預留擋下（60 + 50 > 100）
	overContent := strings.Repeat("c", 50)
	dev2.do("POST", "/games/"+g2+"/snapshots", dev2.snapshotBody(g2, map[string]files{"save": {"f": overContent}})).want(201)
	dev2.put(overContent).want(403, "quota_exceeded")

	// 2. dev2 建立剛好可容納的 40 bytes snapshot（60 + 40 = 100），即使 dev1 正同時完成也不會重複計費誤回 403
	fitContent := strings.Repeat("b", 40)
	created := dev2.do("POST", "/games/"+g2+"/snapshots", dev2.snapshotBody(g2, map[string]files{"save": {"f": fitContent}})).want(201)
	close(pr.proceed)
	wg.Wait()
	if putErr != nil || putStatus != 204 {
		t.Fatalf("dev1 upload failed: status=%d err=%v", putStatus, putErr)
	}

	dev2.put(fitContent).want(204)
	dev2.do("POST", "/snapshots/"+created.str("snapshotId")+"/complete", nil).want(200)
	wantStorageQuota(t, dev2.do("GET", "/storage", nil).want(200), int64Ptr(100), 100, 100)
}

func TestQuotaReleaseDoesNotDropNewerSameHashReservation(t *testing.T) {
	u := &userQuotaState{inFlight: map[string]int64{}, holders: map[string]*quotaReservation{}}
	first := &quotaReservation{user: u, hash: "aa"}
	u.inFlight["aa"] = 80
	u.holders["aa"] = first
	second := &quotaReservation{user: u, hash: "aa"}
	u.inFlight["aa"] = 60
	u.holders["aa"] = second

	var nilRes *quotaReservation
	nilRes.release()
	first.release()
	first.release()
	if got := u.inFlight["aa"]; got != 60 {
		t.Fatalf("newer same-hash reservation lost: inFlight=%d, want 60", got)
	}
	second.release()
	second.release()
	if _, ok := u.inFlight["aa"]; ok {
		t.Fatal("second reservation was not released")
	}
}

func TestQuotaSameHashRetryKeepsReservationAfterUnlock(t *testing.T) {
	e := newEnv(t)
	ctx := context.Background()
	e.user("alice")
	e.user("bob")
	if _, err := e.SetUserQuota(ctx, "alice", 100); err != nil {
		t.Fatal(err)
	}
	if _, err := e.SetUserQuota(ctx, "bob", 100); err != nil {
		t.Fatal(err)
	}
	alice := e.userID("alice")
	bob := e.userID("bob")
	hash := strings.Repeat("ab", 32)
	k := blobstore.Key{User: alice, Hash: hash}

	unlock, ok := e.blobs.TryLock(k)
	if !ok {
		t.Fatal("first TryLock failed")
	}
	first, err := e.reserveBlobQuota(ctx, k, 80)
	if err != nil {
		unlock()
		t.Fatal(err)
	}
	if got := e.quota.inFlightBytes(alice); got != 80 {
		first.release()
		unlock()
		t.Fatalf("first inFlight=%d, want 80", got)
	}

	// 對齊 putBlob 結束順序：先放開 TryLock，同 hash 重試即可建立新預留，舊預留稍後才 release。
	unlock()
	unlockRetry, ok := e.blobs.TryLock(k)
	if !ok {
		first.release()
		t.Fatal("same-hash retry could not TryLock after unlock")
	}
	second, err := e.reserveBlobQuota(ctx, k, 80)
	if err != nil {
		unlockRetry()
		first.release()
		t.Fatal(err)
	}
	first.release()
	if got := e.quota.inFlightBytes(alice); got != 80 {
		second.release()
		unlockRetry()
		t.Fatalf("old release dropped retry reservation: inFlight=%d, want 80", got)
	}

	kb := blobstore.Key{User: bob, Hash: hash}
	unlockBob, ok := e.blobs.TryLock(kb)
	if !ok {
		second.release()
		unlockRetry()
		t.Fatal("bob TryLock failed")
	}
	bobRes, err := e.reserveBlobQuota(ctx, kb, 50)
	if err != nil {
		unlockBob()
		second.release()
		unlockRetry()
		t.Fatal(err)
	}
	if got := e.quota.inFlightBytes(bob); got != 50 {
		t.Fatalf("bob inFlight=%d, want 50", got)
	}
	if got := e.quota.inFlightBytes(alice); got != 80 {
		t.Fatalf("alice inFlight changed to %d", got)
	}

	c := e.login("alice", "pc")
	c.put(strings.Repeat("k", 30)).want(403, "quota_exceeded")

	second.release()
	unlockRetry()
	bobRes.release()
	unlockBob()
	if got := e.quota.inFlightBytes(alice); got != 0 {
		t.Fatalf("alice inFlight=%d, want 0", got)
	}
	if got := e.quota.inFlightBytes(bob); got != 0 {
		t.Fatalf("bob inFlight=%d, want 0", got)
	}
}
