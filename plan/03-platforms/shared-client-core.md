# 共用客戶端核心

## 目標

共用核心讓 Windows、Linux CLI / daemon 共享同步邏輯。Android 可先用 Kotlin 實作相同協議；等協議穩定後再評估 UniFFI 共用 Rust core。

## 模組

```text
scanner
game_detector
manifest
hashing
hash_cache
sync_planner
transfer
local_store
backup_restore
conflict
platform_adapter
```

## Scanner

- 只掃使用者授權路徑。
- 產生相對 path。
- 忽略 `.savehub/`。
- 避免跟隨不安全 symlink，MVP 可預設不跟隨。

## Hash Cache

快速判斷：

```text
path + size + mtime
```

精確判斷：

```text
BLAKE3
```

size / mtime 未變可用 cache；任一變更必須重新 hash。

## Sync Planner

輸入：

- local manifest。
- local last synced snapshot。
- remote latest snapshot。

輸出：

- upload。
- download。
- no-op。
- conflict。

## Backup / Restore

每個 save path 下建立：

```text
.savehub/
  backups/
  staging/
  metadata.db
```

套用遠端 snapshot 前必須先備份。
