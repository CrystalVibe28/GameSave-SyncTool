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
- blob 分段上傳 / 下載。
- retention 與 cleanup worker。
- conflict 偵測與解決。
- 發布歷史版本。
- 本機管理指令、備份與驗證。

## Phase 2：Windows 客戶端 MVP

- Tauri GUI。
- Rust client core。
- 帳密登入。
- 遊戲與同步目標設定。
- 預設自動同步。
- 大檔案分段上傳。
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

- 內建於自架 server 的規則清單（ADR-018），不另建公有服務。
- 遊戲名稱搜尋。
- 引擎 / 存檔位置 / patterns。
- 規則套用。
- 使用者投稿，由 NAS 管理員以本機指令審核、匯入與匯出。

## Phase 6：後期強化

- Linux daemon（`savehubd`，見 [Linux 客戶端計劃](../03-platforms/client-linux.md)）。
- Android WorkManager。
- WebSocket 即時通知（server 與契約見 ADR-019；Rust core、Windows、Android 前景與 Linux `watch`／`savehubd` 已串接，輪詢仍須保留）。
- Snapshot 備註、單檔還原、遊戲封存、整款匯出。
- 定期完整性巡檢、NAS 通知。
- quota。
- E2EE 評估。
- 安裝包與自動更新。
