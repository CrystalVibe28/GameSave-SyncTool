# 同步模型

## Manifest

```json
{
  "gameId": "game_01",
  "deviceId": "device_windows",
  "baseSnapshotId": "snap_001",
  "files": [
    {
      "path": "www/save/file1.rpgsave",
      "size": 12345,
      "mtime": 1782589000,
      "hash": "blake3:abcdef"
    }
  ]
}
```

## Snapshot

Snapshot 是一款遊戲在某台裝置某一時間點的完整版本。

Snapshot 不必重複保存所有 blob；它只引用 blob hash。

## Blob Dedup

同 hash 檔案只存一次：

```text
snap_001 file1 -> blob abc
snap_002 file1 -> blob abc
```

## Latest Snapshot

每款遊戲有一個 server latest completed snapshot。

Client 上傳時必須提供 `baseSnapshotId`。若不一致，進入 conflict。

## Whole-file Sync

MVP 上傳整個變更檔案，不做分塊。

後續支援大型模擬器存檔時再評估：

- content-defined chunking。
- FastCDC。
- multipart upload。
- resumable upload。

## Local Metadata

客戶端保存：

```text
games
game_paths
manifests
hash_cache
sync_jobs
conflicts
settings
```
