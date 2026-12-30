# SaveHub Linux CLI（`savehub`）

Linux 客戶端包含命令列工具 `savehub` 與常駐同步 `savehubd`，直接共用 [`crates/savehub-core`](../crates/savehub-core) 的掃描、manifest、hash cache、三方同步規劃、備份還原與 REST API 邏輯。

- Cargo 套件名稱：`savehub-cli`
- 執行檔名稱：`savehub`、`savehubd`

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
savehub options [--background-kib 512]      # 這台裝置的背景同步限速（KiB/s，0 為不限）
savehub logout

# 遊戲與同步目標
savehub game add "Hollow Knight"
savehub game list [--deleted]
savehub game rename "Hollow Knight" "空洞騎士"   # 只改名稱，不啟動同步
savehub game archive "Hollow Knight"        # 全裝置停止同步並變成唯讀
savehub game unarchive "Hollow Knight"
savehub game options "Hollow Knight" --auto-sync true --backup-keep 5
savehub game retention "Hollow Knight" --max-snapshots 20 --keep-daily-days 7
savehub game fix "Hollow Knight"            # 固定這台裝置的本機版本，只備份不上下傳
savehub game unfix "Hollow Knight"          # 解除固定並列出差異，不套用任一邊
savehub target add "Hollow Knight" --key save --kind directory --path ~/.config/unity3d/Team\ Cherry/Hollow\ Knight
savehub target list "Hollow Knight"
savehub target bind "Hollow Knight" save --path /path/to/save
savehub target rules "Hollow Knight" save --exclude "**/*.tmp" --exclude "logs/**"

# 自架遊戲清單（搜尋、偵測與預覽不寫入設定）
savehub catalog status
savehub catalog search "Witcher" [--offline]
savehub catalog detect [--game-root ~/Games/MyGame] [--library-root /mnt/games] [--no-proton]
savehub catalog suggest the-witcher-3 --profile linux-proton --anchor ~/.local/share/Steam/steamapps/compatdata/292030/pfx/drive_c/users/steamuser/Documents/The\ Witcher\ 3/gamesaves
savehub catalog apply rpg-maker-mv --profile local-game-dir --anchor ~/Games/MyGame --confirm
savehub catalog apply rpg-maker-mv --profile local-game-dir --anchor ~/Games/MyGame --confirm --apply --plan-token <TOKEN>
savehub catalog submit --file ./my-rule.json          # 只預覽
savehub catalog submit --file ./my-rule.json --confirm
savehub catalog submissions [--status pending]
savehub catalog submission <SUBMISSION_ID>

# 遊玩保護（離線也可使用）
savehub play status
savehub play start "Hollow Knight" [--take-over] [--yes]
savehub play end "Hollow Knight" [--game-closed]

# 同步、歷史、備份與還原
savehub upload ["Hollow Knight"] [--from-held] [--choose local] [--confirm-empty-token <TOKEN>] [--keep-interrupted]
savehub pull ["Hollow Knight"] [--use-remote] [--choose remote] [--restore-interrupted]
savehub sync ["Hollow Knight" | --all] [--choose local|remote] [--recover-remote] [--confirm-empty-token <TOKEN>] [--start-token <TOKEN>] [--history-token <TOKEN>] [--interrupted keep|restore] [--game-closed]
savehub history "Hollow Knight" [--status completed|conflicted|trashed] [--page 1] [--all]
savehub backup list "Hollow Knight"
savehub backup pin <BACKUP_ID> [--unpin]
savehub restore "Hollow Knight" --snapshot <SNAPSHOT_ID> [--dry-run] [--publish]
savehub restore "Hollow Knight" --backup <BACKUP_ID> [--dry-run]
savehub restore "Hollow Knight" --snapshot <SNAPSHOT_ID> --path slot1/a.sav [--target save] [--dry-run]
savehub publish "Hollow Knight" <SNAPSHOT_ID>
savehub pin <SNAPSHOT_ID> [--unpin]
savehub note <SNAPSHOT_ID> "通關前" ; savehub note <SNAPSHOT_ID> --clear
savehub export "Hollow Knight" [--snapshot <SNAPSHOT_ID>] --output ~/hollow-knight.zip
savehub diagnostics                              # 只預覽，不寫檔
savehub diagnostics --output ~/savehub-diagnostics.json --confirm
savehub update --check                           # 只檢查 GitHub 最新穩定版
savehub update                                   # 下載並替換同目錄的 savehub 與 savehubd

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
- **關閉遊戲的確認**：會替換或復原本機存檔的操作都要確認遊戲已完全關閉。非互動模式須同時加上 `--game-closed` 與 `--yes`，單獨使用 `--yes` 不會執行。`--game-closed` 只能用於一款指定的遊戲。
- **遊玩保護（`Playing`）**：`play start` 先比對本機與伺服器，確認後開始保護；到 `play end` 為止只備份本機，不上傳、不下載，也不替換存檔。
  - 其他裝置正在遊玩時須以 `--take-over`（或互動確認）明確接管，`--yes` 不能代替。接管只解除占用，兩台都有新進度時仍會保留雙版本。
  - 前景 `watch`（不含 `--once`）與 `savehubd` 啟動時及之後每 5 分鐘，會為這台裝置所有尚未結束的遊玩階段備份進度並續期，不受監看範圍與自動同步開關影響。兩者都沒有執行時不會備份或續期，其他裝置約 15 分鐘後會看到已無人占用；本機保護不受影響。
  - 離線、伺服器不支援或回應遺失時，`localOnly` 為 `true`，表示伺服器尚未確認占用。
  - `play status` 列出本機遊玩中的遊戲與完整 ID。JSON 的 `remoteMissing` 在離線時為 `null`。遠端已找不到的遊戲只能用 `play end <完整 ID> --game-closed` 在本機結束。會先備份，救回後仍維持「稍後決定」。
  - 救回後執行 `savehub sync <遊戲>` 先看差異。以 `savehub sync <遊戲> --resume-token <確認碼>` 恢復同步（JSON 取 `results[0].preview.token`）。確認碼限單一遊戲，兩端內容、最新版或綁定改變時須重新比對。`--yes` 不會解除暫停。恢復後沿用原同步基準判斷分岔，套用下載仍須確認已關閉遊戲。
  - 「稍後決定」期間手動比對會先在本機保存新進度，離線也能備份。解除封存、處理換檔中斷或選擇保留中斷後的寫入，都不會自動恢復同步。若偵測到 NAS 回退，需重新比對選版，原本的恢復確認碼會失效。
  - 離線結束後，程式會在下次同步前核對遊玩前後的救回識別碼。即使錯過刪除事件，也能辨識已救回的遊戲。舊伺服器或舊遊玩紀錄缺少識別碼時，結束後會先暫停，須重新比對。
  - `play end` 須確認遊戲已關閉（`--game-closed`）。會先備份本機，再依開始遊玩時的基準比對並同步。JSON 的 `ended: true` 表示遊玩已結束；若同時有 `error`，代表後續同步離線或需要處理。
- **固定本機版本**：`game fix` 後不上傳也不下載，`sync`、`watch` 與 `savehubd` 只備份本機進度。`game unfix` 解除固定並列出與伺服器最新版的差異，之後以 `upload --from-held` 或 `pull --use-remote` 選擇；選擇前若又有新的存檔寫入，會照一般同步依原基準比對。
- **NAS 版本歷史改變（`HistoryChanged`）**：NAS 還原過備份、換發世代、最新版消失，或伺服器太舊而沒有版號時，停止自動寫入並保留本機。`sync <遊戲>` 會列出兩個方向的變動與 token，比對後以 `--choose local|remote --history-token <TOKEN>` 選版；沒有 token 的 `--choose` 不會執行，內容再變動時 token 失效。
- **換檔中斷（`RecoveryRequired`）**：先維持現狀並暫停同步。完全關閉遊戲後執行 `savehub sync <遊戲> --game-closed --yes`（或互動確認）才會復原。中斷後的新寫入會保留，並進入下述的 `Interrupted`。
- **中斷復原（`Interrupted`）**：替換存檔途中中斷且事後又有檔案變動時，核心會暫停該遊戲同步並回報 `backup_id`；CLI 會顯示差異並要求明確選擇 `--interrupted restore`（改回中斷前備份／伺服器最新版）或 `--interrupted keep`（確認沿用目前存檔繼續同步）。若同時沒有中斷前備份與伺服器最新版，CLI 會以 `Engine::preview_current` 列出目前本機檔案供使用者確認後再呼叫 `keep_interrupted`。
- **遠端缺檔補傳（`MissingBlobs`）**：`app.rs` 與 `watch.rs` 皆已相容 `Status::MissingBlobs` 與 `Game.has_missing_blobs` 輪詢標記，偵測到缺檔時會提示使用者於保有完整檔案的裝置執行同步補傳，並於前景 `watch` 避免重複洗版。
- **清單套用與首次同步**：`catalog detect`／`search`／`suggest` 只預覽。套用必須同時提供 `--confirm --apply`，只建立遊戲與 `linked = false` 的綁定，遊戲進入等待首次同步。`savehub sync <遊戲>` 會列出 `Engine::first_sync` 預覽與 token；非互動模式須另一次執行 `--start-token <TOKEN>`。預覽內容改變時拒絕開始。`--yes`、`watch` 與 `savehubd` 都不會代替使用者開始。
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

## 診斷匯出

`savehub diagnostics` 以唯讀方式整理去識別報告。第一次執行只把全部內容印出，不建立檔案、不建立資料目錄、不遷移舊資料庫，也不讀取金鑰圈或 token 檔。確認後須同時加上 `--output <檔案.json> --confirm` 才會寫入。`--confirm=false` 這類帶值寫法會被拒絕。`--yes` 不會代替這次同意。未登入、離線或舊資料目錄仍可匯出；過程不連線、不同步、不上傳。唯讀預覽不必停止 `savehubd`。

SQLite 的 WAL 模式會記在資料庫檔頭。正常關閉後 `-wal`／`-shm` 通常已刪除，但一般唯讀開啟仍可能重建這兩個副檔。因此沒有 WAL、或 WAL 長度為 0 時，診斷以 `immutable=1` 的 URI 讀取主檔，讀完若發現 WAL 出現內容或主檔變更，會改讀 WAL 或在競態下拒絕。WAL 有內容時必須同時存在可讀的 `-shm`，並在單一讀取交易中查詢；缺 SHM、sidecar 是符號連結、或讀取期間 WAL 狀態改變，都會回報 `dbState: unreadable` 並拒絕寫檔。不會為了預覽新建 WAL/SHM，也不會用 `immutable=1` 忽略有內容的 WAL。路徑會做成百分比編碼的 `file:` URI。資料目錄唯讀時，只要主檔可讀且沒有未完成 WAL，仍可預覽。

報告只含白名單欄位：`schema`、`version`、`platform`、`arch`、`loginState`（固定 `unknown`，因為不存取憑證）、`tokenStore`（`unset`／`secretService`／`file`／`unknown`）、`dbState`（`missing`／`unreadable`／`ready`）、遊戲與綁定／備份統計，以及每款遊戲的序號、本機狀態、自動同步、保留份數、設定版本與是否有 base／衝突／Held／等待首次同步／待完成上傳或發布／中斷替換。遊戲清單合併 `games`、`game_paths` 與 `backups`，以排序後的序號表示。不含帳號、裝置、遊戲名稱、任何識別碼、伺服器網址、絕對路徑、原始錯誤、權杖或存檔內容。CLI 沒有跨行程保存的 `lastError`，也不包含 `savehubd` 執行期記憶體狀態。

寫檔時絕不覆寫既有檔案，拒絕目的地或任一祖先為符號連結，也不寫進資料目錄、`client.db` 與其 WAL／SHM、鎖定檔、token 檔或已綁定的存檔位置。單檔目標只阻擋同一個檔案；備份的 `dir` 一律視為目錄。換帳號後只剩備份的遊戲仍列入報告。若無法讀取資料庫而掌握不了綁定位置，會拒絕寫入。先寫入同目錄暫存檔並以不覆寫方式完成；檔案系統若不支援安全的不覆寫操作則明確失敗。失敗不留下半成品；新檔權限為 `0600`。`--json` 時預覽與寫入結果都包在 `written` 與 `diagnostics`；指定 `--output` 但未 `--confirm` 時仍只輸出一份含 `exitCode` 的 JSON。檢查與寫入之間仍可能有競態；無法取得一致唯讀內容時會拒絕，不會改用較寬鬆的開啟方式。

## 手動更新

`savehub update --check` 與 `savehub update` 只在使用者明確執行時運作，不會在背景自動下載或重啟。兩者都不需要登入，也不讀取憑證。

- 查詢 `https://api.github.com/repos/CrystalVibe28/GameSave-SyncTool/releases/latest` 的最新穩定版，只接受 Linux x86_64 資產 `savehub-cli-linux-amd64.tar.gz`。
- 發行標籤必須是 `vMAJOR.MINOR.PATCH`。草稿、預發行、缺少資產、平台或架構不符時拒絕。
- 必須使用 GitHub Release API 提供的 `digest`（`sha256:<hex>`）。缺少 digest、格式不對或下載後 SHA-256 不符時丟棄暫存檔，不替換執行檔。
- 查詢與下載只走 HTTPS，並限制 GitHub 與其 `githubusercontent.com` 下載主機；轉址若離開 HTTPS 或允許清單即失敗。
- 壓縮檔只接受根目錄的 `savehub`、`savehubd` 與可忽略的 `savehubd.service`。拒絕路徑穿越、連結、重複項目與非 x86_64 ELF。
- `--check` 只回報目前版本、最新穩定版與 `savehubd` 是否正在運作。
- `savehub update` 在校驗通過後，於安裝目錄內建立私有暫存子目錄，再替換目前 `savehub` 所在目錄的 `savehub` 與 `savehubd`。替換前以 hard link 保留舊檔，再原子 rename，原路徑不會先消失。安裝失敗時以備份 rename 還原。
- 同一個安裝目錄同時只能有一個更新在進行；另一個 `savehub update` 會被拒絕。
- `savehubd` 正在運作時拒絕安裝。請先 `savehub daemon stop` 或 `systemctl --user stop savehubd`，更新後再啟動。
- 已是最新版，或本機版本新於 GitHub 最新穩定版時，不會降級。

## 背景同步限速

`savehub options --background-kib <KiB/s>` 限制這台裝置背景同步的速度，上傳與下載合計。預設為 `0`（不限），不帶選項時只檢視。設定只存在本機資料目錄，不影響其他裝置，也不需要登入或連線。

- 受限：`watch` 與 `savehubd` 的自動同步。
- 不受限：`sync`、`upload`、`pull`、還原、匯出、`watch --once` 與 `savehub daemon sync`。
- `savehubd` 或 `watch` 執行期間會占用資料目錄，須先停止才能變更。

## JSON 輸出

加上 `--json` 後，結果與錯誤都寫到 stdout，`exitCode` 與程序退出碼相同。

- 一般指令輸出一份 JSON。失敗時至少有 `error` 與 `exitCode`；在確認提示選擇取消時有 `cancelled: true`，退出碼為 `0`。非互動環境沒有加 `--yes` 時不會提示，直接以退出碼 `3` 結束。
- `sync`、`upload`、`pull` 的 `results` 逐款列出狀態；頂層的 `error` 與 `exitCode` 是其中最嚴重的一項，全部成功時為 `null` 與 `0`。
- `sync`、`upload`、`pull` 未指定遊戲時，封存的遊戲以 `archived: true` 與 `exitCode: 0` 列出；明確指定時為錯誤與退出碼 `3`。
- `game archive`／`game unarchive` 輸出遊戲欄位，另有 `status`：接著同步的結果，沒有同步時為 `null`。解封已生效但後續同步需要處理時，同時有 `error` 與 `exitCode`，並以 `archivedAt: null` 表示已解封。
- `status` 的每款遊戲另有 `deferred`（稍後決定）、`fixed` 與 `playing`（沒有遊玩時為 `null`）。`play start` 輸出 `playing`、`localOnly` 與比對結果 `preview`；`game unfix` 的 `preview` 是改用伺服器版本時的變動，無法比較時為 `null` 並附上 `previewError`。
- `options` 輸出 `backgroundKib`，`0` 為不限。
- `restore` 的 `restored: true` 表示本機已換掉。若同時有 `error`，代表還原後的同步離線、失敗或需要處理。沒有執行還原時只有 `error` 與 `exitCode`。整版還原的 JSON 另有 `uncoveredTargetKeys`；預覽沒有可套用目標時以錯誤結束，不會回報 `restored: true`。
- `publish`、`conflict resolve` 與 `restore --publish` 的 `published`／`resolved`：`true` 表示伺服器上的操作已生效，後續同步的問題另見 `status`、`error` 與 `exitCode`；`null` 表示結果不明，例如送出後斷線，或先前一次發布結果不明、封存期間再次發布被拒；`false` 表示確定沒有執行（取消、或伺服器明確拒絕）。`publish` 會先確認 snapshot 屬於指定遊戲。本機已還原但發布結果不明時，會是 `restored: true`、`published: null`。
- `watch` 與 `savehubd` 每行輸出一個事件，最後一行一定是 `finished`，包含 `exitCode`、`error`、`cancelled`（收到結束訊號或 `savehub daemon stop`）與 `checkedGames`。`watch --once` 被中斷而沒有做完時，若取消前已有衝突、離線或登入失效等錯誤，會保留該錯誤與退出碼；否則退出碼為 `1`。同步途中登入失效時退出碼為 `5`。
- 開始監看前就失敗（例如參數錯誤、資料目錄被占用，或 `savehubd` 啟動時尚未登入）時，只有一行 `error` 與 `exitCode`，沒有 `event`。

```json
{"event":"finished","exitCode":0,"error":null,"cancelled":false,"checkedGames":2}
```

## 常駐同步 `savehubd`

`savehubd` 與 `savehub watch` 共用同一個監看迴圈，同步所有開啟自動同步且已綁定本機路徑的遊戲。它不會代替使用者選擇版本：遇到衝突、首次連結、空目標確認、中斷復原、NAS 版本歷史改變、遊玩保護、只還原到本機的內容，或套用清單後等待首次同步時，會暫停該遊戲並提示一次。封存的遊戲不上傳也不下載；`savehub daemon sync <遊戲>` 同樣停寫。

### 安裝與啟動

```bash
install -Dm755 savehub savehubd -t ~/.local/bin
install -Dm644 savehubd.service -t ~/.config/systemd/user   # 原始碼位於 client-cli/systemd/
savehub login --server https://savehub.example.com --username player
systemctl --user daemon-reload
systemctl --user enable --now savehubd
journalctl --user -u savehubd -f
```

- 執行檔放在其他位置時，以 `systemctl --user edit savehubd` 改寫 `ExecStart`。
- systemd 使用者服務讀不到 shell 設定檔中的環境變數。若平常以 `SAVEHUB_DATA_DIR`、`XDG_DATA_HOME` 或 `SAVEHUB_DAEMON_SOCKET` 執行 `savehub`，須在同一個 override 以 `Environment=` 設定相同的值，否則會使用不同的資料目錄。
- 預設在使用者登入後執行、登出後停止。無人登入的主機需另行執行 `loginctl enable-linger`；此時通常沒有已解鎖的金鑰圈，須以 `--token-store file` 登入。

### 控制

```bash
savehub daemon status                    # 連線、變更偵測方式與各遊戲狀態（封存顯示「已封存，暫停同步」）
savehub daemon sync ["Hollow Knight"]    # 要求立即同步；省略時為所有開啟自動同步的遊戲
savehub daemon stop                      # 等目前的同步結束後停止
```

- `sync` 只送出要求，不等待結果。明確指定的遊戲即使關閉自動同步也會同步一次；已封存的遊戲會拒絕，不會上傳或下載。
- `status` 列出各遊戲狀態。遊戲已封存，或剛解封但核心狀態仍是 `archived` 時，顯示「已封存，暫停同步」；若本機還有未上傳變更，會一併說明。
- 其他 `savehub` 命令需要獨占資料目錄，`savehubd` 執行期間會被拒絕。處理衝突的步驟：

  ```bash
  systemctl --user stop savehubd
  savehub conflict resolve "Hollow Knight"
  systemctl --user start savehubd
  ```

- 開始與結束遊玩同樣須先停止 `savehubd`。開始後重新啟動它，才會定期備份並續期：

  ```bash
  systemctl --user stop savehubd
  savehub play start "Hollow Knight"     # 遊玩結束後改為 play end
  systemctl --user start savehubd
  ```

- 停止時會等進行中的同步與 token 換發結束，最多 240 秒。逾時後 `systemctl stop` 會強制結束，下次啟動從中斷處復原；`savehub daemon stop` 則只回報尚未停止，不會強制結束。
- 登入失效時 `savehubd` 以結束碼 5 結束，由 systemd 逐步拉長間隔重試。重新登入後以 `systemctl --user restart savehubd` 立即恢復。

### 變更偵測

- 以 inotify 監看已綁定的目錄，收到事件後重新比對檔案大小、修改時間、裝置、inode 與狀態變更時間（ctime）。可偵測大小及修改時間相同但 inode 或 ctime 改變的存檔。靜止 `--debounce` 秒後才同步。
- inotify 事件只用來喚醒掃描。事件與掃描都採用同步目標的包含、排除及保留目錄規則，排除的日誌不會延後真正存檔的同步。目錄改名、刪除、監看失效或佇列溢位時會重新核對。即使沒有事件，仍每 30 秒掃描一次，涵蓋網路磁碟、mmap 寫入與以符號連結綁定的檔案。
- 無法監看任一目錄時（例如超過 `fs.inotify.max_user_watches`，或磁碟尚未掛載），改用定期掃描，最長等候 `--interval` 秒。若遠端輪詢、靜止等待、失敗重試或完整掃描先到期，就會提早喚醒。`savehub daemon status` 會顯示「定期掃描」。
- 伺服器端變更以 `--poll` 秒輪詢（ADR-016）。前景 `watch`（不含 `--once`）與 `savehubd` 會另開一條 WebSocket；`Reload` 只提早輪詢，連線正常且上次輪詢成功時才把間隔放寬到 5 分鐘，`--poll` 設得更長時維持原值。斷線或輪詢失敗時恢復原本週期。輪詢仍是必要的 fallback。`--once` 不建立這條連線。

### 安全性

- `savehub.lock` 由 CLI、`watch` 與 `savehubd` 共用，同一資料目錄同時只有一個程序能同步或換發 refresh token。
- 控制 socket 預設為 `$XDG_RUNTIME_DIR/savehub/savehubd.sock`；沒有 `XDG_RUNTIME_DIR` 時放在資料目錄。所在目錄必須是目前使用者擁有的 `0700` 目錄，socket 權限為 `0600`，雙方並以 `SO_PEERCRED` 確認屬於同一個使用者。
- 多個資料目錄同時執行時，須以 `SAVEHUB_DAEMON_SOCKET` 指定不同的絕對路徑。要求會附上資料目錄，不符時 `savehubd` 會拒絕。
- socket 不接受也不回傳帳密、access token 或 refresh token。

### WebSocket

前景 `watch` 與 `savehubd` 以 `Arc<Engine>` 呼叫 `EventSubscriber::start_for_engine`，由獨立執行緒讀取通知：

- `Reload`：只呼叫 `WatchControl::request_poll()`。遊戲清單的版本標記已涵蓋最新版、設定、衝突與缺檔，不依事件類型直接同步。
- `StateChanged`：只在上次輪詢成功且狀態為已連線時，依 `recommended_poll_interval()` 放寬輪詢。發現登入失效時立即輪詢一次，由監看迴圈確認後結束。
- 結束前呼叫 `shutdown()`。`--once` 不連線。
- 封存：迴圈以輪詢得到的 `archivedAt` 暫停遊戲，同步途中得到 `Status::Archived` 時也以同一個 `gameArchived` 事件提示並立即重新輪詢；WebSocket 提示只能讓輪詢提早，不可取代它。具名 `savehub daemon sync` 遇到封存遊戲會拒絕，不會排入同步。
