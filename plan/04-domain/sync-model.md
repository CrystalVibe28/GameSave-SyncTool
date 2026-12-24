# 同步模型

## Manifest

```json
{
  "gameId": "game_01",
  "deviceId": "device_windows",
  "baseSnapshotId": "snap_001",
  "files": [
    {
      "targetKey": "save",
      "path": "file1.rpgsave",
      "size": 12345,
      "modifiedAt": "2026-06-27T19:36:40Z",
      "hash": "<SHA-256 hex>"
    }
  ]
}
```

`path` 相對於 `targetKey` 對應的同步目標，兩者合起來唯一。manifest 是完整清單，未列出的檔案視為已刪除；本裝置未設定的 `targetKey` 必須原樣保留 base snapshot 的項目，避免誤刪其他裝置的存檔。

## Snapshot

Snapshot 是一款遊戲在某台裝置某一時間點的完整版本。

Snapshot 不必重複保存所有 blob；它只引用 blob hash。

## Blob Dedup

同一使用者的同 hash 檔案只存一次：

```text
snap_001 file1 -> blob abc
snap_002 file1 -> blob abc
```

## Latest Snapshot

每款遊戲有一個 server latest completed snapshot。

Client 建立 snapshot 時必須提供 `baseSnapshotId`。Server 在 complete 的 transaction 內比對，若不一致則進入 conflict；此時本地版本的 blob 已全部上傳，兩個版本都保存在 server。

## Whole-file Sync

MVP 上傳整個變更檔案，不做分塊。

後續支援大型模擬器存檔時再評估：

- content-defined chunking。
- FastCDC。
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
