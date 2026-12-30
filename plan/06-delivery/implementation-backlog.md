# 實作 Backlog

## Milestone 0：通訊架構

- OpenAPI 初稿。
- auth / refresh token flow。
- sync target schema。
- snapshot schema。
- blob 串流上傳 / 下載。
- conflict response。
- retention API。

## Milestone 1：Docker Server 基礎

- Go server skeleton。
- PostgreSQL migration。
- blob 目錄掛載。
- Caddy compose。
- health / ready endpoints。
- 儲存區 ID 與掛載檢查。
- 備份腳本與 `verify`。

## Milestone 2：Auth / Device

- 本機指令建立帳號、重設密碼。
- register（預設關閉）。
- login、修改密碼。
- refresh token rotation。
- device list。
- device revoke。

## Milestone 3：Game / Sync Target

- game CRUD。
- sync target CRUD 與裝置綁定。
- include / exclude patterns。
- retention settings。

## Milestone 4：Snapshot / Blob

- create snapshot。
- blob 分段上傳（驗 SHA-256、原子改名）。
- blob 下載（Range）。
- complete snapshot。
- latest snapshot。
- conflict detection（complete transaction 內）。
- conflict resolve、publish。
- snapshot pin。
- retention 與 cleanup worker。

## Milestone 5：Windows Core

- scanner。
- manifest builder。
- SHA-256。
- sync planner。
- conflict 判斷。
- backup / restore。

## Milestone 6：Windows GUI

- login UI。
- game list。
- sync target picker。
- auto sync settings。
- local sqlite（保存綁定、base、未確認請求與還原 journal，不另建獨立 job 佇列表）。
- history。
- conflict resolver。

## Milestone 7：Android MVP

- login。
- Kotlin 實作相同 API / manifest / sync 規則。
- SAF root picker。
- Winlator / mtool 選路引導。
- target picker。
- manual upload / download。
- Room 本機狀態與中斷還原 journal（`UploadState`／`RestoreJob`，不另建獨立 job 佇列表）。
- conflict UI。

## Milestone 8：Linux CLI（Phase 4）

> 「程式碼已合入 `master`」僅代表靜態確認已實作；下列待驗收項目撰寫時均未執行，驗收準則見 [測試與驗收](testing-acceptance.md)。

- Rust CLI 與 XDG 資料目錄（程式碼已合入 `master`：`client-cli/src/main.rs`、`paths.rs`）。
- 登入、金鑰圈／檔案 token store 與裝置管理（沿用 Milestone 2 協議；`client-cli/src/credentials.rs`、`app.rs`）。
- game／target 設定與本機路徑綁定（沿用 Milestone 3；`client-cli/src/cli.rs`）。
- upload／pull／sync／restore 與 SQLite local store（共用 `savehub-core`，沿用 Milestone 4、5；`client-cli/src/app.rs`）。
- history／backup／publish 與 conflict 選版（沿用 Milestone 4、5；`client-cli/src/ui.rs` 標示時間、裝置與最新版）。
- 前景 `watch`（`client-cli/src/watch.rs`，與 Phase 6 `savehubd` 共用監看迴圈）。
- 待驗收：[測試與驗收](testing-acceptance.md)「Linux CLI Tests」，以及 [Linux 客戶端計劃](../03-platforms/client-linux.md) 的外網 HTTPS 登入與自選檔案／目錄同步驗收。
- CLI 隱私診斷匯出（原始碼已實作：`client-cli/src/diagnostics.rs`、`cli.rs` 與 `crates/savehub-core/src/store_readonly.rs`；介面見 [Linux 客戶端計劃](../03-platforms/client-linux.md#診斷匯出) 與 [觀測性與營運](../05-production/observability-operations.md) Client Diagnostics）：`savehub diagnostics` 預覽與 `--output`／`--confirm` 寫檔。驗收尚未執行，見「Linux CLI Tests」診斷條目。

## Milestone 9：後期強化（Phase 6）

> 程式碼合入狀態僅代表靜態確認，不代表已完成實測或對外發布；驗收準則統一見 [測試與驗收](testing-acceptance.md)。

- Linux daemon `savehubd` 與 systemd user unit（程式碼已合入 `master`：`client-cli/src/savehubd.rs`、`daemon.rs`、`inotify.rs`、`client-cli/systemd/savehubd.service`）；待驗收見「Linux Daemon Tests」與 [Linux 客戶端計劃](../03-platforms/client-linux.md) 驗收節。
- Android 選用背景同步與大量傳輸前景服務（程式碼已合入 `master`：`BackgroundSync.kt`、`TransferWorker.kt`，沿用 Milestone 7 手動流程）；待驗收見「Android Tests」背景排程、前景服務、配額暫停與網路／低電量／充電條件項目。
- WebSocket 即時通知（程式碼已合入 `master`，ADR-019：server `server/internal/server/events.go`、core `crates/savehub-core/src/events.rs`、Windows `auto_sync.rs`、Android `LiveEvents.kt`、Linux `watch.rs`；輪詢保留）；待驗收見「Server Tests」事件項目、「Windows Tests」與「Android Tests」WebSocket 項目，以及「Linux CLI Tests」`watch` 輪詢 fallback 項目。
- 版本管理：備註、單檔還原、遊戲封存／解封與整版匯出（程式碼已合入 `master`：server `versions.go`、`export.go`、Rust core 與三端接線，沿用 Milestone 4、6、7）；待驗收見「Server Tests」版本管理項目及 Windows／Linux CLI／Android Tests 對應條目。
- 定期完整性巡檢、NAS 通知與指標（程式碼已合入 `master`：`integrity.go`、`alerts.go`、`metrics.go`；沿用 Milestone 1 `verify` 與儲存區檢查）；待驗收見「NAS 巡檢與告警 Tests」。
- 使用者儲存配額（程式碼已合入 `master`：`migrations/0014_storage_quota.sql`、server `quota.go`、本機管理指令與三端顯示／暫停）；待驗收見「Server Tests」配額項目與 Windows／Linux／Android 既有 `quota_exceeded` 項目。
- E2EE 僅評估（`docs/e2ee-evaluation.md`）：不含加密實作、金鑰交換或加密傳輸驗收；跨端邊界見「跨端案例」E2EE 條目。
- 封裝與更新管線（程式碼與設定已合入 `master`，不代表已在 runner 實建或已發布）：GitHub Actions `.github/workflows/ci.yml`、`desktop.yml`、`android.yml` 於 PR 與推送 `master` 做測試與建置（NSIS、debug APK 等 GitHub Actions artifacts，不建 Release）；`release.yml` 於 `v*` tag 發布 GitHub Release（手動觸發只演練），產物含無 Authenticode 的 NSIS 與 debug 簽章 APK，不含 `.sig`／`latest.json`。Forgejo `.forgejo/workflows/package.yml` 僅手動產生站內 artifact；Windows 選用簽章更新（`client-desktop/src-tauri/src/updater.rs`、`.forgejo/scripts/windows-updater.mjs`）只在 Forgejo `package.yml` 或本機手動建置且預設停用。待驗收見「封裝與發行驗收」與「Linux Daemon Tests」封裝項目。
- Android 依引擎建議存檔路徑（原始碼已實作：`EnginePathSuggester.kt`、`GameCatalogScreen.kt`、`SavePathGuide.kt`；介面見 [Android 客戶端計劃](../03-platforms/client-android.md#依引擎建議路徑) 與 [Android 自架遊戲清單介面](../../docs/android-game-catalog.md)）：Winlator／mtool 結構與引擎標記比對、根目錄篩選保護與手動退路。驗收尚未執行，見「Android Tests」依引擎建議條目。

## 存檔安全與操作體驗

依[存檔安全計畫](save-safety.md)排序。勾選代表工作分支已有實作，實機、安裝與升級驗收另列於第 10 項。括號中的 P0-1 至 P0-6 沿用審查問題編號。每項完成時核對[同編號驗收案例](testing-acceptance.md#存檔安全與操作體驗)，並保留既有跨端回歸測試。

- [x] 01（P0）定義跨端狀態、來源版本、同步基準與重送規則，建立 Rust／Kotlin 共用的輸入與預期結果。
- [x] 02（P0-1）驗證檔案穩定性、暫存副本、覆寫前後內容及空間，處理檔案占用與退避。
- [x] 03（P0-2）處理遊玩開始／結束、離線接續、逾時與接管，分開預先下載和實際套用。
- [x] 04（P0-3、P0-4、P0-5）統一還原保留，區分固定本機版與釘選，加入 NAS 回退保護與還原演練。
- [x] 05（P0-6）隔離復原暫存檔，補齊中斷、退出、重新啟動及未完成復原的保護。
- [x] 06（P0）優先提供 Android 離線本機備份 ZIP 匯出、驗證與匯入，處理撤銷裝置後的備份找回。
- [x] 07（P0）Windows 備份移至本機應用程式資料目錄或自訂位置，支援舊資料遷移、索引重建及唯一副本保護。
- [ ] 08（P1）簡化遊戲庫、首次設定、雙端選版、分級確認與通知。已加入分遊戲暫停、遊戲庫篩選、既有目標優先、選版容量、調低保留數前預覽釘選及通知導引。Windows 與 Android 可手動核對本機備份與伺服器最新版清單，逐份區分相符、不同及無法核對。Windows 也會顯示比對、上下載進度、換檔提示與獨立的備份失敗提醒。取消只停止當次傳輸，維持原排程，換檔開始後只能等候。仍待實機驗證提示與通知操作。
- [ ] 09（P1）已加入事件過濾、失敗重試、逐款背景限速、合成存檔與隔離 API 量測。已驗證 Linux 離線重試、遊玩期間再寫入及大檔部分續傳。仍待 Windows 和 Android 實機量測快取與資源用量。本輪保留獨立備份，暫緩跨版本共用內容。
- [ ] 10（P1）完成跨端、安裝升級、中斷復原、效能與操作體驗的實機驗收，記錄限制和未通過項目。
