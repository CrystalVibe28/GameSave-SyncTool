# SaveHub Linux CLI（`savehub`）

Linux 第一版為純命令列工具，直接共用 [`crates/savehub-core`](../crates/savehub-core) 的掃描、manifest、hash cache、三方同步規劃、備份還原與 REST API 邏輯，不包含常駐 daemon / systemd service。

- Cargo 套件名稱：`savehub-cli`
- 執行檔名稱：`savehub`

## 資料目錄（XDG Base Directory）

依以下順序決定本機資料目錄（Unix 上目錄權限強制 `0700`，拒絕符號連結）：

1. `--data-dir <目錄>`
2. 環境變數 `SAVEHUB_DATA_DIR`
3. `$XDG_DATA_HOME/savehub`（僅在 `XDG_DATA_HOME` 為絕對路徑時採用）
4. `$HOME/.local/share/savehub`

目錄內容：

- `client.db`（`0600`）：本機 SQLite 狀態（綁定路徑、base、hash cache、備份紀錄、journal）。
- `savehub.lock`（`0600`）：`flock` 單實例鎖，防止多個程序同時換發 refresh token 而互相登出。
- `refresh-token`（僅在明確指定 `--token-store file` 時建立，`0600` 權限與原子寫入）。

## 憑證與密碼安全

- **禁止命令列傳密碼**：明確拒絕 `--password` / `-p` / `--pass` / `--passwd`，避免密碼進入 shell 歷史或程序清單；密碼只接受終端機無回顯輸入（`/dev/tty` 關閉 `ECHO`）或 `--password-stdin`，且絕不落盤、離開作用域即清零記憶體。
- **Refresh Token 儲存**：
  - 預設（`--token-store auto`）：使用 Freedesktop Secret Service（透過 `secret-tool` 與 stdin 傳遞，依資料目錄切分 profile）；若無可用系統金鑰圈，**拒絕靜默降級明文檔**並提示使用者。
  - 無桌面環境（headless Linux）於明確知悉風險後，可使用 `--token-store file`（或 `SAVEHUB_TOKEN_STORE=file`），以 `0600` 權限與防符號連結檢查保存 refresh token；登出時先覆寫零位元組再刪除。

## 常用命令

```bash
# 帳號與裝置
savehub login --server https://savehub.example.com --username player
savehub status
savehub password
savehub device list
savehub device revoke <DEVICE_ID>
savehub storage
savehub logout

# 遊戲與同步目標
savehub game add "Hollow Knight"
savehub game list [--deleted]
savehub game options "Hollow Knight" --auto-sync true --backup-keep 5
savehub game retention "Hollow Knight" --max-snapshots 20 --keep-daily-days 7
savehub target add "Hollow Knight" --key save --kind directory --path ~/.config/unity3d/Team\ Cherry/Hollow\ Knight
savehub target list "Hollow Knight"
savehub target bind "Hollow Knight" save --path /path/to/save
savehub target rules "Hollow Knight" save --exclude "**/*.tmp" --exclude "logs/**"

# 同步、歷史、備份與還原
savehub upload ["Hollow Knight"] [--from-held] [--choose local] [--confirm-empty-token <TOKEN>] [--keep-interrupted]
savehub pull ["Hollow Knight"] [--use-remote] [--choose remote] [--restore-interrupted]
savehub sync ["Hollow Knight" | --all] [--choose local|remote] [--recover-remote] [--confirm-empty-token <TOKEN>] [--interrupted keep|restore]
savehub history "Hollow Knight" [--page 1] [--all]
savehub backup list "Hollow Knight"
savehub backup pin <BACKUP_ID> [--unpin]
savehub restore "Hollow Knight" --snapshot <SNAPSHOT_ID> [--dry-run] [--publish]
savehub restore "Hollow Knight" --backup <BACKUP_ID> [--dry-run]
savehub publish "Hollow Knight" <SNAPSHOT_ID>
savehub pin <SNAPSHOT_ID> [--unpin]

# 衝突處理（顯示雙方最後存檔時間、上傳時間、裝置名稱並高亮伺服器最新版）
savehub conflict list ["Hollow Knight"]
savehub conflict show "Hollow Knight" [<CONFLICT_ID>]
savehub conflict resolve "Hollow Knight" [<CONFLICT_ID>] [--keep-local | --keep-remote]

# 前景自動同步監看（Ctrl-C / SIGTERM 安全結束）
savehub watch ["Hollow Knight"...] [--interval 5] [--debounce 10] [--poll 60] [--once] [--include-disabled]
```

所有命令皆支援 `--data-dir <目錄>`、`--json`、`-y/--yes` 與 `--help`。

## 安全確認與退出碼

- **清空保護**：本機目標為空而遠端仍有檔案時，核心回傳綁定當下本機與遠端狀態的確認 `token`；禁止無條件布林 `--confirm-empty`，須改用 `--recover-remote` 安全取回或明確提供 `--confirm-empty-token <TOKEN>`。
- **中斷復原（`Interrupted`）**：替換存檔途中中斷且事後又有檔案變動時，核心會暫停該遊戲同步並回報 `backup_id`；CLI 會顯示差異並要求明確選擇 `--interrupted restore`（改回中斷前備份／伺服器最新版）或 `--interrupted keep`（確認沿用目前存檔繼續同步）。若同時沒有中斷前備份與伺服器最新版，CLI 會以 `Engine::preview_current` 列出目前本機檔案供使用者確認後再呼叫 `keep_interrupted`。
- **遠端缺檔補傳（`MissingBlobs`）**：`app.rs` 與 `watch.rs` 皆已相容 `Status::MissingBlobs` 與 `Game.has_missing_blobs` 輪詢標記，偵測到缺檔時會提示使用者於保有完整檔案的裝置執行同步補傳，並於前景 `watch` 避免重複洗版。
- **退出碼**：`0` 成功、`1` 一般錯誤、`2` 參數錯誤、`3` 需使用者選擇或確認、`4` 離線／網路失敗、`5` 未登入或憑證失效。

## 後期 Linux Daemon（`savehubd`）交界

第一版刻意不做常駐背景服務，但在架構上已預留後期 `savehubd` + `systemd --user` 擴充交界：

- `paths::DataPaths` 與 `paths::InstanceLock`：CLI 與未來 daemon 共用 `$XDG_DATA_HOME/savehub/client.db` 與 `savehub.lock`，並預留 `$XDG_RUNTIME_DIR/savehub/savehubd.sock` 作為本機 IPC socket 路徑。
- `watch::WatchConfig`、`watch::WatchEvent` 與 `watch::WatchEventSink`：排程參數、重試退避與結構化事件已與終端輸出解耦，後期 daemon 可改以 `inotify` + 定期全掃描驅動相同同步流程，並透過 IPC 將狀態與衝突通知轉交 CLI 或桌面通知。
