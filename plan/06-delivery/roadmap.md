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

> 下列「程式碼已合入 `master`」僅代表靜態確認已實作，不代表已完成測試、外網環境驗收或發布。

- 程式碼已合入 `master`：Rust CLI、共用 Rust core、login、game／target、upload／pull／restore、history／conflict 與前景 `watch`（用法見 [client-cli/README.md](../../client-cli/README.md)）。
- 實作入口與待驗收項目見 [實作 Backlog](implementation-backlog.md) Milestone 8 與 [測試與驗收](testing-acceptance.md)「Linux CLI Tests」，目前驗收尚未執行。
- 診斷匯出：原始碼已實作 `savehub diagnostics`（預覽與 `--output`／`--confirm` 寫檔），介面見 [Linux 客戶端計劃](../03-platforms/client-linux.md#診斷匯出)，驗收準則見 [測試與驗收](testing-acceptance.md)「Linux CLI Tests」（驗收尚未執行）。

## Phase 5：公共遊戲清單庫

> 下列「程式碼已合入 `master`」僅代表靜態確認已實作，不代表已完成測試或發布。

- 內建於自架 server 的規則清單（ADR-018），不另建公有服務。內建 7 筆種子；NAS 管理員可離線匯入更新。
- 遊戲名稱搜尋。
- 引擎 / 存檔位置 / patterns。
- 規則套用。Windows 與 Linux CLI 套用後須由使用者開始首次同步。
- 使用者投稿，由 NAS 管理員以本機指令審核、匯入與匯出。
- 程式碼已合入 `master`：server、Rust 偵測與清單客戶端、Windows GUI、Android、Linux CLI。

## Phase 6：後期強化

> 下列標示「程式碼已合入 `master`」僅代表靜態確認已實作，不代表已在各目標環境或 CI runner 完成實測，亦不代表已對外發布。

- Linux daemon（`savehubd`，程式碼已合入 `master`，見 [Linux 客戶端計劃](../03-platforms/client-linux.md)）。
- Android WorkManager（選用背景同步與前景服務，程式碼已合入 `master`，見 [Android 客戶端計劃](../03-platforms/client-android.md)）。
- WebSocket 即時通知（server 與契約見 ADR-019；Rust core、Windows、Android 前景與 Linux `watch`／`savehubd` 程式碼已合入 `master`，輪詢仍須保留）。
- Snapshot 備註、單檔還原、遊戲封存、整款匯出（server、Rust core、Windows、Android 與 Linux CLI 程式碼已合入 `master`，見 [版本管理](../../docs/version-management.md)）。
- 定期完整性巡檢、NAS 通知（Webhook 告警、稽核與指標，程式碼已合入 `master`，見 [NAS 監控](../../docs/nas-monitoring.md)）。
- quota（server 與本機管理指令、Android、Linux CLI 及 Windows 設定程式碼已合入 `master`，見 [使用者儲存配額](../../docs/storage-quota.md)）。
- E2EE 評估（僅完成[評估文件](../../docs/e2ee-evaluation.md)，尚未決定實作）。
- 安裝包與自動更新（程式碼已合入 `master`：GitHub Actions `ci.yml`／`desktop.yml`／`android.yml` 於 PR 與推送 `master` 測試建置，推送 `v*` tag 由 `release.yml` 測試建置後發布 GitHub Release，手動觸發 `release.yml` 只演練不發布；Forgejo `package.yml` 僅手動產生站內 artifact；Windows 選用簽章更新只在 Forgejo 或本機建置且預設停用，GitHub Release 不含 `.sig`／`latest.json` 或 Authenticode 簽章，Android 一般 CI 使用 debug APK，GitHub Release 使用固定正式簽章。此處僅確認原始碼與設定存在，不聲稱已在 runner 實測或已建立 Release，見 [發行與封裝](../../docs/release.md)）。
- 交付追蹤與驗收對照：實作入口與待驗收項目見 [實作 Backlog](implementation-backlog.md) Milestone 9；驗收準則見 [測試與驗收](testing-acceptance.md)（含 Server 版本管理與配額、各端 WebSocket 輪詢 fallback、Linux CLI／Daemon、Android 背景條件、NAS 巡檢與告警、封裝與發行驗收），撰寫時均未執行，不代表驗收通過。
- Winlator／mtool 依引擎建議路徑：原始碼已實作，介面見 [Android 客戶端計劃](../03-platforms/client-android.md#依引擎建議路徑) 與 [Android 自架遊戲清單介面](../../docs/android-game-catalog.md)，驗收準則見 [測試與驗收](testing-acceptance.md)「Android Tests」（驗收尚未執行）。

## 後續提案：跨裝置存檔安全與操作體驗

- **P0** 先統一跨端同步決策，保護遊玩中與離線進度，處理版本回退、還原保留及中斷復原，再補 Android 離線備份匯入／匯出與 Windows 備份遷移。
- **P1** 改善首次設定、選版、危險操作與通知，減少重複掃描和備份寫入，完成實機與升級驗收。
- 遊戲本體儲存與下載暫緩。既有遊戲規則清單維持原範圍。

詳見[設計提案](save-safety.md)、[實作順序](implementation-backlog.md#存檔安全與操作體驗)與[驗收案例](testing-acceptance.md#存檔安全與操作體驗)。本節尚未實作或驗收。
