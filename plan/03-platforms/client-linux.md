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

## 驗收

- CLI 可登入外網 HTTPS server。
- CLI 可同步使用者指定檔案與目錄。
- CLI 可處理 conflict 與 restore。
- `savehubd` 可由 systemd user service 啟動，並在離線、衝突與登入失效時不覆寫存檔。
