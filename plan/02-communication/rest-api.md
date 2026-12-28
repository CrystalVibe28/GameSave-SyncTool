# REST API 規格草案

> **狀態：已實現於 `api/openapi.yaml`。**

## Auth

```http
POST /api/v1/auth/register     預設關閉
POST /api/v1/auth/login
POST /api/v1/auth/refresh
POST /api/v1/auth/logout       只需要 refresh token
POST /api/v1/auth/password
```

## Device / Storage

```http
GET    /api/v1/devices
DELETE /api/v1/devices/{deviceId}
GET    /api/v1/storage
```

## Game

```http
POST   /api/v1/games
GET    /api/v1/games              ?deleted=true 列出可救回的遊戲
GET    /api/v1/games/{gameId}
PUT    /api/v1/games/{gameId}
DELETE /api/v1/games/{gameId}     軟刪除
POST   /api/v1/games/{gameId}/restore
POST   /api/v1/games/{gameId}/archive      唯讀且不清理，與刪除互斥
POST   /api/v1/games/{gameId}/unarchive
```

## Sync Target

```http
POST   /api/v1/games/{gameId}/sync-targets
GET    /api/v1/games/{gameId}/sync-targets
PUT    /api/v1/sync-targets/{targetId}
DELETE /api/v1/sync-targets/{targetId}
PUT    /api/v1/sync-targets/{targetId}/binding    目前裝置的本地路徑
DELETE /api/v1/sync-targets/{targetId}/binding
```

## Snapshot

```http
GET  /api/v1/games/{gameId}/latest
GET  /api/v1/games/{gameId}/snapshots    ?status=completed|conflicted|trashed，只回摘要
POST /api/v1/games/{gameId}/snapshots
GET  /api/v1/snapshots/{snapshotId}
POST /api/v1/snapshots/{snapshotId}/complete
POST /api/v1/snapshots/{snapshotId}/fail
PUT  /api/v1/snapshots/{snapshotId}/pin
PUT  /api/v1/snapshots/{snapshotId}/note         空字串表示清空
GET  /api/v1/snapshots/{snapshotId}/export       整款遊戲的 ZIP 串流
POST /api/v1/snapshots/{snapshotId}/publish      發布為新的最新版
```

建立 snapshot：

```json
{
  "operationId": "0b8f0c5e-7a51-4c55-8a4e-0c5b8d6f1a11",
  "baseSnapshotId": "7d0f3f0e-6c0e-4a53-9d43-5a5d5b9f6b10",
  "configVersion": 3,
  "targets": [
    {
      "key": "save",
      "entries": [
        { "path": "file1.rpgsave", "hash": "<SHA-256 hex>", "size": 12345, "modifiedAt": "2026-06-27T19:36:40Z" }
      ]
    }
  ]
}
```

裝置身分由 token 決定，不放在 body。

## Blob

```http
HEAD /api/v1/blobs/{hash}
GET  /api/v1/blobs/{hash}
PUT  /api/v1/blobs/{hash}     可帶 Content-Range 分段
```

`GET /games/{gameId}` 的 `hasMissingBlobs` 為 true 時，持有相同內容的 client 應對已綁定、符合篩選且與最新版同 hash／大小的本機檔案按 hash 補傳 blob，不建立或 complete snapshot。`createSnapshot` 仍保留「內容相同但提交目標有缺檔」時回 201 修復版本的相容行為，供一般上傳與舊 client 使用。細節見 [同步流程](sync-flows.md) 與 `api/openapi.yaml`。

## Retention

```http
GET /api/v1/games/{gameId}/retention
PUT /api/v1/games/{gameId}/retention
```

## Conflict

```http
GET  /api/v1/conflicts
GET  /api/v1/conflicts/{conflictId}
POST /api/v1/conflicts/{conflictId}/resolve
```

## Game Catalog

```http
GET  /api/v1/game-catalog/entries                        搜尋已核准規則
GET  /api/v1/game-catalog/entries/{entryId}
GET  /api/v1/game-catalog/bundle                         完整清單，供 client 離線快取
POST /api/v1/game-catalog/submissions                    投稿，一律待審
GET  /api/v1/game-catalog/submissions                    本人的投稿
GET  /api/v1/game-catalog/submissions/{submissionId}
```

審核與匯入沒有 HTTP 端點，只能在 NAS 以 `savehub-api catalog` 執行。

## Events（WebSocket）

```http
GET /api/v1/events      WebSocket 變更提示（僅送事件類型與遊戲 ID，輪詢仍為 fallback）
```

連線、合併與重連規則見[輪詢、即時通知與工作佇列](realtime-and-jobs.md#websocket-提示)與 ADR-019。

## Health

```http
GET /api/v1/health        公開；檢查 API 程序存活
GET /api/v1/health/ready  公開；檢查資料庫連線與 blob 儲存區掛載可寫（快取數秒）
```

詳見[觀測性與營運](../05-production/observability-operations.md#health-checks)。

## 錯誤格式

```json
{
  "error": {
    "code": "snapshot_conflict",
    "message": "Base snapshot does not match latest snapshot.",
    "requestId": "3f0c2c9e-0a53-4f3e-9d0c-6d1d0f0f9a77"
  }
}
```
