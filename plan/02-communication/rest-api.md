# REST API 規格草案

> **狀態：已實現於 `api/openapi.yaml`。**

## Auth

```http
POST /api/v1/auth/register
POST /api/v1/auth/login
POST /api/v1/auth/refresh
POST /api/v1/auth/logout
```

## Device

```http
POST   /api/v1/devices
GET    /api/v1/devices
DELETE /api/v1/devices/{deviceId}
```

## Game

```http
POST /api/v1/games
GET  /api/v1/games
GET  /api/v1/games/{gameId}
PUT  /api/v1/games/{gameId}
```

## Sync Target

```http
POST   /api/v1/games/{gameId}/sync-targets
GET    /api/v1/games/{gameId}/sync-targets
PUT    /api/v1/sync-targets/{targetId}
DELETE /api/v1/sync-targets/{targetId}
```

Sync target request：

```json
{
  "deviceId": "device_windows",
  "kind": "directory",
  "localPathHint": "D:/Games/GameA/www/save",
  "includePatterns": ["**/*"],
  "excludePatterns": [".savehub/**"]
}
```

## Snapshot

```http
GET  /api/v1/games/{gameId}/latest
GET  /api/v1/games/{gameId}/snapshots
POST /api/v1/games/{gameId}/snapshots
GET  /api/v1/snapshots/{snapshotId}
POST /api/v1/snapshots/{snapshotId}/complete
POST /api/v1/snapshots/{snapshotId}/fail
```

## Blob

```http
GET  /api/v1/blobs/{hash}
POST /api/v1/blobs/{hash}/upload-url
POST /api/v1/blobs/{hash}/download-url
POST /api/v1/blobs/{hash}/complete
```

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

## 錯誤格式

```json
{
  "error": {
    "code": "snapshot_conflict",
    "message": "Base snapshot does not match latest snapshot.",
    "requestId": "req_123"
  }
}
```
