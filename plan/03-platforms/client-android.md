# Android 客戶端計劃

## 定位

Android 只服務 Winlator / mtool 相關本地遊戲庫，不納入一般 Android 原生遊戲。預設只手動同步。

## 技術棧

- Kotlin。
- Jetpack Compose。
- Room。
- Storage Access Framework。
- DocumentFile。
- WorkManager，用於選用的背景同步，以及大量傳輸的 dataSync 前景服務。
- OkHttp，只用於 app 前景的 WebSocket 提示。

## 路徑策略

MVP 採使用者自選本地遊戲庫根目錄與同步目標。

建議預設：

```text
/storage/emulated/0/Games
```

此路徑只是建議。實際位置依內部儲存、SD 卡或其他掛載點，以及 Android / Winlator / mtool 版本為準。

原則：

- 透過 SAF 選擇目錄。遊戲庫與清單套用頁共用同一個系統選擇器，並要求可持久的讀寫授權。
- 保存 persisted URI permission。
- 不深度支援 `/Android/data`。
- 不要求 `MANAGE_EXTERNAL_STORAGE` 或同等過廣權限。
- 不同步一般 Android 原生遊戲資料。
- Winlator / mtool 由使用者自行指到可被 SAF 存取的遊戲庫。
- 遊戲庫畫面提供可展開的 Winlator / mtool 選路引導，說明共享 Games 目錄、遊戲資料夾、RPG Maker `www/save` 等適用例與 SAF 限制。

## MVP 功能

- 帳密登入。
- 裝置註冊：首次啟動產生並保存 `installationId`。
- 選擇本地遊戲庫根目錄。
- 遊戲庫畫面提供可展開的 Winlator / mtool 選路引導。
- 為遊戲選擇同步檔案與目錄。
- 手動 scan；SAF 權限失效或任何檔案讀取失敗就中止，不得提交不完整的清單。
- 手動 upload / download。
- Room 保存 `Game`、`Target`、`Binding`、`UploadState`、`Backup`、`RestoreJob` 與歷史摘要快取（`CachedSnapshot`／`HistoryCacheMeta`），不另建 `sync_jobs` 佇列表。歷史快照只快取摘要供離線瀏覽，依伺服器與帳號隔離，登出時清除。
- conflict 顯示時間、裝置、高亮最新版本。
- 還原前備份，預設保留 5 份，可調為 1–50 份；釘選的備份不計入份數，也不自動清理。
- 遊戲封存與解封：封存期間停止比對、上傳與補傳，也不可編輯備註、釘選或發布；仍可明確下載、還原到本機或匯出版本。
- 診斷匯出：使用者預覽後自選位置儲存，只輸出白名單內的去識別狀態與錯誤代碼，不自動傳送。
- 歷史快照可選擇單一 `(targetKey, path)` 只還原該檔到本機：預覽與確認、綁定與排除規則保護、確認前後核對、SAF 不完整或權限失效時停止、先備份、驗證 blob、中斷可恢復。不寫未選擇檔案，不推進整體 base，不自動發布。
- 歷史版本可編輯或清空備註（最多 500 個 Unicode 碼點），離線瀏覽時仍會顯示。編輯期間遊戲被封存時停用儲存並保留草稿。
- 歷史版本可整版匯出 ZIP：先存到私有暫存，以 `ZipFile` 驗證中央目錄、manifest、路徑、大小與 SHA-256，通過後才寫入 SAF 新檔並讀回比對。不覆寫既有內容；失敗或取消時清理私有暫存與已開始寫入的輸出檔，開始寫入前或程序重啟後無法證實來源的檔案一律不刪除，只提示可能留有空檔；供應者能確認位於已綁定的存檔位置內時拒絕寫入，不從 SAF 識別碼猜測路徑；版本只含部分 `targetKeys` 時提示使用者。不改變本機存檔與 base。與背景同步共用同一把鎖。

## 背景同步與即時提示

- 預設手動。使用者明確開啟後，每個帳號只建立一個約 6 小時的週期排程；登出、換帳號、登入失效或關閉設定時撤銷。
- 畫面與背景作業共用程序內的同一把鎖（`SyncRuntime.operations`）與同一個 `Api`，refresh token 只由一個流程換發。背景作業取得鎖後會重新核對帳號與設定，過期就停止。
- 背景作業只重用手動的上傳與還原流程，且只放行不需選邊、不需勾選確認的操作。其餘情況見 `Attention`，一律停下並通知，不覆寫本機。
- 封存：背景作業在讀取設定前、上傳前，以及寫入本機前各查詢一次 `GET /games/{gameId}` 的 `archivedAt`，不依賴 Room 快取。伺服器在封存期間仍允許下載，因此寫入本機前的檢查不可移除。
- 待確認的上傳不由背景重送。畫面或背景讀到 `archivedAt`，或建立請求收到 `game_archived` 時，就清除未完成的建立請求、暫存檔與其 `operationId`，保留 base、首次連結、結果不明的 `complete`（`pendingSnapshot`）與發布（含原本的 `expectedLatest`）。封存期間不重送；解封後先確認原結果，再重新掃描並使用新的 `operationId`。
- 上傳遇到 `quota_exceeded` 時，依帳號與遊戲暫停背景重送，保留未完成的建立請求與結果不明的 `complete`。手動上傳，或本機存檔、遠端版本標記、同步目標設定有實質變更後才重新評估。
- 超過 32 MiB 的傳輸需要 dataSync 前景服務；背景無法啟動時改為通知使用者，不自動改用其他方式。
- WebSocket 只在 app 前景連線，事件只觸發 REST 重讀，不掃描也不傳輸。

## 遊戲清單

已可搜尋自架 NAS 的已核准規則，預覽並確認後套用，也可投稿新規則。不覆寫既有目標，也不自動連結或同步。清單套用頁與遊戲庫共用 SAF 選擇器。詳見 [Android 自架遊戲清單介面](../../docs/android-game-catalog.md)。

## 依引擎建議路徑

針對 Winlator／mtool 場景的依引擎路徑建議（原始碼已實作，驗收尚未執行；不擴大至一般 Android 原生遊戲，見 ADR-006）：

- **手動入口**：遊戲庫選路引導的「依引擎自動建議存檔位置」按鈕（直接開啟清單的「依引擎建議」分頁）、清單內的「依引擎建議」篩選頁籤，以及既有目標「指定位置」瀏覽器內的「依引擎建議位置」區塊。皆由使用者手動觸發唯讀掃描，掃描可取消。
- **SAF 授權與範圍**：只在已授權且授權有效的 SAF 遊戲庫根目錄內唯讀列出必要項目（有深度與項目數上限，略過 `.savehub`、Windows 系統目錄及虛擬／不完整項目）；未授權或授權已撤銷時不探查任何本機資料夾並提示重新授權。不存取 `/Android/data`，不讀取存檔內容或計算雜湊。
- **清單來源與結構線索**：先向 NAS 載入已核准清單（快取依伺服器與帳號隔離；離線或舊版伺服器回退帳號快取或內建種子，不上傳本機資訊）。比對 RPG Maker MV（`www/js/rpg_core.js` → `www/save/*.rpgsave`）、MZ（`js/rmmz_core.js` → `save/*.rmmzsave`）、VX Ace（`Data/System.rvdata2` → `Save*.rvdata2`）、NAS 核准的 `game_root` 規則，以及實際存在於已授權目錄內的 Winlator `drive_c`／`users/<user>` 與 Windows 基底（`Documents`、`Saved Games`、`AppData`）和 mtool `MTool/Games/` 結構。若使用者直接授權映射後的 `drive_c` 根目錄本身，不預設其為 `drive_c`，只在實際結構符合下列任一條件才辨識為 `drive_c` 根目錄：有 `users` 且有任一核心目錄（`windows`、`Program Files`、`Program Files (x86)`、`ProgramData`）；或同時有 `windows` 與任一 `Program Files`／`Program Files (x86)`／`ProgramData`（即使沒有 `users`）；或 `users` 下（上限 8 個）使用者目錄含 `Documents`／`AppData`／`Saved Games` 等 profile 標記。僅有單獨 `windows` 或單獨 `users`（無上述搭配或標記）不足夠，不符條件則以一般遊戲庫掃描。不猜測或虛構未確認位置。
- **依據與明確確認**：每筆建議列出 SAF 相對路徑、信心等級、判斷依據、既有綁定重疊狀態與歧義（多規則同時符合、同名重複副本、僅依檔名推測而缺引擎標記、目錄大小寫衝突）。絕不自動綁定、不改動檔案、不默改目標既有篩選規則、不啟動同步：清單入口進入規則預覽並須勾選確認（綁定維持 `linked = false`），目標瀏覽器入口先開確認預覽對話框；建議的篩選與既有不同時只提示，不改寫既有篩選。
- **遊戲根目錄篩選保護**：當目錄目標的建議位置直接位於遊戲根目錄（`base = game_root`、相對路徑為空，且建議包含規則為非 `**/*` 的狹窄規則，例如 VX Ace `Save*.rvdata2`），而既有目標包含規則與之不同（例如預設 `**/*`、空陣列或其他規則）時，直接綁定會把整個遊戲目錄納入同步，因此在確認預覽對話框以及經「前往檢視資料夾」後的「使用此資料夾」都阻擋確認，改提供「編輯篩選規則」或「改由清單套用規則」路徑；其他一般手動選路不受影響。
- **手動退路**：未比對清單規則的資料夾另外列出，並提供 Winlator 容器磁碟對應說明（如存檔留在容器內部 `C:` 未映射到共享儲存）、mtool 選路、手動目錄瀏覽、清單搜尋與投稿新規則等退路。

## 驗收

- 依引擎建議路徑的授權邊界、根目錄篩選防護、清單來源回退與明確確認準則見 [測試與驗收](../06-delivery/testing-acceptance.md)「Android Tests」（尚未執行；裝置端 SAF 情境須於實機或模擬器驗證）。
- App 重啟後 SAF permission 仍可用。
- Android 可手動同步使用者選定目標。
- 不依賴背景常駐連線。
- 未開啟背景同步時不建立任何排程；背景作業不同步封存的遊戲，也不覆寫本機檔案。
- 不要求 `/Android/data` 權限。
