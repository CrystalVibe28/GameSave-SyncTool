# 發行與封裝

早期使用單一版本號，目前原始碼標示為 `0.1.0`。尚未建立 git tag，也還沒有對外 Release。

本文件說明各平台**預定**的封裝方式。撰寫當下沒有執行建置、沒有 runner，因此下列產物路徑都只是設定與慣例，**不是已驗證的發行檔**。

不要把未跑過的 workflow 或本機指令寫成已產出安裝包。不要在此流程上傳套件、推送映像或建立公開 Release。手動 workflow 若成功，產物只會留在 Forgejo 站內 artifact，供該次執行取回。

## 版本

| 元件 | 版本來源 |
| --- | --- |
| Windows 桌面端 | `client-desktop/package.json`、`client-desktop/src-tauri/tauri.conf.json` |
| Android | `client-android/app/build.gradle.kts` 的 `versionName` / `versionCode` |
| Linux CLI | `client-cli/Cargo.toml` |
| Go server | 與其他元件共用早期單一版本；映像由 `server/Dockerfile` 建置 |

協議穩定前不拆 server / client 各自版本。

## Go server

部署入口是 Docker Compose，不是單獨散布的執行檔。

```bash
cp deploy/.env.example deploy/.env   # 填入 POSTGRES_PASSWORD 與 BLOB_HOST_DIR
docker compose -f deploy/compose.yaml build
```

- 映像定義：[`server/Dockerfile`](../server/Dockerfile)
- 建置排除清單：[`server/.dockerignore`](../server/.dockerignore)
- 執行與備份：見根目錄 `README.md` 與 [`plan/05-production/deployment.md`](../plan/05-production/deployment.md)

有 runner 且 runner 具備 Docker 時，可手動觸發 [`image.yml`](../.forgejo/workflows/image.yml) 做不推送的映像建置檢查。`package.yml` 的 server job 只編譯 `savehub-api` 執行檔並上傳站內 artifact；正式部署仍以 Compose 映像為準。兩者都不推送映像。

## Windows 桌面端

預定產物是 Tauri NSIS 安裝檔。`client-desktop/src-tauri/tauri.conf.json` 已設定 `bundle.targets = ["nsis"]`。

在 **Windows** 主機、已安裝 Tauri 前置需求後：

```bash
cd client-desktop
npm ci
npm run tauri build
```

預期輸出目錄為 `client-desktop/src-tauri/target/release/bundle/nsis/`。實際檔名與能否成功產出，需在 Windows 上建置後才能確認。

有 Windows runner 時，可手動觸發 `package.yml` 的 `windows-nsis` job，從站內 artifact `savehub-windows-nsis` 取回輸出。目前沒有 Windows runner。`desktop.yml` 只做前端建置與 `cargo test`，不產生 NSIS。Linux 開發環境不能當成 Windows 安裝檔的建置機。

Refresh token 使用 Windows 認證管理員；這與安裝檔簽章無關。目前沒有程式碼簽章設定。

## Android

目前沒有 release keystore，也沒有 Play 上架設定。可重現的本機組裝目標是 **debug APK**：

```bash
cd client-android
./gradlew assembleDebug
```

預期輸出：`client-android/app/build/outputs/apk/debug/app-debug.apk`。

需要 JDK 17、Gradle Wrapper 8.11.1、Android SDK 35。debug APK 僅供自行側載測試，不是已簽章的正式發行檔。

`android.yml` 與 `package.yml` 的 Android job 使用 Node 容器，並明確安裝 JDK 17 與 Android SDK 35，以配合 checkout 與 `jvmToolchain(17)`。有 runner 時，debug APK 會上傳成站內 artifact `savehub-android-debug`。沒有 runner 時不會產生 APK。

之後若要做 release 簽章：

- keystore 與密碼只放在建置機或 Forgejo secrets，不進 git。
- 先補 `signingConfigs`，再改 `assembleRelease`。
- 在實際簽出 APK 或 AAB 之前，不要把 release 產物寫進發行說明。

## Linux CLI

Cargo 套件名稱為 `savehub-cli`，執行檔為 CLI `savehub` 與常駐同步 `savehubd`。

預定建置：

```bash
cargo build --release -p savehub-cli --locked
```

預期執行檔為 `target/release/savehub` 與 `target/release/savehubd`。`package.yml` 會將兩者與 [`savehubd.service`](../client-cli/systemd/savehubd.service) 打包成 `savehub-cli-linux.tar.gz`。在實際跑過建置與驗證前，不要把它當成可交付的 Linux 發行版。

安裝與啟動步驟見 [client-cli/README.md](../client-cli/README.md) 的「常駐同步」。更新時先停止 `savehubd`，替換兩個執行檔後再啟動。Linux 不做自動更新。

## 手動封裝 workflow

有 runner 之後，可手動觸發 [`package.yml`](../.forgejo/workflows/package.yml)。各 job 工作區獨立，完成後到該次 Actions 執行頁取回站內 artifact：

- `savehub-api`
- `savehub-cli-linux`（內含 `savehub`、`savehubd` 與 systemd user unit）
- `savehub-android-debug`
- `savehub-windows-nsis`（需要 Windows runner）

它不會建立 Release，也不會把這些檔案公開發布。沒有 runner 或站內 artifact 儲存不可用時，無法取回產物。

## 發行前檢查清單

在對外提供任何檔案之前，至少確認：

1. 對應平台已在合適環境實際建置成功。
2. 版本號與 git tag 一致。
3. 沒有把 `.env`、keystore、token 或真實存檔打進產物。
4. Server 仍以 Compose 部署，並已準備備份。
5. Android 若改為 release 簽章，簽章材料未進入倉庫。
6. Linux CLI 產物檔名已確認。
7. 發行說明只描述實際產出並核對過的檔案。
8. 一般 Rust 測試通過，不能代替已設定 `SAVEHUB_TEST_URL` 的 E2E。

自動更新、安裝包代管與商店上架屬於後期項目，現在不做。
