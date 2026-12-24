# 同步流程

> **狀態：已實現於 `api/openapi.yaml`。**

## 上傳流程

```mermaid
sequenceDiagram
  participant C as Client
  participant A as API
  participant O as NAS 磁碟
  participant D as DB

  C->>C: scan selected files/directories
  C->>C: build manifest + SHA-256
  C->>A: GET latest snapshot
  A->>D: read latest completed snapshot
  D-->>A: latest snapshot id
  A-->>C: latest snapshot id
  C->>A: POST create snapshot
  A->>D: save pending snapshot
  A-->>C: snapshot id + missing blob hashes
  loop each missing blob
    C->>A: PUT /blobs/{hash}
    A->>O: stream to temp file + SHA-256
    A->>O: hash 相符才原子改名
    A-->>C: 204
  end
  C->>A: POST complete snapshot
  A->>D: lock game, verify blobs, compare base with latest
  alt base == latest
    A-->>C: 200 completed
  else base != latest
    A-->>C: 409 snapshot_conflict（本地版本已保存）
  end
```

## 下載流程

```text
1. Client 查詢 snapshot。
2. Client 取得 manifest。
3. Client 以 GET /blobs/{hash} 下載缺少的 blob 到 temporary directory。
4. Client 驗證 SHA-256。
5. Client 備份目前本地同步目標。
6. Client 寫入 staging。
7. Client 套用 staging。
8. Client 更新 local metadata。
```

## 衝突流程

```text
local baseSnapshotId = A1
server latestSnapshotId = A2
client 建立 A3 並上傳所有 blob
-> client 呼叫 complete
-> Server 在 transaction 內比對 base 與 latest，標記 A3 為 conflicted
-> Server 保存 conflict record，回 snapshot_conflict
-> Client 顯示本機版本與遠端版本
-> UI 標示時間、裝置、高亮最新版本
-> 使用者選擇保留哪一版
-> client 完成對應動作後才呼叫 resolve
```

## 離線流程

```text
1. Client 偵測本地變更。
2. 網路不可用時建立 pending local manifest。
3. 保存 upload job。
4. 網路恢復後查詢 latest snapshot。
5. base 一致則上傳。
6. base 不一致則進入 conflict。
```

## 大檔案流程

MVP 支援 whole-file large object upload：

- Blob 經 API server 串流寫入磁碟，不整檔載入記憶體。
- Hash 不符的上傳直接捨棄。
- Server complete snapshot 前必須確認 blob 存在。
- 分段續傳上傳放後期。

## 失敗保證

- 上傳失敗：snapshot 不可成為 completed。
- 兩台裝置同時上傳：只有先完成者成為 latest，另一方進入 conflict。
- 下載失敗：不更新 `last_synced_snapshot_id`。
- 還原失敗：原始存檔保留，backup 保留。
- Hash 不符：中止套用。
