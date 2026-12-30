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
- 最新版中被排除的檔案，上傳時由 client 帶入清單（同樣的路徑與 hash，不需重傳內容；目錄只差大小寫時採用本機寫法），否則 server 會當成刪除。它們不是本機內容，不記入 base。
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
- 只差大小寫的重複路徑或上層目錄（例如 `Dir/a` 與 `dir/b`），以及同一路徑既是檔案又是目錄。

## 過濾規則

include / exclude 只接受各平台解讀一致的 glob 子集：每段最多一個 `*`、開頭的 `**/`、結尾的 `/**`，不分大小寫。`?`、`[]`、`{}`、反斜線與路徑中間的 `**` 由 server 拒絕，否則 Windows 存入的規則會讓 Android 無法掃描。完整定義見契約的 `GlobPattern`。

限制加入前已存在的規則不主動改寫，更新目標時可原樣送回，但不可新增。含有這類規則的目標在 Android 仍會停止掃描，直到使用者改用支援的語法。

## Snapshot

Snapshot 是一款遊戲在某一時間點的完整版本。

Snapshot 不必重複保存所有 blob；它只引用 blob hash。內容與最新版相同時不建立新版本。

缺檔修復不需要例外建立 snapshot：最新版引用的 blob 在 server 遺失時，`Game.hasMissingBlobs` 為 true；因為 blob 以 hash 去重共用，持有相同 hash 內容的裝置直接按 hash 重新上傳 blob，所有引用該 hash 的既有 snapshot（含最新版）立即恢復可讀，**最新版 id、manifest 與各裝置 base 都不變**。這也避免多台裝置同時補傳產生假衝突，或把本機篩選規則排除的遠端檔案排除在新清單之外。（`createSnapshot` 對「相同內容但提交目標有缺檔」仍保留回 201 修復版本的 server 相容行為，供一般上傳與舊 client 使用；本系統 client 的純缺檔補傳統一走按 hash 補傳。）封存的遊戲須先解封才能修復：封存期間不可建立修復 snapshot（`createSnapshot` 會回 409 `game_archived`），client 應提示使用者先解除封存。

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
games        自動同步、base 版本與確認過的設定版本、還原狀態、未確認的上傳或發布、替換 journal 與中斷暫停
game_paths   本機路徑與該目標的 base 清單
hash_cache
backups
```

### 遊玩期間的救回紀錄

`rescueId` 是每款遊戲各自的 UUID，僅用於核對是否曾經救回，不能用來排序快照或替代 NAS 世代、最新版號及同步基準。一般發布歷史快照不會換發此值。

離線結束遊玩時，保留待核對的識別碼至下次連線。重啟或再次離線遊玩時沿用最早尚未核對的紀錄。清單輪詢可提早發現救回，不可用遲到的清單解除保護。若無法證明遊玩期間未曾救回，進入「稍後決定」，比對後選版或明確恢復同步才能繼續。

## 跨端決策與重送案例（存檔安全 01）

[共用案例](../../tests/save-safety/sync.json)由 Rust 的 `shared_sync_decisions`、`shared_offline_replay` 和 Android 的 `sharedSyncDecisions`、`sharedOfflineReplay` 讀取。案例使用同一帳號和遊戲、目標 `save`，以相對路徑對應合成內容。省略 `base` 表示沒有已確認的基準，空物件表示已確認的空清單。`linked` 預設為真。排除項不參與比對，但首次連結仍檢查完整遠端清單。

- 來源版本記錄實際載入或還原的 snapshot。只查詢、下載到暫存、還原到本機或取得遊玩權，都不推進同步基準。基準的變更時機依[同步流程](../02-communication/sync-flows.md)。
- `synced` 表示內容已同步。`adopt` 表示兩端相同，僅須確認版本或綁定。`upload`、`download` 是傳輸方向，實際寫入仍受遊玩、穩定性、備份及平台確認限制。
- `choose` 先保留兩邊等待選擇，`confirmEmpty` 必須確認當次清空，`conflict` 用原基準保留分岔版本。篩選規則已變、基準已清除或無法辨識先前同步範圍時，涉及取代或刪除須先確認。
- `replay` 先模擬伺服器已處理但回應遺失，再離線改寫本機並重新啟動。重送原始 create 或同一 snapshot 的 complete。封存或軟刪除期間保留未知結果，解封或救回後先確認。已完成才採用原結果，仍為 pending 的 create 放棄後重新比對，新請求使用新的操作 ID。
