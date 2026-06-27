# 元件邊界

## Server 邊界

Server 負責：

- 身分驗證。
- 裝置授權。
- 遊戲 metadata。
- snapshot 狀態轉移。
- blob 是否存在。
- conflict 建立與解決紀錄。
- WebSocket / polling 通知。
- quota、retention、cleanup。

Server 不負責：

- 掃描使用者本地硬碟。
- 判斷本地遊戲是否正在執行。
- 在 server 端 merge 存檔。
- 信任 client 提供的絕對路徑。

## Client Core 邊界

Client Core 負責：

- 掃描 save path。
- 產生 manifest。
- 計算 BLAKE3。
- hash cache。
- sync planner。
- transfer manager。
- staging / backup / restore。
- local sqlite / Room metadata。

Client Core 不負責：

- 直接操作 server DB。
- 繞過 API 存取 storage。
- 自動解密或 merge 未設計的遊戲存檔格式。

## Platform Adapter

平台差異只能放在 Platform Adapter：

```text
WindowsAdapter
  -> ReadDirectoryChangesW / power status / metered network

LinuxAdapter
  -> inotify / systemd / UPower / NetworkManager

AndroidAdapter
  -> SAF / WorkManager / BatteryManager / ConnectivityManager
```

Sync Core 不應散落平台 if/else。

## 儲存邊界

Metadata 在 PostgreSQL：

- users。
- devices。
- games。
- snapshots。
- snapshot_files。
- conflicts。

Blob 在 BlobStorage：

- 檔案內容。
- 以 hash 為 key。
- 不保存使用者傳入的原始路徑作為 storage path。

## API 契約邊界

`api/openapi.yaml` 是 server 與 client 的共同契約。

不把 Go struct、Rust type、Kotlin data class 任一方當唯一來源。產生器可後加，但 schema 必須先有人審查。
