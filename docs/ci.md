# CI 維護

Forgejo 是主倉庫，GitHub 是鏡像站。自動 CI 與發行在 GitHub Actions（[`.github/workflows/`](../.github/workflows/)）執行；Forgejo 的 workflow 保留為手動備用。

## GitHub Actions

| 檔案 | 用途 | 觸發 |
| --- | --- | --- |
| [`ci.yml`](../.github/workflows/ci.yml) | 版本對齊、OpenAPI lint、Go server 測試、Rust workspace 測試、同步 E2E、Compose 設定檢查與 server 映像建置 | 推送到 `master`、PR（只改 `docs/`、`plan/` 或 Markdown 時略過）、手動 |
| [`desktop.yml`](../.github/workflows/desktop.yml) | 在 Windows 上測試桌面端並建置 NSIS 安裝檔 | 推送到 `master` 或 PR 且改到 `client-desktop/`、`crates/`，手動 |
| [`android.yml`](../.github/workflows/android.yml) | Android JVM 單元測試、debug APK 與裝置測試 APK 組裝。發行時另建置未簽章 release APK | 推送到 `master` 或 PR 且改到 `client-android/`，手動 |
| [`image.yml`](../.github/workflows/image.yml) | 建置 Linux amd64 API 映像，以 PostgreSQL 檢查實際版本、資料庫及 blob 儲存區。只有發行流程收到版本 tag 才推送 GHCR | 手動檢查或由 `release.yml` 呼叫 |
| [`release.yml`](../.github/workflows/release.yml) | 重跑以上檢查，分別在 `android-release` 和 `windows-release` 環境簽署並驗證 APK 與 NSIS 更新檔，建置 server 與 Linux CLI，再發布 GitHub Release | 推送 `v*` tag；手動觸發只演練，不發布 |

Linux CLI 的測試包含在 `ci.yml` 的 `rust` job，不另設 workflow。發行步驟見 [發行與封裝](release.md#發布-github-release)。

## Forgejo Actions

SaveHub 的 Forgejo Actions 定義放在 [`.forgejo/workflows/`](../.forgejo/workflows/)。目前 Forgejo **沒有 runner**，所有 workflow 都只能手動觸發（`workflow_dispatch`），不會因 `push` 或 `pull_request` 自動執行。

本文件只說明如何維護與手動觸發。這些 workflow **尚未在 runner 上跑過**，不能當成已驗證的建置結果。

## 現有 workflow

| 檔案 | 用途 | 觸發 |
| --- | --- | --- |
| [`ci.yml`](../.forgejo/workflows/ci.yml) | 單一版本對齊檢查、OpenAPI lint、Go server 測試、Rust workspace 測試 | 僅手動 |
| [`e2e.yml`](../.forgejo/workflows/e2e.yml) | 自備 PostgreSQL 與測試 server 的 Rust 同步 E2E | 僅手動 |
| [`desktop.yml`](../.forgejo/workflows/desktop.yml) | Windows/Tauri 前端建置與桌面端測試 | 僅手動 |
| [`android.yml`](../.forgejo/workflows/android.yml) | 明確使用 JDK 17 與 Android SDK 35 組裝 debug APK、執行 JVM 單元測試，並組裝裝置測試 APK | 僅手動 |
| [`cli.yml`](../.forgejo/workflows/cli.yml) | Linux CLI 測試與 release 建置 | 僅手動 |
| [`image.yml`](../.forgejo/workflows/image.yml) | 依 `server/Dockerfile` 本機建置映像且不推送 | 僅手動 |
| [`compose.yml`](../.forgejo/workflows/compose.yml) | 以 `deploy/.env.example` 檢查 Compose 設定，不印出解析結果 | 僅手動 |
| [`package.yml`](../.forgejo/workflows/package.yml) | 單一版本檢查，並產生 server 執行檔、Linux CLI 壓縮檔、Android debug APK，以及 Windows NSIS（含選用簽章更新產物） | 僅手動 |

只跑測試的 `e2e.yml` 與只檢查設定的 `compose.yml` 不核對版本。其餘 workflow 都會以 `.forgejo/scripts/check-version.mjs` 核對版本：`package.yml` 與 `image.yml` 的建置 job 以 `needs: version-check` 等待檢查通過；`android.yml`、`cli.yml` 與 `desktop.yml` 在建置前先檢查；`ci.yml` 則有獨立的 `version` job。版本不一致時不會產出產物。

各 job 的工作區彼此獨立。手動流程若有產物，會上傳成 **Forgejo 站內 artifact**，只供該次執行在站內取回。這不是公開 Release，也不會推到套件庫或映像庫。

沒有 runner、runner 不能跑對應標籤，或站內 artifact 儲存不可用時，無法取回產物。這些限制目前都成立。

## Rust 一般測試與 E2E

`crates/savehub-core/tests/sync.rs` 在未設定 `SAVEHUB_TEST_URL` 時會印出略過訊息並直接返回。`ci.yml` 的 `rust` job 與本機未設該變數的 `cargo test --workspace` 都屬這類一般測試：job 成功**只代表未做 E2E 的測試通過**，同步測試被靜默略過，不可算 E2E 成功。

要跑同步 E2E，必須手動觸發 [`e2e.yml`](../.forgejo/workflows/e2e.yml)。該 job 會：

1. 啟動獨立 PostgreSQL 18 服務。
2. 以 `ALLOW_REGISTRATION=true`、`LOGIN_PER_MINUTE=100000`、`MAX_UPLOAD_BYTES=1048576` 啟動測試 server。
3. 設定必要的 `SAVEHUB_TEST_URL`。
4. 執行 `cargo test -p savehub-core`。
5. 若輸出仍出現「未設定 SAVEHUB_TEST_URL，略過」，job 失敗。

無條件略過或缺少 `SAVEHUB_TEST_URL` 都不可視為成功。

## Android job 環境

`client-android/app/build.gradle.kts` 使用 `jvmToolchain(17)`。Android SDK 35 映像未必含 JDK 17，也未必含 checkout 所需的 Node。因此 `android.yml` 與 `package.yml` 的 Android job 改用 `node:24-bookworm`，再明確安裝並檢查 JDK 17，以及 Android SDK 35。

這些安裝步驟尚未在 runner 上驗證。

`android.yml` 會執行 `testDebugUnitTest` 與 `assembleDebugAndroidTest`。前者是 JVM 單元測試；後者只組裝裝置測試 APK。目前沒有模擬器或實機步驟，不可把裝置端測試寫成已執行或已通過。

## 映像檢查

[`image.yml`](../.forgejo/workflows/image.yml) 在 runner 本機執行 `docker build -t savehub-api:ci-check ./server`，接著 `docker image inspect`。不登入、不推送。此 job 不使用 Linux 服務容器，因為建置需要 runner 上的 Docker；沒有 Docker 時會失敗。

## Compose 設定檢查

[`compose.yml`](../.forgejo/workflows/compose.yml) 用 Docker Compose 檢查 `deploy/compose.yaml`。

執行環境的前提：

- 此 job 沒有指定 `container`，環境由 runner 的 `docker` 標籤決定。Forgejo 的預設標籤可能對應到 job 映像，此時步驟在該映像內執行，runner 主機裝了 Docker 也用不到。
- 該環境必須有 Docker CLI 與 Compose plugin，並能執行使用 Node 24 的 checkout action。一般的 Node 映像沒有 Docker CLI，會停在「確認 Docker Compose 可用」。請改用符合條件的 job 映像或標籤。
- 只解析設定，不需要 Docker daemon，也不要為此掛載 `docker.sock`。

檢查方式：

- 複製非敏感範本 `deploy/.env.example` 到暫存檔，並只在該暫存檔寫入檢查用的 `POSTGRES_PASSWORD` 佔位值。範本本身的密碼欄是空的，不覆寫就無法通過 Compose 的必填插值。
- 以 `--env-file` 指向該暫存檔，分別對預設服務與 `--profile tunnel` 執行 `docker compose ... config -q`。
- 使用 `-q`，成功時不把解析後的 Compose 設定印到 log。
- 不讀取、不建立、不依賴真實的 `deploy/.env`，也不啟動服務、不建置、不拉取映像。
- 環境變數的優先順序高於 `--env-file`。執行環境若已有 `POSTGRES_PASSWORD`、`COMPOSE_PROFILES` 等同名變數，會蓋過範本值，檢查結果就不代表範本。不要在 runner 或 job 映像預設這些變數。

此 workflow 尚未在 runner 上跑過，不能當成已驗證的部署結果。

## Windows NSIS 與選用簽章更新

[`package.yml`](../.forgejo/workflows/package.yml) 的 `windows-nsis` job 使用 `runs-on: windows`，先核對 `VERSION` 與所有元件版本對齊，再執行 Tauri 建置並把輸出收成站內 artifact `savehub-windows-nsis`。目前沒有 Windows runner。該 job 需要 Node 24、Rust、MSVC 與 WebView2，且不做 Windows Authenticode 程式碼簽章。Linux container job 不能代替它。

- **預設模式**（`enable_windows_updater = false`）：執行標準 `npm run tauri build`，不需要簽章金鑰，產出的安裝檔預設停用簽章更新。
- **選用簽章更新模式**（`enable_windows_updater = true`）：需先於 Forgejo secrets 設定 `TAURI_SIGNING_PRIVATE_KEY`（私鑰）、選填 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`、以及 `SAVEHUB_UPDATER_PUBKEY`（Base64 公鑰），並在手動觸發時填入受信任 `https://` 的 `windows_updater_endpoint` 與 `windows_updater_download_base_url`。建置期會在 runner 暫存目錄寫入 Tauri `--config` 覆寫檔並於結束時清理，最後把 `*-setup.exe`、`*-setup.exe.sig` 與 `latest.json` 一併收入站內 artifact，不會對外自動發布或建立 tag。
- **鎖檔**：`client-desktop/src-tauri/Cargo.lock` 已納入 `tauri-plugin-updater`。之後變更 `client-desktop/src-tauri/Cargo.toml` 或 `crates/savehub-core/Cargo.toml` 的相依或版本時，兩份鎖檔都要一起更新並提交，見 [發行與封裝](release.md#鎖檔更新)。

## 手動觸發

有 runner 之後，在 Forgejo 的 Actions 頁選擇對應 workflow，再選 `Run workflow`。完成後到該次執行頁下載站內 artifact。沒有 runner 時，手動觸發只會排隊或失敗，不會產出可交付檔案。

在補上 runner 之前：

- 不要把 `on:` 改回 `push` 或 `pull_request`。
- 本機檢查指令見根目錄 `README.md`；本文件不取代那些指令。

## 之後恢復 Forgejo 自動觸發

確認已有可用 runner 後，才把需要的 workflow 加回自動觸發，並依計劃加上 path filter，避免只改文件也建置：

- `ci.yml`：`VERSION`、`.forgejo/scripts/check-version.mjs`、`api/`、`server/`、`crates/`、`client-cli/`、`Cargo.toml`、`Cargo.lock`、`.spectral.yaml`、`client-desktop/package.json`、`client-desktop/package-lock.json`、`client-desktop/src-tauri/Cargo.toml`、`client-desktop/src-tauri/Cargo.lock`、`client-desktop/src-tauri/tauri.conf.json`、`client-android/app/build.gradle.kts`
- `e2e.yml`：維持手動，避免在沒有測試 server 時誤判成功
- `desktop.yml`：`client-desktop/`、`crates/`
- `android.yml`：`client-android/`
- `cli.yml`：`client-cli/`、`crates/`、`Cargo.toml`、`Cargo.lock`
- `image.yml`、`compose.yml`、`package.yml`：維持手動

恢復自動觸發前，先用手動觸發確認各 job 能在實際 runner 上完成。未跑過的 job 不要寫成已通過。一般 `rust` job 通過也不要寫成 E2E 已通過。

## 維護注意事項

- Linux job 目前使用 `runs-on: docker`。Windows NSIS 使用 `runs-on: windows`。更換標籤前，先確認標籤與環境都存在。
- `ci.yml` 的 server job 需要 PostgreSQL 服務與 `TEST_DATABASE_URL`。
- `e2e.yml` 需要另一組獨立 PostgreSQL、可寫入的 blob 目錄，以及已啟動的測試 server。
- Linux 的 Cargo 套件名為 `savehub-cli`，執行檔為 `savehub` 與 `savehubd`（位於 `target/release/`）。
- 不要把 secret、私鑰、keystore、`.env` 或真實存檔寫進 workflow 或倉庫。
- `compose.yml` 只使用 `deploy/.env.example` 與檢查用佔位密碼；不要改成讀取 runner 或 NAS 上的真實 `deploy/.env`，也不要拿掉 `config -q`。
- Windows Authenticode 程式碼簽章、非 Windows 自動更新不在目前範圍。
