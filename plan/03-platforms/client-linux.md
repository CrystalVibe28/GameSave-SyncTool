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
