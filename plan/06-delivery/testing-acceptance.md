# 測試與驗收

## MVP 驗收

- Docker Compose 可啟動 Caddy、API、PostgreSQL。
- Windows GUI 可透過外網 HTTPS 登入。
- 使用者可為一款遊戲選擇多個檔案與目錄。
- Windows 預設自動同步。
- 大檔案可分段上傳並從中斷處續傳。
- Server snapshot 預設保留 20 版加近 7 天每日一版。
- 本地備份預設保留 5 份。
- 衝突 UI 顯示時間、裝置，並高亮最新版本。

## Server Tests

- register / login / refresh。
- revoked device cannot sync。
- sync target CRUD。
- blob upload / download requires auth。
- user cannot read another user's blob by hash。
- blob hash mismatch is rejected and leaves no file。
- registration closed by default, even with no users。
- pending snapshot not latest。
- base mismatch creates conflict。
- two concurrent completes on same base: exactly one becomes latest。
- conflicted snapshot keeps all its blobs。
- retention worker does not delete pinned snapshot。
- retention keeps the last snapshot of each recent day。
- retried create / complete adds no version and no conflict。
- device submitting some targets leaves other targets untouched。
- binding a target that already has remote files cannot overwrite them silently。
- emptying a target needs confirmation。
- stale base, including a purged one, ends in conflict。
- resolve / publish rejected when latest changed。
- cleanup never removes a blob referenced by a concurrent create。
- interrupted chunked upload resumes, also after server restart。
- wrong or empty blob directory blocks reads, writes and cleanup。
- low disk space rejects upload。
- unportable or case-colliding paths rejected。
- every resource of another user returns 404。
- events reach only the owner's devices, only after commit, and carry no content。
- refreshed / expired / revoked token closes the event connection。
- slow event subscriber never blocks others and collapses into one resync。
- polling clients work unchanged without the event connection。

## Windows Tests

- selected file target enters manifest。
- selected directory target enters manifest recursively。
- `.savehub` excluded。
- offline change creates pending job。
- restore creates backup。
- restoring one file changes only that file, keeps the base, and waits for the user before uploading。
- lost create / complete / publish response is retried with the original request, also after restart, without overwriting newer remote progress。
- conflict shows both versions.
- 封存期間不上傳、下載、發布或補傳，本機變更與結果不明的上傳都保留；仍可還原到本機。
- 解封後重新掃描，以新的 `operationId` 上傳；封存前未完成的版本不會被完成，封存期間還原的內容不會自動上傳。
- 遺失回應的發布在封存期間再次發布被拒後，解封再發布仍得到第一次的結果。
- 關閉自動同步的遊戲解封時不同步，封存狀態立即消失。
- 補傳途中被封存時停止後續上傳。
- 以其他遊戲的版本還原、選版或發布時拒絕，本機與 server 都不變。
- 離線而沒有執行的操作回報失敗。
- 匯出到任何已綁定的存檔位置（含子資料夾與連結）時拒絕。
- 套用清單規則的途中與之後，輪詢、即時通知、手動同步、選邊、上傳還原版本與重新啟動都不上傳或繞過；使用者開始後，第一版就包含所有已綁定的目標。
- 清單規則只套用一部分時不恢復同步；既有遊戲處於封存、衝突、待復原或 `Held` 時拒絕套用；加入既有遊戲時，既有位置一起等待，自動同步設定不變。
- 預覽首次同步後內容、連結或保留狀態改變時，或已解除等待後重放，都不能用舊 token 開始；等待期間還原舊版可經由 `Held` 恢復無死路；封存與中斷狀態優先於等待狀態；混合目標的衝突與清空預覽與實際計劃一致。
- 自動同步遇到配額超額（`quota_exceeded`）後不走失敗退避，也不會因斷線重連、定期完整掃描、watcher 重建、儲存保留設定或無關即時通知重試；手動重試或本機存檔、遠端版本標記與同步目標設定有實質變更後才會重新評估，且保留封存、手動模式與錯誤呈現。
- 遊戲設定可重新命名；只改名稱，不啟動同步。封存中的遊戲不能改名。

## Linux CLI Tests

下列為一般驗收項目，撰寫時未執行。`master` 已有憑證、歷史釘選、清空 token、中斷、版本匯出還原與衝突；`history --status`、遊戲改名與清單首次同步在待審 `feat/linux-cli`（`7155ed5`），尚未合入。

- 拒絕命令列傳密碼；無金鑰圈時不靜默改存明文檔。`logout` 後 token 清除，後續命令以未登入結束。
- `history --status completed|conflicted|trashed` 只列出對應狀態；寬限期版本可釘選救回，取消釘選後可再進入寬限期。
- 本機為空而遠端仍有檔案時，須提供當次 `--confirm-empty-token`；舊 token 或內容已變時拒絕。
- 替換中斷後須明確選擇 `--interrupted restore` 或 `--interrupted keep`，未選擇前不同步。
- 整版 ZIP 匯出不覆寫既有檔案，也不寫進已綁定存檔位置；整版還原在沒有可套用目標時拒絕。`restore --path` 只換一個檔案。
- 衝突列出時間、裝置並高亮最新版；未選擇前不覆寫本機或遠端。
- `game rename` 只改名稱，不啟動同步；封存中拒絕改名。
- 清單搜尋、偵測與預覽不寫入設定。套用須 `--confirm --apply`；之後遊戲等待首次同步。`sync <遊戲>` 先列出預覽與 token，非互動須另一次 `--start-token`。`--yes`、`watch` 與 `savehubd` 不代替開始。

## Linux Daemon Tests

- 從乾淨的 checkout 可建置 `savehub` 與 `savehubd`，封裝檔包含兩者與 systemd user unit。
- 配額超額後斷線再連線不會重試上傳；本機存檔或遠端版本改變，或手動同步時才會。
- 對關閉自動同步的遊戲執行 `savehub daemon sync` 並下載新版後，`savehubd` 閒置時不會每秒掃描。
- `savehubd --json` 在正常停止與登入失效時，最後一行都是 `finished`。
- 停止時等進行中的同步與 token 換發結束，重新啟動後不需重新登入。
- 封存的遊戲在一般與具名同步時都不上傳也不下載。

## Android Tests

- SAF permission persists after restart。
- user can select local game library root。
- manual upload / download works。
- app does not require `/Android/data`。
- restoring one historical file changes only that `(targetKey, path)`, keeps the base, and does not publish。
- 版本備註可新增、修改與清空；連到舊版伺服器或遊戲已封存時顯示原因，不誤報成功。
- 匯出 ZIP 在截斷、雜湊不符、路徑不安全、取消或空間不足時不留下可誤認為完整的檔案，也不覆寫既有檔案；救回的衝突版本會提示未包含的目標。
- 選到既有的 0 位元組 `savehub-*.zip` 後，在開始寫入前取消、位置被拒絕或程序重啟，該檔都不會被刪除，且會提示可能留有空檔；開始寫入後取消則清除未完成的輸出檔。
- 匯出到同一供應者的已綁定目錄或其子目錄時拒絕寫入，且已下載的內容可改存他處；點對話框外部不會清掉下載。
- 備註送出失敗（例如離線）後，輸入的內容仍在編輯視窗中，可直接重送。
- 編輯備註期間遊戲被其他裝置封存時，停用儲存且草稿仍在；封存的遊戲仍可匯出歷史版本。離線歷史會顯示備註，但沒有匯出與編輯按鈕。
- 未開啟背景同步時沒有排程；開啟、重開、改條件後仍只有一個；登出或換帳號後為零。
- 背景作業遇到封存、衝突、首次連結、移除、清空或覆寫時不寫入，且相同事項只通知一次。
- 背景與前景同時需要換發 token 時，不會重複使用同一枚 refresh token。
- 大量上傳與下載可從畫面及通知取消，再次同步可接續；還原寫入途中終止程序後可復原。
- 從背景無法啟動前景服務時改為通知；Android 15 的 dataSync 時限到達時停止且不當機。
- 離開前景時 WebSocket 關閉；提示不觸發掃描或傳輸。
- 待審 `t3/android-archive-history-cache`（`17a19bf`）另含：遊戲庫與清單套用頁共用 SAF 選擇器並顯示授權結果；配額超額後暫停背景重送並保留未完成上傳；掃描取消在連結、建立或完成前生效。尚未合入，不得當成 `master` 已交付。

## 跨端案例

- NAS 管理員以本機指令匯入清單或核准投稿後，Windows 與 Android 在 `revision` 改變時更新快取；未審內容不進入搜尋。`master` 的 Linux CLI 不會因匯入而改變。
- 離線或舊版伺服器時，Windows、Android 與待審 Linux CLI 可改用內建 7 筆種子或上次通過驗證的快取，手動同步不受阻擋。
- Windows 套用清單後須由使用者開始首次同步；其他裝置照常同步。待審 Linux CLI 同樣須另一次 token 才開始。
- 任一端改名後，其他端下次讀取遊戲清單應看到新名稱；改名本身不觸發同步。
- E2EE 僅有評估文件，跨端案例不包含加密傳輸或金鑰交換。

## Large File Scenario

```text
1. Select a large save file.
2. Generate manifest.
3. Create snapshot.
4. Upload missing blobs.
5. Complete snapshot.
6. Download and verify hash.
```
