# Android 自架遊戲清單介面

本文說明 Android 客戶端的自架遊戲清單（game catalog）操作方式、路徑映射邊界、投稿與審核流程、舊版伺服器相容行為，以及後續可執行環境的測試指引。

## 1. 對齊契約與產品決策

- 已確認決策：清單內建於自架 NAS 的 PostgreSQL 與 Go API server；由 NAS 管理者以本機指令匯入更新；使用者投稿一律預設 `pending`，由 NAS 管理員在本機審核（核准或駁回）。
- 契約基準：OpenAPI `game-catalog` tag 與 `docs/game-catalog-server.md`（基準 commit `682124836e4cea2a513ec9519f057fd0b56cb021`，已隨 `t3/game-catalog-server` 合入 `master`）。
- 種子與規則語義：`crates/savehub-core/src/catalog.rs` 與 `game-catalog.json`（基準 commit `565b1591eb44486ff31ed722f4fe1f5ec31df8c6`）。Android 內建備援種子放在 `client-android/app/src/main/assets/game-catalog.json`，與 server 種子逐位元組相同（SHA-256 `08f18debdc96cea9cc6afd87b19b0962bd79d5b0e8222edd0e41d13c85018180`）。
- 本文件涵蓋 Android 端自架遊戲清單實作；清單快取獨立存放在應用私有檔案，不依賴 Room schema 欄位。遊戲庫與清單套用頁共用同一個可持久讀寫的 SAF 選擇器，畫面會顯示授權結果。

## 2. 入口與畫面結構

登入並在遊戲庫首頁（未處於中斷還原狀態）時，點選「我的遊戲」列右側的「遊戲清單」按鈕開啟全螢幕 Dialog。頂部有四個篩選頁籤（原始碼已實作「依引擎建議」，驗收尚未執行）：

1. **依引擎建議**：掃描已授權 SAF 遊戲庫內的引擎標記與 Winlator／mtool 結構以建議存檔路徑（完整規則見 [Android 客戶端計劃](../plan/03-platforms/client-android.md#依引擎建議路徑)）。遊戲庫選路引導的「依引擎自動建議存檔位置」按鈕會直接開到此頁（標題顯示「依引擎建議路徑」），既有目標的「指定位置」瀏覽器另有針對單一目標的建議區塊。
2. **搜尋規則**：以名稱、別名、清單 ID（slug）或引擎搜尋，不分大小寫；排序採用與 Rust `Catalog::search` 相同的語義（完全相符 > 前綴 > 子字串 > 引擎相符），並可勾選只看含 `game_root` profile 的規則。搜尋範圍只有已核准內容，不會混入待審或已駁回投稿。
3. **我的投稿**：以狀態篩選（全部／待審／已核准／已駁回）查看本人投稿、管理員備註或駁回原因，並支援分頁與檢視完整 JSON。
4. **投稿新規則**：填寫 `CatalogGame` metadata 表單（也可在任一規則詳細頁按「以此規則為範本投稿新規則」帶入既有內容修改），先產生預覽再明確確認送出。

## 3. 清單來源、快取與舊伺服器相容

- 優先讀取本機檔案快取（`noBackupFilesDir/catalog-<server+userId sha256>.json`），不修改 Room schema，也不會跨伺服器或跨帳號共用快取。
- 背景以 `GET /game-catalog/entries?page=1&perPage=1` 讀取 NAS 全域 `revision`；只有當 revision 與同一台 NAS 先前快取**不同**（不以大小比較，因 NAS 從備份還原可能變小）或快取不存在時，才下載 `GET /game-catalog/bundle` 整份取代。
- 下載的清單與快取載入前都會通過嚴格驗證：拒絕未知欄位（對齊 Rust `deny_unknown_fields`）、`schemaVersion != 1`、`revision < 1`、超過 4 MiB、重複 ID，以及所有路徑、glob、來源 URL 與跨欄位限制。驗證失敗不會覆寫原本可用的快取。
- **舊版伺服器（404 / 405）**：顯示「相容模式」提示，回退到本機已驗證快取或內建種子清單。使用者仍可搜尋並套用這些本機規則，因為建立遊戲、同步目標與 SAF 綁定使用的都是既有 `/games`、`/games/{id}/sync-targets`、`/sync-targets/{id}`、`/sync-targets/{id}/binding` API。線上更新與投稿在相容模式下顯示伺服器尚未啟用清單功能，不影響手動同步。
- **離線或網路失敗**：沿用本機快取（或無快取時的內建種子），並明確顯示來源標示與離線訊息。
- 檢查更新一律用 `GET /game-catalog/bundle`，不傳 `platform=android`（server 對此會回 400），也不主動抓取 `sources[].url`；來源連結只在使用者點擊時交給系統瀏覽器開啟。

## 4. Winlator / mtool 路徑映射規則

清單內 `platforms` 只有 `windows` 與 `linux`（`Platform` enum 定義於 Rust，Android 不可在規則中擅加 `android` 值，否則會讓所有 Rust client 無法解析清單）。Android 端依以下規則處理：

1. **限定在 SAF 已授權遊戲庫內**：只使用使用者已授權（或當場授權）的 SAF 根目錄（`state.root`），所有錨點與目標位置都顯示為相對於該根目錄的相對路徑（例如 `MyGame/www/save`）。綁定 hint 沿用既有 `SAF/<relativePath>` 格式。
2. **`base = game_root` 可直接對應**：代表遊戲安裝根目錄，可在錨點區塊直接點選遊戲庫第一層遊戲資料夾，或瀏覽選擇任意子資料夾。若 profile 的 `anchorPath` 非空（安全相對路徑），會以 `<所選遊戲資料夾>/<anchorPath>` 作為錨點。
3. **其他 `base`（如 `user_profile`、`documents`、`app_data`、`proton_user`）不自動對應**：這些桌面環境基底在 Android 沒有固定位置。頁面會明確說明，並讓使用者自行指定 Winlator 共享磁碟／mtool 遊戲資料夾內實際存放存檔的相對位置。若使用者環境沒有可對應位置，可以不勾選或不套用該 profile。
4. **目標相對路徑可調整**：預覽中每個目標可修改相對於錨點的 `relativePath`（例如遊戲外掛改了存檔資料夾）。篩選 glob 依清單原值呈現並以正體中文說明。
5. **絕不轉送絕對路徑或檔案**：所有套用與投稿路徑都必須通過 `checkCatalogRelativePath`（拒絕開頭 `/`、反斜線、`..`、`.` 空片段、`~`、`$`、`%`、磁碟機路徑字元、`.savehub` 片段、控制字元等）。投稿只送 `CatalogGame` JSON metadata，不附任何檔案或本機 URI。
6. **直接綁定根目錄保護**：若目標完整相對路徑為空（會直接綁定整個 SAF 遊戲庫根目錄），列為阻擋原因，不允許直接套用。
7. **識別標記（markers）與唯讀統計**：預覽會在 IO 執行緒、且在主模型共用的 `operations` 鎖內唯讀檢查 marker 是否存在、目標路徑是否存在及類型（資料夾／檔案）是否相符，並估算符合 glob 的檔案數與大小（上限 5,000 個項目／2,000 個檔案／16 層深度；超過或遇 incomplete/virtual 項目會標示為部分估算）。不計算 hash、不修改任何檔案。缺少 marker 只顯示警示（對齊 Rust `preview_anchor`），不阻擋使用者確認非標準部署；但目標位置不存在、類型不符或有格式／重疊問題的目標必須修正或取消勾選才能確認。
8. **與「依引擎建議」分頁的分工**：第 3 點的「其他 `base` 不自動對應」規範的是「搜尋規則」預覽套用時的錨點選擇；「依引擎建議」則實際掃描已授權 SAF 內現存的 Winlator `drive_c`／Windows 基底或 mtool 目錄結構提出相對位置。兩者都必須由使用者預覽確認，且不自動連結（`linked = false`）或開始同步；目標瀏覽器對「遊戲根目錄且篩選規則不一致」的建議另有阻擋綁定保護。

## 5. 套用安全保證、重複項與部分失敗

按下最終「確認套用 N 個目標」前，必須完成位置檢查、遠端既有目標載入，並勾選確認核取方塊。確認勾選狀態由計畫檢查簽章（含 profile、錨點與各目標相對路徑）、遊戲歸屬、遊戲名稱與勾選集合鍵控，並在上述互動事件中同步重設；任何一項變更都會讓確認核取方塊自動失效，必須重新勾選才能套用。

- **預設排除 `.savehub/**` 與 Rust 一致**：Catalog 規則格式中的 `excludePatterns` 允許為 `[]`（內建種子皆為 `[]`），但 server 建立同步目標時只有省略該欄才會寫入預設排除 `[".savehub/**"]`，明確 POST／PUT 空陣列會清掉預設值。因此比照 Rust `1dde804` `with_savehub_exclude`，在 `planCatalogTargets` 產生計畫時即以 `withSavehubExclude` 補齊（保留原規則順序；若無不分 ASCII 大小寫同值的 `.savehub/**` 則附加於結尾），並在 `inspectCatalogTargets` 預覽統計、POST `create_target`、PUT `update_rules`（執行前雙重保險）與本機 Room DAO `Target` 寫入全部使用同一份補齊後清單，預覽畫面也直接顯示補齊後的排除規則。投稿用的 `CatalogGame` JSON 仍維持規則格式本身定義，不強行改寫 metadata。

- **不靜默覆寫**：遠端遊戲上已存在的 `key` 會標為「重複項」，自動取消勾選且不可勾選，完全不會呼叫其 `PUT /sync-targets/{id}` 或修改其綁定。套用執行前仍會再即時拉取一次 `GET /games/{id}/sync-targets` 預檢；若途中遇到 `409` 也歸類為「重複略過」，不覆寫內容。
- **同名遊戲不靜默合併**：預設選項為建立新遊戲，若帳號下已有同名遊戲會明確警示；使用者也可主動改選套用至某一款既有遊戲（只新增不存在的 `key`）。已封存的遊戲不列入選項，同名時會提示須先解封；套用前也會重新確認未被封存。
- **重疊保護**：與本機其他已綁定位置重疊（含大小寫與祖孫目錄關係）的目標會列為阻擋原因；勾選目標彼此之間也不允許重疊。
- **絕不自動連結或觸發同步**：每個綁定都明確以 `PUT /sync-targets/{id}/binding` 傳送 `"linked": false`。改綁前與 `Library.bind` 一樣先執行 `library.reconcilePendingUpload(gameId)` 協調未完成的上傳重送。套用完成後只刷新遊戲快取，結果頁清楚引導使用者回遊戲頁執行既有「掃描存檔 → 比對進度」首次連結流程；若本機為空目標則提醒選擇採用遠端，避免清空遠端。
- **部分失敗與不重刪回滾**：套用階段分成 `create_game`、`list_targets`、`create_target`、`update_rules`、`bind_target`。每個目標獨立歸類為：
  - 已建立並綁定（未連結）
  - 重複略過（未覆寫）
  - 失敗（附階段中文名稱、原因、已建立的伺服器 targetId）
  - 未執行（如建立遊戲失敗或 upload 協調未完成）
  若 `update_rules` 失敗，不會繼續綁定尚未正確設定篩選規則的目標。失敗時**不會自動刪除**已建立的遊戲或伺服器目標；結果頁提供「返回預覽調整路徑或重試」，重試時已完成建立的 key 會預檢為重複項自動略過，不會重複建立或覆寫。

## 6. 投稿預覽、待審提示與管理員審核

- 表單只允許選擇 `windows` / `linux` 平台標記，不會寫入 `android`。Proton runtime 會要求 `linux` + `proton_user` + `steamAppId`；跨欄位限制與 server `validateCatalogGame` 對齊。
- 按「檢查並產生投稿預覽」後，本地先執行完整驗證（`name`/`alias`/`engine`/`note` trim、slug 格式、文字安全與憑證標記拒絕、`https://` 且無 userinfo 的來源 URL、`YYYY-MM-DD` 日期、安全相對路徑、glob 子集與前綴重疊、256 KiB 上限）。預覽顯示正體中文摘要與實際將送出的完整 JSON（`engine`/`steamAppId`/`note` 為 null 時省略欄位；`includePatterns` 省略或表單留空時明確帶 `["**/*"]`；絕不含 `status` 或任何未知欄位）。
- 預覽後若再改表單，會提示「表單已修改」並禁止送出，直到重新產生預覽。使用者須勾選確認無絕對路徑與敏感資訊後才能送出。
- `POST /game-catalog/submissions` 的 body 直接是 `CatalogGame` JSON（無外層包裝），由沿用同一個 `Api` 實例與同一序列鎖執行（不會另建 `Api` 造成 refresh token 輪換競爭）。
- 錯誤處理：`409 game_catalog_duplicate_submission` 顯示重複投稿說明並提供「前往我的投稿」按鈕；`429 rate_limited` 顯示每小時 60 筆上限提示；`400 validation_error` 顯示伺服器錯誤並保留預覽。
- App 完全沒有呼叫任何 HTTP 審核、核准、駁回或匯入端點，畫面亦明確說明審核由 NAS 管理員在本機執行。管理員操作方式（供參考）：

```bash
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog list
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog show <submissionId>
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog approve <submissionId> --note "已確認"
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog reject <submissionId> --reason "包含個人絕對路徑"
docker compose -f deploy/compose.yaml exec -T savehub-api savehub-api catalog import - < my-catalog.json
```

## 7. 程式結構與整合點

| 檔案 | 內容 |
| --- | --- |
| `client-android/app/src/main/java/io/savehub/android/GameCatalog.kt` | 資料模型、嚴格 JSON 解析與 camelCase 序列化、server/Rust 對齊驗證、搜尋排序、路徑與 glob 工具、正體中文標籤 |
| `client-android/app/src/main/java/io/savehub/android/GameCatalogDraft.kt` | 投稿表單草稿模型、`build()` 驗證與大小檢查、範本帶入 |
| `client-android/app/src/main/java/io/savehub/android/GameCatalogPlan.kt` | 純 Kotlin 套用規劃、重複與重疊判定、部分失敗結果型別 |
| `client-android/app/src/main/java/io/savehub/android/GameCatalogRepository.kt` | `CatalogRemote`（一般使用者 HTTP API）、檔案快取、種子載入、舊版降級、SAF 唯讀檢查、套用執行器 |
| `client-android/app/src/main/java/io/savehub/android/GameCatalogScreen.kt` | 自架清單 Compose UI（搜尋、預覽套用、結果、投稿、我的投稿） |
| `client-android/app/src/main/assets/game-catalog.json` | 與 `565b159` 種子相同的內建備援 JSON |
| `client-android/app/src/test/java/io/savehub/android/GameCatalogTest.kt` | 純 JVM 回歸測試原始碼（不依賴 Robolectric） |

既有檔案的整合點：

- `SaveHubModel.kt`：透過 `internal suspend fun <T> catalogSession(...)` 提供共用 `Api`（避免 refresh token 重複輪換）、`Library` 與 `applicationContext`，並沿用 `operations` Mutex 與 `dao.pending()` 還原鎖檢查。
- `MainActivity.kt`：在 `Games` 畫面以 `catalogOpen` 狀態與「遊戲清單」`TextButton` 開啟 `GameCatalogScreen`。
- `build.gradle.kts`：單元測試依賴 `org.json:json:20240303` 與 JUnit 4；清單快取不佔用 Room entity 或資料庫遷移。

## 8. 驗證狀態與後續測試指引（尚未執行）

本次依任務限制**只做靜態閱讀與編寫，未執行編譯、Gradle build、任何測試、lint 或 OpenAPI 驗證器**。

在允許建置與測試的環境中，建議至少執行：

```bash
cd client-android
./gradlew :app:compileDebugKotlin :app:testDebugUnitTest
```

單元測試 `GameCatalogTest` 涵蓋：內建種子載入與 MV／MZ 規則正確性、別名搜尋排序、各層未知欄位拒絕、`android` 平台值拒絕、絕對路徑／`..`／`~`／環境變數路徑拒絕、glob 子集、別名重複、非 https 與含帳密 URL、憑證標記、目標前綴重疊、預設值與 round-trip、`fromJson`／投稿 JSON 不含 `status` 或 `android`、草稿驗證與大小上限、純規劃器對重複 key／既有綁定重疊／根目錄空路徑的阻擋、缺 marker 僅警示、同名遊戲不自動合併、`CatalogApplyResult` 各類結果分類，以及 `withSavehubExclude` 補齊預設排除（含 ASCII 大小寫邊界）與種子 `excludePatterns: []` 在計畫中的補齊結果。

裝置／模擬器手動驗收建議：
1. 搭配已合入 `t3/game-catalog-server` 的 NAS server 啟動後，確認全新安裝即可搜尋到 7 筆種子規則，搜尋 `RPGMV`、`RPGMZ`、`VX Ace` 可正確找到對應規則。
2. 選擇 `game_root` profile，選擇含 `www/save/*.rpgsave` 的 MV 遊戲目錄，預覽顯示正確檔案數後套用；確認結果頁與遊戲頁該目標保持未連結，且按「掃描存檔」「比對進度」才進入首次連結選擇。
3. 在相同遊戲再次套用相同 profile，確認已存在的 `save` key 顯示為重複略過，原有 patterns 與位置完全未變。
4. 故意讓其中一個目標的 SAF 位置在預檢後不存在（或與其他綁定重疊），確認部分失敗與重複項在結果頁分開列出，且已建立的項目未被刪除。
5. 用舊版 NAS 映像檔（無 `/game-catalog/*` 路由）登入，確認出現相容模式提示，仍可用內建種子預覽與套用，手動同步不受影響。
6. 投稿一筆新規則，確認預覽 JSON 與待審提示正確；送出後「我的投稿」顯示 `pending`；重複送出同 slug 出現 409 提示。由管理員在 NAS 本機 `approve` 後，按「從 NAS 更新已核准清單」可搜尋到該規則；`reject` 後投稿列表顯示駁回原因且不進入搜尋。
