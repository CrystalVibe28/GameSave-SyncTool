# CI 維護

SaveHub 的 Forgejo Actions 定義放在 [`.forgejo/workflows/`](../.forgejo/workflows/)。目前 Forgejo **沒有 runner**，所有 workflow 都只能手動觸發（`workflow_dispatch`），不會因 `push` 或 `pull_request` 自動執行。

本文件只說明如何維護與手動觸發。這些 workflow **尚未在 runner 上跑過**，不能當成已驗證的建置結果。

## 現有 workflow

| 檔案 | 用途 | 觸發 |
| --- | --- | --- |
| [`ci.yml`](../.forgejo/workflows/ci.yml) | OpenAPI lint、Go server 測試、Rust workspace 測試 | 僅手動 |
| [`desktop.yml`](../.forgejo/workflows/desktop.yml) | Windows/Tauri 前端建置與桌面端測試 | 僅手動 |
| [`android.yml`](../.forgejo/workflows/android.yml) | Android debug APK 組裝 | 僅手動 |
| [`cli.yml`](../.forgejo/workflows/cli.yml) | Linux CLI 測試與 release 建置 | 僅手動 |
| [`package.yml`](../.forgejo/workflows/package.yml) | 在 runner 工作區產生 server 執行檔、Linux CLI 壓縮檔與 Android debug APK | 僅手動 |

`package.yml` 不上傳套件庫、不建立 Forgejo Release、不推送容器映像。Windows NSIS 安裝檔不在 Linux container job 內建置，見 [發行與封裝](release.md)。

## 手動觸發

有 runner 之後，在 Forgejo 的 Actions 頁選擇對應 workflow，再選 `Run workflow`。沒有 runner 時，手動觸發只會排隊或失敗，不會產出可交付檔案。

在補上 runner 之前：

- 不要把 `on:` 改回 `push` 或 `pull_request`。
- 不要為了「先跑起來」接外部 CI、套件庫或容器登錄。
- 本機檢查指令見根目錄 `README.md`；本文件不取代那些指令。

## 之後恢復自動觸發

確認已有可用 runner 後，才把需要的 workflow 加回自動觸發，並依計劃加上 path filter，避免只改文件也建置：

- `ci.yml`：`api/`、`server/`、`crates/`、`client-cli/`、`Cargo.toml`、`Cargo.lock`、`.spectral.yaml`
- `desktop.yml`：`client-desktop/`、`crates/`
- `android.yml`：`client-android/`
- `cli.yml`：`client-cli/`、`crates/`、`Cargo.toml`、`Cargo.lock`
- `package.yml`：維持手動，避免誤產封裝檔

恢復自動觸發前，先用手動觸發確認各 job 能在實際 runner 映像上完成。未跑過的 job 不要寫成已通過。

## 維護注意事項

- Job 目前使用 `runs-on: docker`。更換 runner 標籤前，先確認標籤與容器映像都存在。
- `ci.yml` 的 server job 需要 PostgreSQL 服務與 `TEST_DATABASE_URL`。
- Android job 使用 JDK 17 與 Android SDK 35，對應 `client-android/` 的 Gradle Wrapper。
- Linux CLI 仍可能由其他工作補齊指令；`cli.yml` 與 `package.yml` 只假設 workspace 套件名稱為 `savehub-cli`。
- 不要把 secret、keystore、`.env` 或真實存檔寫進 workflow。
- 安裝包簽章、自動更新與對外發布不在目前範圍。
