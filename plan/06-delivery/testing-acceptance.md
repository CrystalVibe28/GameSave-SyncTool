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
- 版本備註只接受 completed／conflicted 版本與非 null 字串（最多 500 個 Unicode 碼點）；封存與軟刪除不可並存，封存期間上傳、complete、發布、釘選、備註、解決衝突與改名回 409 `game_archived` 且暫停寬限期與清理，解封後重新起算寬限期。
- 整版 ZIP 匯出只讀取，不改變最新版、綁定或任何裝置的 base；其他使用者的快照沿用 404 隔離規則。
- 配額預設無限制；`quotaUsedBytes` 按單一使用者去重後的 blob 計算（含寬限期資料與 `missing` 記錄），不同使用者互不分攤也不互相影響。
- 超過配額回 403 `quota_exceeded`（非 507 `storage_full`）；並發預留與 `.part` 部分檔計入控管，不因重試或重啟突破上限。配額只能由 NAS 本機管理指令設定、查詢與清除，並寫入稽核日誌。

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
- WebSocket 提示只提早輪詢並重讀畫面，不繞過輪詢結果或遊戲的自動同步設定；斷線、停止或輪詢失敗時恢復原本輪詢週期，登出或切換帳號後關閉連線。

## Linux CLI Tests

下列為一般驗收項目，撰寫時未執行。

- 拒絕命令列傳密碼；無金鑰圈時不靜默改存明文檔。`logout` 後 token 清除，後續命令以未登入結束。
- `history --status completed|conflicted|trashed` 只列出對應狀態；寬限期版本可釘選救回，取消釘選後可再進入寬限期。
- 本機為空而遠端仍有檔案時，須提供當次 `--confirm-empty-token`；舊 token 或內容已變時拒絕。
- 替換中斷後須明確選擇 `--interrupted restore` 或 `--interrupted keep`，未選擇前不同步。
- 整版 ZIP 匯出不覆寫既有檔案，也不寫進已綁定存檔位置；整版還原在沒有可套用目標時拒絕。`restore --path` 只換一個檔案。
- 衝突列出時間、裝置並高亮最新版；未選擇前不覆寫本機或遠端。
- `game rename` 只改名稱，不啟動同步；封存中拒絕改名。
- 清單搜尋、偵測與預覽不寫入設定。套用須 `--confirm --apply`；之後遊戲等待首次同步。`sync <遊戲>` 先列出預覽與 token，非互動須另一次 `--start-token`。`--yes`、`watch` 與 `savehubd` 不代替開始。等待期間 `upload --from-held` 拒絕上傳還原版本。
- 投稿檔若不是一般檔案（例如目錄或 FIFO）會在開啟前拒絕。
- 可經外網 HTTPS 登入並同步使用者自選的檔案與目錄；離線累積的本機變更在恢復連線後同步。
- 可顯示帳號配額用量與上限；上傳遇 `quota_exceeded` 時明確回報配額錯誤且不產生新的 completed 版本。
- `watch` 的 WebSocket 提示只提早輪詢；連線中斷或輪詢失敗時恢復原輪詢週期，輪詢仍為正確性來源。
- `savehub diagnostics` 不帶 `--output` 或只帶 `--output`（含搭配 `--yes`）只輸出預覽，不建立檔案或資料目錄；單獨 `--confirm` 或 `--confirm=false`／`--confirm=true` 以參數錯誤（退出碼 2）拒絕。只有 `--output <檔案.json> --confirm` 才寫檔；`--json` 時結果含 `written`／`diagnostics`，未確認的 `--output` 只輸出一份含 `exitCode` 的 JSON。
- 診斷隱私白名單：未登入、離線時均可使用且不連線、不同步；不讀金鑰圈或 token 檔，`loginState` 恆為 `unknown`，`tokenStore` 與 `dbState` 只取白名單列舉值。`savehubd` 執行期間仍可唯讀預覽。輸出只有版本／平台／架構、統計與各遊戲狀態及布林旗標，不含帳號、裝置或遊戲名稱、任何識別碼、伺服器網址、絕對路徑、錯誤原文、權杖或存檔內容，也不含跨行程 `lastError` 或 `savehubd` 記憶體狀態；換帳號後只剩備份的遊戲仍以序號列出。
- 診斷 SQLite 唯讀與 WAL 一致性：不建立資料目錄、不遷移 DB、不新建 WAL／SHM；無 WAL 或零長度 WAL 以 `immutable=1` 讀取並於讀後複核，有內容 WAL 必須有既有可讀 `-shm` 且在單一唯讀交易查詢。缺 SHM、sidecar 為符號連結或讀取期間 WAL 狀態改變時回 `dbState: unreadable` 並拒絕寫檔；主檔可讀且無未完成 WAL 時，資料目錄唯讀仍可預覽。
- 診斷寫檔安全：不覆寫既有檔案，拒絕目的地或任一祖先為符號連結；拒寫進資料目錄、`client.db` 及其 WAL／SHM、鎖定檔、token 檔或已綁定存檔位置（單檔目標只擋同一檔案，備份 `dir` 視為目錄）；DB 不可讀而無法確認綁定位置時拒絕寫檔。以同目錄暫存檔完成不覆寫寫入，權限 `0600`，失敗不留半成品。

## Linux Daemon Tests

- 從乾淨的 checkout 可建置 `savehub` 與 `savehubd`，封裝檔包含兩者與 systemd user unit。
- 配額超額後斷線再連線不會重試上傳；本機存檔或遠端版本改變，或手動同步時才會。
- 對關閉自動同步的遊戲執行 `savehub daemon sync` 並下載新版後，`savehubd` 閒置時不會每秒掃描。
- `savehubd --json` 在正常停止與登入失效時，最後一行都是 `finished`。
- 停止時等進行中的同步與 token 換發結束，重新啟動後不需重新登入。
- 封存的遊戲在一般與具名同步時都不上傳也不下載。
- 可由 systemd user service 啟動；離線、未解決衝突、首次連結、清空確認或登入失效時不覆寫本機或遠端存檔，需要使用者選擇時暫停該遊戲並提示以 CLI 處理。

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
- 遊戲庫與清單套用頁共用 SAF 選擇器並顯示授權結果。
- 配額超額後暫停背景重送，並保留未完成的建立請求與結果不明的 `complete`；手動上傳或內容有實質變更後才重新評估。
- 掃描存檔期間取消，會在連結目標、建立版本或送出 `complete` 之前生效。
- 背景排程的網路條件（連線網路與選用的 Wi-Fi only／unmetered）、低電量不執行與選用充電條件均與設定一致；條件未滿足時不執行背景同步。
下列依引擎建議驗收項目撰寫時未執行；裝置端 SAF 授權與掃描情境須於實機或模擬器驗證，未實測不代表通過。

- 授權與掃描邊界：未授權或 SAF 授權失效時不探查本機資料夾；掃描只在已授權 SAF 根目錄內唯讀列必要項目（有深度／項目數上限、略過 `.savehub` 與系統／虛擬項目）並可取消，不讀存檔內容或雜湊，不存取 `/Android/data`。只針對 Winlator／mtool 結構（含 `drive_c` 與 `MTool/Games/`）及 MV／MZ／VX Ace 標記與已核准 `game_root` 規則建議，未確認位置不虛構；直接授權 `drive_c` 根目錄時，符合「有 `users` 加任一核心目錄（`windows`／`Program Files`／`Program Files (x86)`／`ProgramData`）」、「`windows` 加任一 `Program Files`／`Program Files (x86)`／`ProgramData`（無 `users` 亦可）」或「`users` 下使用者目錄有 profile 標記」任一條件才辨識為 `drive_c`；只有單獨 `windows` 或單獨 `users`（無上述搭配或標記）須維持一般遊戲庫掃描，不得當成 `drive_c`。
- 清單來源與明確確認：優先讀 NAS 已核准清單（按伺服器與帳號隔離快取），離線或舊版伺服器回退帳號快取或內建種子且不上傳本機資訊。建議須列出相對路徑、信心、依據、重疊與歧義（多規則、同名副本、僅檔名推測、大小寫衝突）；不自動綁定、不改檔、不改寫既有篩選、不啟動同步：清單入口須勾選確認且維持 `linked = false`，目標瀏覽器入口須於確認預覽對話框確認。
- 根目錄篩選防護與手動退路：目錄目標建議位於遊戲根目錄（`base = game_root`、相對路徑為空、建議包含規則非 `**/*`）且既有目標包含規則與之不同（如預設 `**/*` 或空陣列）時，確認預覽對話框與瀏覽器「使用此資料夾」皆阻擋綁定，並導向「編輯篩選規則」或清單套用；其他一般手動選路不受影響。未比對清單的資料夾與存檔留在 Winlator 容器內部等情境，提供結構說明、手動瀏覽、清單搜尋與投稿退路。

## NAS 巡檢與告警 Tests

下列為營運驗收項目，撰寫時未執行。

- 巡檢設為關閉時不執行背景排程；啟用時前一輪未完成則略過新觸發，正在上傳或清理的 blob 略過而不誤標。
- 儲存區標記不符、卸載或權限異常時中止巡檢且不批次標記 `missing`；確認檔案遺失或大小／SHA-256 不符才標記，重新驗證正確後自動清除標記；暫時性讀取錯誤（如 `EIO`）不變更標記而計入 `unreadable`。
- Webhook 預設停用；非 `https://` 或含帳號密碼的網址拒絕啟用，且不跟隨轉址。同一事件在冷卻期內只成功送達一次，傳送逾時或失敗不阻塞 API 或巡檢；payload 與日誌不含檔案路徑、使用者或遊戲名稱、權杖與 webhook 網址。
- `/metrics` 預設停用；啟用後只綁定設定的獨立位址、僅回應 `GET`／`HEAD`，不經 Caddy 對外提供，且標籤不含個資或檔案路徑。

## 封裝與發行驗收

下列項目須在對應 CI runner 或本機主機驗證；撰寫本文未執行任何 CI 或本機建置，也不聲稱已在 runner 實測、建立 tag 或發布 Release。

- 所有元件版本與 `VERSION` 一致；推送 `v*` tag 與 `VERSION` 不符時 GitHub `release.yml` 的 `version` job 失敗且不發布。Linux 封裝內容沿用「Linux Daemon Tests」首項（含 `savehub`、`savehubd` 與 `savehubd.service`）。
- GitHub PR 與推送 `master`：觸發 `ci.yml`（含版本核對與 E2E）及符合路徑過濾的 `desktop.yml`／`android.yml`；只產生測試結果與 GitHub Actions artifacts（NSIS、debug APK），不建立 tag、不建立 GitHub Release、不推送容器映像。
- GitHub 發行與演練：推送 `v*` tag 觸發 `release.yml` 時，須待 `version` 與 `ci`、`desktop`、`android`、`server`、`cli` 全數成功後，才由 `publish` job 建立正式 Release，附上 `*-setup.exe`（無 Authenticode）、`savehub-android-debug.apk`、`savehub-cli-linux-amd64.tar.gz` 與 `savehub-api-linux-amd64`；任一 job 失敗不發布，也不產生 `.sig`／`latest.json` 或容器映像。手動 `workflow_dispatch` 觸發 `release.yml` 只產生 artifacts 與執行摘要說明，不發布 Release。
- Forgejo 手動封裝與產物衛生：Forgejo `package.yml` 僅手動觸發，產物只留在 Forgejo 站內 artifact，不建立 tag 或公開 Release；所有管線產物均不含 `.env`、私鑰、keystore 或 token。
- Windows NSIS 與選用簽章更新界線：GitHub `desktop.yml`／`release.yml` 在 `windows-latest` 建置未啟用 updater 的 NSIS；只有 Forgejo `package.yml` 或本機手動建置能啟用選用簽章更新，啟用時須產出安裝檔、`.sig` 與 `latest.json`，且版本、`https://` 下載網址與簽章彼此對應；未提供有效端點與公鑰時執行期 updater 維持停用。
- Android debug 界線與安裝安全：GitHub 與 Forgejo 流程（含 GitHub Release 附件）均只產生 `assembleDebug` 的 debug 簽章 APK（`applicationId` 固定為 `io.savehub.android`），僅供側載測試，不包含 release keystore 簽章或商店上架。相同 debug 簽章且 `versionCode` 可相容升級時可直接覆蓋安裝，不需解除安裝；只有跨 runner／本機導致 debug keystore 不同或版本不相容時才無法直接覆蓋。解除安裝會清除 app 私有資料、設定、已持久化的 SAF 授權、未完成同步／還原紀錄與 app 內本機備份，任何需要移除舊版的驗收都必須先確認存檔已同步完成或另存至 app 私有目錄外，不得把卸載當成預設升級步驟。
- 選用更新遇非 `https://`、本機或範例網域端點、無效公鑰，或任何 `dangerous*`／`allowDowngrades` 設定時保持停用；只在使用者主動檢查並確認後安裝，同步或還原進行中不安裝，轉址至非 `https://` 時中止。

## 跨端案例

- NAS 管理員以本機指令匯入清單或核准投稿後，Windows、Android 與 Linux CLI 在 `revision` 改變時更新快取；未審內容不進入搜尋。
- 離線或舊版伺服器時，Windows、Android 與 Linux CLI 可改用內建 7 筆種子或上次通過驗證的快取，手動同步不受阻擋。
- Windows 與 Linux CLI 套用清單後須由使用者開始首次同步；其他裝置照常同步。Linux 非互動須另一次 token 才開始。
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

## 存檔安全與操作體驗

以下為[存檔安全計畫](save-safety.md)的驗收案例，編號對應[實作待辦](implementation-backlog.md#存檔安全與操作體驗)。以合成存檔、隔離帳號和臨時資料庫執行。事前記錄兩端內容雜湊、同步基準、伺服器最新版及可還原副本，事後逐一核對，不能只看畫面成功訊息。

| 編號 | 操作情境 | 通過條件 |
|---|---|---|
| 01 | 兩端套用相同案例，涵蓋單邊／雙邊改動、相同內容、首次連結、排除規則變動、離線與回應遺失 | Rust 與 Kotlin 同樣判斷方向及是否須確認。重試不重複發布，單純查詢不推進基準。 |
| 02 | 原檔 `1111`，下載 `2222`，備份完成後遊戲寫入 `3333` 並保留相同大小與修改時間。另測多檔連寫、鎖定、空間不足及 SAF 權限失效 | 新寫入不能被無聲取代。不能可靠驗證就停止，保留原檔、復原依據與基準。退避期間不忙迴圈重試。 |
| 03 | A 載入第 1 版後 B 發布第 2 版，A 再從記憶體中的第 1 版存檔。重跑 Android 模擬器、離線、忘記結束及手動接管情境 | A 遊玩期間不換檔，預先下載不改基準，分岔時兩份皆可找回。逾時不授權覆寫。 |
| 04a | Android 還原歷史、單檔或本機備份後重啟並執行背景排程。Windows 關閉自動同步，還原等於本機基準但已落後遠端的版本 | 沒有新寫入時不自動發布或被換回新版。固定期間繼續遊玩仍保留本機備份。解除固定重新比對，釘選不改變同步狀態。 |
| 04b | NAS 備份第 1 版，兩端同步到第 2 版後回復舊資料庫和 blob。另測最新版消失、已過寬限期的刪除項目及正常發布舊版 | 重新開放前可先救回到期項目。回退後暫停兩端自動寫入並提示比較，不誤報已同步。正常發布舊內容仍取得新版本。 |
| 05 | 同步目錄含真實的 `.recover`，換檔中斷後遊戲又寫入。分別在自動及手動模式下重啟，另測更新與結束程式 | 不破壞同名檔或中斷後的新進度。未完成的操作先復原或要求選擇，重複復原安全，無新舊混合版本被上傳。 |
| 06 | Android 離線匯出單份、整款及全部備份，在乾淨環境匯入。另測撤銷裝置、不同帳號、重複匯入、截斷、路徑越界、超額、取消 | 可還原原內容與釘選、備註。原帳號能找回備份與復原紀錄，其他帳號不可讀。匯入不改遊戲檔案、綁定、基準或遠端，不留下可誤認成功的半份備份。 |
| 07 | Windows 遷移途中斷電、備份磁碟離線、索引遺失、調低保留數，並讓後續備份超過保留上限 | 遷移未驗證前不刪來源。可從清單重建並實際還原。釘選及唯一未上傳進度不被輪替，缺少必要備份時不換檔。 |
| 08 | 新手在第二台裝置設定已有遊戲，再嘗試下載覆寫、選邊、取消、發布及清空。另測視窗隱藏、登入失效與通知權限被拒 | 操作前能辨識兩端版本、未上傳進度、受影響裝置及復原位置。取消不寫入。異常可從遊戲庫找回，相同通知不重複打擾。 |
| 08 | 暫停選版並保留待確認上傳，準備相符、不同、損毀三份本機備份，手動核對最新版。另測缺失空目標、無法連線及遊玩期間操作 | 只取得一次最新版清單，區分三種結果。缺少空目標視為內容不同。無法取得有效清單時不沿用上次結果。遊玩期間不發出核對請求。基準、暫停、備份、原請求及遊戲檔案均不變。 |
| 08 | Windows 遊玩或暫停期間拔除備份磁碟，重啟後仍斷線，再接回磁碟。另測解除暫停與重試同時發生，以及直接選版換檔 | 遊玩和衝突資訊保留，同一備份失敗只通知一次。離線退避到期只補做本機備份，解除暫停後不藉由重試傳輸。成功後重新發生失敗才再提醒。只有完成換檔並驗證所有綁定位置的備份才可藉此清除警告。 |
| 08 | Windows 上傳新內容，另一端下載同一目標、兩個路徑共用的相同內容。確認後套用已完整暫存的檔案 | 上傳與下載顯示實際方向與項目數，最後一項成功後顯示完成數。核對完整暫存不重複計為下載。換檔提示只在確認後出現。 |
| 08 | Android 在首次連結前、連結後但建立版本前、最後一次核對 NAS 後但完成版本前取消。重新開啟 Room 再比對。另測舊通知及主畫面等鎖期間取消 | 沒有發出的請求不會被重送。首次連結保留確認要求，已建立但未完成的版本可續傳。真正回應遺失仍能查證原結果。舊通知和等鎖畫面都不能取消另一個傳輸。 |
| 09 | 以 1,024 個各 64 KiB 的檔案比較初掃、快取命中、只改一檔及全量還原。另測每秒寫入排除日誌、單一遊戲失敗及大檔續傳 | 排除事件不妨礙真正存檔到期。重試只處理失敗項目。每個備份均可單獨驗證與還原。背景上下載共用一個上限，手動操作不受限。記錄讀寫量、耗時、尖峰記憶體及 CPU。 |
| 10 | Windows 實機與 Android Winlator／mtool 交替遊玩，測試斷網、重開機、安裝、相容升級、簽章不相容及解除安裝後重建 | 核對發行簽章與保留選項。升級不遺失進度或待復原資料。需移除前有可用的獨立備份。實測遊玩卡頓、磁碟負載及 Android 耗電，記錄裝置、建置類型、測量區間與未驗證項目。 |

原有測試通過不能代替上述情境。平台不支援的保護措施須記錄實際退回的安全行為，編譯成功與實機驗收分開列示。


### 工作分支補測（2026-12-30）

以下使用合成存檔、隔離 PostgreSQL 18 和本機 API。Windows 前端使用 Linux 上的無頭 Chrome 與模擬 Tauri 指令，另以 Windows GNU 目標檢查 Tauri。實機範圍見第 10 項。

| 項目 | 重現及通過條件 |
|---|---|
| 02、05 | 預覽後、穩定性等待中及中斷後，將上層目錄改指另一份相同內容。新換檔紀錄須先核對整批目標的實際目錄，原位置恢復前不改任一目標。舊紀錄沒有保存實際目錄，仍沿用舊有的綁定、連結與雜湊檢查。 |
| 03 | 遊玩時另一台裝置刪除遊戲，分別在清單更新前後結束遊玩。Windows 保留本機備份與基準，救回再重啟仍暫停。已知刪除時不得發出同步、租約或重建請求。 |
| 03 | Linux 清單快取已清空時，`play status` 仍能找回完整 ID。已刪除遊戲拒絕名稱、短 ID 與僅有 `--yes` 的請求。確認關閉後只做本機備份並結束遊玩，救回後保持暫停。 |
| 03 | 對含 468 款既有測試遊戲的隔離資料庫套用 0020，全部取得不同的救回識別碼。另以乾淨資料庫重現離線結束、再次遊玩、另一台裝置刪除又救回，確認保留原基準與暫停。舊伺服器沒有識別碼也要暫停。延遲清單不影響新遊玩階段。 |
| 03、08 | 在選版、預覽還原上傳、NAS 歷史核對時才發現救回。舊確認不得覆寫，重複送出仍拒絕，重新比對並選版後不會因同一次救回再暫停。即使檔案相同，再次救回也使恢復確認碼失效。 |
| 03、08 | Android 離線結束後重啟、再次遊玩，或收到延遲清單。回應屬於另一款遊戲時不得清除待核對紀錄。救回後拒絕沿用先前的上傳、最新版、歷史版及單檔還原預覽，本機備份仍可離線取回。 |
| 04 | 上傳第一段後改變世代，確認第二段未送出。模擬遊玩預覽時換代、清單世代型別錯誤及待查證快照回 404 後換代。重新連回原 NAS 不解除保護。 |
| 04 | 同裝置以新操作提交與最新版相同的內容後，舊 pending 不得遲到發布。空目標重建、缺少原始身分時，發布或衝突選本機版回 409，保留歷史。 |
| 07 | 首次建立 Windows 備份位置失敗、原磁碟標記遺失、切換磁碟後舊副本仍在、已綁定位置改指備份，均應停止可能混入或覆寫備份的操作。 |
| 08 | Windows 在預覽期間切換遊戲再切回，舊預覽與衝突查詢不能觸發操作。還原版上傳時離線或內容改變，須維持保護。保留原基準的分岔會產生衝突。 |
| 08 | Windows 從「稍後決定」恢復同步時，先顯示兩端差異。離線、取消或確認碼過期均不可解除暫停，核對通過後只啟動一次同步。 |
| 08 | Android 遊玩中、離線結束尚未核對、確認前存檔改寫、遊戲再次救回或 NAS 回退，都要維持暫停。確認恢復時保留原基準。從暫停狀態選本機版後取消分段上傳，保留續傳資料。建立或完成快照的回應遺失時，保留暫停和原請求，不自動重送。 |
| 08 | 取消時核對本次傳輸識別碼，驗證部分下載可續傳、提交前停止、換檔時已不可取消。一般排程不變，從「稍後決定」選版後取消仍暫停，NAS 選版失敗不殘留傳輸狀態。 |
| 08 | Linux 手動比對在離線時仍保留本機進度。舊確認碼不能接受本機、遠端或世代變動。明確恢復後仍保留分岔，遠端新版只下載到暫存。NAS 選本機空版須二次確認。處理中斷後的新寫入、還原或解除封存不清除暫停。 |
| 09 | 輪替已排除的日誌不延後合法存檔的同步期限。只是不符合納入規則且無法確認種類的刪除事件仍觸發補掃。 |

本輪執行結果

- 在 Linux 連接隔離 API，執行 `cargo test --locked --workspace --no-fail-fast -- --include-ignored --test-threads=3`。419 項通過，無略過。包括 31 項 CLI 整合測試，以及離線監看、遊玩期間再次寫入、1,024 份合成存檔完整還原。另驗證 Linux 離線結束後第一個操作為 `pull --use-remote --yes --game-closed` 時，首次發現救回須停在比對畫面，不能沿用原選項換檔。測試主機同時執行其他工作，此輪只用來判斷行為。
- Go 新增的三項救回測試先失敗，實作後通過。首次競態測試在高負載下有逾時與 500 回應。受影響案例重跑通過，再以 PostgreSQL 18.7 執行 `go vet ./...` 和 `go test -race -count=1 -timeout 30m ./...`，全部通過。OpenAPI Spectral 檢查無錯誤，保留三項既有警告。
- 桌面前端建置成功。Linux 上以原始逾時設定重新執行 16 項 Node 測試與 24 項 Chrome 互動測試，全部通過。桌面排程與匯出的獨立 Rust 測試共 28 項通過。追加救回識別碼及恢復同步核對後，再次執行 `cargo check --locked --all-targets --target x86_64-pc-windows-gnu` 通過。尚未驗證 Windows 實機或作業系統通知。
- Android 的救回核對、取消與過期預覽分兩輪各重現 6 項失敗。另以 Robolectric 重現遊玩時能解除暫停的問題。修正後 `testDebugUnitTest` 共 29 組、301 項全部通過，無略過。`assembleDebug` 與 `compileDebugAndroidTestKotlin` 成功。尚未在裝置上執行測試，Winlator、mtool 和實際 SAF 提供者仍待實機驗收。

### 工作分支驗證紀錄（2026-12-29）

| 項目 | 本機驗證 | 尚待確認 |
|---|---|---|
| 01–02 | Rust、Kotlin 使用同一組 [19 項比對與 3 項重送案例](../../tests/save-safety/sync.json)。另測失聯重送、封存、規則變動、同大小與同時間寫入、逐檔驗證與空間預檢。Windows 的換檔預覽改綁位置、目標或選擇不同來源版本後必須重新確認。 | Windows 檔案占用與不同 SAF 提供者的實際行為。 |
| 03–04 | 在隔離 PostgreSQL 執行 Go 競態測試，另演練備份回復、換發世代和寬限期。Rust 工作區接上隔離 API，356 項測試通過（另有 1 項預設略過的合成量測已獨立執行），含 CLI 及離線分岔、固定、接管、重啟與拒絕跨世代重送。 | Winlator／mtool 暫停程序、裝置斷網及多機交替遊玩。 |
| 05–06 | Rust 測試涵蓋換檔中斷、保留遊戲原有的 `.recover`、綁定遺失。Android 單元測試共 260 項通過，含 Robolectric 驗證中斷後新寫入、離線 ZIP、重複匯入、撤銷後認領、舊裝置復原與損毀封鎖。 | 實機 SAF 提供者、強制停止、取消與裝置儲存空間不足。 |
| 07 | 共用核心測試涵蓋遷移、重建、巢狀路徑、連結、舊副本清理前重新驗證、磁碟離線與唯一副本保護。新版增加存檔槽或填入原本的空目標，都不能作為清掉舊版的依據。NSIS 掛鉤做過獨立語法編譯。 | Windows 實際安裝、升級、解除安裝、外接磁碟中斷及還原。 |
| 08–10 | 桌面前端 `npm run build` 成功，`node --test src/*.test.mjs tests/library.browser.mjs` 通過 16 項原有測試與 10 項 Chrome 互動測試。桌面 Rust 以 `cargo check --all-targets --target x86_64-pc-windows-gnu` 交叉檢查通過。Android 通知分流測試通過，`:app:compileDebugAndroidTestKotlin` 和 `:app:assembleDebug` 成功。 | Windows 通知點擊、權限拒絕、安裝簽章與 Android 實機均未驗收。未執行 GitHub Actions。 |

追加回歸測試涵蓋以下情境。

- Windows、Linux 和 Android 在遊戲清單看到 NAS 歷史異常後，即使當時遊戲已封存、後來又連回原伺服器，也會保留警告及結果不明的請求。Rust 另測清單晚於本機同步回應時不誤報。
- 缺檔補傳在每一段送出前及回報完成前核對世代、版本與封存狀態。Android 使用模擬伺服器與 SAF 測試提供者，Rust 使用隔離 API。一般快照上傳在本次測試時僅於建立及完成前核對，12 月 30 日已補上逐段核對。
- Windows 和 Android 的本機備份核對各自驗證單次清單讀取、相符、不同、損毀、暫停、遊玩保護與未重送原請求。Windows 另測錯誤索引與無效目標，Android 另測空目標備份、拒絕小數及最新版異動後清除過期標記。
- [桌面互動測試](../../client-desktop/tests/library.browser.mjs)在 Linux 使用無頭 Chrome 159 與模擬 Tauri 指令。測試會在預覽尚未回來及確認框已開啟時切換遊戲，驗證舊操作失效。另驗證取消、稍後決定、關閉遊戲確認、釘選、備份位置、核對失敗及通知導引。通知測試從前端收到 `open-game` 事件開始，未驗證作業系統是否送達。

Linux 監看排除事件的回歸測試與修正同時提交。另以修正前的 `inotify.rs` 隔離重現排除檔案仍喚醒監看的問題，再以工作分支驗證通過。

#### 復原、遊玩與輪替補測

- 在隔離 PostgreSQL 把已傳完檔案的待完成快照設為 30 天前就逾期，分別救回遊戲、執行 `finish-restore` 及解封。立即清理後再送達舊完成請求，應收到 `409 snapshot_already_failed`。原操作仍可查到失敗結果，已完成的版本與版號不變。
- Linux 使用合成目錄測試遠端刪除後的遊玩與復原保護。測試父目錄連結和綁定後才改向的路徑，涵蓋另一款遊戲的上傳、暫停期間本機備份及中斷復原。Windows 目錄接合點及其他重新分析點另需實機驗證。
- Rust 與 Android 均模擬基準停在第 1 版，清單先見第 3 版，再見第 2 版或同版號不同快照。核對原請求和基準仍保留。Rust 另驗證等待期間收到回退警告後，連回原伺服器也不能繼續原上傳或換檔。
- Android 認領遇到遺失的空檔時，受影響遊戲保留復原紀錄且暫停同步與換檔，完好備份可以認領及匯出。離線 ZIP 使用 22 位元組壓縮資料，解壓後 4,400 位元組可匯入，4,401 位元組拒絕。
- Android 以 A、B、A 順序儲存遊玩備份，保留數為 1 時仍保留 B 和最新 A，預先下載的檔案不變。兩端皆驗證索引指向的檔案被改寫後不可清理。Rust 另測輪替中途釘選、復原、NAS 核對期間改寫、清單外新增檔案及遷移後副本損毀。
- Android 遊玩期間重新開啟詳情，遠端刪除同步目標也不釋放本機綁定。結束遊玩後才重新讀取設定。另測小數和字串版號，以及封存目錄無法建立時，回退警告與原操作仍在，恢復可寫入後才可保存請求並選版。

隔離 PostgreSQL 18 的 Go 競態測試通過 3 個套件。Rust 工作區接上隔離 API，首次全跑通過 369 項。補上等待期間收到警告的案例後，重跑共用核心通過 270 項（含 107 項同步測試）。CLI 的 100 項為首次全跑結果。另單獨執行預設略過的合成量測，還原後 1,024 個檔案的路徑和 SHA-256 均相符。量測時同機也在建置 Android，這次數值不作效能比較。

Android 本輪 28 組單元測試共 269 項通過，無略過。已執行 `:app:compileDebugAndroidTestKotlin` 和 `:app:assembleDebug`，並核對 APK 已產生。環境沒有 Android 裝置，未執行裝置測試。Windows 的目錄連結、安裝、通知以及跨端交替遊玩仍待實機驗收。

#### 遊玩續期、備份提示與同步進度補測

- Rust 工作區以隔離 API 和 PostgreSQL 18 執行 `cargo test --locked --workspace`，379 項通過，包含 CLI 單元 83 項、CLI 行為 21 項、核心單元 154 項、跨裝置同步 109 項和版本匯出 12 項。三項預設略過的負載量測均另行執行，詳見下方紀錄。
- 共用核心測試確認未遊玩的遊戲長時間持有同步鎖時，續租可以略過。Linux 另測備份時間計入續期間隔、極長輪詢與靜止等待不溢位、監看失效後仍按期限排程，以及內容改寫後恢復檔案大小和修改時間。
- Windows 在 Linux 上以 `cargo check --locked --all-targets --target x86_64-pc-windows-gnu` 通過交叉編譯檢查。桌面排程模組獨立執行 24 項測試，包含持續刪除排除目錄內檔案、備份失敗提醒、離線重試與寫入中退避。前端建置、16 項單元測試和 13 項模擬 Tauri 的 Chrome 互動測試通過。尚未在 Windows 實機驗證通知、換檔與安裝。
- Android 手動核對伺服器最新版時，清單缺少必要修改時間或格式錯誤會回報無法核對。時間不同但檔案內容一致仍判為相符。這一輪 Android 單元測試 270 項通過。

#### Android 取消傳輸與換檔補測

在同一套隔離 SDK 中，先重現首次連結前取消、連結後誤送建立請求、完成前取消卻在重啟後發布、舊通知取消下一個同名傳輸、等待同步鎖的畫面可取消別人的作業。修正後上傳流程 40 項與通知 3 項通過。另以測試用 SAF 提供者在真正開啟寫入時檢查通知並模擬延遲取消，確認顯示換檔等待訊息、取消按鈕已移除、寫入完成且沒有遺留待復原紀錄。

含上述案例的 `:app:testDebugUnitTest` 共 28 組 276 項通過，無略過。`:app:assembleDebug` 和 `:app:compileDebugAndroidTestKotlin` 通過。建置時 `libandroidx.graphics.path.so` 未移除偵錯符號，按原檔封裝。尚未以裝置執行測試，實際通知延遲、SAF 權限與系統暫停仍待驗收。

#### 09 背景傳輸實測

設定隔離 API 的 `SAVEHUB_TEST_URL` 後執行 `cargo test -p savehub-core --test sync background_limit_paces -- --nocapture`。兩台測試裝置各設 128 KiB/s，同步 256 KiB 新內容。上傳 4.727 秒，另一台下載至暫存區 3.148 秒，均符合至少 2 秒的下限。暫存內容與上傳逐位元組相同，原存檔不變。時間包含 API、雜湊與磁碟操作，測試略過 10 秒與 2 秒的穩定性等待。此測試檢查上限，不保證最低傳輸速度。

#### 09 離線監看與大檔續傳

兩案在 Linux x86-64 的 debug 測試程序單獨執行，同機另有建置工作。CPU 每秒 100 ticks，讀寫量為程序的 `rchar` 與 `wchar`，尖峰為程序啟動至量測結束的 `VmHWM`。讀寫量包含測試本身的存取，並非實際磁碟流量。

| 案例 | 耗時（秒） | 讀取／寫入（位元組） | 使用者／核心 CPU（秒） | 尖峰 KiB |
|---|---:|---:|---:|---:|
| 離線監看兩款遊戲 | 31.220 | 1,939 / 17,077 | 0.11 / 0.03 | 19,008 |
| 從部分檔案續傳及確認套用 | 1.733 | 24,501,934 / 2,315,471 | 0.78 / 0.04 | 23,076 |

- `cargo test -p savehub-cli --lib offline_watch_workload -- --ignored --nocapture` 以定期掃描監看暫停同步的遊戲。第一份備份在計時前建立。每秒寫入一次排除日誌，另將兩位元組的存檔改寫一次並恢復修改時間。只偵測到一次變更，兩份備份均通過驗證，內容分別為 v1 與 v2。另一款遊戲的存檔目錄無法讀取，30.348 秒後重試。這項測試包含真正的穩定性等待。另以 inotify 測試更密集的排除事件。
- 將 `SAVEHUB_TEST_URL` 指向隔離 API，設定伺服器 `MAX_UPLOAD_BYTES=1048576` 後執行 `cargo test -p savehub-core --test sync large_file_is_chunked_and_resumed -- --nocapture`。檔案共 3,500,000 位元組，保留前 1,234,567 位元組。只收到一次 blob 下載要求，範圍為 `bytes=1234567-`，回應為 HTTP 206。套用後逐位元組相同且暫存已移除。計時包含同程序測試代理、重新比對、模擬使用者確認及換檔，不含上傳與穩定性等待。

#### 09 遊玩期間的備份

設定隔離 API 的 `SAVEHUB_TEST_URL` 後執行 `cargo test -p savehub-core --test sync play_backup_workload -- --ignored --nocapture`。Linux 測試程序手動開始遊玩並取得租約，以 1 MiB 合成存檔分別觸發四次續租。包含實際的穩定性等待，不含兩次續租之間的 5 分鐘。計數器與離線監看相同。

| 階段 | 耗時（秒） | 讀取／寫入（位元組） | 使用者／核心 CPU（秒） | 尖峰 KiB |
|---|---:|---:|---:|---:|
| 首份備份 | 12.428 | 6,293,378 / 1,057,396 | 0.22 / <0.01 | 17,920 |
| 存檔沒變 | 0.064 | 2,099,077 / 34 | 0.05 / <0.01 | 17,920 |
| 等待期間遊戲再次寫入 | 10.090 | 3,147,653 / 1,048,609 | 0.07 / <0.01 | 18,020 |
| 下一輪穩定後備份 | 12.356 | 7,341,958 / 1,057,400 | 0.22 / <0.01 | 18,020 |

第三列包含測試程序代替遊戲寫入 1 MiB。該輪偵測到變動，沒有新增備份。第一份與最後一份可各自驗證，遊戲目錄保留最新寫入，遊玩狀態、遠端版本及同步基準不變。未量測實際遊戲畫面卡頓或行動裝置耗電。

#### 09 合成存檔量測

執行 `cargo test -p savehub-core --test save_workload -- --ignored --nocapture` 可重跑。首次測量使用 Linux x86-64、debug 核心、記憶體檔案系統及 1,024 個各 64 KiB、內容各異的檔案。測試期間其他編譯工作也在執行。冷掃描指空的雜湊快取。合成資料的時間已設在穩定期之前。每個階段都驗證結果，完整還原包含暫存、備份換檔前的內容與換檔，另於計時後逐檔重新計算雜湊。

| 階段 | 經過秒數 | 程序讀取／寫入 MiB（約） | 使用者／核心 CPU 秒 | 程序累計尖峰 KiB |
|---|---:|---:|---:|---:|
| 初掃 | 6.582 | 64 / 0 | 3.10 / 0.16 | 5692 |
| 全部命中快取 | 0.014 | <0.01 / 0 | 0.01 / 0 | 5980 |
| 單檔變更 | 0.020 | 0.064 / 0 | 0.01 / 0.01 | 6180 |
| 建立獨立備份 | 8.228 | 128 / 64 | 5.08 / 0.31 | 6284 |
| 完整還原 | 37.332 | 512 / 128 | 20.89 / 1.47 | 7768 |

讀寫量取自 Linux `/proc/self/io` 的 `rchar` 與 `wchar`，包含少量量測輸出。CPU 時間每秒 100 ticks。此案例未涵蓋實體磁碟延遲、資料庫復原紀錄、網路、Windows 閒置耗用或 Android 耗電。同步決策與換檔前仍須完整驗證內容。

#### 10 實機驗收步驟（尚未執行）

使用隔離伺服器、測試帳號及可丟棄的遊戲目錄。先把一份測試存檔匯出到裝置外，另開空目錄試還原。檢查每個目標的相對路徑、大小、SHA-256 和空目標，另記錄伺服器最新版、本機基準與待復原狀態。只核對檔案數會漏掉同大小的改寫。

1. **交替遊玩**。在 Windows 與 Android 同步到同一版，Android 手動開始遊玩並以 Winlator 或 mtool 載入。讓 Windows 儲存下一版。Android 斷網並暫停 SaveHub 超過 15 分鐘，再恢復連線。核對遊戲目錄與基準不變，再從原進度手動儲存。關閉遊戲並結束遊玩後，兩份分岔都應可取回。交換裝置重跑，另測手動接管。
2. **換檔與復原**。在多檔存檔的確認預覽後改寫其中一檔，保留大小與修改時間。確認舊預覽失效。再用乾淨副本測試換檔中斷、重啟前遊戲另有寫入、備份磁碟離線和 SAF 權限撤銷。核對原始檔案、遊戲自己的 `.recover` 及中斷後的新進度。未完成復原前，伺服器不得收到混合版本。
3. **安裝與升級**。記錄平台、版本、建置類型與簽章是否相容。Windows 以預設和自訂位置各做一次升級與移除，檢查備份和復原紀錄。舊版移除程式需另外驗證。Android 先測同簽章升級，再用不同簽章確認覆蓋安裝遭拒。只有在測試環境已完成復原和離線 ZIP 試還原後，才進行移除與重裝。匯入後重新授權並核對原內容。
4. **操作與負載**。測試背景提醒點擊、重複提醒、拒絕通知權限、一般取消及「稍後決定」後重啟。以同一批檔案各跑不限速與 128 KiB/s，另測手動同步。分開記錄閒置、連續排除日誌、單一遊戲失敗與實際遊玩時的耗時、CPU、記憶體、磁碟讀寫、傳輸及耗電，註明測量區間與連線條件。

逐案記錄裝置與系統版本、測試版本、重現步驟、預期和實際結果、雜湊核對及未驗證項目。紀錄不含使用者存檔、憑證或個人路徑。
