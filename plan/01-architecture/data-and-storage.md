# 資料與儲存架構

## 核心實體

```text
User
  Device
  Game
    SyncTarget
    Snapshot
      SnapshotFile
        Blob
    Conflict
    RetentionPolicy
```

## SyncTarget

第一版不依賴遊戲自動辨識。使用者為每款遊戲設定多個同步目標：

```text
sync_targets
- id
- game_id
- device_id
- kind: file / directory
- local_path_hint
- relative_root
- include_patterns
- exclude_patterns
- created_at
```

`local_path_hint` 只作 client 顯示與本機映射用途，server 不使用它組 storage key。

## PostgreSQL 表

```text
users
refresh_tokens
devices
games
sync_targets
snapshots
snapshot_files
blobs
conflicts
retention_policies
sync_events
```

## Storage

MVP 直接使用 S3-compatible storage，建議 MinIO。

```text
s3://savehub-blobs/blobs/blake3/ab/abcdef...
```

API server 不直接把 blob 寫入本地正式儲存路徑。

## 傳輸

- Client 向 API 要 presigned upload URL。
- Client 直接上傳 blob 到 MinIO。
- Client 回報 upload complete。
- Server 驗證 blob 存在後完成 snapshot。

## Retention

Server snapshot retention：

- 預設每款遊戲 20 版。
- 使用者可調整。
- 手動 pin 的 snapshot 不自動清理。

Local restore backup：

- 預設每款遊戲保留最近 5 份。
- 使用者可調整。
