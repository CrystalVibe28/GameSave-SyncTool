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

## 同步策略

- 預設自動同步的完整 daemon 不進第一版。
- CLI 可支援 `savehub watch` 作為簡單前景 watcher。
- 真正 `savehubd`、systemd user service、inotify fallback 放後期。
- 常駐期間以 Rust core 的[即時通知 API](shared-client-core.md#即時通知-api)提早輪詢，輪詢仍須保留。

## 驗收

- CLI 可登入外網 HTTPS server。
- CLI 可同步使用者指定檔案與目錄。
- CLI 可處理 conflict 與 restore。
