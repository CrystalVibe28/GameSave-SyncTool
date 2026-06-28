# 同步流程

> **狀態：已實現於 `api/openapi.yaml`。**

## 上傳流程

```mermaid
sequenceDiagram
  participant C as Client
  participant A as API
  participant O as MinIO/S3
  participant D as DB

  C->>C: scan selected files/directories
  C->>C: build manifest + BLAKE3
  C->>A: GET latest snapshot
  A->>D: read latest completed snapshot
  D-->>A: latest snapshot id
  A-->>C: latest snapshot id
  C->>A: POST create snapshot
  A->>D: validate base snapshot
  A-->>C: snapshot id + missing blob hashes
  loop each missing blob
    C->>A: POST /blobs/{hash}/upload-url
    A-->>C: presigned PUT URL
    C->>O: PUT blob
    C->>A: POST /blobs/{hash}/complete
  end
  C->>A: POST complete snapshot
  A->>D: verify blobs and mark completed
```

## 下載流程

```text
1. Client 查詢 snapshot。
2. Client 取得 manifest。
3. Client 對缺少的 blob 向 API 申請 presigned download URL。
4. Client 從 MinIO / S3 下載 blob 到 temporary directory。
5. Client 驗證 BLAKE3。
6. Client 備份目前本地同步目標。
7. Client 寫入 staging。
8. Client 套用 staging。
9. Client 更新 local metadata。
```

## 衝突流程

```text
local baseSnapshotId = A1
server latestSnapshotId = A2
client 嘗試上傳 A3
-> Server 回 snapshot_conflict
-> Server 保存 conflict record
-> Client 顯示本機版本與遠端版本
-> UI 標示時間、裝置、高亮最新版本
-> 使用者選擇保留哪一版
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

- Blob 走 presigned URL，不經 API server body。
- 上傳完成後由 client 回報 blob complete。
- Server complete snapshot 前必須確認 blob 存在。
- multipart upload 放後期。

## 失敗保證

- 上傳失敗：snapshot 不可成為 completed。
- 下載失敗：不更新 `last_synced_snapshot_id`。
- 還原失敗：原始存檔保留，backup 保留。
- Hash 不符：中止套用。
