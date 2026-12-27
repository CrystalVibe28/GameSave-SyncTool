# 版本管理：備註、封存、匯出

契約以 `api/openapi.yaml` 為準；本文件說明行為的理由與客戶端接線方式。

## Snapshot 備註

- 讀取：所有 snapshot 摘要與詳情都有 `note`，空字串表示沒有備註。
- 寫入：`PUT /api/v1/snapshots/{snapshotId}/note`，內容 `{"note": "..."}`，回傳完整 snapshot。
- 清空：傳入空字串。漏填或 `null` 回 400，避免 client 的錯誤把備註清掉。
- 長度：server 先移除前後空白，剩餘最多 500 個 Unicode 碼點（不是 UTF-16 長度，Kotlin 請用 `codePointCount`）。
- 只有 completed 與 conflicted 可加備註。備註不影響保留策略；要長期保留版本請用釘選。

## 遊戲封存

- `POST /api/v1/games/{gameId}/archive` 與 `/unarchive`，都不需要內容，回傳遊戲，可安全重送。
- `Game.archivedAt` 不為 null 就是已封存。`GET /games` 仍會列出封存的遊戲，由 client 自行分組。

| 封存期間 | 行為 |
|---|---|
| 瀏覽歷史、下載 blob、匯出 | 照常 |
| 裝置綁定（`PUT`／`DELETE .../binding`） | 照常；新裝置要先綁定路徑才能還原到本機 |
| 建立 snapshot（上傳）、complete、fail、發布、釘選、備註、解決衝突 | 409 `game_archived` |
| 改名、刪除、同步目標、保留設定 | 409 `game_archived` |
| 保留策略與清除 | 停止；寬限期內的版本也保留，`purgeAt` 為 null |

封存與軟刪除是兩個獨立狀態，且不可並存：刪除會在寬限期後清掉所有版本，因此封存的遊戲必須先解封才能刪除。資料庫也有 CHECK 約束。

併發由遊戲列鎖保證：封存與所有寫入 transaction 都先鎖定同一列，寫入取得鎖後才檢查封存狀態。
進行中的 complete 要嘛在封存前完成，要嘛收到 `game_archived`。封存時所有裝置的 pending snapshot 會標記為 failed，解封後不會有過時的上傳復活。

解封後立即恢復普通行為。封存前就在寬限期內的版本重新計算完整的寬限期，不會一解封就消失。

### 客戶端接線

1. 輪詢 `GET /games`，`archivedAt` 有值時停止該遊戲的自動與手動上傳、自動下載，並停用上表中的變更操作。
2. 任何寫入收到 `game_archived` 時視為暫停：保留本機變更與待上傳工作，不重試，也不自動解封。
3. 還原到本機照常：綁定路徑、下載 blob、備份、套用。
4. 解封後重新掃描並以**新的** `operationId` 建立 snapshot，不可重送封存前未完成的建立請求：
   - 失敗紀錄還在時，`complete` 回 409 `snapshot_already_failed`，重送建立請求得到 `status: failed`。
   - 失敗紀錄最多保留到封存後約 48 小時（上傳期限加 24 小時），封存期間也照常清除。之後 `complete` 回 404 `snapshot_not_found`，
     重送建立請求則會被當成**新的上傳**，可能把過時的內容送出。
   - 例外是封存前已完成、但回應遺失的上傳：只要該版本還在，解封後重送原請求會得到原本的結果。
   - Rust core 無法分辨這兩種情況，因此解封後原樣重送一次來確認，且**只採用 `completed` 的結果**；其他結果一律以 `fail` 放棄，
     再重新掃描並以新的 `operationId` 上傳，不會完成過時的內容。
5. `archivedAt` 有值且 `hasMissingBlobs` 為 true 時不可自動修復，也不得建立修復 snapshot（`createSnapshot` 會得到 `game_archived`）。顯示缺檔警告並提示使用者先解封，
   解封後再依一般修復流程按 hash 補傳 blob（不建立新 snapshot）。封存期間匯出或下載也可能發現損壞，使 `hasMissingBlobs` 變成 true。

Android 的實作與限制見 [Android README](../client-android/README.md#遊戲封存與解封)。

### Rust core 與 Windows 桌面版

```rust
engine.set_archived(&game_id, true)?    // 封存；false 為解封，接著重新掃描同步
engine.sync(&game_id)?                  // 封存時回 Status::Archived { pending }，不傳輸任何檔案
engine.export_snapshot(&snapshot_id, &path)?  // 拒絕已綁定的存檔位置，其餘同 api.export_snapshot
```

- `Status::Archived` 序列化為 `{"state": "archived", "pending": true}`；`pending` 表示本機有還沒同步的內容，檔案都留在原處。
- `set_archived` 與同步、還原共用每款遊戲的互斥鎖：進行中的同步完成後才送出封存，封存前也先確認上次結果不明的上傳。
- 本機關閉自動同步的遊戲，解封時只解除封存而不同步，`set_archived` 回 `None`。由其他裝置解封時，介面輪詢得知後呼叫 `clear_archived_status` 清除過期的封存狀態。
- 上次的結果無法先確認時，封存、還原、發布等操作不會執行並回傳錯誤；得到 `Ok` 就代表操作已執行，其中的狀態是接著同步的結果。
- `publish`、`resolve`、`upload_held`、`choose` 在封存時回 `Error::Api`，代碼為 `game_archived`。
- 還原、選版、發布與解決衝突前都先確認版本屬於指定的遊戲，不符就拒絕，不寫入本機或 server。
- 同步途中被其他裝置封存時，寫入得到 `game_archived` 後停止；自動下載在改寫本機檔案前再查一次。
- Linux `savehub daemon status` 把 `archived` 顯示成「已封存，暫停同步」；有未上傳變更時會一併說明。
- `restore` 與 `restore_file` 照常。解封後仍是還原狀態，等使用者決定才上傳，即使封存前有一筆遺失回應的上傳已經成立，或還原的內容剛好等於本機過時的 base。
- 封存期間可設定路徑；但上次上傳的結果還沒確認時會拒絕，需先解封並同步。
- 封存與缺檔補傳：封存時不補傳；補傳途中被封存時，傳完當下的檔案就停止。解封後的第一次同步會重新檢查，即使封存前已試過無法補齊。

## 匯出整款遊戲的指定版本

`GET /api/v1/snapshots/{snapshotId}/export` 回傳 ZIP 串流，需要一般的 Bearer token。版本由 snapshot ID 指定；要匯出最新版就用 `Game.latest.id`。

```text
manifest.json                 第一個項目
dir-save/slot1/a.sav          kind=directory 的目標 save
file-config                   kind=file 的目標 config
```

- `manifest.json` 的 `files[]` 是一般 manifest 項目加上 `archivePath`，`hash` 為 SHA-256。
- 前綴避免單檔與目錄目標相撞，也避開 `con` 這類 Windows 保留名稱。
- 單檔目標沒有原始檔名，client 可從自己的 `localPathHint` 得知。
- 沒有檔案的目標只出現在 `targetKeys`，不會有 ZIP 項目。
- 涵蓋範圍以 `targetKeys` 為準，不可由 `snapshot.status` 推斷。衝突的本地版本只含該裝置提交的目標；釘選救回後 `status` 會顯示 `completed`，
  內容仍是同一個子集。要完整的遊戲請匯出最新版，或在 `targetKeys` 少於目前同步目標時提示使用者。
- 匯出前會以與上傳相同的規則重新檢查路徑；不安全或相撞時回 400，不會產生檔案。

Server 邊讀邊壓縮，不在 NAS 建立暫存檔，也不改變最新版、綁定、`linked` 或 base。Client 同樣不可因匯出而推進 base。

### 失敗與完整性

開始傳送前會檢查儲存區、所有 blob 是否存在及大小是否相符，有問題就回一般的 JSON 錯誤。
傳送途中逐檔重算 SHA-256；不符或讀取失敗時，server 直接中斷連線，且 ZIP 沒有中央目錄。發現問題的 blob 會先取得與上傳、清理相同的鎖，重驗磁碟上現行的檔案，確認遺失或損壞才標記，讓仍持有檔案的裝置補傳；
暫時的讀取錯誤與儲存區離線不會標記。

HTTP 狀態碼 200 只代表開始傳送。Client 必須：

1. 寫入目的地旁的暫存檔，不可直接寫入使用者選的檔名。
2. 確認回應正常結束，沒有傳輸錯誤。
3. 以中央目錄開啟 ZIP（Kotlin 用 `ZipFile`，不要用 `ZipInputStream` 判斷完整性），確認 `formatVersion` 為 1。
4. 確認除 `manifest.json` 外的項目與 `files[].archivePath` 完全相同，沒有缺少、多餘或重複。
5. 逐項解壓並比對 `size` 與 `hash`。
6. 全部通過才改名為正式檔案並顯示成功；任何一步失敗就刪除暫存檔。

不支援續傳，也沒有 `Content-Length`。進度可用已解壓的位元組數對 `totalBytes` 估算，下載量不會等於 `totalBytes`。

Android 若用 SAF 無法原子改名，先存到 app 的快取目錄驗證，再複製到使用者選的位置，並比對複製後的長度與雜湊。

## 相容性

- 只新增欄位、端點與錯誤碼。舊 client 忽略 `note`、`archivedAt`，對封存遊戲的寫入會收到 409。
- 新 client 連到舊 server 時沒有這兩個欄位：`note` 視為空字串，`archivedAt` 視為 null；新端點會回 404 `not_found`。
- 所需的 schema 在 `0010_version_management.sql`，只新增欄位，不依賴其他編號的 migration。升級後不支援降版。
