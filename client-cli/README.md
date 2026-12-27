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
  - 預設（`--token-store auto`）：使用 Freedesktop Secret Service（透過 `secret-tool` 與 stdin 傳遞，依資料目錄切分 profile）；若無可用系統金鑰圈，**拒絕靜默降級明文檔**並提示使用者。金鑰圈讀取失敗會明確報錯，不會當成尚未登入。
  - 無桌面環境（headless Linux）於明確知悉風險後，可使用 `--token-store file`（或 `SAVEHUB_TOKEN_STORE=file`），以 `0600` 權限與防符號連結檢查保存 refresh token；登出時先覆寫零位元組再刪除。

## 常用命令

```bash
# 帳號與裝置
savehub login --server https://savehub.example.com --username player
savehub status
savehub password
savehub device list
savehub device revoke <DEVICE_ID>
savehub storage                             # NAS 空間與帳號配額
savehub logout

# 遊戲與同步目標
savehub game add "Hollow Knight"
savehub game list [--deleted]
savehub game archive "Hollow Knight"        # 全裝置停止同步並變成唯讀
savehub game unarchive "Hollow Knight"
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
savehub restore "Hollow Knight" --snapshot <SNAPSHOT_ID> --path slot1/a.sav [--target save] [--dry-run]
savehub publish "Hollow Knight" <SNAPSHOT_ID>
savehub pin <SNAPSHOT_ID> [--unpin]
savehub note <SNAPSHOT_ID> "通關前" ; savehub note <SNAPSHOT_ID> --clear
savehub export "Hollow Knight" [--snapshot <SNAPSHOT_ID>] --output ~/hollow-knight.zip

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

## 版本管理

- **儲存配額**：`storage` 顯示配額上限與計入配額的用量。配額由 NAS 管理員設定；達上限時上傳會失敗（`quota_exceeded`），要刪除舊資料並等寬限期結束，或請管理員調高。`watch` 遇到超額後不會自動重試，也不會因重新連線或定期完整掃描而再試；要等本機存檔再變動、遠端版本標記改變，或使用者手動同步。
- **封存**：`game archive` 需要確認。封存的遊戲不上傳也不下載：未指定遊戲的 `sync`／`upload`／`pull` 會略過它，明確指定時以退出碼 `3` 結束；`watch` 只提示一次並暫停，解封後立即重新掃描。取得遊戲清單後才被封存也一樣處理。歷史、匯出與只還原到本機照常；封存期間還原成功的狀態是 `archived`。CLI 不會自動解封。
  - `game archive` 會先確認上次結果不明的上傳；`game unarchive` 接著重新比對並同步，已關閉自動同步的遊戲則只解封。兩者都重新讀取伺服器狀態後才回報成功，離線或錯誤時以非零退出碼結束。解封後的同步需要選擇、離線或失敗時，解封仍然有效。
- **備註**：`note` 會取代既有備註，最多 500 字；清除必須明確使用 `--clear`。
- **匯出**：下載到目的地旁的暫存檔，由核心逐項驗證後才產生檔案，絕不覆寫既有檔案，也拒絕寫進同步中的存檔位置。以 Ctrl-C 強制中斷時，可能在該資料夾留下 `.tmp` 開頭的暫存檔，可直接刪除。
- **整版還原**：只套用本機已綁定、且來源版本有涵蓋的目標。預覽沒有任何可套用目標時（尚未綁定，或版本不含這些目標），即使加上 `--dry-run` 或 `--yes` 也會拒絕，不會寫入磁碟，也不會進入 Held。版本只涵蓋部分目標時，會列出未涵蓋的目標；這些位置維持原樣。
- **單檔還原**：`restore --path` 只換掉一個檔案，流程與整版還原相同：先列出差異並確認，以核心的預覽權杖核對內容沒有變動，備份後才替換，之後進入 Held。不支援本機備份來源，也不可搭配 `--publish`。檔案已與本機相同時不做任何事。

連到不支援備註、封存或匯出的舊版伺服器時，會提示更新伺服器；其他功能照常。

## JSON 輸出

加上 `--json` 後，結果與錯誤都寫到 stdout，`exitCode` 與程序退出碼相同。

- 一般指令輸出一份 JSON。失敗時至少有 `error` 與 `exitCode`；在確認提示選擇取消時有 `cancelled: true`，退出碼為 `0`。非互動環境沒有加 `--yes` 時不會提示，直接以退出碼 `3` 結束。
- `sync`、`upload`、`pull` 的 `results` 逐款列出狀態；頂層的 `error` 與 `exitCode` 是其中最嚴重的一項，全部成功時為 `null` 與 `0`。
- `sync`、`upload`、`pull` 未指定遊戲時，封存的遊戲以 `archived: true` 與 `exitCode: 0` 列出；明確指定時為錯誤與退出碼 `3`。
- `game archive`／`game unarchive` 輸出遊戲欄位，另有 `status`：接著同步的結果，沒有同步時為 `null`。解封已生效但後續同步需要處理時，同時有 `error` 與 `exitCode`，並以 `archivedAt: null` 表示已解封。
- `restore` 的 `restored: true` 表示本機已換掉。若同時有 `error`，代表還原後的同步離線、失敗或需要處理。沒有執行還原時只有 `error` 與 `exitCode`。整版還原的 JSON 另有 `uncoveredTargetKeys`；預覽沒有可套用目標時以錯誤結束，不會回報 `restored: true`。
- `publish`、`conflict resolve` 與 `restore --publish` 的 `published`／`resolved`：`true` 表示伺服器上的操作已生效，後續同步的問題另見 `status`、`error` 與 `exitCode`；`null` 表示結果不明，例如送出後斷線，或先前一次發布結果不明、封存期間再次發布被拒；`false` 表示確定沒有執行（取消、或伺服器明確拒絕）。`publish` 會先確認 snapshot 屬於指定遊戲。本機已還原但發布結果不明時，會是 `restored: true`、`published: null`。
- `watch` 每行輸出一個事件，最後一行一定是 `finished`，包含 `exitCode`、`error`、`cancelled`（收到結束訊號）與 `checkedGames`。`watch --once` 被中斷而沒有做完時，若取消前已有衝突、離線或登入失效等錯誤，會保留該錯誤與退出碼；否則退出碼為 `1`。同步途中登入失效時退出碼為 `5`。
- 開始監看前就失敗（例如參數錯誤或資料目錄被占用）時，只有一行 `error` 與 `exitCode`，沒有 `event`。

```json
{"event":"finished","exitCode":0,"error":null,"cancelled":false,"checkedGames":2}
```

## 後期 Linux Daemon（`savehubd`）交界

第一版刻意不做常駐背景服務，但在架構上已預留後期 `savehubd` + `systemd --user` 擴充交界：

- `paths::DataPaths` 與 `paths::InstanceLock`：CLI 與未來 daemon 共用 `$XDG_DATA_HOME/savehub/client.db` 與 `savehub.lock`，並預留 `$XDG_RUNTIME_DIR/savehub/savehubd.sock` 作為本機 IPC socket 路徑。
- `watch::WatchConfig`、`watch::WatchEvent` 與 `watch::WatchEventSink`：排程參數、重試退避與結構化事件已與終端輸出解耦，後期 daemon 可改以 `inotify` + 定期全掃描驅動相同同步流程，並透過 IPC 將狀態與衝突通知轉交 CLI 或桌面通知。
- `watch::run` 負責安裝訊號處理並輸出最後的 `finished` 事件；排程迴圈 `run_with_sink` 目前是私有函式，daemon 要重用時再公開，並自行處理啟動與結束。
- 每個指令（包含唯讀的 `status`、`history`）都會取得 `savehub.lock`，因此 daemon 執行期間 CLI 會被擋下，必須先完成 IPC 或讓 daemon 只在同步時持有鎖，否則使用者無法處理衝突。
- 封存：迴圈以輪詢得到的 `archivedAt` 暫停遊戲，同步途中得到 `Status::Archived` 時也以同一個 `gameArchived` 事件提示並立即重新輪詢；日後的 WebSocket 提示只能讓輪詢提早，不可取代它。
