# Windows Desktop Client

Tauri 2 + TypeScript UI（無前端框架）+ `crates/savehub-core`。

- `src/`：UI。
- `src-tauri/src/main.rs`：UI 命令、通知區圖示與單一執行個體。
- `src-tauri/src/auto_sync.rs`：檔案監看、輪詢與重試排程。
- `src-tauri/src/diagnostics.rs`：匯出診斷資料。
- `src-tauri/src/secrets.rs`：refresh token 存放於 Windows 認證管理員。

`src-tauri` 不屬於根目錄的 Cargo workspace，因為建置需要 WebView 系統套件。

## 開發

需要 Rust、Node.js 24 以上；Windows 另需 [Tauri 前置需求](https://tauri.app/start/prerequisites/)。

```bash
npm ci
npm run tauri dev
npm run tauri build    # 在 Windows 產生 NSIS 安裝檔
cd src-tauri && cargo test && cargo clippy --all-targets
```

Linux 可以執行同一套 UI 供開發測試，但登入狀態只存在記憶體，重新啟動後需再登入。

## 本機資料

- `%LOCALAPPDATA%\io.savehub.desktop\client.db`：綁定、base、hash cache 與備份記錄。
- 每個存檔位置的 `.savehub/`：本地備份與下載暫存。

伺服器網址必須是 `https://`，只有 localhost 可用 `http://`。

## 選用簽章更新

- 預設停用：`src-tauri/tauri.conf.json` 不含更新端點或公鑰，未於建置期注入受信任 `https://` 端點與 minisign 公鑰時，不會啟用官方 `tauri-plugin-updater`。
- 啟用方式：僅在 Windows NSIS 建置期以 Tauri `--config` 覆寫注入 `bundle.createUpdaterArtifacts` 與 `plugins.updater`（詳見 [發行與封裝](../docs/release.md)），禁止任何 `http://` fallback 或內建佔位金鑰。
- 使用行為：在「SaveHub 設定」由使用者手動檢查更新並二次確認才下載安裝；任一款遊戲同步進行中時，會阻擋安裝與重啟。
- 鎖檔注意：首次在可連線環境建置或測試前，請先以 Cargo 更新 `src-tauri/Cargo.lock` 以納入 `tauri-plugin-updater`。
