# SaveHub

SaveHub 是個人自架的遊戲存檔同步管理系統，目標是讓使用者自行選擇要同步的存檔檔案與目錄，並把每次同步保存成可追蹤、可還原的 snapshot。

## 目錄

- `api/openapi.yaml`：API 契約。
- `server/`：Go API server。
- `crates/savehub-core/`：Rust 共用 client core。
- `client-cli/`：Rust CLI。
- `client-desktop/`：Windows/Tauri client。
- `client-android/`：Android/Kotlin client。
- `deploy/`：Docker Compose 與 Caddy。
- `plan/`：產品、架構、平台與交付計劃。

## 本機檢查

```bash
cd server && go test ./...
cargo test --workspace
docker compose -f deploy/compose.yaml config -q   # 需先建立 deploy/.env
```

## 部署

```bash
cp deploy/.env.example deploy/.env   # 填入 JWT_SECRET 與 POSTGRES_PASSWORD
docker compose -f deploy/compose.yaml up -d --build
```
