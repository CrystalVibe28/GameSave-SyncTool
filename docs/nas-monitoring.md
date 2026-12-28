# NAS 定期完整性巡檢、告警、稽核與維運指標

本文件說明 SaveHub 伺服端在 NAS 部署環境下的定期完整性巡檢、可選 HTTPS Webhook 告警、結構化稽核日誌與內網維運指標設定方式與安全邊界。

## 環境變數總覽

以下皆為選填設定，在 `deploy/.env` 中設定並透過 `deploy/compose.yaml` 傳入 `savehub-api`：

| 環境變數 | 預設值 | 說明 |
| --- | --- | --- |
| `INTEGRITY_CHECK_INTERVAL` | `24h` | 背景 SHA-256 完整性巡檢週期。填 `0`、`0s`、`off`、`false` 或 `disabled` 可關閉；啟用時不可小於 `1m`。 |
| `ALERT_WEBHOOK_URL` | 空（停用） | NAS 告警 HTTPS Webhook 網址。唯有管理員明確設定才會啟用；僅接受 `https://` 且不可內嵌帳號密碼。 |
| `ALERT_WEBHOOK_TOKEN` | 空 | 選填，以 `Authorization: Bearer <token>` 隨 Webhook 送出。未設定 `ALERT_WEBHOOK_URL` 時不會生效。 |
| `ALERT_COOLDOWN` | `1h` | 同類告警成功送達後的去重冷卻時間，最小 `1m`。 |
| `ALERT_TIMEOUT` | `10s` | 單次 Webhook HTTP 請求逾時上限，範圍 `1s`–`1m`。 |
| `METRICS_ADDR` | 空（停用） | 內網維運指標監聽位址（例如 `:9090` 或 `127.0.0.1:9090`）。僅提供 `GET`/`HEAD /metrics`，不經由 Caddy 對外公開。 |

---

## 背景完整性巡檢（Checksum Patrol）

`savehub-api` 啟動服務後，若 `INTEGRITY_CHECK_INTERVAL` 未關閉，會依週期執行全量 SHA-256 巡檢（首次於一個完整週期後執行，避免容器重啟當下與啟動清理同時壓滿 NAS 磁碟 I/O）。

### 安全與並發保證

1. **不重疊執行**：
   - 使用固定間隔計時器（每次巡檢完成後才重置下一個週期），並加上程序內 `atomic` 互斥保護；若前一次尚未完成，重疊呼叫會直接略過。
2. **儲存區未掛載或標記異常時絕不大批誤標**：
   - 巡檢開始前先驗證 `$BLOB_DIR/.savehub-storage` 與資料庫 `instance.storage_id` 相符；不符時立即中止，不寫入任何 `missing = true`。
   - 巡檢途中若某個 blob 讀取或驗證失敗，在將該 blob 標記為 `missing = true` 之前，會立即重新檢查 `.savehub-storage` 與檔案權限（`fs.ErrPermission`）。一旦確認儲存區已卸載、標記不符或權限異常，立即中止整輪巡檢並發出 `storage_unavailable` 告警，絕不將剩餘檔案大批誤標為遺失。
3. **與上傳及清理互斥**：
   - 每個 blob 檢查前皆取得與上傳（`putBlob`）及清理（`removeBlob`、`CleanTemp`）共用的 `blobstore.TryLock(key)`。
   - 若目標 blob 正在上傳或清理中，巡檢直接略過該筆（計入 `skipped`），既不阻塞用戶上傳，也不會誤判。
   - 取得鎖後會重新查詢 `blobs` 資料表；若已被清理程序正常移除（`pgx.ErrNoRows`），直接略過且不視為損壞。
4. **修復與還原**：
   - 只有確認檔案不存在，或大小、SHA-256 不符時，才會標記 `missing = true`；下次仍持有該檔案的 client 同步時會依既有流程自動補傳。
   - 其他讀取錯誤（例如暫時的 `EIO`、NFS 逾時）代表狀態未知：不變更原有標記，計入 `unreadable` 並繼續檢查下一筆，整輪結果記為 `error`（若同時發現損壞則為 `damaged`），留待下次巡檢判定。
   - 若先前標記 `missing = true` 的 blob 經完整 SHA-256 驗證恢復正常，會自動清除 `missing` 標記。
   - 手動一次性檢查使用 `docker compose -f deploy/compose.yaml run --rm savehub-api savehub-api verify [--checksum]`（第一個 `savehub-api` 是 compose 服務，第二個是執行檔）。它遵守相同的標記規則；有 blob 損壞或讀取失敗時，檢查完其餘項目後以非零狀態結束。
5. **手動 `verify` 與線上服務分屬不同程序**：
   - 上述 `TryLock` 只在 API 程序內有效，擋不住另一個程序。因此 `verify` 逐筆讀取 `blobs` 資料列與其版本（PostgreSQL `xmin`），讀檔後只在版本未變時才寫入標記；讀檔期間若有補傳、巡檢或清理寫入該列，舊判定作廢並重新檢查，即使 `missing` 最後回到相同的值也一樣。
   - 資料列已被清理移除時直接略過，不計入檢查數。
   - 讀檔期間不持有資料庫連線、交易或鎖，因此可在服務運行時執行，不會阻塞上傳與清理。
   - 這只涵蓋 `verify`；仍僅支援單一 API 實例，不可讓多個 API 程序共用同一個 `BLOB_DIR`。

---

## 可選 NAS HTTPS Webhook 告警

告警功能預設完全關閉，唯有管理員明確設定 `ALERT_WEBHOOK_URL` 時才會啟用。

### 支援事件

| `event` | `severity` | 觸發條件 |
| --- | --- | --- |
| `storage_unavailable` | `critical` | 儲存區標記不符、未掛載、readiness 磁碟檢查失敗，或上傳、清理、巡檢期間偵測到儲存區異常 / 權限錯誤。 |
| `storage_low_space` | `warning` | 上傳遇到 `ErrNoSpace`，或背景巡檢檢查到可用空間低於 `MIN_FREE_BYTES`。 |
| `blob_corruption` | `critical` | 背景完整性巡檢完成後發現一筆以上遺失或 SHA-256 / 大小不符的 blob。 |
| `blob_unreadable` | `warning` | 背景完整性巡檢完成後有 blob 讀取失敗、無法判定是否損壞。 |

### Webhook Payload 格式

所有 Webhook 皆以 `POST` 送出 `Content-Type: application/json`，並僅攜帶固定摘要與數值統計：

```json
{
  "service": "savehub-api",
  "version": "0.0.1",
  "event": "blob_corruption",
  "severity": "critical",
  "timestamp": "2026-12-27T12:00:00Z",
  "summary": "背景完整性巡檢發現遺失或損壞的存檔區塊，持有相同檔案的裝置下次同步時將自動補傳",
  "details": {
    "checkedBlobs": 120,
    "badBlobs": 1,
    "newlyMarkedBlobs": 1,
    "skippedBlobs": 0
  }
}
```

### 去重、隔離與防洩漏設計

- **冷卻去重**：同一 `event` 在 `ALERT_COOLDOWN`（預設 `1h`）內只會成功送達一次，避免 NAS 磁碟異常時引發告警風暴；不同類型事件各自獨立計算冷卻。
- **失敗退避**：逾時、連線錯誤或非 2xx 回應不會占用整段冷卻，只退避 1 分鐘；之後同類事件再發生就會重新傳送。失敗的那一則**不會自動重送**：`storage_unavailable` 等會持續觸發的事件很快就會補上，但 `blob_corruption`、`blob_unreadable` 只在巡檢完成時觸發，要等下一輪巡檢。可用指標 `alert_webhook_total{result="failed"}` 監控傳送失敗。
- **非同步隔離與逾時**：Webhook 由獨立 HTTP client（TLS 1.2+、獨立連線池、禁止自動跳轉 3xx）在背景發送，受並發上限（2）與 `ALERT_TIMEOUT` 限制，絕不阻塞 API 請求、上傳或巡檢。
- **不洩漏敏感資訊**：
  - 啟動設定錯誤與執行期日誌皆不輸出 `ALERT_WEBHOOK_URL`、`ALERT_WEBHOOK_TOKEN`、主機名稱、查詢參數或遠端回應內文（錯誤一律歸類為 `timeout`、`tls_error`、`dns_error`、`network_error`、`unexpected_status` 等固定代碼）。
  - Webhook payload 不含本機／NAS 檔案路徑、使用者名稱、使用者 ID、遊戲名稱、存檔檔名或權杖；`details` 欄位亦限制僅能序列化數值與布林值。

---

## 結構化稽核日誌（Audit Log）

依據 `plan/05-production/observability-operations.md`，稽核事件以 JSON 結構化日誌輸出至 `stderr`（`msg: "audit"`，不另建資料表），且絕不記錄密碼、access/refresh token、Webhook 網址／權杖或本機絕對路徑：

| `event` | 觸發時機 | 主要欄位 |
| --- | --- | --- |
| `user_created` | `savehub-api user create` | `user_id` |
| `password_reset` | `savehub-api user reset-password` | `user_id` |
| `password_changed` | `POST /api/v1/auth/password` | `user_id`, `device_id` |
| `user_quota_updated`／`user_quota_cleared` | `savehub-api user set-quota`、`user clear-quota` | `user_id`, `quota_bytes`（僅 `updated`） |
| `game_catalog_submitted` | `POST /api/v1/game-catalog/submissions` | `user_id`, `device_id`, `submission_id` |
| `game_catalog_approved`／`game_catalog_rejected` | `savehub-api catalog approve`、`reject` | `submission_id`；`approved` 另有 `entry_id`, `outcome` |
| `game_catalog_imported` | `savehub-api catalog import` | `on_conflict`, `upstream_revision`, `inserted`, `updated`, `skipped` |
| `device_registered` | 新裝置首次登入建立裝置紀錄 | `user_id`, `device_id`, `platform` |
| `login` | `POST /api/v1/auth/login` | `user_id`, `device_id` |
| `device_revoked` | `DELETE /api/v1/devices/{deviceId}` | `user_id`, `device_id` |
| `game_deleted` | `DELETE /api/v1/games/{gameId}` | `user_id`, `device_id`, `game_id` |
| `game_archived`／`game_unarchived` | `POST /api/v1/games/{gameId}/archive`、`/unarchive`；狀態實際改變時才記錄。封存使上傳中的 snapshot 失敗時不另外記錄 `snapshot_failed`，也不計入 `sync_job_failed_total` | `user_id`, `device_id`, `game_id` |
| `snapshot_exported` | `GET /api/v1/snapshots/{snapshotId}/export` 完整傳送後 | `user_id`, `device_id`, `game_id`, `snapshot_id` |
| `snapshot_created` | `POST /api/v1/games/{gameId}/snapshots` 建立新 pending snapshot | `user_id`, `device_id`, `game_id`, `snapshot_id` |
| `snapshot_completed` | `POST /api/v1/snapshots/{snapshotId}/complete` | `user_id`, `device_id`, `game_id`, `snapshot_id` |
| `snapshot_published` | `POST /api/v1/snapshots/{snapshotId}/publish` | `user_id`, `device_id`, `game_id`, `snapshot_id`, `source_id` |
| `snapshot_failed` | `POST /api/v1/snapshots/{snapshotId}/fail` | `user_id`, `device_id`, `game_id`, `snapshot_id` |
| `snapshot_expired` | 背景清理將逾時 pending snapshot 標記為 failed | `count` |
| `snapshot_deleted` | 保留策略軟刪除（`stage: "trashed"`）或過寬限期硬刪除（`stage: "purged"`）；資料庫提交成功後才記錄 | `stage`, `reason`, `user_id`, `game_id`, `snapshot_id` |
| `conflict_created` | `complete` 偵測到 base 與最新版不符 | `user_id`, `device_id`, `game_id`, `conflict_id` |
| `conflict_resolved` | `POST /api/v1/conflicts/{conflictId}/resolve` | `user_id`, `device_id`, `conflict_id`, `resolution` |
| `storage_low_space` | 上傳空間不足或巡檢偵測低於保留空間 | `source`, `free_bytes`, `total_bytes`（上傳時附 `user_id`） |
| `storage_unavailable` | 儲存區標記異常、readiness 失敗或巡檢中止 | `source` |
| `integrity_check_completed` | 背景完整性巡檢完成 | `status`, `checked`, `bad`, `newly_marked`, `recovered`, `skipped`, `unreadable`, `duration_ms` |

---

## 內網維運指標（Prometheus Text Format）

設定 `METRICS_ADDR`（例如在 Docker 內網設 `:9090` 供同網路的 Prometheus / VictoriaMetrics 抓取，或在單機設 `127.0.0.1:9090`）後，服務會另外啟動獨立的 HTTP 監聽器提供 `GET /metrics`。

> **安全提醒**：`deploy/compose.yaml` 與 `deploy/Caddyfile` 預設不轉發也不對外開啟指標連接埠。請勿將 `METRICS_ADDR` 指向公開介面或加入 Caddy 公開路由。

### 提供的指標（不含任何個資或高基數標籤）

- **API 與傳輸**：
  - `api_request_total{route="..."}`（僅使用靜態路由樣板；未知路徑一律歸類為 `unmatched`）
  - `api_error_total{route="...",class="4xx|5xx"}`
  - `blob_upload_bytes_total`
  - `blob_download_bytes_total`（blob 下載與版本匯出實際送出的位元組；匯出以 ZIP 壓縮後計算）
- **Snapshot 與同步工作**：
  - `snapshot_created_total`
  - `snapshot_deleted_total{stage="trashed|purged"}`（移入寬限期／永久刪除；資料庫提交成功後才計數）
  - `snapshot_conflict_total`
  - `sync_job_failed_total`
- **儲存與資料庫**（抓取時以 10 秒快取更新，避免頻繁查詢 DB 或磁碟）：
  - `storage_used_bytes`
  - `storage_free_bytes`
  - `storage_total_bytes`
  - `storage_available`（`1` 正常 / `0` 異常）
  - `db_query_duration_ms`（Prometheus histogram：`_bucket`、`_sum`、`_count`）
- **完整性巡檢與告警**：
  - `integrity_check_runs_total{result="ok|damaged|error"}`
  - `integrity_check_last_timestamp_seconds`
  - `integrity_check_last_duration_seconds`
  - `integrity_check_last_checked_blobs`
  - `integrity_check_last_bad_blobs`
  - `alert_webhook_total{event="...",result="sent|deduped|failed|dropped"}`（`deduped` 含失敗退避期間略過的次數）

---

## Docker Compose 設定範例

在 `deploy/.env` 加入所需項目（以下為範例值，請替換為實際設定）：

```dotenv
# 每 24 小時進行一次背景 SHA-256 巡檢（設 off 可關閉）
INTEGRITY_CHECK_INTERVAL=24h

# 選填：僅在明確設定 https:// 網址時啟用告警
ALERT_WEBHOOK_URL=https://notify.example.com/savehub-hook
ALERT_WEBHOOK_TOKEN=replace-with-your-bearer-token
ALERT_COOLDOWN=1h
ALERT_TIMEOUT=10s

# 選填：僅供 Docker 內部監控網路抓取，不對外開 port
METRICS_ADDR=:9090
```

若使用本機（NAS 主機）上的 Prometheus 抓取，建議改以 `compose.override.yaml` 僅綁定 loopback，例如：

```yaml
services:
  savehub-api:
    ports:
      - "127.0.0.1:9090:9090"
```

並保持 `Caddyfile` 僅代理 `8080`，不暴露 `9090`。
