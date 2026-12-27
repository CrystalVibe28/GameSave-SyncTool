# 使用者儲存配額（Storage Quota）

本文件說明 SaveHub Phase 6 的使用者儲存配額設計、計費口徑、本機管理命令、API 行為與邊界保護機制。

## 設計目標

- **預設無限制**：資料庫欄位 `users.quota_bytes` 預設為 `NULL`，既有帳號與新建帳號在未設定前均不受配額限制。
- **使用者隔離**：每位使用者的配額上限、去重用量、並發上傳預留鎖皆互相獨立，不跨使用者去重，也不互相影響或阻塞。
- **與實體磁碟空間分離**：配額屬帳號政策上限，超額回傳 `403 Forbidden`（錯誤碼 `quota_exceeded`，client 不應自動重試）；NAS 實體磁碟空間不足仍維持 `507 Insufficient Storage`（`storage_full`）。
- **單一實例假設**：沿用伺服端單一 API 實例模型，以程序內 per-user 鎖與 PostgreSQL `users FOR NO KEY UPDATE` 共同保證並行一致，且嚴格遵守「先取記憶體鎖、再取 DB 連線」的鎖序，避免小連線池下與資料庫互等。

## 資料庫遷移

- 獨立遷移檔：`server/internal/server/migrations/0014_storage_quota.sql`
- 內容：於 `users` 表新增 `quota_bytes bigint CHECK (quota_bytes IS NULL OR quota_bytes >= 0)`。
  - `NULL`：無限制。
  - `>= 0`：該使用者允許的最大去重儲存容量（bytes）；`0` 代表不允許新增任何非零位元組的新 blob（空檔 0 bytes 仍允許）。

## 容量計算口徑

### 每人實際去重容量（含寬限期版本）

每位使用者的配額用量 `quotaUsedBytes` 定義為：

```sql
SELECT coalesce(sum(size), 0)::bigint FROM blobs WHERE user_id = $1
```

計入範圍與原則：

1. **單一使用者去重**：`blobs` 主鍵為 `(user_id, hash)`。同一使用者在不同檔案、不同版本或不同遊戲間共用相同 SHA-256 內容時只計一次；不同使用者即使上傳相同內容，仍各自計費與存放。
2. **包含所有寬限期資料**：
   - 目前最新版、歷史版本、釘選版本、未解決衝突版本與進行中 `pending` snapshot 引用的 blob。
   - **軟刪除遊戲**與**保留策略淘汰（`trashed`）snapshot** 在 `PURGE_GRACE_DAYS`（預設 7 天）寬限期內所引用的 blob。
   - 失去所有 snapshot 引用後、尚未超過 `PURGE_GRACE_DAYS` 寬限期而尚未被清理的無引用 blob（`unreferenced_since` 尚未到期）。
3. **包含待修復的 `missing = true` 記錄**：磁碟遺失或 `verify` 偵測損壞後標記為 `missing = true` 的 blob 仍保留於 `blobs` 表中，因此持續計入 `quotaUsedBytes`，直到由裝置補傳修復，或因不再被引用並經清理刪除該資料列。
4. **未提交部分檔受配額保護**：`GET /api/v1/storage` 的 `quotaUsedBytes` 僅統計已入庫 `blobs`（即使儲存區暫時 `unavailable` 仍可由 PostgreSQL 回報）；實際上傳預留（`reserveBlobQuota`）時會額外計入同一使用者於 `.tmp/` 下其他 hash 的 `.part` 檔案實際額外大小（若該 hash 已登記於 `blobs`，例如正在修復 `missing = true` 的檔案，僅計 `max(0, part - 已登記大小)`，避免重複計費；進行中者取預留量與額外 `.part` 大小的較大值），確保即使多次中斷或重啟後，`.tmp/` 與 `blobs` 總磁碟用量也不會突破配額。若因舊的閒置部分檔造成超額，系統會先以 `TryLock` 僅清除實際產生額外佔用的閒置部分檔再重算，既避免殘檔鎖死正常上傳，也不會誤刪修復中的部分檔。

### `GET /api/v1/storage` 欄位對照

| 欄位 | 型別 | 說明 |
| --- | --- | --- |
| `status` | `ok \| low_space \| unavailable` | NAS 磁碟與掛載狀態（維持既有語意，不因配額而改動） |
| `usedBytes` | `int64` | 目前使用者的**健康可用** blob 去重總大小（`WHERE user_id = $1 AND NOT missing`） |
| `quotaUsedBytes` | `int64` | 目前使用者**計入配額**的實際去重容量（`WHERE user_id = $1`，含寬限期版本與待修復 `missing` 記錄） |
| `quotaBytes` | `int64 \| null` | 目前使用者的儲存配額上限（bytes）；無限制時為 `null` |
| `freeBytes` | `int64` | NAS 剩餘可用空間（`unavailable` 時為 `0`） |
| `totalBytes` | `int64` | NAS 總空間（`unavailable` 時為 `0`） |

當儲存區為 `unavailable` 時，`quotaBytes` 與 `quotaUsedBytes` 仍由 PostgreSQL 正常回傳。

## 本機管理命令

管理命令僅於 NAS 本機透過 `savehub-api` 執行（不開放 HTTP 端點），並寫入結構化 audit log（`user_quota_updated` / `user_quota_cleared`）：

```bash
# 查詢使用者目前配額與計入配額用量
savehub-api user quota <名稱>

# 設定使用者儲存配額（支援純 bytes，以及 B、K/KiB、M/MiB、G/GiB、T/TiB、KB、MB、GB、TB）
savehub-api user set-quota <名稱> <大小>

# 解除使用者儲存配額（恢復為無限制 NULL）
savehub-api user clear-quota <名稱>
```

Docker Compose 操作範例：

```bash
docker compose -f deploy/compose.yaml exec savehub-api savehub-api user set-quota alice 10GiB
docker compose -f deploy/compose.yaml exec savehub-api savehub-api user quota alice
docker compose -f deploy/compose.yaml exec savehub-api savehub-api user clear-quota alice
```

注意事項：

- `<名稱>` 比對不分大小寫（與 `user reset-password` 一致）。
- 單位說明：`KiB`/`MiB`/`GiB`/`TiB`（或 `K`/`M`/`G`/`T`）為 1024 進位；`KB`/`MB`/`GB`/`TB` 為 1000 進位；不接受負數、小數或溢位數值。
- 允許將配額調降為低於目前 `quotaUsedBytes`：系統**不會**自動刪除既有資料，但會阻止後續新增容量，直到使用者刪除遊戲／降低保留版數並待清理釋放，或管理員調高／解除配額。

## 配額檢查與邊界保證

### 1. Snapshot 預檢（`POST /api/v1/games/{gameId}/snapshots`）

- 交易內建立 `pending` snapshot 前，統計本次 manifest 中所有去重後的 `hash` 並比對 `blobs` 表，計算真正新增的位元組數（已存在或 `missing = true` 待修復且大小未增加者不重複扣算）。
- 預檢僅依交易內一致的已入庫 `quotaUsedBytes` 檢查（`quotaUsedBytes + needed > quotaBytes`），不加計可能過期的記憶體 `inFlight` 也不取得 per-user 配額鎖，既杜絕連線池互等，也避免其他並發上傳於等待遊戲鎖期間完成而被重複計費誤回 `403`；並發上傳的實際配額上限由 `PUT /api/v1/blobs/{hash}` 的預留與提交複驗嚴格把關。
- 若超額則立即回傳 `403 quota_exceeded`，**不建立 `pending` snapshot**，也不會提前修改既有的 `pending` 狀態或 `blobs.unreferenced_since`，避免產生殘留資料與半套已上傳檔案。
- 若新增容量為 `0`（例如內容完全去重、發布歷史版本、解決衝突、或僅修復既有的 `missing` blob），即使已達上限或高於上限仍放行。

### 2. 並行上傳與分段上傳（`PUT /api/v1/blobs/{hash}`）

- **寫前預留與部分檔控管（`reserveBlobQuota`）**：
  - 於持有 `s.blobs.TryLock(k)` 後，鎖定該使用者的程序內 `quotaTracker` 狀態，查詢 DB 配額與 `quotaUsedBytes`，並加計同一使用者**其他 hash** 的暫時額外佔用：對 `.tmp/` 中各 `.part` 先扣除 `blobs` 已登記大小（`max(0, part - 已登記大小)`，避免修復 `missing` blob 時與 `quotaUsedBytes` 重複計費），進行中的 hash 再取「預留量與額外 `.part` 大小」的較大值（避免重複扣算），其餘閒置 `.part` 計入額外大小（重啟後同樣生效）。
  - 若因閒置 `.part` 造成超額且扣除後可容納此次上傳，會先以 `EvictIdlePartialHashes`（逐一 `TryLock`）僅清除實際產生額外佔用的閒置部分檔再重算；正在上傳中（持有 `TryLock`）的其他 hash 與已涵蓋於 `blobs` 的修復部分檔皆不會被誤清。
  - 分段上傳每一段皆以同一個完整 `total` 評估且排除自身 `hash`，不會因多段傳輸而重複扣算；若第一段即宣告超額，在寫入任何暫存資料前即回 `403 quota_exceeded`。
  - 若分段中途因其他檔案先提交或管理員調降配額導致後續分段超額，回傳 `403 quota_exceeded` 並立即呼叫 `s.blobs.Discard(k)`（先驗證儲存區掛載）清除 `.part`、`.state` 與 `.state.new`，避免殘留。
- **傳輸續期與落盤前待刪意圖**：
  - 保留 `uploadBody`（`slowReader`）於大檔傳輸期間定期續期等待中的 `pending` snapshot。
  - 最後一段在呼叫 `s.blobs.Append` 改名落盤前先寫入 `blob_deletions` 待刪記錄，確保崩潰或寫庫失敗時已落盤檔案仍可由清理任務安全回收。
- **原子提交複驗（`commitBlobWithQuota`）**：
  - 檔案通過 SHA-256 驗證並改名落盤後，在同一把 per-user 鎖內開啟交易並以 `SELECT quota_bytes FROM users WHERE id = $1 FOR NO KEY UPDATE` 鎖定該使用者列（避免與建立 snapshot 的外鍵鎖互擋），重新計算 `quotaUsedBytes` 與 `delta` 後，於同一交易內原子寫入 `blobs`（重設 `missing = false` 與 `unreferenced_since = NULL`）並清除 `blob_deletions`，最後在解鎖前釋放該 hash 的進行中預留。
  - 藉此消除「已入庫但未釋放預留造成重複扣算」與「已釋放預留但未入庫造成並發超額」兩種競態視窗。
  - 若上傳途中管理員將配額調降導致提交複驗失敗，交易回滾後確保 `blob_deletions` 已有記錄並交由 `purgeBlobDeletionLocked` 依掛載保護安全刪檔；若刪檔當下儲存區異常，待刪記錄會保留，待掛載恢復後由清理任務（`drainBlobDeletions`）自動回收，不殘留無主孤兒檔也不損壞既有資料。

### 3. 中斷與錯誤釋放

- 請求結束時透過 `defer quotaRes.release()` 保證釋放記憶體進行中預留：不論客戶端中途斷線（`io.ErrUnexpectedEOF`）、`400 blob_hash_mismatch`、`409 upload_offset_mismatch`、`503 storage_unavailable` 或 `507 storage_full`，都不會造成配額預留外洩。
- 中斷後遺留於 `.tmp/` 的 `.part` 仍受配額控管，且後續正常上傳需要空間時會自動回收閒置部分檔，不會因單次斷線鎖死配額至 24 小時清理週期。

### 4. 遺失檔案修復（`missing = true`）

- 既有 `blobs` 列（`missing = true`）的原大小已包含在 `quotaUsedBytes` 中，因此補傳相同大小的修復請求其 `delta = 0`。
- 即使使用者已達配額上限，或管理員曾將配額調降低於目前用量，仍可透過一般同步或分段上傳完成修復，不會遭到誤擋或重複扣算；同時在修復完成前也無法藉由 `missing = true` 繞過配額偷塞其他新檔案。

### 5. 清理釋放

刪除遊戲、調降保留版數或版本淘汰不會立即釋放配額，要依序經過兩段寬限期，各為一個 `PURGE_GRACE_DAYS`（預設 7 天）：

1. **版本寬限期**：遊戲或 snapshot 先標記 `deleted_at`，期滿後由清理任務（`Cleanup`）永久刪除。這段期間仍可救回，也仍引用其 blob。
2. **blob 寬限期**：清理任務發現 blob 已沒有任何 snapshot 引用時，才標記 `unreferenced_since` 並重新起算；期滿且仍無引用，才由 `collectBlobs` -> `removeBlob` 刪除 `blobs` 資料列與檔案。

- `quotaUsedBytes` 在第二段結束、`blobs` 資料列刪除後才下降，因此預設約需 14 天（清理每小時執行一次）。仍被其他版本引用的 blob 不會釋放。
- `missing = true` 且失去所有引用的 blob 同樣要經過 blob 寬限期，才由 `removeBlob` 清除並釋放配額。

## 錯誤回應格式

```http
HTTP/1.1 403 Forbidden
Content-Type: application/json
```

```json
{
  "error": {
    "code": "quota_exceeded",
    "message": "已超過使用者儲存配額",
    "requestId": "3f0c2c9e-0a53-4f3e-9d0c-6d1d0f0f9a77"
  }
}
```
