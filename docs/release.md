# 發行與封裝

早期使用單一版本號，目前原始碼標示為 `0.0.2`。推送 `v*` tag 後，GitHub Actions 會自動測試、建置並發布 Release。

## 發布 GitHub Release

1. 依下方「版本」更新 `VERSION`、所有元件版本與兩份鎖檔，並遞增 Android `versionCode`，合併回 `master`。
2. 在 GitHub 對 `master` 手動觸發 `release.yml` 演練，確認測試、建置與 Android 與 Windows 更新簽章均通過。演練只產生附件與執行摘要。
3. 建立並推送與 `VERSION` 一致的 tag：

   ```bash
   git tag -a v0.0.2 -m 'SaveHub v0.0.2'
   git push origin v0.0.2   # Forgejo 主倉庫
   git push github v0.0.2   # 觸發 GitHub Release
   ```

任一測試或建置失敗、或 tag 與 `VERSION` 不一致時，都不會發布。發行說明由 [`release-notes.sh`](../.github/scripts/release-notes.sh) 依前一個 tag 之後的 `feat`、`fix`、`perf` commit 標題產生。

Release 附上 Windows 安裝檔、更新簽章與 `latest.json`（未做 Authenticode 簽章）、固定正式簽章的 `savehub-android.apk`、Linux CLI 壓縮檔與 server 執行檔，另將 Linux amd64 API 映像推送至 GHCR。

Android 沿用 `io.savehub.android`。正式版使用同一張簽章憑證並逐版遞增 `versionCode`，可直接覆蓋更新。**首次從舊版 debug APK 切換**時簽章不同，需先移除舊版。解除安裝會一併刪除 app 私有資料、設定、已持久化的 SAF 授權、Room 內未完成的上傳／還原紀錄，以及存放於 app 內的本機備份，可能造成資料遺失與中斷後無法復原。非必要不要解除安裝；確需移除前，必須先確認重要存檔已同步到伺服器或複製到 app 私有目錄外的安全位置，並確認沒有未完成的上傳／還原操作。

GitHub Actions（`.github/workflows/`）涵蓋 PR、推送 `master` 與 `v*` tag。

Forgejo 目前沒有 runner，下列 Forgejo 流程尚未驗證。

不要把未跑過的 workflow 或本機指令寫成已產出安裝包。Forgejo 手動 workflow 若成功，產物只會留在 Forgejo 站內 artifact，供該次執行取回。

## 版本

根目錄 [`VERSION`](../VERSION) 是早期單一版本號的基準來源（不含 `v` 前綴），目前為 `0.0.2`。所有元件版本都必須與 `VERSION` 一致：

| 元件 | 版本來源 |
| --- | --- |
| 基準來源 | `VERSION` |
| API 契約 | `api/openapi.yaml` 的 `info.version` |
| Go server | `server/internal/server/server.go` 的 `Version`（映像由 `server/Dockerfile` 建置） |
| 共用核心 | `crates/savehub-core/Cargo.toml` 的 `[package].version` |
| Linux CLI | `client-cli/Cargo.toml` 的 `[package].version` |
| Windows 桌面端 | `client-desktop/package.json`、`client-desktop/package-lock.json`（頂層與 `packages[""]`）、`client-desktop/src-tauri/Cargo.toml`、`client-desktop/src-tauri/tauri.conf.json` |
| 鎖檔 | `Cargo.lock` 的 `savehub-core`、`savehub-cli`，以及 `client-desktop/src-tauri/Cargo.lock` 的 `savehub-desktop`、`savehub-core` |
| Android | `client-android/app/build.gradle.kts` 的 `versionName`（`versionCode` 須為正整數，每次對外封裝遞增） |

協議穩定前不拆 server / client 各自版本。變更版本前可用下列指令靜態核對所有檔案是否對齊（此處未在無建置環境執行）：

```bash
node .forgejo/scripts/check-version.mjs
# 選填：同時比對預計發行版本號
EXPECTED_VERSION=0.0.2 node .forgejo/scripts/check-version.mjs
```

GitHub 的 `ci.yml` 與 `release.yml`，以及 Forgejo 除只跑測試的 `e2e.yml`、只檢查設定的 `compose.yml` 外的 workflow，都會執行同一份核對腳本。GitHub 的 `desktop.yml` 與 `android.yml` 不單獨核對版本（由 `release.yml` 的 `version` job 先核對），見 [CI 維護](ci.md)。

### 鎖檔更新

變更版本或 Rust 相依後，以下列指令只更新本倉庫套件與新增的相依，不升級其他套件，也不編譯：

```bash
cargo update --workspace
cargo update --workspace --manifest-path client-desktop/src-tauri/Cargo.toml
```

兩份 `Cargo.lock` 都要提交。桌面端另有鎖檔，且相依 `savehub-core`，因此改動 `crates/savehub-core/Cargo.toml` 時也要更新。

## Go server

GitHub 的 [image.yml](../.github/workflows/image.yml) 在發行演練和推送 tag 時都會以 PostgreSQL 啟動 API，驗證就緒狀態與版本。只有推送 tag 時才以 `GITHUB_TOKEN` 的 `packages: write` 權限發布 `ghcr.io/crystalvibe28/savehub-api:<版本號>`，最新穩定版本另加 `latest`。首次發行後請核對 [Package](https://github.com/users/CrystalVibe28/packages/container/package/savehub-api) 可見性，私有套件需要先登入 GHCR。

部署入口是 Docker Compose。使用預建映像的步驟見 [README](../README.md#部署)。以下為自行建置方式。

```bash
cp deploy/.env.example deploy/.env   # 填入 POSTGRES_PASSWORD 與 BLOB_HOST_DIR
docker compose -f deploy/compose.yaml build
```

- 映像定義：[`server/Dockerfile`](../server/Dockerfile)
- 建置排除清單：[`server/.dockerignore`](../server/.dockerignore)
- 執行與備份：見根目錄 `README.md` 與 [`plan/05-production/deployment.md`](../plan/05-production/deployment.md)

有 runner 且 runner 具備 Docker 時，可手動觸發 [`image.yml`](../.forgejo/workflows/image.yml) 做不推送的映像建置檢查。`package.yml` 的 server job 只編譯 `savehub-api` 執行檔並上傳站內 artifact；正式部署仍以 Compose 映像為準。兩者都不推送映像。

## Windows 桌面端

GitHub 正式版內建 `https://github.com/CrystalVibe28/GameSave-SyncTool/releases/latest/download/latest.json` 和驗章公鑰。`desktop.yml` 在發行時只將 GitHub Actions 變數 `SAVEHUB_UPDATER_PUBKEY`（Tauri 產生的 .pub 檔內容）與端點編入應用程式。獨立的 `sign-windows` job 在 `windows-release` 環境使用 [簽章腳本](../.github/scripts/sign-windows.sh) 為 NSIS 綁定版本並簽章，使用 minisign 核對安裝檔與簽章版本後才產生更新清單。演練也會驗證這條路徑。

請將環境限於 `master` 分支及 `v*` 標籤，環境 Secret 為 `TAURI_SIGNING_PRIVATE_KEY` 和選用的 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`。離線備份私鑰並限制存取。任意更換公鑰會讓既有安裝無法驗證新版本。

一般開發建置使用 Tauri NSIS 安裝檔。`client-desktop/src-tauri/tauri.conf.json` 已設定 `bundle.targets = ["nsis"]`，但預設**不開啟** `bundle.createUpdaterArtifacts`，也**不內建** `plugins.updater` 端點或簽章公鑰。

在 **Windows** 主機、已安裝 Tauri 前置需求後，預設建置（停用簽章更新）：

```bash
cd client-desktop
npm ci
npm run tauri build
```

預期輸出目錄為 `client-desktop/src-tauri/target/release/bundle/nsis/`。實際檔名與能否成功產出，需在 Windows 上建置後才能確認。

Forgejo 有 Windows runner 時，可手動觸發 Forgejo `package.yml` 的 `windows-nsis` job，從 Forgejo 站內 artifact `savehub-windows-nsis` 取回輸出（目前沒有 Forgejo runner）。GitHub 的 [`.github/workflows/desktop.yml`](../.github/workflows/desktop.yml) 則在 `windows-latest` 執行測試並建置 NSIS，於相關路徑的 PR、推送 `master`、手動觸發及 `release.yml` 呼叫時上傳 GitHub Actions artifact；Forgejo 的 `desktop.yml` 只做前端建置與 `cargo test`，不產生 NSIS。一般 PR 和分支建置不使用正式簽章。Linux 開發環境不能當成 Windows 安裝檔的建置機。

Refresh token 使用 Windows 認證管理員；這與安裝檔或更新器簽章無關。目前沒有 Windows Authenticode 程式碼簽章設定。

### 選用簽章更新（官方 `tauri-plugin-updater`）

SaveHub Windows 桌面端整合官方 Tauri v2 updater（`tauri-plugin-updater`），但採**預設停用、建置期顯式啟用**設計：

- 未在建置期提供有效的 `https://` 端點與 minisign 公鑰時，執行期不註冊 updater plugin，設定頁會顯示停用狀態與原因。下列設定一律視為無效而停用：
  - `http://`、本機位址、範例網域或含帳號密碼的端點。
  - 無法解碼成 minisign 公鑰的 `pubkey`。
  - 任何未設為 `false` 的 `dangerous*` 選項（`dangerousInsecureTransportProtocol`、`dangerousAcceptInvalidCerts`、`dangerousAcceptInvalidHostnames` 及其 kebab-case 寫法）與 `allowDowngrades`。
  - 未設 `requireSignedVersion: true`。`latest.json` 本身沒有簽章，這個選項要求安裝檔簽章內的版本與公告版本相同，舊安裝檔才無法冒充新版。
- 設定通過上述檢查、但 updater plugin 仍無法載入時（例如同一選項同時以 camelCase 與 kebab-case 寫入），只停用更新並在設定頁說明原因，SaveHub 仍可正常開啟與同步；不會改用較寬鬆的設定重試。
- 可在設定中手動檢查，或選擇啟動時自動檢查、自動下載。安裝前仍需確認。
- 檢查與下載只使用 HTTPS；端點或安裝檔網址若轉址到 `http://`，該次檢查或下載會失敗，因此託管主機的每一段轉址都必須是 HTTPS。
- 連線逾時為 15 秒，超過 30 秒沒有收到資料就中止；每個端點的檢查總共最多 60 秒。下載不設總時間上限，只要持續收到資料就不會中斷。逾時後可在設定頁重試，下載會從頭開始。
- 下載的更新檔留在記憶體中，關閉應用程式後需重新下載。正在同步、還原、匯出或變更同步設定時不可安裝。安裝前會暫停同步引擎，避免中斷存檔寫入。
- 安裝程式啟動失敗時會恢復同步，但通知區圖示可能已經消失，需要重新啟動 SaveHub。
- 依官方 Tauri v2 行為，Windows 安裝程式啟動後 SaveHub 會立即結束以便覆寫執行檔，安裝完成後自動重新啟動。

#### 1. 金鑰產生與保存（由維護者離線或於受控主機執行）

依照官方 Tauri v2 文件，在維護者受控環境產生 minisign 金鑰對（**切勿在 CI 自動產生，切勿提交私鑰，也不可放入 `.env`**）：

```bash
npx tauri signer generate -w <私鑰儲存路徑>
```

- 私鑰內容與（可選）私鑰密碼只存放在維護者受控機器、GitHub 受限發行環境或 Forgejo runner secrets：
  - `TAURI_SIGNING_PRIVATE_KEY`
  - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`（私鑰有設密碼時）
- 對應的公鑰（`.pub` 檔內容，本身已是 Base64，原樣使用）存放於 GitHub Actions 變數或 Forgejo secret `SAVEHUB_UPDATER_PUBKEY`（或本機建置期暫存覆寫檔），不進 git。

#### 2. 透過手動 workflow 產出簽章更新產物

以下 workflow 步驟只適用於 Forgejo `package.yml`（含 `enable_windows_updater` 輸入）；GitHub Actions 的 `desktop.yml` 與 `release.yml` 不提供此開關。在具備 Forgejo Windows runner 且已配置上述 secrets 後，手動觸發 Forgejo `package.yml` 並填入以下輸入：

- `release_version`（選填）：須與 `VERSION` 一致，避免版本錯置。
- `enable_windows_updater`：設為 `true`（預設為 `false`）。
- `windows_updater_endpoint`：受信任 `https://` 更新 manifest 網址（例如由維護者自管 HTTPS 站台提供 `latest.json`）。
- `windows_updater_download_base_url`：預計託管 NSIS 安裝檔的受信任 `https://` 基底網址，用於產生 `latest.json` 內的 `url`。
- `windows_updater_notes`（選填）：寫入 `latest.json` 的版本摘要。

workflow 會以 `.forgejo/scripts/windows-updater.mjs` 在 runner 暫存目錄產生建置期覆寫檔，執行 `npm run tauri build -- --config <暫存設定檔>`，建置完成即刪除暫存設定檔，並收集下列檔案至站內 artifact `savehub-windows-nsis`（**不會**自動發布、建立 tag 或上傳到外部主機）：

- `*-setup.exe`（Windows NSIS 安裝檔）
- `*-setup.exe.sig`（Tauri CLI 產出的 minisign 簽章檔）
- `latest.json`（含 `version`、`notes`、`pub_date` 與 `platforms["windows-x86_64"]` / `platforms["windows-x86_64-nsis"]` 的 `signature` 與 `https://` 下載 `url`）

#### 3. 本機 Windows 手動建置簽章更新

若在維護者 Windows 主機手動建置，先在工作目錄外準備暫存 JSON 覆寫檔（包含 `bundle.createUpdaterArtifacts: true` 與 `plugins.updater` 的 `pubkey`、`endpoints`、`requireSignedVersion: true`、`windows.installMode: "passive"`），設定該終端機工作階段的 `TAURI_SIGNING_PRIVATE_KEY`（不可用 `.env`），再執行：

```bash
node .forgejo/scripts/check-version.mjs
cd client-desktop
npm ci
npm run tauri build -- --config <暫存覆寫檔路徑>
```

取得 `*-setup.exe`、`*-setup.exe.sig` 後，再以 `.forgejo/scripts/windows-updater.mjs write-manifest` 產出 `latest.json`，並由維護者人工核對後手動放到自管 HTTPS 主機。Tauri 更新簽章驗證的是更新檔完整性，並不等於 Windows Authenticode 憑證簽章。

## Android

### GitHub Release 正式簽章

`release.yml` 以 `release: true` 呼叫 `android.yml`。測試通過後，`assembleRelease` 產生未簽章 APK，作為保留一天的中間產物 `android-unsigned`。獨立的 `sign-android` job 使用 [簽章腳本](../.github/scripts/sign-android.sh) 檢查對齊、簽署並驗證憑證。缺少金鑰、簽章失敗或指紋不符都會中止發行。Release 附件只收錄驗證過的 `savehub-android.apk`。

在 GitHub 的 Settings → Environments → `android-release` 限制來源為分支 `master` 和標籤 `v*`。只讓受信任的維護者推送這些 ref，標籤須指向已演練的提交。把下列資料設為該環境的 Secrets，僅供簽署步驟使用。

| 名稱 | 內容 |
| --- | --- |
| `ANDROID_KEYSTORE_BASE64` | JKS 金鑰庫的單行 Base64 編碼 |
| `ANDROID_KEYSTORE_PASSWORD` | 金鑰庫密碼 |
| `ANDROID_KEY_ALIAS` | 簽章金鑰別名 `savehub-release` |
| `ANDROID_KEY_PASSWORD` | 私鑰密碼 |

請在倉庫外保管原始金鑰庫，另做離線備份，密碼分開保存。Base64 可直接解碼，禁止寫入 git、日誌或附件。若重建 GitHub 環境，從原始備份還原同一把金鑰和兩組密碼。遺失金鑰會影響既有安裝的更新，切勿為排除指紋錯誤而重建金鑰或改掉驗證值。

下載 APK 後，可用 Android SDK Build Tools 執行 `apksigner verify --print-certs savehub-android.apk`，核對簽章憑證 SHA-256 指紋。

```text
d70ff983bdd1deb0e1247b5ce2e5a96fdc6d54daac952654131e92e4ae50d807
```

### 本機與一般 CI

使用 JDK 17、Gradle Wrapper 8.11.1 和 Android SDK 35，在 `client-android/` 執行 `./gradlew assembleDebug` 可建立 `app/build/outputs/apk/debug/app-debug.apk`。一般 GitHub CI 和 Forgejo 備用工作流程保留 `savehub-android-debug` 供側載測試，無須正式金鑰。專案未設定 Play 上架。

## Linux CLI

Cargo 套件名稱為 `savehub-cli`，執行檔為 CLI `savehub` 與常駐同步 `savehubd`。

預定建置：

```bash
cargo build --release -p savehub-cli --locked
```

預期執行檔為 `target/release/savehub` 與 `target/release/savehubd`。`package.yml` 會將兩者與 [`savehubd.service`](../client-cli/systemd/savehubd.service) 打包成 `savehub-cli-linux.tar.gz`。在實際跑過建置與驗證前，不要把它當成可交付的 Linux 發行版。

安裝與啟動步驟見 [client-cli/README.md](../client-cli/README.md) 的「常駐同步」。使用 `savehub update --check` 查詢。更新時先停止 `savehubd`，執行 `savehub update` 驗證並替換同一目錄內的兩個執行檔後再啟動。Linux 不做自動更新。

## 手動封裝 workflow

有 runner 之後，可手動觸發 [`package.yml`](../.forgejo/workflows/package.yml)。各 job 工作區獨立，完成後到該次 Actions 執行頁取回站內 artifact：

- `savehub-api`
- `savehub-cli-linux`（內含 `savehub`、`savehubd` 與 systemd user unit）
- `savehub-android-debug`
- `savehub-windows-nsis`（需要 Windows runner）

它不會建立 Release，也不會把這些檔案公開發布。沒有 runner 或站內 artifact 儲存不可用時，無法取回產物。

## 發行前檢查清單

在對外提供任何檔案之前，至少確認：

1. 已執行 `node .forgejo/scripts/check-version.mjs`，確認 `VERSION` 與所有元件版本號對齊，且與預計 git tag 一致。
2. 對應平台已在合適環境實際建置成功（若更動 Rust 相依，須先更新並提交兩份 `Cargo.lock`）。
3. 沒有把 `.env`、私鑰、keystore、token 或真實存檔打進倉庫或產物。
4. Server 仍以 Compose 部署，並已準備備份。
5. 若啟用 Windows 簽章更新，已核對 `*-setup.exe`、`*-setup.exe.sig` 與 `latest.json` 的版本號、`https://` 下載連結與簽章內容，並確認未啟用任何 `dangerous*` 選項或 `allowDowngrades`。
6. 確認 Android APK 的簽章憑證指紋與上方記錄相符，附件不含 debug APK、未簽章 APK 或金鑰。
7. Linux CLI 產物檔名已由整合員確認。
8. 發行說明只描述實際產出並核對過的檔案。
9. 一般 Rust 測試通過，不能代替已設定 `SAVEHUB_TEST_URL` 的 E2E。

商店上架、Windows Authenticode 憑證簽章與無人確認的安裝仍不在目前範圍。
