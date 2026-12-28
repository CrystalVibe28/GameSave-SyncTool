# SaveHub

SaveHub 是個人自架的遊戲存檔同步管理系統，目標是讓使用者自行選擇要同步的存檔檔案與目錄，並把每次同步保存成可追蹤、可還原的 snapshot。

## 目錄

- `api/openapi.yaml`：API 契約。
- `server/`：Go API server。
- `crates/savehub-core/`：Rust 共用 client core。
- [`client-cli/`](client-cli/README.md)：Linux CLI `savehub` 與常駐同步 `savehubd`。`master` 上的 CLI 尚未串接自架遊戲清單；清單命令、遊戲改名與 `history --status` 在待審的 `feat/linux-cli`（`7155ed5`），尚未合入。
- [`client-desktop/`](client-desktop/README.md)：Windows/Tauri 桌面客戶端，支援自動同步、衝突處理、歷史還原、版本管理、遊戲改名、自架遊戲清單與選用簽章更新。套用清單後須由使用者開始首次同步。
- [`client-android/`](client-android/README.md)：Android/Kotlin 客戶端，支援手動同步、選用背景同步、版本管理、本機備份、伺服器設定與自架遊戲清單。
- `deploy/`：Docker Compose 與 Caddy。
- [`docs/`](docs/README.md)：維運指南、實作文件與發行／CI 維護說明。
- `plan/`：產品、架構、平台與交付計劃。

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

```bash
cp deploy/.env.example deploy/.env   # 填入 POSTGRES_PASSWORD 與 BLOB_HOST_DIR
docker compose -f deploy/compose.yaml up -d --build
docker compose -f deploy/compose.yaml exec savehub-api savehub-api user create <名稱>   # 印出隨機密碼
```

日常維運、升級、備份還原與排障從 [NAS 管理員操作指南](docs/nas-operator-guide.md) 開始；完整的 Cloudflare 與還原步驟見 [部署規劃](plan/05-production/deployment.md)。
