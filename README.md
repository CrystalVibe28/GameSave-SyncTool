# SaveHub

SaveHub 是個人自架的遊戲存檔同步管理系統，目標是讓使用者自行選擇要同步的存檔檔案與目錄，並把每次同步保存成可追蹤、可還原的 snapshot。

## 目錄

- `api/openapi.yaml`：API 契約。
- `server/`：Go API server。
- `crates/savehub-core/`：Rust 共用 client core。
- [`client-cli/`](client-cli/README.md)：Linux CLI `savehub` 與常駐同步 `savehubd`，支援遊戲改名、`history --status` 與自架遊戲清單。套用清單後須由使用者確認首次同步。
- [`client-desktop/`](client-desktop/README.md)：Windows/Tauri 桌面客戶端，支援自動同步、衝突處理、歷史還原、版本管理、遊戲改名、自架遊戲清單與選用簽章更新。套用清單後須由使用者開始首次同步。
- [`client-android/`](client-android/README.md)：Android/Kotlin 客戶端，支援手動同步、選用背景同步、版本管理、本機備份、伺服器設定與自架遊戲清單。遊戲庫與清單套用頁共用 SAF 選擇器；配額超額後背景上傳會暫停。
- `deploy/`：Docker Compose 與 Caddy。
- [`docs/`](docs/README.md)：維運指南、實作文件與發行／CI 維護說明。
- `plan/`：產品、架構、平台與交付計劃。

## 取得與更新

從 [GitHub Release](https://github.com/CrystalVibe28/GameSave-SyncTool/releases/latest) 取得安裝檔。從 0.0.3 起，Windows 正式版可在設定頁、Android 正式版可在登入頁與遊戲庫檢查和下載新版。啟動時檢查與自動下載預設關閉，安裝時仍需確認。檢查更新會連線到 GitHub，不需要登入 NAS。

Android 0.0.2 的 debug 簽章無法直接覆蓋為正式版。移除舊版會清除本機備份、設定、未完成操作與資料夾授權，請先完成同步或將重要資料另存到 App 以外。詳見[發行注意事項](docs/release.md)。

Linux x86_64 用 `savehub update --check` 查詢。停止 `savehubd` 後執行 `savehub update`，再重新啟動常駐同步。詳見 [Linux CLI](client-cli/README.md#手動更新)。

## 本機檢查

```bash
cd server && go test ./...   # 未設定 TEST_DATABASE_URL 時略過整合測試
cargo test --workspace
docker compose -f deploy/compose.yaml config -q   # 需先建立 deploy/.env
```

Server 整合測試需要 PostgreSQL 18，每個測試使用獨立 schema：

```bash
docker run -d --rm --name savehub-test-pg -e POSTGRES_PASSWORD=test -p 127.0.0.1:55432:5432 postgres:18-alpine
cd server && TEST_DATABASE_URL='postgres://postgres:test@127.0.0.1:55432/postgres?sslmode=disable' go test ./...
```

Rust 核心的同步測試需要一個開放註冊、已啟動的 server；未設定 `SAVEHUB_TEST_URL` 時略過：

```bash
# server 端請設定 ALLOW_REGISTRATION=true LOGIN_PER_MINUTE=100000 MAX_UPLOAD_BYTES=1048576
SAVEHUB_TEST_URL=http://localhost:8080 cargo test -p savehub-core
```

## 部署

Linux amd64 可直接使用 GHCR 的 API 映像。在 `deploy/.env` 設定 PostgreSQL 密碼、blob 目錄及 `SAVEHUB_API_IMAGE=ghcr.io/crystalvibe28/savehub-api:0.0.3`，再執行下列指令。也可用 `:latest` 追蹤最新穩定版，正式環境建議固定版號，升級前先備份。私有套件需先登入 GHCR。

```bash
docker compose -f deploy/compose.yaml pull savehub-api
docker compose -f deploy/compose.yaml up -d --no-build
```

若要在 NAS 自行建置，保留預設的 `savehub-api:local`。

```bash
cp deploy/.env.example deploy/.env   # 填入 POSTGRES_PASSWORD 與 BLOB_HOST_DIR
docker compose -f deploy/compose.yaml up -d --build
docker compose -f deploy/compose.yaml exec savehub-api savehub-api user create <名稱>   # 印出隨機密碼
```

日常維運、升級、備份還原與排障從 [NAS 管理員操作指南](docs/nas-operator-guide.md) 開始；完整的 Cloudflare 與還原步驟見 [部署規劃](plan/05-production/deployment.md)。
