# 元件邊界

## Server 邊界

Server 負責：

- 身分驗證。
- 裝置授權。
- 遊戲 metadata。
- snapshot 狀態轉移。
- blob 收發、hash 驗證與儲存。
- conflict 建立與解決紀錄。
- 補齊裝置未提交的同步目標，確保每個 snapshot 完整。
- 儲存區掛載檢查與剩餘空間保護。
- retention、cleanup。

Server 不負責：

- 掃描使用者本地硬碟。
- 判斷本地遊戲是否正在執行。
- 判斷檔案是否符合 include / exclude 規則（只保存規則，由 client 套用）。
- 在 server 端 merge 存檔。
- 信任 client 提供的絕對路徑。

## Client 邊界

Client 端整體負責：

- 掃描 save path。
- 產生 manifest。
- 計算 SHA-256。
- hash cache。
- sync planner。
- transfer job。
- staging / backup / restore。
- local sqlite / Room metadata。

Rust Client Core MVP 先負責：

- Windows / Linux 一般檔案系統 scanner。
- manifest / hashing / hash cache。
- sync planner / conflict 判斷。
- backup / restore。

Rust Client Core MVP 暫不負責：

- Android SAF / Room integration。
- 跨 Android / Rust 的 local DB 抽象。
- 完整 transfer manager 框架。
- daemon / WorkManager / background scheduler 抽象。

Client 端不負責：

- 直接操作 server DB。
- 繞過 API 存取 blob 目錄。
- 自動解密或 merge 未設計的遊戲存檔格式。

## Platform Adapter

平台差異放在平台層；Rust sync core 不散落平台 if/else，也不在 Android MVP 強行導入 Adapter：

```text
WindowsAdapter
  -> ReadDirectoryChangesW / power status / metered network

LinuxAdapter
  -> inotify / systemd / UPower / NetworkManager

AndroidAdapter
  -> SAF / WorkManager / BatteryManager / ConnectivityManager
```

Android MVP 先以 Kotlin + SAF 實作同一套協議與規則，等協議穩定後再評估 UniFFI。

## 儲存邊界

Metadata 在 PostgreSQL：

- users。
- devices。
- games。
- snapshots。
- snapshot_files。
- conflicts。

Blob 在 NAS 磁碟（`BLOB_DIR`）：

- 檔案內容。
- 以使用者 ID + SHA-256 為 key。
- 不保存使用者傳入的原始路徑作為 storage path。

## API 契約邊界

`api/openapi.yaml` 是 server 與 client 的共同契約。

不把 Go struct、Rust type、Kotlin data class 任一方當唯一來源。產生器可後加，但 schema 必須先有人審查。
