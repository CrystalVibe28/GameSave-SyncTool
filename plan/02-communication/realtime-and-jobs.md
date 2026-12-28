# 輪詢、即時通知與工作佇列

## Polling

MVP 只用 polling（ADR-016）。有 WebSocket 提示時仍須保留。

- `GET /games` 一次回傳所有遊戲的 `latest`、`configVersion` 與 `openConflictCount`，不必逐款查詢。
- `configVersion` 改變時，先重新取得同步目標再掃描。
- Windows / Linux：前景或常駐時定期 polling。
- Android 前景：每分鐘查詢，WebSocket 連線時每 5 分鐘；只更新畫面，不自動同步。背景只有使用者開啟背景同步後，才由 WorkManager 約每 6 小時檢查。

## WebSocket 提示

後期功能（ADR-019），完整契約見 `api/openapi.yaml` 的 `/api/v1/events`。它只讓 client 提早做原本輪詢會做的事，不是資料來源。

| 事件 | 重讀 |
|---|---|
| `resync` | 全部 |
| `game.changed` | `GET /games` |
| `target.changed` | `GET /games/{gameId}/sync-targets` |
| `snapshot.changed` | 正在顯示的 `GET /games/{gameId}/snapshots` |
| `conflict.changed` | `GET /conflicts` 與 `GET /games` |

Client 串接方式：

1. 登入後連到 `wss://<主機>/api/v1/events`，在握手請求帶 `Authorization: Bearer <access token>`。不要把 token 放進 URL，也不要記錄握手標頭。
2. 收到事件後等待約 1 秒，把這段時間的事件合併成一次重讀；自動同步直接觸發既有的「立即輪詢」，沿用原本的鎖與重試。重讀進行中又收到事件時，結束後再讀一次。
3. 連線正常時輪詢可放寬到 5 分鐘一次；斷線、429 或 503 時恢復原本的週期。
4. Refresh 仍由原本唯一的流程負責。Refresh 後舊連線會以 4401 關閉，等 refresh 完成再以新 token 重連。
5. 收到 4409 不自動重連；其他斷線以 1 秒起、上限 60 秒的指數退避加隨機延遲重連，收到 `resync` 後才重設退避。
6. 握手得到 404 表示 server 是舊版，本次執行期間只用輪詢。

各平台：

- Windows / Linux：常駐或 `watch` 期間保持一條連線，共用 Rust core 的 `events` 模組（見[共用客戶端核心](../03-platforms/shared-client-core.md#即時通知-api)）。
- Android：只在前景連線，進入背景即關閉；不為它常駐背景服務。

## 本地同步工作狀態

尚未開始的上傳變更加總成最後狀態，並保留最早的 `baseSnapshotId`；已開始的傳輸若發現來源檔案改變，呼叫 fail 後重新掃描。

目前三端實作皆**不另建獨立的 `sync_jobs` 佇列表**，改以本機狀態列保存可恢復的不變量：

- **Windows / Linux（Rust SQLite）**：每次同步重新掃描並與 `games.base_id`／`game_paths.base` 比對，等同於合併後的待上傳工作，重啟後不會遺失；僅持久化未確認的 `create`/`complete`（`pending`）、未確認的發布（`publishing`）與替換中斷紀錄（`journal`），重試退避由排程在記憶體管理。見[同步流程的失敗保證](sync-flows.md#失敗保證)。
- **Android（Room + WorkManager）**：以 `UploadState` 保存 `base`、`operation`、`pendingSnapshot`、`pendingCreateDigest` 與待確認發布，以單槽 `RestoreJob` 記錄還原中斷狀態；選用的背景週期同步與重試交由 WorkManager 與 `BackgroundSyncSettings` 管理。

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
- charging 可選。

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
