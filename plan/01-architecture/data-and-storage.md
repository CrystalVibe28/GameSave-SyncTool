# 資料與儲存架構

## 核心實體

```text
User
  Device
    Session
  Game
    SyncTarget
      TargetBinding（每台裝置一筆）
    Snapshot
      SnapshotFile
        Blob
    Conflict
```

## SyncTarget

第一版不依賴遊戲自動辨識。使用者為每款遊戲設定多個同步目標：

```text
sync_targets
- id
- game_id
- key
- kind: file / directory
- include_patterns
- exclude_patterns

target_bindings
- target_id
- device_id
- local_path_hint
- linked
- revision
```

`key` 是跨裝置的邏輯名稱（例如 `save`、`config`），同一遊戲內唯一。manifest 以 `targetKey` + 相對路徑識別檔案，不同裝置把同一個目標綁定到各自的本地路徑。

目標的任何變更都會遞增遊戲的 `config_version`。Client 建立 snapshot 時必須帶上目前的版本，過期就要先重新取得目標設定。

`linked` 表示這台裝置已經處理過遠端既有內容。綁定一個遠端已有檔案的目標時，`linked` 為 false 且不能上傳，直到使用者選擇要用哪一邊；更改路徑後會重設。

每個綁定有一個 `revision`，新建、換路徑或重設連結時換新。Snapshot 建立時記下當時的 `binding_revisions`，complete 只連結這些綁定，避免把上傳途中才改變的綁定誤標為已連結。

`local_path_hint` 只作 client 顯示與本機映射用途，server 不使用它組 storage key。

## PostgreSQL 表

```text
schema_migrations        已套用的 migration 紀錄
instance                 blob 儲存區 ID
users                    含可選儲存配額 quota_bytes（0014）
devices
sessions
games                    含保留設定、config_version、latest_snapshot_id、archived_at（0010）
sync_targets
target_bindings          含 revision（0002）
snapshots                含 note（0010）
snapshot_files
unchanged_operations     內容與最新版相同的操作去重紀錄（0003）
blobs
blob_deletions           磁碟上可能有檔案、但 blobs 沒有對應列的待回收項目（0004）
conflicts
game_catalog_state       自架遊戲規則清單的全域 revision 與種子版本（0012）
game_catalog_entries     已核准的遊戲規則清單（0012）
game_catalog_submissions 使用者投稿與審核紀錄（0012）
```

另有 `NOTIFY` 觸發器掛載於 `games`、`sync_targets`、`target_bindings`、`conflicts`、`snapshots` 與 `sessions`（`0016`），供 WebSocket 即時通知（ADR-019）在 commit 後推送變更提示。

## Storage

Go API 直接把 blob 寫入 `BLOB_DIR`（掛載自 NAS 磁碟）。

```text
$BLOB_DIR/.savehub-storage          儲存區 ID
$BLOB_DIR/.tmp/                     上傳中的分段
$BLOB_DIR/<user_id>/ab/abcdef...
```

- 依使用者分目錄：去重與存取權限都限於自己上傳過的 blob，知道 hash 也無法取得他人檔案。
- 上傳先寫入同一磁碟的暫存檔，SHA-256 相符並 fsync 後才原子改名，再 fsync 上層目錄，不會留下半個 blob。
- 儲存區 ID 同時存在磁碟與資料庫。兩者不符（例如 NAS 沒掛載、Docker 建了空目錄）時，拒絕所有 blob 讀寫與清理。
- 剩餘空間低於 `MIN_FREE_BYTES` 時拒絕上傳，避免塞滿磁碟連帶弄壞 PostgreSQL。

## Blob 清理

1. 沒有任何 snapshot 引用的 blob 先標記時間，不立即刪除。
2. 超過寬限期後鎖定該列，重新確認仍無引用，才刪除資料列，再刪除檔案。
3. 刪除資料列與寫入 `blob_deletions` 在同一個 transaction；檔案刪除並 fsync 上層目錄後才移除該記錄，失敗則下次清理重試。
4. 上傳在落盤前先寫入 `blob_deletions`，登記 `blobs` 時一併移除；落盤後、登記前中斷的檔案由下次清理回收。只要 `blobs` 有對應列就不刪檔。
5. 建立 snapshot 時先寫入引用，再鎖定並檢查 blob 是否存在。因此清理要嘛看到引用而放棄，要嘛先完成而讓 client 重新上傳。

pending、未解決衝突、已淘汰但仍在寬限期內的 snapshot 都算引用。

## 傳輸

- Client 以 `PUT /blobs/{hash}` 串流上傳，server 邊寫邊驗 SHA-256；大檔以 `Content-Range` 分段，可從中斷處續傳。
- Client 以 `GET /blobs/{hash}` 下載，支援 `Range` 續傳。
- Server 確認所有 blob 存在後完成 snapshot。

## Retention

Server snapshot retention：

- 預設每款遊戲 20 版，加上近 7 天每天的最後一版（UTC）。
- 目前最新版永遠保留。
- 淘汰後標記 `deleted_at`，7 天後才刪除；期間可列出，釘選即可救回。
- 使用者可調整。
- 手動 pin 的 snapshot 不自動清理，也不計入版數。
- 未解決衝突引用的 snapshot 不自動清理，也不計入版數。
- 封存的遊戲完全不清理；解封後，寬限期內的版本重新計算寬限期。

Local restore backup：

- 預設每款遊戲保留最近 5 份。
- 使用者可調整。
