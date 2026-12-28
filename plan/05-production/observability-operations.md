# 觀測性與營運

日常操作見 [NAS 管理員操作指南](../../docs/nas-operator-guide.md)；環境變數、告警、指標與稽核事件的完整定義見 [NAS 監控](../../docs/nas-monitoring.md)。

## Logs

JSON structured logs：

```text
timestamp
level
request_id
user_id
device_id
route
status
duration_ms
error_code
```

不記錄：

- access token。
- refresh token。
- password。
- 使用者完整本機絕對路徑。

## Metrics

server 已提供 Prometheus 文字格式的 `GET /metrics`。預設停用，設定 `METRICS_ADDR` 後才在獨立的內網埠監聽，不經 Caddy 對外。主要指標如下（其餘空間與巡檢時間／數量指標見 [NAS 監控](../../docs/nas-monitoring.md#內網維運指標prometheus-text-format)）：

```text
api_request_total
api_error_total
blob_upload_bytes_total
blob_download_bytes_total
snapshot_created_total
snapshot_deleted_total
snapshot_conflict_total
sync_job_failed_total
storage_used_bytes
storage_free_bytes
storage_total_bytes
storage_available
db_query_duration_ms
integrity_check_runs_total
integrity_check_last_timestamp_seconds
integrity_check_last_duration_seconds
integrity_check_last_checked_blobs
integrity_check_last_bad_blobs
alert_webhook_total
```

## 告警

設定 `ALERT_WEBHOOK_URL` 後，儲存區異常、空間不足與巡檢發現損壞或無法讀取的 blob 時，會送出 HTTPS Webhook。預設停用。API 本身停止時無法自行告警，需由外部監看 `/api/v1/health/ready`。

## Health Checks

```http
GET /api/v1/health
GET /api/v1/health/ready
```

`/api/v1/health/ready` 要檢查：

- DB。
- Blob 目錄是原本的儲存區且可寫入。

結果快取數秒，避免公開端點被用來大量觸發磁碟寫入。

## Cleanup Workers

每小時執行一次：

- 24 小時沒有上傳活動的 pending snapshot 標記為 failed 並清除。
- 過期的上傳暫存檔。
- retention（每日一版會隨時間過期，不能只在上傳時計算）。
- 超過寬限期的 snapshot、遊戲與無引用 blob。

儲存區檢查失敗時不執行 blob 清理。

## 完整性檢查與缺檔補傳

server 預設每 24 小時在背景執行一次 SHA-256 巡檢（`INTEGRITY_CHECK_INTERVAL`），標記規則與下述 `verify --checksum` 相同。

`savehub-api verify [--checksum]`（`--checksum` 會重算 SHA-256）比對資料庫與磁碟，把缺少、大小不符或 hash 損壞的 blob 標記為遺失（`blobs.missing`），有問題 blob 時 exit code 非零。**它只標記問題，不會自行還原檔案位元。** 若管理者已從備份救回先前因 checksum 損壞而被標記的檔案，可再執行 `verify --checksum` 清除標記；client 成功補傳同一 hash 時，server 也會清除遺失標記。

注意：`verify` 在檢查前**會先執行 `Migrate`** 並檢查 `.savehub-storage` 與 DB `storage_id` 是否相符，因此必須使用與預計運行的服務相同版本的 image，並建議以一次性容器執行（`docker compose -f deploy/compose.yaml run --rm savehub-api savehub-api verify --checksum`），不要用較新版本 image 對準備降版回退的 DB 執行。詳見[部署規劃](deployment.md)的「完整性驗證與一次性容器」章節。

`Game.hasMissingBlobs` 代表目前最新版引用了遺失的 blob（尚無最新版時為 false）。舊版 server 未提供此欄位時，client 以 `false` 處理，原本的上傳、下載與還原照常可用，但不會由這個旗標觸發缺檔修復。

### 可補傳的前提與限制（身份、範圍、同內容）

blob 以 SHA-256 hash 去重共用。client 重新上傳缺少的 hash 後，**所有引用同一 hash 的既有 snapshot（含目前最新版）立即恢復可讀，不需要發布新版本或呼叫 complete**。這消除了「內容相同的修復版本」在多台裝置同時補傳時，後 complete 者因 base 不等於新 latest 而被 server 誤判為衝突的問題，也不占用 snapshot 保留版數或動到本機 pending／base。

所有補傳來源都受到三層限制：

- **身份**：使用已登入使用者的 token（server 以 `user_id` 隔離 blob），以及這台裝置自己的綁定。Rust 的 `bound()` 只接受 server 上綁定於本 `device_id` 且路徑與本機記錄一致的目標；Android `Scanner` 核對 SAF binding 的 root、hint、文件 id 與目標類型。絕不用 server 的 `localPathHint` 或遠端 manifest 路徑去開啟本機其他檔案；實際讀取路徑一律來自本機掃描項目。切換帳號或登入狀態時清除記憶體中的補傳嘗試快取，不跨身份沿用。
- **觸及範圍**：只處理這台裝置已綁定的同步目標，且只挑目前 include / exclude 規則允許的路徑。未綁定目標、被排除路徑、`.savehub` 等完全不讀來補傳；也不建立或 complete snapshot，因此被篩選排除的遠端項目永遠留在原 manifest 中，不會被誤刪或覆寫。
- **同內容**：只對「在最新版 manifest 中出現的路徑」上傳「本機該路徑檔案 hash 與 size 都相同」的內容。本機已有新進度（hash 不同）、同名不同檔或找不到的檔案一律不上傳。上傳過程中 server 仍會驗證整檔 SHA-256，本機檔案若在上傳期間改變（`LocalChanged` 或 `blob_hash_mismatch`）就中止該 blob 補傳，不會把不同內容寫進遺失的 hash 下。

若本機找不到足夠的相同內容、缺檔位於未綁定／已排除／已移除的目標，或存在未解決衝突（自動補傳只在 `UpToDate` 觸發），client 無法保證補齊；此時**明確提示使用者**，由持有完整檔案且已綁定路徑的其他裝置同步補傳，或由管理者從備份還原 blob，不可靜默重試或建立版本。

server 仍保留 `createSnapshot` 對「相同內容但提交目標有缺檔」回 201 修復版本、`complete` 以原 latest 為 base 的相容能力（供一般上傳與舊 client 使用），並在 `complete` 時照常檢查 `missingBlobHashes`。本系統 client 的**正常使用者上傳**維持 `create → 上傳 missingBlobHashes → complete` 不變，純缺檔補傳則統一走下面的按 hash 流程。

### Rust 核心（Windows 與 Linux CLI／`savehubd`）

Windows 與 Linux（`savehub watch`／`savehubd`）輪詢的 marker 除了 `latest.id`、`configVersion`、`openConflictCount`（及封存狀態），也包含 `hasMissingBlobs`，因此即使最新版 id 未變，缺檔旗標出現或消失都會觸發一次同步。

當三方比對為 `UpToDate`（本機無新進度、非衝突或只還原狀態）且 `hasMissingBlobs` 為 true 時：

1. 重新向 server 取得該 `latest.id` 的 manifest，挑出符合上述身份、範圍與同內容條件的候選本機檔案（依 hash 去重）。
2. 逐一呼叫既有 `Api::upload` 按 hash 補傳：它先 `HEAD /blobs/{hash}`，已存在（200）直接略過，缺檔（404）才分段 `PUT`（單段固定 1 MiB，不超過 server `maxUploadBytes` 下限）。**全程不呼叫 createSnapshot、complete 或 fail，也不寫入本機 pending／base。**
3. 完成後重新讀取 `GET /games/{id}`：若 `hasMissingBlobs` 已變 false，清除該遊戲的補傳嘗試記錄並回 `Synced`；若仍為 true：
   - 遇到過 409 `upload_in_progress` 表示其他裝置正在傳同一 blob，回 `MissingBlobs`（不計入同步失敗退避，也不記入略過快取，方便稍後手動再查），不當作錯誤或衝突。
   - 其餘無法補齊情況回 `MissingBlobs`，並在記憶體記下 `(latest.id, local token, configVersion)`；同一版本、設定與本機內容尚未變化且旗標仍為 true 時，下次 `step` 直接回提示而**不再重發整批 HEAD**，避免每 10 分鐘完整掃描都對數萬檔案發 HEAD。一旦旗標變 false（其他裝置補齊），下一次輪詢即因 marker 改變而同步並回到 `Synced`。

`missingBlobs` 狀態在 Windows 顯示明確原因與「重新檢查並補傳」手動按鈕。按鈕會在取得同一遊戲鎖之後才讓 force 生效，並把 force 傳到 `skip_cached_repair`，因此即使背景剛重填快取也會重新讀取遊戲旗標並重試補傳；旗標已清除則回到已同步。背景輪詢與完整掃描呼叫時 force 維持 false，仍保留防重試：若版本、設定與本機內容都未變，且先前已確認這台裝置無法補齊，則不再重發整批 HEAD。Linux CLI 端共用同一套核心流程：單次 `savehub sync` 會在保有相同內容時直接補傳，`watch`／`savehubd` 遇到 `MissingBlobs` 則僅提示一次以避免洗版。補傳本身永不推進 `latest`、不改 base，也不產生衝突；只還原未上傳（held）、排除規則與 UpToDate 保護維持不變。

### Android（維持手動同步）

Android 不做背景或自動補傳，也不因旗標自動重試：

- `Game` 快取 `hasMissingBlobs`（Room 3 → 4 migration 預設 `0`，解析時舊 server 缺欄位回 `false`）。遊戲詳細頁在旗標為 true 時顯示說明與手動「補傳遺失的存檔」按鈕。
- 使用者按下後只做上述按 hash 補傳（先確認最新版 id 未變、`manifestFor` 驗證 `gameId` 與 completed 狀態），**完全不呼叫 create / complete / fail，也不改 `UploadState`（base、operation、digest 全保留）**。
- `upload_in_progress` 記為其他裝置進行中，`blob_hash_mismatch` 停止本次並提示存檔已變更；完成後重新讀取遊戲狀態並把結果顯示在訊息區：已補齊則提示恢復完整；仍未補齊則明確指出可能位於未綁定、已排除路徑、本機內容不同或其他裝置上傳中，畫面不會自動連續重送。

## Audit Log

以結構化 log 記錄（不另建資料表），完整事件見 [NAS 監控](../../docs/nas-monitoring.md#結構化稽核日誌audit-log)：

- login。
- device register / revoke。
- snapshot create / delete。
- conflict resolve。
- 儲存空間不足、儲存區異常、巡檢結果。
- 帳號建立、密碼重設、配額變更。
- 遊戲封存與匯出。
- 遊戲清單投稿、審核與匯入。

## Client Diagnostics

Client 可匯出診斷包：

- app version。
- platform。
- 每款遊戲的同步狀態與最近的錯誤資訊。
- 不包含 token、真實存檔內容、遊戲名稱、伺服器位址與完整本機路徑。

目前各端現況（靜態盤點）：

- **Windows GUI**：已實作，匯出脫敏後的錯誤訊息（替換存檔路徑、使用者目錄與伺服器主機）、同步狀態與遊戲／快照識別碼。
- **Android**：已實作，由使用者預覽後自選位置儲存，採更嚴格的白名單輸出（只含已知錯誤代碼或例外行號、以清單序號取代遊戲名稱，不含任何識別碼或錯誤訊息原文）。
- **Linux CLI**：原始碼已實作 `savehub diagnostics`（介面見 [Linux 客戶端計劃](../03-platforms/client-linux.md#診斷匯出)，驗收尚未執行）。輸出只含白名單欄位與布林旗標：不讀金鑰圈或 token 檔，`loginState` 固定為 `unknown`；CLI 沒有跨行程保存的 `lastError`，也不含 `savehubd` 執行期記憶體狀態，因此不含上方通則所稱的「最近的錯誤資訊」原文，也不含遊戲名稱、識別碼、伺服器位址、路徑或存檔內容。
