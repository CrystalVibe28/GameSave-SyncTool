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

> 下列「程式碼已合入 `master`」僅代表靜態確認已實作，不代表已完成測試或發布。

- 內建於自架 server 的規則清單（ADR-018），不另建公有服務。內建 7 筆種子；NAS 管理員可離線匯入更新。
- 遊戲名稱搜尋。
- 引擎 / 存檔位置 / patterns。
- 規則套用。Windows 套用後須由使用者開始首次同步。
- 使用者投稿，由 NAS 管理員以本機指令審核、匯入與匯出。
- 程式碼已合入 `master`：server、Rust 偵測與清單客戶端、Windows GUI、Android。Linux CLI 清單命令在待審 `feat/linux-cli`（`7155ed5`），尚未合入。

## Phase 6：後期強化

> 下列標示「程式碼已合入 `master`」僅代表靜態確認已實作，不代表已在各目標環境或 CI runner 完成實測，亦不代表已對外發布。

- Linux daemon（`savehubd`，程式碼已合入 `master`，見 [Linux 客戶端計劃](../03-platforms/client-linux.md)）。
- Android WorkManager（選用背景同步與前景服務，程式碼已合入 `master`，見 [Android 客戶端計劃](../03-platforms/client-android.md)）。
- WebSocket 即時通知（server 與契約見 ADR-019；Rust core、Windows、Android 前景與 Linux `watch`／`savehubd` 程式碼已合入 `master`，輪詢仍須保留）。
- Snapshot 備註、單檔還原、遊戲封存、整款匯出（server、Rust core、Windows、Android 與 Linux CLI 程式碼已合入 `master`，見 [版本管理](../../docs/version-management.md)）。
- 定期完整性巡檢、NAS 通知（Webhook 告警、稽核與指標，程式碼已合入 `master`，見 [NAS 監控](../../docs/nas-monitoring.md)）。
- quota（server 與本機管理指令、Android、Linux CLI 及 Windows 設定程式碼已合入 `master`，見 [使用者儲存配額](../../docs/storage-quota.md)）。
- E2EE 評估（僅完成[評估文件](../../docs/e2ee-evaluation.md)，尚未決定實作）。
- 安裝包與自動更新（手動封裝 workflow 與 Windows 選用簽章更新程式碼已合入 `master`，預設停用，尚未於 runner 實建或對外發布，見 [發行與封裝](../../docs/release.md)）。
