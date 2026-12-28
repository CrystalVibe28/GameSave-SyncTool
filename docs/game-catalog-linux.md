# Linux CLI 自架遊戲清單

本文說明 `savehub catalog` 的操作方式、安全限制，以及與共用核心 `catalog_client`、偵測、確認和首次同步 API 的對應。伺服器契約見 [game-catalog-server.md](game-catalog-server.md)，Rust 核心見 [game-catalog.md](game-catalog.md)。

程式碼已合入 `master`（含共用清單 API 與首次同步預覽的 `ConfirmEmpty`、`Conflict`、`held`）。撰寫時未執行測試。

## 清單來源、快取與內建備援

- 已登入時，`catalog status` 與搜尋會呼叫 `CatalogCache::sync`，以目前伺服器與帳號更新已核准清單。
- 快取目錄是資料目錄下的 `catalog-cache/`，依正規化伺服器位址與帳號隔離，不含 token、密碼或投稿內容。
- `revision` 只與同一範圍的快取比較，不同就整份取代，不與內建清單版本比大小。
- `--offline`、離線、舊版伺服器（404 / 405 / 501）或清單驗證失敗時，沿用同範圍已驗證快取；沒有快取才用 `Catalog::builtin()`。
- 清單無法更新不會阻擋手動同步。

## 搜尋、偵測與預覽

```bash
savehub catalog search "Witcher"
savehub catalog detect --library-root /mnt/games
savehub catalog suggest the-witcher-3 --profile linux-proton --anchor ~/.local/share/Steam/steamapps/compatdata/292030/pfx/drive_c/users/steamuser/Documents/The\ Witcher\ 3/gamesaves
```

- 線上搜尋使用 `GET /game-catalog/entries`，預設平台 `linux`；失敗時改搜尋本機清單。
- `detect` 使用 Linux `DetectionContext`，預設包含 Steam Proton 與 `libraryfolders.vdf` 次要遊戲庫。`--game-root` 直接檢查該遊戲資料夾；`--library-root` 只掃第一層。
- `suggest` 呼叫 `Detector::preview_anchor`。`game_root` 規則請傳遊戲資料夾；其他規則傳存檔資料夾本身。
- 這些命令不建立遊戲、不綁定路徑、不上傳也不下載。

## 確認與套用

```bash
savehub catalog apply rpg-maker-mv --anchor ~/Games/MyGame
savehub catalog apply rpg-maker-mv --anchor ~/Games/MyGame --confirm
savehub catalog apply rpg-maker-mv --profile local-game-dir --anchor ~/Games/MyGame --confirm
savehub catalog apply rpg-maker-mv --profile local-game-dir --anchor ~/Games/MyGame --confirm --apply --plan-token <TOKEN>
```

- 未加 `--confirm` 只顯示草稿與檢查結果。
- 加上 `--confirm` 會產生確認計劃，仍不寫入。
- `--apply` 必須同時有 `--confirm`，非互動或 `--json` 還要帶先前 `--confirm` 產生的 `--plan-token`，才呼叫 `ConfirmedPlan::apply`。
- 不覆寫既有目標 key，不自動把目標標成已連結，也不改自動同步或手動模式設定。
- 封存中的既有遊戲會拒絕套用。
- 套用成功或部分失敗後，遊戲停在 `Status::AwaitingStart`。CLI **不會**在套用後呼叫 `start_first_sync`。
- 部分失敗時列出已完成與未完成項目，不自動刪除已建立的遊戲或遠端目標，也不上傳已完成的部分目標。

## 開始首次同步

套用與開始是兩次同意：

1. `savehub sync <遊戲>` 遇到 `AwaitingStart` 時呼叫 `Engine::first_sync`，列出每個位置的檔案數、開始後動作與 token，然後以退出碼 `3` 結束。
2. 內容未變時，另一次執行 `savehub sync <遊戲> --start-token <TOKEN>`，才呼叫 `Engine::start_first_sync`。
3. token 由核心依目前位置、本機內容、同步設定與遠端版本計算，可跨 CLI 程序使用；預覽已改變時拒絕開始，需重新檢視。
4. 只有明確指定單款遊戲的互動 `savehub sync <遊戲>` 可在看過預覽後當場確認；`upload`、`pull`、整批 `sync`、`--yes`、`--json` 都不能代替這次同意。
5. `watch` 與 `savehubd` 只提示一次並略過，不會開始首次同步，也不會清除等待狀態。
6. 預覽會列出 `ConfirmEmpty`、`Conflict` 與 `held`：開始後若本機為空需再確認清空，雙方都有變更會建立衝突版本，Held 則只解除等待、不立即傳輸。
7. 等待首次同步期間，`upload --from-held` 會拒絕並要求先檢視預覽，不會上傳還原版本。

開始之後若兩邊內容不同，仍走既有首次連結選擇流程。

## 投稿與本人狀態

```bash
savehub catalog submit --file ./my-rule.json
savehub catalog submit --file ./my-rule.json --confirm
savehub catalog submissions --status pending
savehub catalog submission <投稿 ID>
```

- 投稿檔必須是單筆 `CatalogGame` JSON，且必須是一般檔案。目錄、FIFO 等非常態檔案會在開啟前拒絕，避免卡住。送出前以 `prepare_catalog_submission` 檢查，並印出即將送出的內容。
- 未加 `--confirm` 不會 POST。
- 投稿不得夾帶本機絕對路徑、權杖或存檔；核心會拒絕常見絕對路徑、可執行檔與憑證字樣。
- `POST` 遇到網路錯誤時結果不明，應先查本人投稿再決定是否重送。
- CLI 只查詢自己的投稿，不提供核准、駁回、匯入或匯出。審核由 NAS 管理員在本機以 `savehub-api catalog` 執行。

## 相依與驗證

- 需要 `savehub-core` 提供 `catalog_client`、`Status::AwaitingStart`、`Engine::first_sync` 與 `Engine::start_first_sync`。
- 依任務限制，本次沒有執行編譯、型別檢查或任何測試。合併共用 API 後請執行：

```bash
cargo test -p savehub-core
cargo test -p savehub-cli
```
