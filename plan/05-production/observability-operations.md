# 觀測性與營運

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

後期再加入，MVP 先以 log 與 `GET /storage` 觀察：

```text
api_request_total
api_error_total
blob_upload_bytes_total
blob_download_bytes_total
snapshot_created_total
snapshot_conflict_total
sync_job_failed_total
storage_used_bytes
db_query_duration_ms
```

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

`savehub-api verify [--checksum]` 比對資料庫與磁碟，把缺少、大小不符或 hash 損壞的 blob 標記為遺失（`blobs.missing`）。**它只標記問題，不會自行還原檔案位元。** 若管理者已從備份救回先前因 checksum 損壞而被標記的檔案，可再執行 `verify --checksum` 清除標記；client 成功補傳同一 hash 時，server 也會清除遺失標記。

`Game.hasMissingBlobs` 代表目前最新版引用了遺失的 blob（尚無最新版時為 false）。舊版 server 未提供此欄位時，client 以 `false` 處理，原本的上傳、下載與還原照常可用，但不會由這個旗標觸發缺檔修復。

### 可補傳的前提

blob 以 SHA-256 hash 去重共用。client 重新上傳缺少的 hash 後，所有引用同一 hash 的 snapshot 立即可讀；**只有 client 真正持有相同 hash 內容的檔案時才能補傳**。所有補傳來源都限制在：

- 這台裝置已綁定的同步目標（不以 server 的 `localPathHint` 推定或開啟未綁定路徑）。
- 目前 include / exclude 規則涵蓋、且重新掃描與 hash 驗證通過的本機檔案；被排除的路徑既不讀來上傳，也不因修復從遠端清單被刪除。

若本機找不到相同內容、缺檔位於未綁定或已移除的目標，或本機仍有未同步的新進度／未解決衝突，client 無法保證修復；此時**明確提示使用者**，由持有完整檔案且已綁定路徑的其他裝置同步補傳，或由管理者從備份還原 blob，不可靜默重試或反覆建立版本。

### Rust 核心與 Windows（自動同步）

Windows 每 60 秒輪詢的 marker 除了 `latest.id`、`configVersion`、`openConflictCount`，也包含 `hasMissingBlobs`，因此即使最新版 id 未變，缺檔旗標出現或消失都會觸發一次同步。

當三方比對為 `UpToDate`（本機無新進度、非衝突或只還原狀態）且 `hasMissingBlobs` 為 true 時：

1. 重新向 server 取得最新版 manifest，檢查本機掃描清單是否在所有已綁定目標上與**遠端完整清單**完全相同（路徑與 hash 逐一相同）：
   - **完全相同**：用既有 `POST /games/{id}/snapshots` 建立修復版本。新 server 對「內容相同但所提交目標有缺檔」回 201 與 `missingBlobHashes`，client 上傳這些缺少的 blob 後呼叫 `complete`；server 以原最新版作為該版本的 `baseSnapshotId`，內容相同而補齊 blob。若建立期間或補傳後發現本機無法提供清單中的全部缺檔，client 呼叫 `/fail` 放棄這個未完成 snapshot，**絕不 complete 也不寫入本機 pending**，直接回報缺檔狀態。
   - **回 200 `completed` 但旗標仍為 true**：表示遺失 blob 只在這台裝置未提交的目標。server 不建立新版本，client 也不呼叫 complete 或重試，直接顯示 `missingBlobs` 提示。
2. **清單不完全相同**（常見情況：遠端有本機目前篩選規則排除的檔案，若提交本機清單並 complete 會把那些遠端檔案從最新版移除）：不建立或完成任何 snapshot，改為對遠端完整清單中「已綁定、符合篩選、本機有相同 hash 與大小」的檔案逐一按 hash 檢查並補傳 blob（分段上限用 server 下限 1 MiB，既有 blob 由 HEAD 直接略過），完成後重新讀取 `GET /games/{id}` 旗標確認結果。
3. 一般 `Upload` / `Conflict` 路徑若仍缺少本機沒有的 `missingBlobHashes`，也會先 fail 該次 pending snapshot 並回報錯誤，不再以 complete 反覆失敗。

`missingBlobs` 狀態在 Windows 顯示明確原因與「重新檢查並補傳」手動按鈕，不算傳輸失敗退避。因為無法修復時不推進 `latest`、不建立新版本，且輪詢 marker 未再改變，自動同步不會陷入補傳迴圈；只有旗標或版本再次變化、本機檔案變動或定期完整掃描時才重新檢查。

### Android（維持手動同步）

Android 不做背景或自動補傳，也不因旗標自動重試：

- `Game` 快取 `hasMissingBlobs`（Room 3 → 4 migration 預設 `0`，解析時舊 server 缺欄位回 `false`）。遊戲詳細頁在旗標為 true 時顯示說明與手動「補傳遺失的存檔」按鈕。
- 使用者按下後走與上述相同的兩條路徑（完整清單一致才允許 201 → 上傳 `missingBlobHashes` → complete；有篩選排除的遠端項目時改走按 hash 直接補傳，不建立版本）。上傳中本機內容改變或仍有本機提供不了的缺檔時，以 `/fail` 放棄修復 snapshot 並保留原同步基準；只有成功 complete 且沒有其他未完成上傳操作時才更新本機基準。
- 完成後重新讀取遊戲狀態並把結果顯示在訊息區：已補齊則提示恢復完整；仍未補齊則明確指出可能位於未綁定、已排除路徑或本機內容不同，提示由其他裝置或備份處理，畫面不會自動連續重送。

## Audit Log

以結構化 log 記錄（不另建資料表）：

- login。
- device register / revoke。
- snapshot create / delete。
- conflict resolve。
- 儲存空間不足。

## Client Diagnostics

Client 可匯出診斷包：

- app version。
- platform。
- 每款遊戲的同步狀態與最近的錯誤訊息。
- 不包含 token、真實存檔內容、遊戲名稱、伺服器位址與完整本機路徑。
