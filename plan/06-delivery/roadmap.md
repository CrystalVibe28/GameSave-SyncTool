# RoadMap

## Phase 0：通訊架構完整規劃

- OpenAPI。
- Auth flow。
- Device model。
- Sync target model。
- Snapshot / blob flow。
- Conflict flow。
- Retention flow。

## Phase 1：Docker 伺服端

- Go API server。
- PostgreSQL。
- Caddy / HTTPS。
- register / login / refresh token。
- device。
- game。
- sync target。
- snapshot。
- blob 串流上傳 / 下載。
- retention。
- conflict。

## Phase 2：Windows 客戶端 MVP

- Tauri GUI。
- Rust client core。
- 帳密登入。
- 遊戲與同步目標設定。
- 預設自動同步。
- 大檔案串流上傳。
- history / restore。
- conflict UI。
- 本地備份保留設定。

## Phase 3：Android 客戶端 MVP

- Kotlin + Jetpack Compose。
- 共用 API / manifest / sync 規則，不導入 Rust UniFFI。
- SAF 選擇本地遊戲庫。
- 手動同步。
- Room local store。
- conflict UI。
- Winlator / mtool 路徑引導。

## Phase 4：Linux CLI

- Rust CLI。
- 共用 Rust client core。
- login。
- game / target。
- upload / pull / restore。
- history / conflict。

## Phase 5：公共遊戲清單庫

- 公共 metadata service。
- 遊戲名稱搜尋。
- 引擎 / 存檔位置 / patterns。
- 規則套用。
- 使用者提交與審核。

## Phase 6：後期強化

- Linux daemon。
- Android WorkManager。
- 分段續傳上傳。
- quota。
- E2EE 評估。
- 安裝包與自動更新。
