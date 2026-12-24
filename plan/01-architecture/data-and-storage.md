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
- key
- kind: file / directory
- local_path_hint
- include_patterns
- exclude_patterns
- created_at
```

`key` 是跨裝置的邏輯名稱（例如 `save`、`config`），同一遊戲、同一裝置內唯一。manifest 以 `targetKey` + 相對路徑識別檔案，不同裝置用相同 key 指向各自的本地路徑。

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

Go API 直接把 blob 寫入 `BLOB_DIR`（掛載自 NAS 磁碟）。

```text
$BLOB_DIR/<user_id>/ab/abcdef...
```

- 依使用者分目錄：去重與存取權限都限於自己上傳過的 blob，知道 hash 也無法取得他人檔案。
- 上傳先寫入同一磁碟的暫存檔，SHA-256 相符並 fsync 後才原子改名，不會留下半個 blob。
- 刪除 blob 前必須確認沒有任何 snapshot 引用，包含 pending 與未解決衝突的 snapshot。

## 傳輸

- Client 以 `PUT /blobs/{hash}` 串流上傳，server 邊寫邊驗 SHA-256。
- Client 以 `GET /blobs/{hash}` 下載，支援 `Range` 續傳。
- Server 確認所有 blob 存在後完成 snapshot。

## Retention

Server snapshot retention：

- 預設每款遊戲 20 版。
- 使用者可調整。
- 手動 pin 的 snapshot 不自動清理，也不計入版數。
- 未解決衝突引用的 snapshot 不自動清理，也不計入版數。

Local restore backup：

- 預設每款遊戲保留最近 5 份。
- 使用者可調整。
