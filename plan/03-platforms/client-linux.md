# Linux 客戶端計劃

## 定位

Linux 第一版（Phase 4）只做 CLI。Phase 6 另加常駐同步 `savehubd`，以 systemd user service 執行。

## 技術棧

- Rust CLI。
- Rust client core。
- SQLite local store。

## 第一版功能

```bash
savehub login
savehub game add
savehub target add
savehub upload
savehub pull
savehub restore
savehub history
```

已接上共用核心的版本管理功能（用法見 [`client-cli/README.md`](../../client-cli/README.md)）：儲存配額、遊戲封存／解封、重新命名、版本備註、整版 ZIP 匯出，以及以 `restore --path` 還原單一檔案。`history --status trashed` 可列出寬限期版本並以釘選救回。整版還原在預覽沒有可套用目標時會拒絕，避免沒換任何檔案卻回報成功或進入 Held。`savehub daemon status` 以中文顯示封存狀態。

自架遊戲清單的 CLI 命令見 [`docs/game-catalog-linux.md`](../../docs/game-catalog-linux.md)。套用後須另以首次同步預覽 token 明確開始；`watch` 與 `savehubd` 不代替使用者開始。WebSocket 即時通知與 `savehubd` 於 Phase 6 加入，規則見下方同步策略。

## 同步策略

- CLI 支援 `savehub watch` 作為簡單前景 watcher。
- `savehubd` 與 `watch` 共用監看迴圈，以 inotify 喚醒並保留定期掃描，遠端以 polling 為準。
- 常駐期間以 Rust core 的[即時通知 API](shared-client-core.md#即時通知-api)提早輪詢，輪詢仍須保留。
- `savehubd` 與 CLI 不可同時使用同一個資料目錄；執行期間只能以 `savehub daemon status|sync|stop` 透過本機 Unix socket 控制。
- `savehubd` 不代替使用者選擇版本；衝突、首次連結與清空確認都需停止後以 CLI 處理。

## 診斷匯出

`savehub diagnostics` 以唯讀方式產生本機去識別報告（原始碼已實作，驗收尚未執行）：

- **預覽與確認**：不帶 `--output`（或只帶 `--output` 未加 `--confirm`）只預覽全部內容，不建立檔案。寫檔必須同時指定 `--output <檔案.json> --confirm`；`--confirm` 不接受值（如 `--confirm=false` 拒絕），`--yes` 與非互動／`--json` 模式都不代替 `--confirm`。`--json` 時預覽與寫入結果包在 `written` 與 `diagnostics` 欄位；指定 `--output` 但未確認時只輸出一份含 `exitCode` 的 JSON。
- **離線與常駐**：未登入或離線也可診斷；不連線、不同步、不上傳，唯讀預覽不必停止 `savehubd`。
- **白名單與隱私**：只含 `schema`、`version`、`platform`、`arch`、`loginState`（固定 `unknown`，因不讀金鑰圈或 token 檔）、`tokenStore`（`unset`／`secretService`／`file`／`unknown`）、`dbState`（`missing`／`unreadable`／`ready`）、遊戲與綁定／備份統計，以及每款遊戲的排序序號、本機狀態、自動同步、保留份數、設定版本與 base／衝突／Held／等待首次同步／待確認上傳或發布／中斷替換布林旗標。序號合併 `games`、`game_paths`、`backups` 排序產生，換帳號後只剩備份的遊戲仍會列入。不含帳號、裝置、遊戲名稱、任何識別碼、伺服器網址、絕對路徑、原始錯誤、權杖或存檔內容；無跨行程 `lastError` 與 `savehubd` 記憶體狀態。
- **SQLite 唯讀與 WAL 一致性**：不建立資料目錄、不遷移舊資料庫、不新建 WAL／SHM。無 WAL 或零長度 WAL 以 `immutable=1` 讀取並於讀後複核（WAL 出現內容或主檔變更則改讀 WAL 或在競態下拒絕）；有內容 WAL 必須有既有可讀 `-shm` 並在單一唯讀交易查詢。缺 SHM、sidecar 為符號連結或讀取期間 WAL 狀態改變時回報 `dbState: unreadable` 並拒絕寫檔；不會用 `immutable=1` 忽略有內容的 WAL。資料目錄唯讀但主檔可讀且無未完成 WAL 時仍可預覽。
- **寫檔限制**：絕不覆寫既有檔案，拒絕目的地或任一祖先為符號連結；拒寫進資料目錄、`client.db` 及其 WAL／SHM、鎖定檔、token 檔或已綁定存檔位置（單檔目標只阻擋同一個檔案，備份 `dir` 一律視為目錄）。資料庫不可讀而無法掌握綁定位置時拒絕寫入。先寫同目錄暫存檔再以不覆寫方式完成（檔案系統不支援安全不覆寫時明確失敗），新檔權限 `0600`，失敗不留下半成品。檢查與寫入間仍可能有競態；無法取得一致唯讀內容時拒絕而不放寬開啟方式。

## 驗收

- 診斷預覽不落檔、白名單與唯讀 WAL 保護及寫檔路徑限制符合上述規則；具體條目見 [測試與驗收](../06-delivery/testing-acceptance.md)「Linux CLI Tests」（尚未執行）。
- CLI 可登入外網 HTTPS server。
- CLI 可同步使用者指定檔案與目錄。
- CLI 可處理 conflict 與 restore。
- `savehubd` 可由 systemd user service 啟動，並在離線、衝突與登入失效時不覆寫存檔。
