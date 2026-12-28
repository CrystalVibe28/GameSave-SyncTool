# Windows 遊戲規則清單與 Rust 串接

說明 Windows 桌面版「遊戲規則清單」的操作方式，以及 Linux CLI 可直接使用的 Rust API。伺服器端契約與審核指令見 [game-catalog-server.md](game-catalog-server.md)，偵測與確認核心見 [game-catalog.md](game-catalog.md)。

## 操作

從左側欄開啟「遊戲規則清單」。

### 清單來源

畫面上方會顯示目前使用的清單、修訂版與規則筆數：

| 顯示 | 意義 |
| --- | --- |
| 自架伺服器最新清單 | 剛從目前的伺服器下載並驗證 |
| 自架伺服器本機快取 | 伺服器清單沒有變動，或暫時無法更新而沿用上次下載的內容 |
| 內建清單 | 沒有可用的快取，使用程式內附的清單 |

離線、舊版伺服器或伺服器清單驗證失敗時會顯示原因，並依序改用本機快取、內建清單。清單無法更新不影響存檔同步。「重新整理清單」會略過修訂版比對，直接重新下載。

### 尋找規則

- **掃描本機候選**：唯讀檢查常見存檔位置與 Steam 遊戲庫。遊戲裝在別處時，可加入「遊戲資料夾」，或加入「遊戲庫父資料夾」（只掃一層）。
- **搜尋**：依名稱、別名、ID 或引擎搜尋已核准的規則，再按「預覽預設位置」，或自行選擇資料夾。連不上伺服器時改搜尋本機清單。

文件資料夾若已移到 OneDrive 或其他磁碟，自動掃描與「預覽預設位置」仍會找 `%USERPROFILE%\Documents`，請改用「選擇存檔資料夾並預覽」。

手動選資料夾時，每筆規則下方會提示該選哪一層：

- 位於遊戲安裝目錄的規則：選遊戲安裝資料夾本身，程式會接上規則的相對基準路徑。
- 其他規則：選存檔資料夾本身，不要選「文件」等上層。例如規則的相對基準路徑是 `My Games/Foo` 時，選 `Foo`。

### 套用規則

1. 在預覽畫面選擇建立新遊戲或加入既有遊戲，勾選目標，並核對路徑與 include / exclude 規則。修改後會依新內容重新統計檔案數與大小，尚未統計完成時不會顯示舊數字。
2. 按「下一步：檢視最終確認」。畫面會列出每個目標重新統計的檔案數、大小與警告，例如沒有任何符合規則的檔案。此時仍未建立任何資料。
3. 核對後按「確認並套用規則」。

- 不會覆寫既有目標：既有遊戲已有同名 key、已封存、處於本機還原保留（`Held`）或衝突／待復原狀態，或路徑與其他綁定重疊時會拒絕套用。
- 每次確認只能套用一次。登出或換帳號後必須重新確認。
- 套用不會改寫存檔，也**不會開始同步**，要由你在該遊戲的頁面開始，見下一節。
- 只套用一部分時，已建立的項目會保留並逐項列出。這款遊戲繼續等待，不會只上傳已完成的位置，也不會自動恢復。
- 顯示「套用結果不明」代表建立請求已送出但沒有收到明確回應，伺服器可能已建立該遊戲或目標。請先看左側清單或返回草稿重新檢查，不要直接重建。

### 開始首次同步

套用後，該遊戲顯示「等待開始首次同步」：

1. 按「檢視並開始首次同步…」。畫面列出每個位置的路徑、檔案數、大小，以及會上傳、下載、不傳輸、先請你選擇、先確認清空或建立衝突版本。若等待期間曾還原舊版到本機（`Held`），會說明解除等待後不會立即傳輸，而是回到還原保留狀態由你決定。還沒設定位置的目標也會列出，它們不包含在這次同步。
2. 按「開始首次同步」。伺服器沒有存檔的位置會上傳，這台電腦沒有存檔的位置會下載，兩邊不同或需確認清空時會先請你確認；若既有位置落後而新位置要上傳，會先上傳本機版本建立衝突供你選擇。

- 開始前，這款遊戲在這台電腦上的所有位置都暫停同步，包含加入規則前就有的位置。其他裝置照常同步。
- 重新啟動、按「立即同步」、開啟自動同步或手動加入位置都不會開始；等待期間封存、中斷或衝突狀態仍優先顯示與保護。
- 檢視期間存檔、位置、連結狀態、保留狀態或伺服器版本有變時會拒絕開始，請重新檢視；已開始過的 token 不可重複使用。
- 開始首次同步若遇到伺服器儲存配額超額（`quota_exceeded`），會與其他手動同步一樣通知背景排程暫停自動重試，不會重複打失敗退避。
- 自動同步設定不會改變。關閉時，開始只會同步這一次。
- 不透過清單、直接按「加入位置」設定的遊戲不受影響，加入後就會同步。

更新後第一次開啟時資料庫會新增這個等待狀態。之後若改回舊版程式，舊版不認得它，會直接同步等待中的遊戲；降版前請先完成首次同步，或移除該遊戲在這台電腦的位置。

### 投稿規則

1. 在「投稿新規則與我的投稿」填寫規則，或帶入既有遊戲。帶入時只有名稱、目標 key、類型與 include / exclude 規則，不含本機路徑。
2. 按「預覽並檢查投稿內容」。畫面顯示的 JSON 就是將要送出的全部內容，修改表單後必須重新預覽。
3. 按「確認送出待審投稿」。

送出前會在本機拒絕**常見格式**的絕對路徑、家目錄、環境變數、可執行檔與憑證字樣，也不會讀取存檔。相對路徑、檔名規則、說明文字與來源網址中的個人名稱或帳號無法自動辨識，送出前請自行檢查預覽。

送出時若沒有收到明確回應，投稿可能已經送達，請先重新整理「我的投稿紀錄」再決定是否重送。

投稿一律為待審，只能由 NAS 管理員在本機以 `savehub-api catalog approve` 或 `reject` 處理。「我的投稿紀錄」只顯示自己的投稿、狀態與審核備註。

## 本機快取

- 位置：`%LOCALAPPDATA%\io.savehub.desktop\catalog-cache\`，可安全刪除，下次開啟清單時會重新下載。
- 每組伺服器與帳號各用一個檔案，不含 token、密碼或投稿內容。
- 內容通過 `Catalog::from_json_str` 驗證後才會取代舊檔，讀取時也會再驗證一次。
- `revision` 只與同一個快取比較，不同就整份更新，因此 NAS 還原備份後版號變小也能更新。它與內建清單的 `revision` 無關。

## Linux CLI 可用的 API

以下都在 `savehub-core`，不依賴 Tauri。Linux CLI 已呼叫這些 API，操作見 [game-catalog-linux.md](game-catalog-linux.md)。

```rust
use savehub_core::catalog::Platform;
use savehub_core::catalog_client::{CatalogCache, CatalogCacheScope};
use savehub_core::confirmation::ConfirmationDraft;
use savehub_core::detection::{DetectionContext, Detector, local_existing_bindings};

let cache = CatalogCache::new(data_dir.join("catalog-cache"));
let scope = CatalogCacheScope::from_store(&engine.store)?;
let resolved = cache.sync(&engine.api, scope.as_ref(), false)?; // 離線使用改呼叫 load_offline
if let Some(notice) = &resolved.notice {
    eprintln!("{notice}");
}

let existing = local_existing_bindings(&engine.store)?;
let detector = Detector::new(&resolved.catalog)?;
let report = detector.detect(&DetectionContext::for_platform(Platform::Linux), &existing);

// 使用者選定一筆建議、核對並明確確認後才執行
let draft = ConfirmationDraft::from_suggestion(&report.suggestions[0]);
let plan = draft.confirm(&existing)?;
let applied = plan.apply(&engine, None)?; // Err(ApplyError) 會列出已完成與未完成的項目

// 套用後遊戲停在 Status::AwaitingStart。印出每個位置會發生的事，使用者另外同意後才開始
let seen = engine.first_sync(&applied.game_id)?;
let status = engine.start_first_sync(&applied.game_id, &seen.token)?;
```

| 用途 | API |
| --- | --- |
| 更新清單並處理回退 | `CatalogCache::sync`；來源與原因在 `ResolvedCatalog::source`、`fallback_reason`、`notice` |
| 只讀本機清單 | `CatalogCache::load_offline`、`Catalog::search` |
| 線上搜尋 | `Api::catalog_entries(&CatalogEntriesQuery)` |
| 直接下載清單 | `Api::catalog_bundle` |
| 手動指定位置 | `Detector::preview_anchor`；`game_root` 規則傳入遊戲資料夾，其他規則傳入存檔資料夾本身 |
| 編輯後重新統計與檢查 | `ConfirmationDraft::inspect`；`messages` 會阻擋確認，`warnings` 只是提醒 |
| 預覽首次同步 | `Engine::first_sync`；回傳 `FirstSync`（含 `targets`、`unbound`、`held`、`token`），動作包含 `None`、`Upload`、`Download`、`Choose`、`ConfirmEmpty`、`Conflict`，不改變狀態也不算同意 |
| 開始首次同步 | `Engine::start_first_sync(game_id, token)`；token 跨程序確定性產生且單次有效，內容或狀態改變、或非等待狀態時回傳錯誤 |
| 投稿前檢查並取得預覽 | `prepare_catalog_submission(&CatalogGame)` |
| 投稿（內部會再檢查一次） | `Api::submit_catalog_game(&CatalogGame)` |
| 查詢自己的投稿 | `Api::my_catalog_submissions`、`Api::my_catalog_submission` |
| 判斷舊版伺服器 | `is_server_unsupported(&Error)` |

CLI 串接時要遵守：

- `detect`、`search` 與預覽預設不寫入任何設定，`apply` 必須由使用者以互動或獨立旗標明確觸發。
- 開始首次同步是另一次同意，不可在 `apply` 後自動呼叫 `start_first_sync`，也不可由 `sync`、`watch` 或 `savehubd` 代為開始。命令形式見 [Linux CLI 自架遊戲清單](game-catalog-linux.md)。
- 投稿前先印出 `SubmissionPreview::pretty_json` 再要求確認。
- 不提供審核或匯入功能，也不要自動開啟 `sources[].url`。
- `POST` 遇到網路錯誤時結果不明，先查自己的投稿再決定是否重送。重複送出同一個 `id` 時，伺服器回 `game_catalog_duplicate_submission`。

## 測試

測試原始碼在 `crates/savehub-core/src/` 的 `catalog_client.rs`、`detection.rs`、`confirmation.rs`、`engine.rs`，以及 `client-desktop/src-tauri/src/catalog_ui.rs`，涵蓋快取隔離、版號變小、舊版伺服器、離線、損壞清單、投稿檢查、手動選遊戲資料夾、編輯後重新統計、單次確認、部分失敗、結果不明與等待開始。

`crates/savehub-core/tests/sync.rs` 對真正的 server 確認套用途中持續同步、部分失敗、重新啟動與過期預覽都不會上傳，需設定 `SAVEHUB_TEST_URL`，否則會略過。

畫面沒有自動測試，登出後丟棄先前帳號的回應、修改後的統計標示，以及「檢視並開始首次同步」需要手動確認。

依任務限制，本次**沒有執行**編譯、型別檢查或任何測試。合併前請執行：

```bash
cargo test -p savehub-core
cd client-desktop && npm ci && npm run build
cd src-tauri && cargo test
```
