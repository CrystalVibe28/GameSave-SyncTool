# Linux 客戶端計劃

## 定位

Linux 第一版只做 CLI，不做 daemon / systemd service。daemon 是後期功能。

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

已接上共用核心的版本管理功能（用法見 [`client-cli/README.md`](../../client-cli/README.md)）：儲存配額、遊戲封存／解封、版本備註、整版 ZIP 匯出，以及以 `restore --path` 還原單一檔案。整版還原在預覽沒有可套用目標時會拒絕，避免沒換任何檔案卻回報成功或進入 Held。

遊戲清單、WebSocket 即時通知與 daemon 不在 CLI 第一版，由後續工作接續。

## 同步策略

- 預設自動同步的完整 daemon 不進第一版。
- CLI 可支援 `savehub watch` 作為簡單前景 watcher。
- 真正 `savehubd`、systemd user service、inotify fallback 放後期。
- 常駐期間以 Rust core 的[即時通知 API](shared-client-core.md#即時通知-api)提早輪詢，輪詢仍須保留。

## 驗收

- CLI 可登入外網 HTTPS server。
- CLI 可同步使用者指定檔案與目錄。
- CLI 可處理 conflict 與 restore。
