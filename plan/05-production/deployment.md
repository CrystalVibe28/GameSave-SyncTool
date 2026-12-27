# 部署規劃

## 目標環境

第一目標是家用 NAS + Docker，並可透過 HTTPS 公開到外網。

## MVP Docker Compose

服務：

```text
caddy
savehub-api
postgres
```

Volumes：

```text
postgres_data
blob_data（或以 BLOB_HOST_DIR 指定 NAS 路徑）
caddy_data
```

Env：

```text
POSTGRES_PASSWORD   必填
BLOB_HOST_DIR       blob 的 NAS 絕對路徑
PUID / PGID         API 容器的執行身分，需能寫入 BLOB_HOST_DIR
ALLOW_REGISTRATION  預設 false
CADDY_SITE_ADDRESS  對外網域
TRUSTED_PROXIES     Cloudflare 或 Tunnel 的來源網段
TUNNEL_TOKEN        使用 Cloudflare Tunnel 時填寫
```

必填項目沒有預設值，未設定時 Compose 會拒絕啟動。

## 第一個帳號

```bash
docker compose -f deploy/compose.yaml exec savehub-api savehub-api user create <名稱>
```

指令會印出隨機密碼，登入後可修改。

## Cloudflare

兩種接法擇一，並設定 `TRUSTED_PROXIES`，否則所有使用者會共用同一個登入次數限制：

- **代理（橘雲）**：Cloudflare 連到 NAS 的 443。SSL 模式用 Full (strict)，`TRUSTED_PROXIES` 填 Cloudflare 公布的網段。
- **Tunnel**：以 `--profile tunnel` 啟動 `cloudflared`，public hostname 指向 `http://caddy:80`，`CADDY_SITE_ADDRESS=:80`，`TRUSTED_PROXIES=private_ranges`。此時不要對外開放 NAS 的 80 / 443。

限制：Free / Pro 單次請求 100 MB、origin 125 秒內必須回應，因此 `MAX_UPLOAD_BYTES` 不可調到 100 MB 以上。

## 即時通知（WebSocket）

`/api/v1/events` 使用 WebSocket。內附的 Caddyfile 不需修改；連不上時同步仍以輪詢進行，只是較慢。

- Cloudflare：確認該網域的 Network → WebSockets 已開啟。
- 自行使用 Nginx：該路徑需設定 `proxy_http_version 1.1`、轉送 `Upgrade` 與 `Connection` 標頭，`proxy_read_timeout` 至少 60 秒。
- 重新載入 Caddy 設定、重啟 API 或 PostgreSQL 都會中斷連線，client 會自行重連並重讀。

確認是否運作：

- API log 中 route 為 `GET /api/v1/events` 的紀錄在連線**結束時**寫入，`status` 101 表示曾成功升級，`duration_ms` 是連線時間（最長約 15 分鐘，之後以新 token 重連屬正常）。
- 出現 `event listener stopped` 表示 API 與 PostgreSQL 的通知連線中斷，每 5 秒自動重試，期間握手回 503。
- `error_code` 為 `too_many_connections` 表示連線數達上限。

## HTTPS

- Caddy 預設負責 TLS。
- 支援使用者自訂 domain。
- 反向代理到 API server。

## Backup

必須備份：

- PostgreSQL dump。
- blob 目錄（含 `.savehub-storage`，不含 `.tmp`）。
- `.env`。

`sudo deploy/backup.sh <目的地>` 先 dump PostgreSQL 再複製 blob，不需停機：dump 引用的 blob 至少還會保留一個寬限期（7 天），只要複製在這之前完成就一致。

## 升級

- 先備份。API 啟動時自動套用 migration，完成前不接受請求。
- 不支援降版；要退回舊版，請連同資料庫一起還原。
- PostgreSQL 大版本升級以 dump / restore 進行。

## Restore Drill

```text
1. 還原 blob 目錄（含 .savehub-storage）與 .env。
2. 只啟動 postgres，還原 dump。
3. 執行 savehub-api verify --checksum，確認沒有缺少或損壞的 blob。
4. 啟動 API 與 Caddy。
5. Windows client 可登入並下載 snapshot。
```
