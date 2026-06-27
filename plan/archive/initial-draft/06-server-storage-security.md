# 06. Server, Storage, Security

## Server MVP

Server 第一版只做同步流程必需功能：

- 使用者註冊 / 登入。
- JWT access token + refresh token。
- 裝置註冊。
- 遊戲建立 / 查詢。
- snapshot 建立 / 查詢。
- manifest 上傳。
- blob 上傳 / 下載。
- conflict 建立。
- LocalStorage。
- PostgreSQL migration。
- Docker Compose。

推薦 Go 套件組合：

```text
Router: chi
Database: pgx
SQL: sqlc 或手寫 pgx query，MVP 可先手寫
Migration: goose
Storage: local filesystem first, minio-go later
Auth: argon2id + JWT library
Config: envconfig 或標準環境變數解析
Logging: slog
```

## Storage 決策

MVP 用本地檔案儲存：

```text
/data/savehub/blobs/
  blake3/
    ab/
      abcdef...
```

原因：

- 開發最快。
- Docker Compose 少一個服務。
- 先驗證 sync model，比先接 MinIO 更重要。

但程式碼必須走 `BlobStorage` interface，避免把業務邏輯綁死本地檔案。

Phase 3 加：

- MinIO。
- S3Storage implementation。
- storage health check。
- presigned upload / download。
- user quota。
- snapshot retention。

## Docker Compose MVP

MVP 服務：

```text
api
postgres
```

Volume：

```text
postgres_data
savehub_blobs
```

環境變數：

```text
DATABASE_URL
JWT_SECRET
BLOB_STORAGE_DRIVER=local
BLOB_STORAGE_LOCAL_PATH=/data/savehub/blobs
```

Phase 3 再加入：

```text
minio
caddy
```

## 安全底線

不可延後：

- HTTPS，正式部署必須透過 Caddy / Nginx。
- Argon2id password hashing。
- refresh token rotation。
- device revocation。
- request body size limit。
- 單檔大小限制。
- 單次 snapshot 檔案數限制。
- path traversal 防護。
- 所有上傳路徑只能是相對路徑。
- 上傳未完成不可成為 completed snapshot。

路徑必須拒絕：

```text
../save
/etc/passwd
C:\Users\...
\\server\share
empty path
```

Server 永遠不相信 client 提供的路徑。

## E2EE

MVP 不做端對端加密。

原因：

- 會影響 server 端去重。
- 會增加 conflict 與搜尋複雜度。
- MVP 目標是先驗證同步模型。

但資料模型可保留：

```text
encryption_scheme
encrypted_blob_key
key_version
```

正式產品化前再評估 per-library encryption key。

## 監控與維運

Phase 2 起加入：

- structured logging。
- sync event log。
- failed upload cleanup。
- old pending snapshot cleanup。

Phase 6 起加入：

- Prometheus metrics。
- audit log。
- backup / restore script。
- rate limit。
- old snapshot retention worker。

關鍵 metrics：

```text
api_request_count
api_error_count
blob_upload_bytes
blob_download_bytes
snapshot_created_count
snapshot_conflict_count
sync_job_failed_count
storage_used_bytes
```
