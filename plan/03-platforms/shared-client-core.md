# 共用客戶端核心

## 目標

Rust 共用核心先讓 Windows Tauri 與後續 Linux CLI / daemon 共享同步邏輯。

Android MVP 先用 Kotlin 實作相同 API、manifest 與 sync 規則；等協議穩定且重複成本明顯後，再評估 UniFFI 共用 Rust core。

## MVP 範圍

Rust core 放入：

- manifest model / builder。
- hashing。
- hash cache 規則。
- sync planner。
- 一般檔案系統 scanner。
- conflict 判斷。
- backup / restore。

- REST API client（含分段上傳、續傳下載、token 換發）。
- 本機 SQLite 與單次同步流程，供 GUI 與 CLI 共用。

暫不放入：

- Android UniFFI binding。
- 跨 Android / Rust 的 local DB 抽象。
- 完整 transfer manager 框架。
- daemon / WorkManager / background scheduler 抽象。
- game detector 大框架。

## 模組

```text
scanner         掃描、過濾規則、hash cache 判斷
manifest        清單比對與路徑檢查
hashing
sync_planner    純函式的三方比對
backup_restore  暫存、備份、替換、當機回復
api
store           本機 SQLite
engine          單次同步流程
```

## Scanner

- 只掃使用者授權路徑。
- 產生相對 path。
- 任何層級的 `.savehub/` 都忽略。
- 過濾規則不分大小寫，`*` 不跨越 `/`；排除規則符合目錄時整個目錄都排除。
- 只差大小寫的路徑視為同一個檔案，不當成變更。
- 避免跟隨不安全 symlink，MVP 可預設不跟隨。
- 根目錄不存在或任何檔案讀取失敗時整次掃描失敗，不回傳部分結果。

## Hash Cache

快速判斷：

```text
path + size + mtime
```

精確判斷：

```text
SHA-256
```

size / mtime 未變可用 cache；任一變更必須重新 hash。替換或回復存檔會改變內容並設定 mtime，開始替換與回復完成時都要清除該遊戲的 cache。

## Sync Planner

輸入：

- local manifest。
- local last synced snapshot（base，查詢 remote 不得改動它）。
- remote latest snapshot。
- 目標綁定的 `linked` 狀態。

輸出：

- upload。
- download。
- no-op。
- conflict。
- 首次連結（需使用者選擇）。

## Backup / Restore

每個 save path 下建立：

```text
.savehub/
  backups/
  staging/
```

檔案目標放在同一層目錄的 `.savehub/`。其餘本機狀態集中在應用程式資料夾的 `client.db`。

套用遠端 snapshot 前必須先備份。
