# 即時通知與工作佇列

> **狀態：已實現於 `api/openapi.yaml`。**

## WebSocket 角色

WebSocket 只做通知，不做必要狀態提交。

事件：

```text
snapshot_created
conflict_created
device_revoked
quota_warning
server_message
```

事件 payload 範例：

```json
{
  "type": "snapshot_created",
  "gameId": "game_01",
  "snapshotId": "snap_002",
  "deviceId": "device_windows",
  "createdAt": "2026-06-28T12:00:00Z"
}
```

## Polling Fallback

Client 必須能不用 WebSocket 工作。

- Windows / Linux：WebSocket + periodic polling。
- Android 前景：可用 WebSocket。
- Android 背景：WorkManager polling。

## Client Job Queue

本地必須保存 job：

```text
sync_jobs
- id
- game_id
- type: upload / download / restore
- status: pending / running / failed / done / cancelled
- retry_count
- next_retry_at
- last_error
```

## Retry

預設 retry：

```text
30 秒
2 分鐘
10 分鐘
1 小時
```

Android 使用 WorkManager 條件：

- network connected。
- Wi-Fi only 可選。
- battery not low。
- charging for large jobs 可選。

## Debounce

檔案變動後不立刻同步：

```text
1. 等待 5-15 秒。
2. 檢查 size / mtime。
3. 再等待 2 秒。
4. 未變才 hash。
```

Android 不做 watcher-first，採手動與排程。
