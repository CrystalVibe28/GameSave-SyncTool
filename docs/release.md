# 發行與封裝

早期使用單一版本號，目前原始碼標示為 `0.1.0`。尚未建立 git tag，也還沒有對外 Release。

本文件說明各平台**預定**的封裝方式。撰寫當下沒有執行建置、沒有 runner，因此下列產物路徑都只是設定與慣例，**不是已驗證的發行檔**。

不要把未跑過的 workflow 或本機指令寫成已產出安裝包。不要在此流程上傳套件、推送映像或建立公開 Release。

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

`package.yml` 的 server job 只在有 runner 時編譯 `savehub-api` 執行檔，方便檢查能否建置；正式部署仍以 Compose 映像為準。該 job 不推送映像。

## Windows 桌面端

預定產物是 Tauri NSIS 安裝檔。`client-desktop/src-tauri/tauri.conf.json` 已設定 `bundle.targets = ["nsis"]`。

在 **Windows** 主機、已安裝 Tauri 前置需求後：

```bash
cd client-desktop
npm ci
npm run tauri build
```

預期輸出目錄為 `client-desktop/src-tauri/target/release/bundle/nsis/`。實際檔名與能否成功產出，需在 Windows 上建置後才能確認。

`desktop.yml` 目前只做前端建置與 `cargo test`，不產生 NSIS。Linux 開發環境不能當成 Windows 安裝檔的建置機。

Refresh token 使用 Windows 認證管理員；這與安裝檔簽章無關。目前沒有程式碼簽章設定。

## Android

目前沒有 release keystore，也沒有 Play 上架設定。可重現的本機組裝目標是 **debug APK**：

```bash
cd client-android
./gradlew assembleDebug
```

預期輸出：`client-android/app/build/outputs/apk/debug/app-debug.apk`。

需要 JDK 17、Gradle Wrapper 8.11.1、Android SDK 35。debug APK 僅供自行側載測試，不是已簽章的正式發行檔。

`android.yml` 與 `package.yml` 的 Android job 在有 runner 時執行同一組裝步驟。沒有 runner 時不會產生 APK。

之後若要做 release 簽章：

- keystore 與密碼只放在建置機或 Forgejo secrets，不進 git。
- 先補 `signingConfigs`，再改 `assembleRelease`。
- 在實際簽出 APK 或 AAB 之前，不要把 release 產物寫進發行說明。

## Linux CLI

計劃中的 Linux 第一版是 CLI，套件名稱為 `savehub-cli`。另一項工作可能仍在補齊指令；目前 `master` 上的 CLI 仍可能只是骨架。

預定建置：

```bash
cargo build --release -p savehub-cli --locked
```

預期執行檔：`target/release/savehub-cli`。`package.yml` 會再做成 `savehub-cli-linux.tar.gz`。在 CLI 功能完成並實際跑過建置前，不要把它當成可交付的 Linux 發行版。

Linux 第一版不做 daemon、systemd service 或自動更新。

## 手動封裝 workflow

有 runner 之後，可手動觸發 [`package.yml`](../.forgejo/workflows/package.yml)。它只把檔案留在 runner 工作區：

- `dist/savehub-api`
- `dist/savehub-cli` 與 `dist/savehub-cli-linux.tar.gz`
- `dist/savehub-android-debug.apk`

它不會建立 Release，也不會上傳這些檔案。Windows NSIS 仍須在 Windows 主機建置。

## 發行前檢查清單

在對外提供任何檔案之前，至少確認：

1. 對應平台已在合適環境實際建置成功。
2. 版本號與 git tag 一致。
3. 沒有把 `.env`、keystore、token 或真實存檔打進產物。
4. Server 仍以 Compose 部署，並已準備備份。
5. Android 若改為 release 簽章，簽章材料未進入倉庫。
6. 發行說明只描述實際產出並核對過的檔案。

自動更新、安裝包代管與商店上架屬於後期項目，現在不做。
