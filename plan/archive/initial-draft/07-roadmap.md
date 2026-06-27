# 07. RoadMap

## 全體 RoadMap

### Phase 0：規格與原型

目標：鎖定同步模型與 MVP 邊界。

- 定義 Game、Device、Snapshot、Manifest、Blob、Conflict。
- 決定 whole-file sync、snapshot versioning、不自動 merge。
- 定義 REST API contract。
- 定義 RPG Maker MV / MZ / VX Ace 掃描規則。
- 定義本地 SQLite / Room 保存項目。
- 定義安全寫入策略。

完成標準：能畫出 `scan -> manifest -> upload blob -> create snapshot -> download -> restore`。

### Phase 1：Server + Rust CLI MVP

目標：用 CLI 跑通完整同步。

- Go API server。
- PostgreSQL。
- LocalStorage。
- Rust CLI。
- 登入、裝置註冊、加入遊戲。
- 掃描 save path、產生 manifest、BLAKE3。
- 上傳 blob、建立 snapshot。
- 下載與還原。
- 衝突保留。

完成標準：兩台電腦可同步同一款 RPG Maker 存檔。

### Phase 2：Windows Desktop MVP

目標：第一個一般使用者可用的 GUI。

- Tauri GUI。
- 遊戲掃描與清單。
- 手動同步。
- snapshot history。
- conflict UI。
- 本地備份。
- file watcher + debounce。

完成標準：Windows 使用者不用 CLI 可完成同步與還原。

### Phase 3：Linux CLI / Daemon

目標：支援 Linux 桌面與 Steam Deck。

- 共用 Rust core。
- CLI parity。
- `savehubd` daemon。
- systemd user service。
- inotify + periodic fallback。
- WebSocket + polling fallback。

完成標準：Linux 可長時間背景同步，不漏掉基本變更。

### Phase 4：Android MVP

目標：可靠的 Android 手動同步。

- Kotlin + Jetpack Compose。
- SAF 選擇資料夾。
- Room。
- 手動掃描。
- 手動上傳 / 下載。
- 本地備份與 staging。
- WorkManager 基本排程。

完成標準：Android 可與 Windows / Linux 同步同一款遊戲。

### Phase 5：大量遊戲管理

目標：50+ 遊戲仍能管理。

- 多層資料夾掃描。
- RPG Maker 引擎辨識。
- 批次加入同步。
- 批次同步。
- favorite games。
- 自訂 save path。
- 自訂掃描規則。
- 搜尋 / 篩選 / 最近變更排序。

完成標準：使用者不需要一個一個手動設定 50 款遊戲。

### Phase 6：儲存與網路升級

目標：接近正式自架產品。

- S3Storage / MinIO。
- presigned upload / download。
- blob dedup。
- user quota。
- snapshot retention。
- retry queue。
- WebSocket device channel。
- Prometheus metrics。

完成標準：server 可支援更多資料量與較長時間自架。

### Phase 7：安全與產品化

目標：讓非開發者能部署與使用。

- Caddy / HTTPS。
- device revocation。
- audit log。
- backup / restore script。
- installer / package。
- 自動更新評估。
- 完整文件。
- E2EE 設計評估。

完成標準：使用者可照文件自架並安裝客戶端。

## Server RoadMap

1. 基礎 API：auth、device、game、snapshot、blob、PostgreSQL、migration、LocalStorage。
2. 同步邏輯：latest snapshot、base validation、conflict、snapshot status、sync event。
3. Storage 抽象：BlobStorage、LocalStorage、S3Storage、MinIO。
4. 傳輸最佳化：presigned URL、size limit、quota、retry。
5. 通知與背景任務：WebSocket、cleanup worker、retention worker。
6. 安全部署：HTTPS、rate limit、audit log、metrics、backup。

## Windows RoadMap

1. CLI / Core 驗證。
2. Tauri GUI MVP。
3. 準即時同步：notify、debounce、job queue、WebSocket。
4. 電源與資源管理：電池、metered network、tray、開機自啟。
5. 大量遊戲體驗：批次掃描、自訂規則、搜尋篩選。

## Linux RoadMap

1. 共用 Core + CLI。
2. Daemon：`savehubd` + systemd user service。
3. 檔案監控：inotify + fallback。
4. 桌面整合：Tauri Linux、tray、desktop entry。
5. 電源與網路：UPower、NetworkManager、suspend / resume。

## Android RoadMap

1. 基礎 App：登入、裝置綁定、Room、API client。
2. SAF 檔案存取：persisted URI permission、DocumentFile。
3. 手動同步 MVP：上傳、下載、備份、staging、衝突提示。
4. 排程同步：WorkManager、Wi-Fi only、充電條件、前景 WebSocket 提示。
5. Foreground 大量同步：通知、取消、queue、恢復狀態。
6. Winlator / mtool 友善化：`/storage/emulated/0/Games` 引導、Android/data 限制說明。

## 建議實作順序

```text
1. Server MVP + Rust CLI
2. Windows Tauri Client
3. Linux CLI / Daemon
4. Android 手動同步
5. 大量遊戲管理
6. MinIO / S3 storage
7. Android 排程同步
8. 安全、部署、文件、產品化
```
