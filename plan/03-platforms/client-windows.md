# Windows 客戶端計劃

## 定位

Windows GUI 是 MVP 一部分，也是第一個完整客戶端。

## 技術棧

- Tauri。
- TypeScript UI。
- Rust client core。
- SQLite local store。
- notify / ReadDirectoryChangesW。

## MVP 功能

- 帳密登入。
- 裝置註冊：首次啟動產生並保存 `installationId`。
- 建立遊戲。
- 為遊戲選擇多個同步檔案與目錄。
- 預設自動同步。
- 手動同步。
- 版本歷史，還原前預覽差異（比對兩份 manifest）。
- 還原預設只影響本機，另提供「發布為最新版」。
- 還原前備份。
- 本地備份保留設定，預設 5 份。
- snapshot retention 設定，預設 20 版。
- 衝突 UI：顯示時間、裝置、高亮最新版本。
- 刪除與救回遊戲；刪除只停止同步，各裝置的存檔保留。
- 裝置列表與移除、修改密碼、伺服器空間狀態、匯出診斷資料。

## 後期功能

- 遊戲規則清單（Phase 5）：搜尋、偵測預覽、確認套用與投稿，見 [操作文件](../../docs/game-catalog-windows.md)。

## 檔案偵測

- watcher + periodic scan。
- debounce 10 秒。
- 檔案穩定後才 hash / upload。
- 離線時保留 base，恢復連線後重新掃描並上傳。
- 每 60 秒輪詢 server，每 10 分鐘完整掃描一次，補上監看漏掉的事件。

## 常駐

- 關閉視窗後留在通知區繼續同步，由圖示選單結束。
- 只允許一個執行個體，避免同時換發 refresh token。
- Refresh token 存放於 Windows 認證管理員。
- 開機自動啟動由使用者在設定中開啟，啟動後只留在通知區。
- 自動同步遇到衝突時發出系統通知，同一個衝突每次執行只通知一次；點選通知會開啟視窗。

## 刪除的遊戲

- 本機綁定保留，救回後直接繼續同步。
- 新的同步目標選到同一個位置時，若原本的遊戲或目標已從 server 刪除，就釋出舊綁定；替換存檔中斷而尚未回復的除外。

## 大檔案

- 超過 `maxUploadBytes` 的檔案分段上傳，可從 `Upload-Offset` 續傳；下載可用 `Range` 續傳。
- 上傳失敗可 retry。
- 未完成上傳不建立 completed snapshot。

## 驗收

- 使用者可選多個目錄與檔案同步。
- Windows 預設自動同步。
- 衝突畫面清楚標示最新版本與裝置。
- 外網 HTTPS server 可正常登入與同步。
