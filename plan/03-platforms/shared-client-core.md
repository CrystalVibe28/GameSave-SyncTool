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
events          WebSocket 提示的連線、合併與重連（ADR-019）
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

套用清單規則後，engine 在進入 planner 之前就停在 `AwaitingStart`，直到使用者開始，見[套用清單規則後](../02-communication/sync-flows.md#套用清單規則後)。

## 即時通知 API

規則見[WebSocket 提示](../02-communication/realtime-and-jobs.md#websocket-提示)。`events` 只回報該重讀什麼，不讀寫存檔或 SQLite。Windows 已串接（`client-desktop/src-tauri/src/auto_sync.rs`）；Linux daemon 與 `savehub watch` 可直接使用：

```rust
let (subscriber, receiver) = EventSubscriber::start_for_engine(engine.clone(), EventConfig::default())?;
loop {
    match receiver.recv_timeout(until_next_poll) {
        Ok(EventNotice::Reload(plan)) => { /* 立即輪詢一次；plan 指出哪些遊戲的內容要重讀 */ }
        Ok(EventNotice::StateChanged(state)) => {
            interval = state.recommended_poll_interval(DEFAULT_NORMAL_POLL_INTERVAL, DEFAULT_CONNECTED_POLL_INTERVAL);
            // 用新的 interval 重算下次輪詢時間，斷線時才不會等完放寬後的週期
        }
        Err(RecvTimeoutError::Timeout) => { /* 定期輪詢 */ }
        Err(RecvTimeoutError::Disconnected) => { /* 連線已停止：改用一般輪詢，不可立即重建 */ }
    }
}
subscriber.shutdown(); // 收到 SIGTERM 時；drop 也會關閉並等待執行緒
```

呼叫端必須遵守：

- 收到提示只能觸發既有的輪詢與 `engine.sync`，不可據此直接下載或覆寫，也不可略過手動同步設定。`engine.sync` 已有每款遊戲的鎖。
- 上次輪詢失敗時不要使用放寬的週期。
- 連線會自行換 token、退避與重連，不需重建。只有狀態為 `Stopped` 時才需要新的 `EventSubscriber`，而且只在使用者重新登入後建立；`ReplacedByNewerConnection`（4409）與 `UnsupportedServer`（404）不可自動重建。先 drop 舊的再建立，否則名額仍被占用。
- 同一個 `Engine` 最多一條連線。server 另以裝置為單位只留最新一條，因此 CLI 與 daemon 不可用同一個裝置登入同時連線，daemon 執行時由它獨占。
- 連線直接連到伺服器，不使用 `HTTPS_PROXY`；必須經代理才能連外的環境會持續重試，並以輪詢同步。

權杖只放在握手的 `Authorization` 標頭，`Debug` 輸出會遮罩。tungstenite 會以 trace 等級記錄整個握手請求，因此 `savehub-core` 以 `log` 的 `max_level_debug` 在編譯期移除 trace；引用 core 的程式都會受影響，不可移除。

## Backup / Restore

每個 save path 下建立：

```text
.savehub/
  backups/
  staging/
```

檔案目標放在同一層目錄的 `.savehub/`。其餘本機狀態集中在應用程式資料夾的 `client.db`。

套用遠端 snapshot 前必須先備份。

### 單檔還原 API

規則見[還原歷史版本](../02-communication/sync-flows.md#還原歷史版本)。

```rust
engine.preview_file(&game_id, &FileSource { snapshot_id, target_key, path })? // -> Preview
engine.restore_file(&game_id, &source, &preview.token)?                       // -> Status
```

`FileSource` 可由 `{ "snapshotId", "targetKey", "path" }` 反序列化。介面接線：

1. 檔案清單取自 `api.snapshot(id)?.files()`；`path` 必須是該清單中的原字串，檔案目標為 `.`，介面應改顯示目標名稱。也可沿用既有 `preview` 差異中的 `added` 與 `changed`；`removed` 不在該版本中，不可選。
2. 呼叫 `preview_file`，顯示回傳的差異，並說明只改變這台裝置、會先備份。差異為空表示已相同，不需要還原。
3. 使用者確認後，以同一個 `FileSource` 與 token 呼叫 `restore_file`。得到 `LocalChanged` 時重新預覽，不可自動重試。
4. 其餘沿用還原整個版本的畫面：`held` 狀態提供「上傳為最新版」（`upload_held`），還原前的內容在本機備份中。`interrupted` 狀態時停用單檔還原。

### 封存

`engine.set_archived(&game_id, archived)` 封存或解封，與同步共用每款遊戲的互斥鎖。封存時 `sync` 回傳 `Status::Archived { pending }`，不傳輸檔案；`restore` 與 `restore_file` 仍可使用。細節見[版本管理](../../docs/version-management.md#rust-core-與-windows-桌面版)。

### 發布結果不明

`publish` 失敗後，`publish_unsettled(&game_id, &snapshot_id)` 為 true 代表結果不明（斷線、5xx，或先前那次還沒確認），介面應提示「結果尚未確認」並重新整理版本清單，不要自動重試。使用者再次發布同一版本時，core 會沿用第一次的最新版；得到 `latest_changed` 就重新顯示最新版再讓使用者決定。成功後也要重新讀取最新版，因為那次發布之後可能已有其他裝置的新進度。
