# AGENTS.md

## 基本規則

- 語言：正體中文。
- Commit：使用 Conventional Commits，說明文字使用繁體中文，例如 `chore: 初始化專案骨架`。
- 先讀 `plan/README.md`，再依任務讀相關計劃文件。
- 變更以最小可用為準；不要為未確認需求新增依賴、抽象或腳手架。

## 專案架構

- `api/`：OpenAPI 契約，server 與 client 共用。
- `server/`：Go API server。
- `crates/`：Rust 共用 client core。
- `client-cli/`：Rust CLI。
- `client-desktop/`：Windows/Tauri client 規劃入口。
- `client-android/`：Android/Kotlin client 規劃入口。
- `deploy/`：Docker Compose、Caddy 與部署設定。
- `docs/`：實作文件；產品與架構計劃放在 `plan/`。
- `plan/`：計劃書與決策紀錄。

## 開發習慣

- Go 先用標準庫；必要時才加第三方套件。
- Rust workspace 共享核心邏輯，平台差異放在 adapter 層。
- 不 commit secret、真實遊戲存檔或大型 fixture。
- `.env.example` 可 commit，`.env*` 不可 commit。
- 基本檢查：`go test ./...`、`cargo test --workspace`、`docker compose -f deploy/compose.yaml config`。
