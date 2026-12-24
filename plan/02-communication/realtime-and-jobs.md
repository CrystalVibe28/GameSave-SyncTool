# 輪詢與工作佇列

## Polling

MVP 只用 polling，WebSocket 延後（ADR-016）。

- `GET /games` 一次回傳所有遊戲的 `latest`、`configVersion` 與 `openConflictCount`，不必逐款查詢。
- `configVersion` 改變時，先重新取得同步目標再掃描。
- Windows / Linux：前景或常駐時定期 polling。
- Android 前景：開啟畫面與手動同步時查詢；背景 polling 後期以 WorkManager 實作。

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
- base_snapshot_id
- operation_id
```

尚未開始的 upload job 合併成最後狀態，但保留最早的 `base_snapshot_id`。已開始的 job 若發現來源檔案改變，呼叫 fail 後重新掃描。

Windows / Linux 不另存 job 表：每次同步都重新掃描並與保存的 base 比對，等同於合併後的 upload job，重啟後也不會遺失。只有「已送出 complete 但沒收到回應」需要保存。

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

可重試：網路錯誤、429、5xx（依 `Retry-After`）。其餘 4xx 不可原樣重試。

重試必須沿用相同的 `operationId`，不會產生重複版本。

## Debounce

檔案變動後不立刻同步：

```text
1. 等待 5-15 秒。
2. 檢查 size / mtime。
3. 再等待 2 秒。
4. 未變才 hash。
```

Android 不做 watcher-first，採手動與排程。
