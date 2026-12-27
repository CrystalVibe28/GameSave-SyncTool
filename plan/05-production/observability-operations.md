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

## 完整性檢查

`savehub-api verify` 比對資料庫與磁碟（`--checksum` 會重算 SHA-256）。缺少或損壞的 blob 會在 DB 標記為遺失（`missing`），任何仍持有相同檔案的 client 下次同步時會自動補傳；有問題 blob 時 exit code 非零。

注意：`verify` 在檢查前**會先執行 `Migrate`** 並檢查 `.savehub-storage` 與 DB `storage_id` 是否相符，因此必須使用與預計運行的服務相同版本的 image，並建議以一次性容器執行（`docker compose -f deploy/compose.yaml run --rm savehub-api verify --checksum`），不要用較新版本 image 對準備降版回退的 DB 執行。詳見[部署規劃](deployment.md#完整性驗證與一次性容器verify-會先-migrate)。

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
