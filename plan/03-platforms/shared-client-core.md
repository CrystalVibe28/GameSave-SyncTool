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

暫不放入：

- Android UniFFI binding。
- 跨 Android / Rust 的 local DB 抽象。
- 完整 transfer manager 框架。
- daemon / WorkManager / background scheduler 抽象。
- game detector 大框架。

## 模組

```text
scanner
manifest
hashing
hash_cache
sync_planner
backup_restore
conflict
```

## Scanner

- 只掃使用者授權路徑。
- 產生相對 path。
- 忽略 `.savehub/`。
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

size / mtime 未變可用 cache；任一變更必須重新 hash。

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
  metadata.db
```

套用遠端 snapshot 前必須先備份。
