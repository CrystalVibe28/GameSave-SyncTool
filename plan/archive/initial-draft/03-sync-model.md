# 03. Sync Model

## 核心概念

SaveHub 不同步「整個資料夾狀態」本身，而是把每次同步保存成 snapshot。

```text
Game
  Snapshot
    Manifest
    Files
      relative_path -> blob_hash
```

每個 snapshot 是某台裝置在某個時間點上傳的一個完整存檔版本。

## Manifest

Client 掃描 save path 後產生 manifest：

```json
{
  "gameId": "game_01",
  "deviceId": "device_windows_pc",
  "baseSnapshotId": "snap_001",
  "files": [
    {
      "path": "file1.rpgsave",
      "size": 12345,
      "mtime": 1782589000,
      "hash": "blake3:abcdef..."
    },
    {
      "path": "global.rpgsave",
      "size": 2345,
      "mtime": 1782589010,
      "hash": "blake3:123456..."
    }
  ]
}
```

判斷檔案是否相同時以 hash 為準。`mtime` 與 `size` 只用來加速 hash cache。

## Blob

Blob key 使用 hash：

```text
blobs/blake3/ab/abcdef...
```

若不同 snapshot 引用相同 hash，只保存一份 blob。

MVP 上傳方式：

```text
Client -> API Server -> LocalStorage
```

Phase 3+：

```text
Client -> API Server：要求上傳授權
Client -> MinIO / S3：直接 PUT blob
Client -> API Server：提交 snapshot metadata
```

## 上傳流程

```text
1. Client 掃描遊戲 save path。
2. 以 path + size + mtime 判斷是否需要重新 hash。
3. 產生 manifest。
4. 查詢 server latest snapshot。
5. 如果 baseSnapshotId 等於 latestSnapshotId，允許建立新 snapshot。
6. 上傳 server 缺少的 blob。
7. 提交 snapshot metadata。
8. Server 將 snapshot 標記為 completed。
9. Server 記錄 sync event。
```

上傳未完成時不可建立 completed snapshot。

## 下載 / 還原流程

```text
1. Client 查詢 snapshot。
2. 下載 manifest。
3. 下載缺少的 blob 到 temporary directory。
4. 驗證 blob BLAKE3 hash。
5. 備份目前本地 save path。
6. 寫入 staging directory。
7. 最後以 rename / replace 套用。
8. 更新 local metadata。
```

中途失敗時：

- 不修改原始 save path。
- 不更新 `last_synced_snapshot_id`。
- 保留錯誤紀錄，讓 job 可重試。

## 衝突規則

不要自動覆蓋，不做二進位 merge。

```text
如果 client.baseSnapshotId == server.latestSnapshotId：
    建立一般 snapshot

如果 client.baseSnapshotId != server.latestSnapshotId：
    建立 conflict 或要求使用者選擇
```

衝突時要保留兩邊版本：

```text
Game A 發生存檔衝突
- Windows PC：2026-06-28 20:10
- Android Phone：2026-06-28 21:03
```

使用者可以：

- 保留本機版本並上傳為新 snapshot。
- 套用遠端版本。
- 下載遠端為另一份備份。
- 手動選擇之後再同步。

## 本地狀態資料庫

Desktop / CLI 使用 SQLite；Android 使用 Room。

至少保存：

```text
games
local_paths
last_local_manifest
last_synced_snapshot_id
hash_cache
sync_jobs
conflict_state
```

## 檔案偵測策略

三平台都使用同一原則：

```text
File Watcher + Periodic Scan + Manual Sync
```

不要只依賴 watcher。

偵測到變動後：

```text
1. 等待 debounce 5-15 秒。
2. 檢查 size / mtime 是否穩定。
3. 重新掃描該遊戲 save path。
4. 產生 manifest。
5. 有實際 hash 變更才排入 sync job。
```

Android 不追求即時 watcher，以手動同步與 WorkManager 排程為主。

## RPG Maker MVP 規則

優先支援：

```text
RPG Maker MV / MZ:
- detect: www/js/rpg_core.js 或 www/data/System.json
- save path: www/save
- save patterns: *.rpgsave, global.rpgsave, config.rpgsave

RPG Maker VX Ace:
- detect: Game.ini
- save patterns: Save*.rvdata2, *.rvdata2
```

掃描結果必須讓使用者確認，不要自動把所有候選都加入同步。

## 安全寫入策略

每次要套用遠端 snapshot 前：

```text
.savehub/
  backups/
  staging/
  metadata.db
```

必須做到：

- 先下載到 temp。
- 驗證 hash。
- 備份原始存檔。
- 寫入 staging。
- 最後替換。
- 替換成功後才更新本地 metadata。

這條規則比即時同步更重要，不能省。
