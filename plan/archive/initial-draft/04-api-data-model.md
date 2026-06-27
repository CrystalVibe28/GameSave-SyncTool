# 04. API And Data Model

## 資料表草案

```text
users
- id
- email
- password_hash
- created_at

refresh_tokens
- id
- user_id
- token_hash
- expires_at
- revoked_at

devices
- id
- user_id
- name
- platform
- client_version
- last_seen_at
- revoked_at

games
- id
- user_id
- title
- engine
- fingerprint
- created_at

game_paths
- id
- game_id
- device_id
- local_path
- save_path
- created_at

snapshots
- id
- game_id
- device_id
- parent_snapshot_id
- base_snapshot_id
- status
- created_at
- completed_at

snapshot_files
- id
- snapshot_id
- relative_path
- size
- mtime
- hash
- blob_id

blobs
- id
- hash
- size
- storage_key
- created_at

sync_events
- id
- game_id
- device_id
- snapshot_id
- event_type
- message
- created_at

conflicts
- id
- game_id
- local_snapshot_id
- remote_snapshot_id
- status
- resolved_snapshot_id
- created_at
- resolved_at
```

## Snapshot 狀態

```text
pending
uploading
completed
failed
conflict
```

只有 `completed` snapshot 可作為 latest snapshot。

## REST API 草案

Auth：

```http
POST /api/v1/auth/register
POST /api/v1/auth/login
POST /api/v1/auth/refresh
POST /api/v1/auth/logout
```

Device：

```http
POST   /api/v1/devices
GET    /api/v1/devices
DELETE /api/v1/devices/{deviceId}
```

Game：

```http
POST /api/v1/games
GET  /api/v1/games
GET  /api/v1/games/{gameId}
PUT  /api/v1/games/{gameId}
```

Snapshot：

```http
GET  /api/v1/games/{gameId}/latest
GET  /api/v1/games/{gameId}/snapshots
POST /api/v1/games/{gameId}/snapshots
GET  /api/v1/snapshots/{snapshotId}
POST /api/v1/snapshots/{snapshotId}/complete
POST /api/v1/snapshots/{snapshotId}/fail
```

Blob：

```http
GET /api/v1/blobs/{hash}/exists
PUT /api/v1/blobs/{hash}
GET /api/v1/blobs/{hash}
```

Conflict：

```http
GET  /api/v1/conflicts
POST /api/v1/conflicts/{conflictId}/resolve
```

## 建立 Snapshot Request

```json
{
  "gameId": "game_01",
  "deviceId": "device_01",
  "baseSnapshotId": "snap_001",
  "files": [
    {
      "path": "file1.rpgsave",
      "size": 12345,
      "mtime": 1782589000,
      "hash": "blake3:abcdef"
    }
  ]
}
```

Server 行為：

- 驗證所有 `path` 必須是相對路徑。
- 拒絕 `..`、絕對路徑、磁碟代號、空路徑。
- 驗證檔案數量與大小限制。
- 檢查 `baseSnapshotId` 是否等於 latest snapshot。
- 如不相等，建立 conflict 或回傳 conflict-required。
- 回傳缺少的 blob hash 清單。

## BlobStorage 介面

Go 端概念：

```go
type BlobStorage interface {
    Put(ctx context.Context, key string, r io.Reader, size int64) error
    Get(ctx context.Context, key string) (io.ReadCloser, error)
    Exists(ctx context.Context, key string) (bool, error)
    Delete(ctx context.Context, key string) error
}
```

MVP 實作：

```text
LocalStorage -> /data/savehub/blobs
```

後續實作：

```text
S3Storage -> MinIO / AWS S3 / Cloudflare R2 / Backblaze B2
```

業務邏輯只依賴介面，不直接寫死本地路徑。

## OpenAPI

Monorepo 內保留：

```text
api/openapi.yaml
api/examples/create-snapshot.request.json
api/examples/manifest.example.json
```

OpenAPI 是跨 Go、Rust、TypeScript、Kotlin 的共同契約。

MVP 可以先手寫 API 文件；第一個 CLI 跑通後補 OpenAPI schema。
