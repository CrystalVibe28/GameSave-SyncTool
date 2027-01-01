# AGENTS.md

## 基本規則

- 語言：正體中文。
- Commit：使用 Conventional Commits，說明文字使用繁體中文，例如 `chore: 初始化專案骨架`。
- 每完成一步就 commit 一次，不要把多個步驟累積成一個 commit。
- 先讀 `plan/README.md`，再依任務讀相關計劃文件。
- 變更以最小可用為準；不要為未確認需求新增依賴、抽象或腳手架。

## 分支規則

- 執行任務時，優先選擇已有且符合用處的分支進行開發。
- 開發前先從 `master` 合併最新進度到工作分支。
- 合併工作分支回 `master` 時，使用 Three-way Merge（例如 `git merge --no-ff <branch>`），不要使用 fast-forward。
- Merge commit 訊息使用 git 預設格式，例如 `Merge branch 'feat/server-auth'`。
- 需要建立新分支時，分支名稱使用 `<type>/<short-summary>`，例如 `feat/server-auth` 或 `fix/sync-conflict`。
- 建立新分支後，需在 `AGENTS.md` 簡短記錄該分支的用途。

## 倉庫與推送

- Forgejo（remote `origin`）是主倉庫，GitHub（remote `github`，公開）是鏡像站；兩邊的 `master` 與 tag 必須一致。
- 使用者要求推送時，先推 Forgejo 再推 GitHub：`git push origin master && git push github master`。工作分支只在需要時推到 Forgejo，不推到 GitHub。
- 不在 GitHub 上直接改檔或合併，也不對任一邊的 `master` force push；GitHub 出現主倉庫沒有的 commit 時，先停下來回報。
- 推到 GitHub 等於公開。推送前以 `git log github/master..master` 確認內容，其他工作階段合併進 `master` 的 commit 也會一起公開；不可含 secret、內部主機名稱或除錯輸出。

## CI 與 workflow

- Forgejo 沒有 runner，不能跑 workflow；所有 CI、編譯與 Release 都由 GitHub Actions（`.github/workflows/`）負責，新增或修改 workflow 只改這裡。
- `.forgejo/workflows/` 只是未驗證的備用設定。`.forgejo/scripts/` 仍被 GitHub workflow 使用，不可刪除。
- `ci.yml`：推送 `master` 或 PR 時執行，只改 `docs/`、`plan/` 或 Markdown 時略過。`desktop.yml` 與 `android.yml`：改到對應目錄時才執行。`release.yml`：推送 `v*` tag 時執行。`image.yml`：由發行流程呼叫，測試 API 映像並僅於版本 tag 推送 GHCR。五者都可手動觸發。
- 推送後以 `gh run list` 確認結果；失敗時先看 log 分辨程式問題或下載等環境問題，後者用 `gh run rerun <run-id> --failed` 重跑。未在 GitHub 跑過的 job 不可寫成已通過。
- 細節見 `docs/ci.md`。

## 版本號與 Release

- 所有元件共用單一版本號（SemVer），以根目錄 `VERSION` 為準，不含 `v`；git tag 為 `v` 加上版本號，例如 `v0.0.1`。
- 只在使用者要求發行時才改版本號或打 tag。改版本時須同步 `docs/release.md`「版本」表列的所有檔案與兩份 `Cargo.lock`，並遞增 Android `versionCode`，再執行 `node .forgejo/scripts/check-version.mjs` 核對。
- 發布步驟：
  1. 更新版本號，合併回 `master` 並推送到兩邊，等 GitHub CI 通過。
  2. 執行 `gh workflow run release.yml --ref master` 演練；只建置，不發布。
  3. 在演練通過的 commit 建立 annotated tag：`git tag -a vX.Y.Z <commit> -m 'SaveHub vX.Y.Z'`。
  4. 推送 tag：`git push origin vX.Y.Z && git push github vX.Y.Z`。GitHub 收到後自動測試、編譯並建立 Release。
  5. 以 `gh release view vX.Y.Z` 確認附檔與說明。
- 不手動建立 Release 或上傳附檔。任一 job 失敗就不會發布；環境問題重跑即可，程式問題則修正後改用新的版本號，不移動或重用已推送的 tag。
- 發行說明由上一個 tag 之後的 `feat`、`fix`、`perf` commit 標題自動產生，因此這些標題要讓使用者看得懂。
- 細節與各平台簽章限制見 `docs/release.md`。

## 專案架構

- `api/`：OpenAPI 契約，server 與 client 共用。
- `server/`：Go API server。
- `crates/`：Rust 共用 client core。
- `client-cli/`：Linux Rust CLI（`savehub`）與常駐同步（`savehubd`）。
- `client-desktop/`：Windows/Tauri 桌面客戶端。
- `client-android/`：Kotlin、Jetpack Compose 與 Room 的 Android 客戶端。
- `deploy/`：Docker Compose、Caddy 與部署設定。
- `docs/`：實作文件；產品與架構計劃放在 `plan/`。
- `plan/`：計劃書與決策紀錄。

## 開發習慣

- Go 先用標準庫；必要時才加第三方套件。
- Rust workspace 共享核心邏輯，平台差異放在 adapter 層。
- 不 commit secret、真實遊戲存檔或大型 fixture。
- `.env.example` 可 commit，`.env*` 不可 commit。
- 基本檢查：`go test ./...`（整合測試需設定 `TEST_DATABASE_URL`，見 `README.md`）、`cargo test --workspace`、`docker compose -f deploy/compose.yaml config -q`（需先依 `deploy/.env.example` 建立 `deploy/.env`）。

## 分支記錄

- `docs/openapi-full-spec`：Milestone 0 通訊架構完整規劃，撰寫完整的 OpenAPI 3.1 規格。
- `feat/nas-blob-storage`：blob 改由 Go API 存到 NAS 磁碟，修正契約缺口並更新技術棧。
- `feat/server-mvp`：依審查結論修正計劃與 OpenAPI 契約，並實作完整的 Go API server。
- `feat/windows-client`：實作 Rust 共用核心（掃描、同步、備份還原）與 Windows/Tauri GUI。
- `feat/android-client`：實作 Android/Kotlin 客戶端，支援 Winlator / mtool 遊戲庫與手動同步。
- `feat/version-management`：版本管理的 server 端與契約：snapshot 備註、遊戲封存／解封、整款遊戲指定版本匯出。
- `t3/game-catalog-server`：實作 Phase 5 遊戲規則清單後端、本機管理指令與 OpenAPI 契約。
- `t3/windows-sync-ui-history`：修正 Windows 桌面版衝突選版、版本歷史寬限期與釘選救回，以及自動同步排程問題。
- `fix/android-sync-recovery`：修復 Android 中斷復原、待確認上傳協調、SAF 授權與清單/寫入檢查、歷史待清理與釘選救回、排除規則再納入移除確認，以及上下載 409/416 與內容編碼處理。
- `fix/nas-backup`：修正備份腳本提前覆寫與來源掛載風險，補齊 NAS 儲存與 PUID、HTTPS／Cloudflare／Tunnel 逾時、還原驗證、版本升降與 PG 大版本升級文件。
- `fix/core-save-safety`：修正 Rust core 的清空確認、中斷復原、hash 快取與放寬篩選造成的存檔資料風險。
- `docs/e2ee-evaluation`：Roadmap Phase 6 端對端加密（E2EE）評估文件與架構成本分析。
- `fix/server-snapshot-integrity`：修正 server 的 snapshot 連結與重送、路徑與 glob 防護、衝突版本救回，以及遺失 blob 的回報。
- `t3/ci-platform-delivery`：補齊 Windows、Android、Go 與 Linux CLI 的 Forgejo 手動 workflow、封裝設定與發行維護文件；並依審查修正 JDK 17、Rust E2E、映像檢查、站內 artifact 與 Windows NSIS job。
- `feat/nas-monitoring`：實作 NAS 定期完整性巡檢、可選 HTTPS Webhook 告警、稽核事件與維運指標。
- `t3/websocket-live-notifications`：server 以 WebSocket 推送資料變更提示（PostgreSQL 觸發器、契約、ADR-019 與操作說明），輪詢仍為必要的 fallback。
- `t3/android-save-path-guide`：在 Android 遊戲庫接上可展開的 Winlator / mtool 選路引導，並修正計劃文件中路徑教學的歸屬。
- `fix/blob-reliability`：修復 blob 分段續傳卡死、上下載協定對齊、pending 續期與 GC 刪檔可靠性。
- `t3/blob-reliability-review`：依複審修正 `fix/blob-reliability` 的短寫進度、刪檔目錄同步與未登記落盤檔案。
- `t3/rust-catalog-windows-ui`：實作 Rust 共用核心自架遊戲清單 API、分伺服器與帳號快取、投稿驗證，以及 Windows Tauri 搜尋、偵測預覽、確認套用與投稿介面。
- `t3/windows-signed-updater`：接續本機 `master` 手動交付流程，實作 Windows Tauri 選用簽章更新、單一版本對齊與發行維運文件。
- `t3/rust-sync-restore-safety`：Rust core 的建立、完成與發布在回應遺失後沿用原請求確認結果，並新增歷史版本的單檔預覽與本機還原 API。
- `fix/missing-blob-repair`：實作跨端最新版遺失 blob 的安全補傳、輪詢標記與手動提示。
- `t3/android-archive-history-cache`：實作 Android Room v5／v6 無損遷移、遊戲封存與解封、按帳號與遊戲隔離的離線歷史摘要快取，以及本機備份保留數設定與釘選保護。
- `feat/storage-quota`：實作 Phase 6 使用者儲存配額（獨立 migration、去重容量與並行預留控管、本機管理命令、OpenAPI 契約、回歸測試與維運文件）。
- `t3/game-catalog-detection`：實作公共遊戲清單資料格式、平台存檔偵測、規則建議與使用者確認核心（不含自動綁定）。
- `t3/android-single-file-restore`：在 Android 歷史快照中選擇單一 `(targetKey, path)`，只還原該檔到本機。
- `t3/android-regression-tests`：補齊 Android 單元與裝置端回歸測試原始碼、測試來源設定，以及手動 CI 對單元與測試程式碼建置的涵蓋。
- `t3/android-server-settings`：實作 Android 伺服器設定與管理（目標規則編輯、保留策略、遊戲與遠端目標管理、救回、修改密碼、裝置管理與撤銷、配額顯示與錯誤處理）。
- `t3/android-background-sync`：Android 選用的 WorkManager 背景同步、大量傳輸的前景服務與取消，以及 app 前景的 WebSocket 重讀提示。
- `t3/android-self-hosted-catalog`：實作 Android 自架遊戲清單介面，串接 NAS 已核准清單查詢與離線快取、SAF 規則預覽與確認套用（不覆寫、不自動連結）、規則投稿預覽與待審狀態查詢，並相容未支援清單 API 的舊版伺服器。
- `feat/linux-cli`：實作 Linux CLI（共用 Rust 核心、安全憑證處理、XDG 資料目錄、前景 watch 與後期 daemon 交界）。
- `t3/rust-version-export-api`：實作 Rust 共用核心的版本管理 API 模型與安全 ZIP 串流匯出及回歸測試。
- `t3/android-sync-safety`：修正 Windows 手動補傳快取、Android 排除檔缺檔與上傳確認、放寬規則後的覆寫保護，以及舊伺服器忽略 deleted 查詢時的救回清單。
- `t3/rust-version-restore`：Rust engine 補上封存防護、使用量與局部還原的共用介面，並在 Windows Tauri 接上版本管理（封存、備註、匯出、單檔還原與發布不明結果提示）。
- `t3/linux-sync-daemon`：實作 Phase 6 Linux `savehubd` 常駐同步 daemon、本機 Unix socket 控制與狀態、inotify/輪詢備援、systemd user service、CLI 管理入口與回歸測試。
- `t3/android-diagnostics-export`：Android 由使用者預覽並自選位置匯出診斷檔，只含白名單內的去識別狀態與錯誤代碼。
- `t3/nas-operator-guide`：撰寫 NAS 管理員操作指南（`docs/nas-operator-guide.md`）、補齊文件索引，並修正計劃與清單文件中已合入功能仍寫成未做的舊描述。
- `t3/websocket-realtime-reconnect`：實作 Rust 共用核心的 WebSocket 即時通知接收、去重背壓、安全連線與重連機制，串接 Windows 自動同步，並提供 Linux daemon 可用的介面。
- `t3/android-version-export-notes`：實作 Android 歷史版本備註編輯（`PUT /snapshots/{id}/note`）與指定版本 ZIP 串流驗證及 SAF 匯出。
- `ci/github-actions`：新增 GitHub Actions 的 CI 與 tag 觸發 Release，並將版本定為 0.0.1。
- `feat/docker-nonroot`：部署的 Caddy 與 PostgreSQL 容器改以非 root 執行，並補上既有 volume 的升級與還原步驟。
- `docs/save-safety-plan`：整理跨端存檔安全、本機備份、操作體驗與效能的後續計畫及驗收條件。
