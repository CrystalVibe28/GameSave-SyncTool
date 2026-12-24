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
JWT_SECRET          必填
POSTGRES_PASSWORD   必填
BLOB_HOST_DIR       blob 的 NAS 絕對路徑
ALLOW_REGISTRATION  預設 false；第一個帳號不受限
CADDY_SITE_ADDRESS  對外網域
```

必填項目沒有預設值，未設定時 Compose 會拒絕啟動。

## HTTPS

- Caddy 預設負責 TLS。
- 支援使用者自訂 domain。
- 反向代理到 API server。

## Backup

必須備份：

- PostgreSQL dump。
- blob 目錄；先 dump PostgreSQL 再複製 blob，期間暫停清理工作，避免 DB 引用到未備份的 blob。
- `.env`。

## Restore Drill

```text
1. 啟動新 Docker Compose。
2. restore PostgreSQL。
3. restore blob 目錄。
4. 啟動 API。
5. Windows client 可登入並下載 snapshot。
```
