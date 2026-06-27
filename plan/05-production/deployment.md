# 部署規劃

## 目標環境

第一目標是家用 NAS + Docker，並可透過 HTTPS 公開到外網。

## MVP Docker Compose

服務：

```text
caddy
savehub-api
postgres
minio
```

Volumes：

```text
postgres_data
minio_data
caddy_data
```

Env：

```text
DATABASE_URL
JWT_SECRET
S3_ENDPOINT
S3_BUCKET
S3_ACCESS_KEY
S3_SECRET_KEY
PUBLIC_BASE_URL
```

## HTTPS

- Caddy 預設負責 TLS。
- 支援使用者自訂 domain。
- 反向代理到 API server。

## Backup

必須備份：

- PostgreSQL dump。
- MinIO bucket。
- `.env`。

## Restore Drill

```text
1. 啟動新 Docker Compose。
2. restore PostgreSQL。
3. restore MinIO data。
4. 啟動 API。
5. Windows client 可登入並下載 snapshot。
```
