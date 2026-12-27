# 同步模型

## Manifest

Snapshot 的 manifest 是整款遊戲的完整檔案清單：

```json
{
  "entries": [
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

`path` 相對於 `targetKey` 對應的同步目標，兩者合起來唯一。`kind=file` 的目標 `path` 固定為 `.`，因為各裝置的實際檔名可能不同。

## 分區提交

- Client 一次提交本裝置**所有已綁定**的目標，每個目標都是完整清單，未列出的檔案視為已刪除。
- 未綁定的目標不提交，由 server 從最新版補齊。
- 本機被過濾規則排除的檔案不提交；client 套用 snapshot 時也不得刪除符合排除規則的本機檔案。因此新增排除規則只會停止同步，不會刪檔。
- 最新版中被排除的檔案，上傳時由 client 原樣帶入清單（同樣的路徑與 hash，不需重傳內容），否則 server 會當成刪除。它們不是本機內容，不記入 base。
- 被排除的檔案同時從本機 base 移除，base 也只記錄當時規則涵蓋的檔案。放寬規則後，它們視為新檔案：本機有就上傳，遠端有就下載，兩邊不同則進入衝突。
- 裝置錯過了排除期間時，無法分辨遠端少掉的檔案是被排除還是被刪除。因此設定版本改變後，若下載會移除本機檔案，先顯示差異由使用者選擇；base 與最新版在目前設定下一致後，刪除照常自動同步。
- 從遊戲移除一個目標後，新 snapshot 不再包含它；歷史版本不變，本機檔案不刪。

## 路徑規則

為了能在 Windows、Linux、Android 間還原，server 拒絕：

- 空片段、`.`、`..`、開頭或結尾的 `/`。
- 反斜線、控制字元與 `< > : " | ? *`。
- 以空白或 `.` 結尾的片段。
- Windows 保留名稱（`CON`、`NUL`、`COM1` 等，含副檔名）。
- 第一層為 `.savehub`。
- 只差大小寫的重複路徑，以及同一路徑既是檔案又是目錄。

## Snapshot

Snapshot 是一款遊戲在某一時間點的完整版本。

Snapshot 不必重複保存所有 blob；它只引用 blob hash。內容與最新版相同時不建立新版本。

## Blob Dedup

同一使用者的同 hash 檔案只存一次：

```text
snap_001 file1 -> blob abc
snap_002 file1 -> blob abc
```

## Latest Snapshot

每款遊戲有一個 server latest completed snapshot，記錄在 `games.latest_snapshot_id`，不以時間推算。

Client 建立 snapshot 時必須提供 `baseSnapshotId`：產生這次變更所依據的、本裝置最後成功同步的版本。Server 在 complete 的 transaction 內比對，若不一致則進入 conflict；此時本地版本的 blob 已全部上傳，兩個版本都保存在 server。

Server 不要求 base 仍然存在。離線很久的裝置，其 base 可能已被清除，一樣進入 conflict。

## Whole-file Sync

以整個檔案為單位去重；上傳時可分段，但不做內容分塊。

後續支援大型模擬器存檔時再評估：

- content-defined chunking。
- FastCDC。

## Local Metadata

客戶端保存：

```text
settings
games        自動同步、base 版本與確認過的設定版本、還原狀態、未確認的上傳、替換 journal 與中斷暫停
game_paths   本機路徑與該目標的 base 清單
hash_cache
backups
```
