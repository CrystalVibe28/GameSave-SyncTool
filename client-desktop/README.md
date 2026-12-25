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
