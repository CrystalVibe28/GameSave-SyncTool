# 同步流程

> **狀態：已實現於 `api/openapi.yaml`。**

## 上傳流程

```mermaid
sequenceDiagram
  participant C as Client
  participant A as API
  participant O as NAS 磁碟
  participant D as DB

  C->>C: 掃描已綁定的目標（任一失敗就中止）
  C->>C: 產生各目標的檔案清單 + SHA-256
  C->>A: POST create snapshot（baseSnapshotId = 本機最後成功同步的版本）
  A->>D: 鎖定遊戲，檢查設定版本、綁定與清空保護
  alt 內容與最新版相同
    A-->>C: 200 completed（不建立新版本）
  else 有變更
    A-->>C: 201 snapshot id + missing blob hashes + maxUploadBytes
    loop 每個缺少的 blob
      C->>A: PUT /blobs/{hash}（大檔以 Content-Range 分段）
      A->>O: 附加到暫存檔並累積 SHA-256
      A->>O: 最後一段且 hash 相符才原子改名
    end
    C->>A: POST complete snapshot
    A->>D: 鎖定遊戲、確認 blob、比對 base 與 latest
    alt base == latest
      A->>D: 補齊未提交的目標，成為 latest
      A-->>C: 200 completed
    else base != latest
      A-->>C: 409 snapshot_conflict（本地版本已保存）
    end
  end
```

`baseSnapshotId` 是產生這次變更所依據的版本，**不是剛從 server 查到的 latest**。只有以下情況可以推進本機的 base：

- 成功套用一個遠端 snapshot。
- 上傳得到 completed。
- 衝突解決完成：base 改為使用者據以選擇的衝突版本內容。選本機時它就是新的最新版；選遠端時，本機沒再改過就會下載，改過則重新比對。
- 首次連結時使用者選擇本機：以畫面上顯示的遠端版本作為 base，否則 complete 必定衝突。
- 遠端版本較新，但本裝置綁定的目標內容都與 base 相同。

查詢 latest 不得改動 base，否則離線裝置會無聲覆蓋其他裝置的進度。

## 首次連結

裝置綁定一個遠端已有檔案的目標時（新裝置、重灌、補綁、改路徑），`linked` 為 false，上傳會得到 `target_link_required`：

- 本機與遠端相同：直接上傳，server 會自動標記已連結。
- 本機空白：下載並套用後，以 `linked: true` 更新綁定。
- 兩邊不同：由使用者選擇。選遠端則備份後套用；選本機則直接以 `linked: true` 更新綁定再上傳，遠端舊內容仍在歷史中。
- 遠端只剩被排除的檔案：server 以完整清單判斷，仍視為已有內容。本機沒有涵蓋的檔案時直接連結；本機有檔案時由使用者選擇。兩者都保留遠端被排除的檔案。

### 套用清單規則後

Windows 與 Linux（Rust core）套用公共清單規則後，遊戲進入「等待開始首次同步」，由使用者看過每個位置會上傳或下載什麼，再明確開始：

- 等待期間整款遊戲不上傳也不下載，包含既有位置。Server 要求一次提交所有已綁定的目標，不能只暫停新位置。
- 狀態存在本機資料庫，第一個目標綁定前就設下。輪詢、WebSocket 提示、檔案變動、手動同步、開啟自動同步與重新啟動都不會解除；等待期間也不可透過選邊或上傳還原版本繞過，且封存、替換中斷與未解決衝突優先於等待狀態。
- 只套用一部分時一樣等待，不自動恢復。既有遊戲若處於封存、衝突、待復原、未確認上傳或 `Held` 則拒絕套用；沒有建立任何目標就失敗時，照常同步。
- 預覽不算同意。開始時必須帶上預覽的跨程序確定性 token，位置、本機內容、連結或保留狀態、同步設定、未綁定清單或遠端版本有變，或遊戲已解除等待時就拒絕，要重新確認。
- 開始後依上述首次連結規則進行，兩邊不同或需確認清空時先請使用者選擇，衝突時先上傳本機版本建立衝突再選；若等待期間曾還原舊版到本機（`Held`），解除等待後先回到 `Held` 由使用者決定去留，不產生死路。自動同步設定不變；關閉時只同步這一次。
- 使用者自行加入位置的流程不變，加入後就會同步。遊戲已在等待時，加入位置不算開始。

## 清空保護

某個目標在遠端有檔案、這次卻提交空清單時，回傳 `empty_target_unconfirmed`。使用者確認後以 `confirmEmpty: true` 重送。

確認只對使用者看見的那次清空有效：client 以目標、所有目標的掃描內容、設定版本與遠端版本算出 token，任何一項改變就重新詢問，不會沿用到之後才變空的目標。

本機沒有清空、只是遠端在 base 之後才新增檔案的空目標不需詢問：連同其他變更一起上傳後，base 不符會成為衝突，不會清除遠端檔案。

根目錄不存在或讀取失敗屬於掃描錯誤，不可當成空清單提交。

## 下載流程

```text
1. Client 查詢 snapshot，取得 manifest。
2. 只處理本裝置已綁定的目標。
3. 以 GET /blobs/{hash} 下載缺少的 blob 到 temporary directory，驗證 SHA-256。
4. 檢查所有目的路徑，有不相容的檔名就整批停止。
5. 確認本機內容仍與使用者看到的一致，否則重新比對。
6. 備份目前本地同步目標。
7. 寫入 staging 後套用。符合排除規則的本機檔案一律不刪。
8. 更新本機 base。
```

## 還原歷史版本

- 預設只還原本機：走下載流程，但**不改動 base**，之後的變更仍以原本的 base 上傳。還原後的內容在檔案再次改變前不會自動上傳，也不會被遠端新版覆蓋；放寬過濾規則不算檔案改變。因此還原後若改過同步設定，只新增檔案時不會自動上傳，需由使用者選擇上傳為最新版；既有檔案改變或刪除仍照常上傳。
- 歷史版本沒有的檔案會被移除，包含當時被排除、之後才納入同步的檔案。還原前必須預覽這些移除，執行時本機掃描結果（含規則改變的影響）與預覽不同就拒絕，並先備份。
- 只還原一個檔案：以 `targetKey` 與 `path` 指定該版本中的一個檔案，只寫入它，不移除也不改動其他檔案與目標。只差大小寫時採用本機寫法。
  - 預覽、執行前核對本機內容、hash 驗證、備份整個目標與中斷回復都與還原整個版本相同。預覽只能用來還原同一個檔案。
  - 以下情況拒絕：目標未綁定、版本屬於其他遊戲、檔案不在該版本或已被排除、需要移除其他檔案才放得下（檔案與目錄同名），以及替換中斷後尚未選擇存檔。
  - 同樣不改動 base，還原後的整份本機內容（包含其他尚未上傳的變更）等到檔案再次改變或使用者選擇上傳，才以原本的 base 上傳。檔案本來就相同時不做任何事，其他變更照常同步。
- 發布為最新版：`POST /snapshots/{id}/publish`，不需重傳 blob；其他裝置會跟進。

## 衝突流程

```text
local baseSnapshotId = A1
server latestSnapshotId = A2
client 建立 A3 並上傳所有 blob
-> complete 時 server 標記 A3 為 conflicted，建立 conflict，回 snapshot_conflict
-> client 暫停該遊戲的自動同步，遊玩與本地備份照常
-> UI 顯示兩個版本的裝置、存檔時間與上傳時間，高亮 server 最新版
-> 使用者選擇，client 帶 expectedLatestSnapshotId 呼叫 resolve
   -> keep_local：server 把 A3 發布為新的最新版
   -> keep_remote：server 標記已解決，client 接著套用最新版
-> 若最新版已改變，回 latest_changed，重新顯示後再選
```

每台裝置在每款遊戲最多一個未解決衝突；解決前再上傳會得到 `conflict_open`。

## 離線流程

```text
1. Client 偵測本地變更，保存 pending upload job（多次變更合併，保留最早的 base）。
2. 網路恢復後重新掃描並上傳。
3. base 一致則完成；不一致則本地版本仍會完整上傳，再進入 conflict。
```

離線太久、base 已被 server 清除時，一樣進入 conflict。

## 封存期間

- 讀到 `archivedAt` 或收到 `game_archived` 時，停止上傳、自動下載、發布、解決衝突與缺檔補傳。本機檔案、base 與結果不明的上傳都保留，不自動重試，也不自動解封。
- 明確還原到本機照常，仍不改動 base。解封後還是等使用者決定才上傳。
- 解封後先確認封存前沒有收到回應的上傳，再重新掃描；需要上傳時使用新的 `operationId`。封存前未完成的版本已失敗，不會被完成。關閉自動同步的遊戲解封後，等使用者手動同步才做這些事。

完整規則見 [版本管理](../../docs/version-management.md)。

## 失敗保證

- 上傳失敗：snapshot 不可成為 completed。
- 兩台裝置同時上傳：只有先完成者成為 latest，另一方進入 conflict。
- 回應遺失：以相同 `operationId` 重試，不會產生重複版本或衝突；內容與最新版相同的上傳也一樣。發布歷史版本則以相同參數重送。即使最新版已再推進，都回傳原結果。
- Rust client 在送出 create 與 complete 前，先把完整請求（create 含 `operationId` 與 `baseSnapshotId`）存入本機資料庫。沒有收到回應時，該遊戲的下一個操作（同步、還原、改路徑或規則等）會先原樣重送，重新啟動後也一樣：
  - create 回 completed：以送出當時的檔案清單與回傳的版本作為 base，再比對目前檔案與最新版。
  - create 仍是 pending：還沒成為最新版。呼叫 fail 放棄，從不變的 base 重新掃描上傳，不發布可能過期的內容或清空確認。
  - Server 明確拒絕（4xx 錯誤碼）才放棄記錄；逾時、401、408、429、5xx 與代理的錯誤頁都保留到下次確認。結果確認前不可改路徑，否則舊位置的內容會被記成新位置的 base。
- 發布沒有收到回應時，保存來源版本與第一次的 `expectedLatestSnapshotId`，但不自行重送，因為使用者看到的是失敗。使用者再次發布同一版本時沿用第一次的值：已成功就得到原結果；沒成功而最新版已改變則回 `latest_changed`，重新核對後才以新的最新版發布。
- 下載失敗：不更新本機 base。
- 還原失敗：以替換前寫入的 journal 與 backup 回復原狀；當機時於下次同步前先回復，不會把半新半舊的內容當成本機變更上傳。
- 回復時保留中斷期間的其他變更。若回復後的內容與替換前不同，就可能新舊混合：該遊戲暫停同步並記錄在本機資料庫，重新啟動或檔案再變動都不解除，直到使用者預覽後選擇「使用目前的存檔」，或還原中斷前的備份或其他涵蓋所有目標的版本。沒有備份也沒有遠端版本時，列出目前的檔案供確認後繼續。
- Hash 不符：中止套用。

## 遺失 blob 補傳

`Game.hasMissingBlobs` 為 true 代表最新版引用了遺失的 blob。blob 以 hash 共用，client 補傳 blob 本身即可修復既有最新版，**不建立或 complete snapshot**：

1. client 重新掃描已綁定且符合篩選規則的目標，並取得該 `latest.id` 的完整 manifest。
2. 只對本機檔案路徑、hash、size 都與 manifest 相同者，先 `HEAD /blobs/{hash}`（200 略過），404 才 `PUT /blobs/{hash}`（可先從 `Upload-Offset` 續傳）。不讀取或上傳未綁定、已排除路徑或本機內容不同的檔案。
3. 補傳完成後重讀 `GET /games/{id}` 旗標。多台裝置同時補傳同一 hash 時，晚到者遇已存在 blob 得 204、遇 409 `upload_in_progress` 則稍後以 `HEAD` 確認；兩者都不是衝突，不進入 conflict，也不推進 `latest` 或改變任何裝置的 base。
4. 若仍有本機提供不了的缺檔（未綁定、已移除或已排除目標、本機無相同內容），client 明確提示並停止自動重試；由持有完整內容的其他裝置補傳或由管理者從備份還原。

舊版 server 未提供 `hasMissingBlobs` 時照常做一般同步。一般使用者上傳（本機內容有變更）仍使用 create 回傳的 `missingBlobHashes` 補齊後 complete 的原有流程。`createSnapshot` 對「內容相同但提交目標有缺檔」仍保留回 201 修復版本的 server 相容行為，供舊 client 使用；本系統 client 的純缺檔補傳不走這條路徑。
