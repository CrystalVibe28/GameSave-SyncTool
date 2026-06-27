# 02. Architecture

## 整體架構

```text
Windows / Linux CLI
Windows Tauri Desktop
Android Kotlin App
        |
        | REST + JSON
        | WebSocket notification，Phase 2+
        v
Go API Server
        |
        +-- PostgreSQL：metadata / snapshot / device / conflict
        |
        +-- BlobStorage interface
              +-- Local filesystem，MVP
              +-- MinIO / S3-compatible，Phase 3+
```

伺服器管理版本與狀態，客戶端負責掃描本地檔案、計算 manifest、上傳缺少的 blob、下載並安全套用 snapshot。

## 技術選型

| 區域 | 選擇 | 理由 |
|---|---|---|
| Server | Go | API server 偏 IO-bound，Go 開發快、部署簡單、生態成熟。 |
| DB | PostgreSQL | metadata 關聯明確，支援 transaction 與後續查詢。 |
| Storage | LocalStorage first，MinIO/S3 later | MVP 快；透過介面保留擴充。 |
| CLI / Core | Rust | 檔案掃描、hash、manifest、跨平台核心適合 Rust。 |
| Windows GUI | Tauri + TypeScript + Rust | 桌面體積小，能共用 Rust core。 |
| Linux | Rust CLI + daemon | 適合 systemd user service 與 headless 使用。 |
| Android | Kotlin + Jetpack Compose + Room | Android 檔案權限、背景限制與 SAF 用原生最穩。 |
| Hash | BLAKE3 | 適合大量小檔案，速度快，跨語言有實作。 |
| Protocol | REST + JSON | MVP 易 debug；後續可補 OpenAPI 與 WebSocket。 |

## 元件責任

### Server API

- 使用者註冊 / 登入。
- 裝置註冊與撤銷。
- 遊戲建立、查詢與路徑 metadata。
- snapshot 建立、查詢與狀態管理。
- manifest 驗證。
- blob 上傳、下載與去重。
- conflict 建立與解決。
- sync event log。

### Client Core

- 掃描 save path。
- 辨識 RPG Maker 存檔規則。
- 建立 manifest。
- 使用 hash cache 降低重算成本。
- 比對 local / remote snapshot。
- 建立同步計劃。
- 上傳 / 下載 blob。
- 還原前備份。
- staging 寫入與 hash 驗證。
- conflict 提示與保留。

### Windows Desktop

- 遊戲清單。
- 掃描結果確認。
- 手動同步。
- snapshot history。
- 衝突處理 UI。
- 檔案監控與 debounce。
- tray / 自動啟動，Phase 4。

### Linux Client

- CLI 先行。
- `savehubd` daemon，Phase 2。
- systemd user service。
- inotify / periodic scan fallback。
- Steam Deck / handheld 電源網路策略，後續。

### Android Client

- SAF 選擇遊戲資料夾。
- persisted URI permission。
- Room 保存本地狀態。
- 手動同步優先。
- WorkManager 定期檢查。
- Foreground Service 處理大量同步。

## 部署形態

MVP Docker Compose：

```text
savehub-api
postgres
local storage volume
```

Phase 3 自架正式版：

```text
savehub-api
postgres
minio
caddy
```

API server 必須盡量無狀態，永久資料只放 PostgreSQL 與 BlobStorage。

## Monorepo 目錄建議

```text
savehub/
  plan/
  README.md
  LICENSE
  .editorconfig
  .gitignore
  docker-compose.yml

  api/
    openapi.yaml
    examples/

  server/
    cmd/
    internal/
    migrations/
    go.mod

  crates/
    savehub-core/
    savehub-types/
    savehub-client/

  client-cli/
    Cargo.toml
    src/

  client-desktop/
    package.json
    src/
    src-tauri/

  client-android/
    settings.gradle.kts
    build.gradle.kts
    app/

  deploy/
    compose/
    caddy/

  docs/
  scripts/
```

第一個開發批次只需要建立：

```text
api/
server/
crates/savehub-core/
client-cli/
deploy/compose/
```
