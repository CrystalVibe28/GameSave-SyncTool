# 公共遊戲清單、存檔路徑偵測與規則建議（Rust Core）

本文說明 `savehub-core` 新增的 `catalog`、`detection`、`confirmation` 三個模組，以及後續 GUI / CLI 與自架伺服器清單代理串接時的介面與限制。

依 2026-12-27 正式決策，公共遊戲清單採**「自架伺服器內建清單，可匯入更新，由 NAS 管理員審核」**模式：不使用外部公共查詢服務，種子資料隨專案內建；匯入檔先由 NAS 管理員審核，批准後才提供給一般客戶端。本 crate 的種子資料與偵測本身完全自給自足，沒有任何外部查詢或網路依賴。

## 1. 範圍與安全邊界

- 遵循 ADR-005 的原始精神擴充後期 Phase 5：自選同步目標仍是基礎，清單與自動偵測只提供**建議**，不取代使用者選擇。
- **不會自動綁定**：`detect`、`preview_anchor`、`confirm` 全部是純記憶體或唯讀檔案系統操作；即使呼叫 `ConfirmedPlan::apply`，也只在使用者明確確認後才由 UI / CLI 主動呼叫。
- **不改寫遊戲檔**：整個流程不建立、改名、覆寫或刪除任何遊戲存檔；`apply` 也不會觸發上傳、下載或 `sync`。
- **保留首次連結確認**：`apply` 建立的目標沿用 server 預設 `linked = false`，必須由使用者再走既有「首次連結方向選擇與預覽」流程後才會同步。
- **平台範圍**：Rust core 支援 `windows` 與 `linux`（含 Linux Steam Proton prefix）。依 ADR-002、ADR-006 與 `plan/03-platforms/shared-client-core.md`，Android 以 Kotlin + SAF 獨立實作，本階段不提供 Android 原生遊戲路徑，也不導入 UniFFI。
- **無外部查詢依賴**：`detect` / `preview_anchor` 只讀取本機檔案系統與 `DetectionContext` 給定的環境路徑；`sources[].url` 只是給 UI 顯示的出處文字，Rust core **絕不**自動請求這些 URL。
- **不在本次範圍**：自架伺服器清單資料表、管理員匯入／審核 API、`GET /catalog` 端點與 `api.rs` client 方法、Android Kotlin 清單解析、GUI / CLI / Tauri command 串接。第 7 節列出已核對現有 server 程式碼後的 schema 對齊規格。

## 2. 版本化資料格式與驗證

### 檔案與載入入口

- 內建資料：`crates/savehub-core/data/game-catalog.json`（透過 `include_str!` 內嵌進 crate）。
- `Catalog::builtin() -> Result<&'static Catalog>`：內建清單，執行緒安全共享並只驗證一次（`OnceLock`）。
- `Catalog::from_json_str(text: &str) -> Result<Catalog>`：從 JSON 字串載入（適合未來 API 回應或測試）。
- `Catalog::from_path(path) -> Result<Catalog>`：從本機 JSON 檔案載入（先檢查檔案大小再讀取）。

### 版本與大小限制

- `schemaVersion`：目前固定為 `1`（`CATALOG_SCHEMA_VERSION`），不相符直接拒絕，不做靜默降級。
- `revision`：單調遞增整數，必須 `> 0`。未來下載新版清單時應比較 `revision` 後再取代本機快取；舊 revision 不應覆蓋新快取。
- JSON 大小上限：`MAX_CATALOG_BYTES` = 4 MiB。
- 所有結構皆 `#[serde(deny_unknown_fields)]`：拼錯欄位名或塞入未支援欄位會在反序列化階段失敗。
- 建議呼叫端在建構自訂 `Catalog` struct 後，使用 `Detector::new(&catalog)`（內部呼叫 `catalog.validate()?`）或直接呼叫 `catalog.validate()?`，因為 serde 反序列化本身不執行跨欄位業務驗證。

### 結構概覽（JSON camelCase）

```text
Catalog
  schemaVersion: u32 (= 1)
  revision: u64 (> 0)
  games: [CatalogGame]

CatalogGame
  id: slug                     例如 "rpg-maker-mv"、"cyberpunk-2077"，全清單唯一
  name: string (1..=128)       遊戲或引擎名稱
  aliases: [string] (<=32)     不分大小寫搜尋，同一遊戲內不可重複（含與 name 相同）
  engine?: string (1..=64)
  kind: "game" | "engine"      engine 類別以遊戲資料夾名稱作為建議遊戲名
  steamAppId?: u32 (> 0)       Proton profile 必填
  sources: [SourceReference]   1..=16 筆，https:// 網址、標題、kind、verifiedAt (YYYY-MM-DD)
  profiles: [RuleProfile]      1..=16 個，id 在遊戲內唯一

RuleProfile
  id: slug
  platforms: ["windows" | "linux"]  不可重複、不可為空
  runtime: "native" | "proton"      預設 native；proton 僅允許 Linux + proton_user 且有 steamAppId
  base: user_profile | documents | app_data | local_app_data | home | xdg_data_home | game_root | proton_user
  anchorPath: string           相對於 base 的相對路徑（POSIX / 分隔），空字串代表 base 本身
  markers: [string]            相對於 anchor 的識別檔/目錄；自動偵測必須全部存在
  installDirNames: [string]     選填；僅 game_root 可用，對應 steamapps/common/<name>
  targets: [TargetTemplate]    1..=32 個，key 唯一且同 profile 內本機相對位置不得互相重疊
  note?: string (1..=512)      顯示給使用者的限制或注意事項

TargetTemplate
  key: string                  ^[a-z0-9][a-z0-9_-]{0,63}$，與 server 契約相同
  kind: "directory" | "file"    沿用 scanner::Kind
  relativePath: string         相對於 anchor；空字串僅允許 directory
  includePatterns: [string]    不可為空（避免空陣列在 server/scanner 語意中等於全部涵蓋）
  excludePatterns: [string]    預設 []
```

### glob 與路徑驗證規則

- `includePatterns` / `excludePatterns` 各最多 100 筆，每筆 1..=256 字元、不含控制字元、非純空白，符合 server `checkPatterns` 與 OpenAPI 限制。
- 實際呼叫既有 `scanner::Rules::new` 編譯 `GlobSet`（不分大小寫、`*` 不跨 `/`、`.savehub` 永遠排除）。
- **對齊最新 server `portableGlob` / OpenAPI `GlobPattern`**：每段最多一個 `*`，`**` 只能用於開頭 `**/` 或結尾 `/**`，不支援 `?`、`[]`、`{}` 與反斜線；另外禁止開頭 `./` 與 `..` 片段。所有 catalog 與 `ConfirmationDraft` patterns 都必須通過此檢查，因此 `ConfirmedPlan::apply` 新建目標後呼叫 `api.update_target` 時不會觸發 server 的 `validation_error`，也不依賴舊規則豁免（與 `fix/server-snapshot-integrity` 合入後的 server 規則一致）。
- 若使用者想同步整個資料夾，必須明確使用 `["**/*"]`，不允許用空 `includePatterns` 隱含全選。
- `anchorPath`、`relativePath` 與 `markers` 拒絕絕對路徑、反斜線、`.`、`..`、空片段、Windows 不合法字元與 `.savehub` 片段。

## 3. 內建資料與公開來源

內建 7 筆資料只記錄「路徑、副檔名、存檔組成」等事實性規則與必要名稱，不複製 wiki 或官方支援頁面內文；遊戲名稱與商標權屬各權利人。來源與查證日期直接存放在每筆 `sources`（`verifiedAt = 2026-12-27`），UI 應提供「查看資料來源」入口。

| ID | 類別 | 涵蓋平台 / 環境 | 建議目標與 patterns | 主要公開來源 |
| --- | --- | --- | --- | --- |
| `rpg-maker-mv` | engine | Windows / Linux 遊戲目錄 | `www/save`，`*.rpgsave`；marker `www/js/rpg_core.js` | MV 核心腳本 `StorageManager`、根 `package.json` `main = www/index.html`、官方 RPG Maker 論壇 MV 辨識說明 |
| `rpg-maker-mz` | engine | Windows / Linux 遊戲目錄 | `save`，`*.rmmzsave`；marker `js/rmmz_core.js` | MZ 核心腳本 `StorageManager`（`fileDirectoryPath`、`filePath`、`_` 備份）、根 `package.json` `main = index.html` |
| `rpg-maker-vx-ace` | engine | Windows / Linux 遊戲目錄 | 遊戲根目錄，只含 `Save*.rvdata2`；marker `Data/System.rvdata2` | 公開 RGSS3 教學與計劃文件初始 helper |
| `cyberpunk-2077` | game | Windows 原生；Linux Proton（App ID 1091500） | `%USERPROFILE%/Saved Games/CD Projekt Red/Cyberpunk 2077`（或 Proton `steamuser` 對應路徑），`**/*` | CD PROJEKT RED 官方技術支援頁、Steam 商店頁、Valve Proton 原始碼 |
| `the-witcher-3` | game | Windows 原生；Linux Proton（App ID 292030） | `Documents/The Witcher 3/gamesaves`，`*.sav`、`*.png`、`*.json` | CD PROJEKT RED 官方支援頁（明載路徑與三種副檔名）、Steam 商店頁、Valve Proton 原始碼 |
| `factorio` | game | Windows 原生、Linux 原生、Linux Flatpak Steam（App ID 427520） | `%APPDATA%/Factorio/saves`、`~/.factorio/saves` 等，只含 `*.zip` | Factorio 官方 Wiki `Application directory`（含 Flatpak 前綴說明）、Steam 商店頁 |
| `terraria` | game | Windows 原生、Linux 原生（App ID 105600） | 同一 anchor 拆成 `players`（`Players` 下 `*.plr`）與 `worlds`（`Worlds` 下 `*.wld`） | Terraria 官方 Wiki `World`、`Character`、伺服器指南；Linux `Players` 由 PCGamingWiki 交叉核對（來源標為 `community_reference`） |

### 重要更正：RPG Maker MZ 與計劃早期 helper 的差異

計劃早期在 `game-detection-rules.md` 寫「MV / MZ：`www/save`、`*.rpgsave`」。核對公開核心腳本後確認：

- MV 根 `package.json` 的 `main` 是 `www/index.html`，`StorageManager.localFileDirectoryPath()` 取 `process.mainModule.filename` 所在目錄加 `save/`，故為 `www/save/`，副檔名 `.rpgsave`。
- MZ 桌面版根 `package.json` 的 `main` 是 `index.html`，腳本同樣加 `save/`，故實際位置是遊戲根目錄下的 `save/`，副檔名為 `.rmmzsave`（例如 `config.rmmzsave`、`file1.rmmzsave`）。
- MZ 寫入本地檔案時會先把舊檔改名為 `<檔名>_` 備份，若中斷可能殘留 `file1.rmmzsave_`。include 只寫 `*.rmmzsave` 時自然不會納入這些 `_` 暫時檔。

因此本清單把 MZ 修正為 `save` + `*.rmmzsave`，並同步更新計劃文件的 helper 描述。

### 刻意不收入的路徑

- **Steam Cloud `userdata/<userID>/<appid>/remote`**：含帳號 ID 且與 Steam Cloud 同步機制耦合，自動建議容易誤抓其他帳號或繞過 Proton / 本地路徑。文件與 profile `note` 提醒使用者 Steam Cloud 可能同時作用。
- **自訂存檔根目錄**：例如 Factorio `config-path.cfg` / `config.ini` 自訂 `write-data`、Terraria 自訂 `worldpath`、非 Steam 的 Wine / Lutris prefix。這些由使用者透過「搜尋遊戲 → 選擇本機位置預覽」指定。
- **網頁版 RPG Maker MV / MZ**：存檔在瀏覽器 `localStorage` / IndexedDB，不是磁碟上的 `*.rpgsave` 或 `*.rmmzsave`，無法以檔案目標同步。

## 4. Rust API 與使用流程

模組已從 `lib.rs` 公開：

```rust
use savehub_core::catalog::{Catalog, Platform};
use savehub_core::confirmation::{ConfirmationDraft, ConfirmedPlan};
use savehub_core::detection::{Detector, DetectionContext, local_existing_bindings};
```

### 4.1 清單搜尋

- `catalog.search(query: &str) -> Vec<&CatalogGame>`：
  - 空白字串回傳全部項目（維持檔案順序）。
  - 非空白依「完全相符 > 前綴 > 子字串 > 引擎名稱相符」排序，再依名稱與 ID 穩定排序。
  - 比對欄位：`name`、`id`、`aliases`，低分比對 `engine`。大小寫不敏感。

### 4.2 自動偵測

1. 建立 `DetectionContext`：
   - `DetectionContext::for_platform(Platform::Windows / Linux)`（或 `Default::default()` 取目前編譯平台）。
   - 預設從環境變數讀取 `USERPROFILE`、`APPDATA`、`LOCALAPPDATA`、`HOME`（僅接受絕對路徑；空字串視為未設定），並推導 `Documents`、Linux `XDG_DATA_HOME`（預設 `$HOME/.local/share`）。
   - Linux 預設 Steam roots：`~/.local/share/Steam`、`~/.steam/steam`、`~/.var/app/com.valvesoftware.Steam/.local/share/Steam`。
   - `steam_roots` 代表含有 `steamapps` 的 Steam 根目錄；偵測時會讀取其中的 `steamapps/libraryfolders.vdf` 與 `config/libraryfolders.vdf`（上限 2 MiB，只擷取 `"path"` 鍵值對並支援 `\\` 與 `\"` 轉義），自動找出次要 Steam 遊戲庫內的 Proton `compatdata`。
   - **明確指定額外搜尋範圍**：
     - `game_roots`：每一項直接被當成遊戲根目錄檢查（適合檔案選擇器選了某一款遊戲資料夾）。若不存在或不是資料夾會在 `report.warnings` 列出。
     - `library_roots`：只掃描其**第一層子目錄**作為遊戲根目錄候選（適合使用者的 `D:\Games` 或 `/mnt/games`），不會遞迴掃描整個硬碟，也不跟隨 symlink 子目錄（超過 4096 個子目錄會截斷並警告）。`base = game_root` 的 profile 也會自動對各 Steam 遊戲庫的 `steamapps/common` 第一層做同樣掃描（因此 Steam 上的 MV / MZ 遊戲不需手動加入 `library_roots` 即可被發現）。
     - `include_proton`：Linux 預設 `true`，設 `false` 可只找原生路徑。
2. 讀取目前本機綁定作為重疊依據：
   - `let existing = local_existing_bindings(&engine.store)?;`
   - 或直接從 UI 已知的 `(game_id, target_id, path, kind)` 組成 `Vec<ExistingBinding>`。
3. 執行：
   - `let detector = Detector::new(catalog)?;`
   - `let report = detector.detect(&context, &existing);`
4. 安全檢查細節：
   - anchor 必須是實際存在的資料夾，且 `fs::canonicalize` 後仍在該已授權 base 的 canonical 路徑之內（避免 anchor 內的 symlink 跳出授權根目錄）。
   - `markers` 逐段以 `symlink_metadata` 檢查，任一層是 symlink 即不採信。
   - 回傳的 `anchor` / `local_path` 保留使用者友善的非 `\\?\` verbatim 路徑；canonical 路徑只用於去重與 containment 檢查。
5. 每個 `GameSuggestion` 對應一個「catalog 項目 + profile + 實際 anchor」：
   - 若使用者電腦同時有 Windows 原生路徑與 Linux Proton 路徑（跨機或模擬環境），或有多個相同引擎的遊戲資料夾，會各自成為獨立建議。UI 應讓使用者選擇要建立哪一個，而不是盲目全部合併。
   - `targets` 內 `available` 代表目前符合 `Engine::check_path` 的位置條件（加上 server `localPathHint` 最長 1024 字元限制）。
   - `selected` 預設為 `available && overlap_paths.is_empty()`。不可用的目標仍會列出並附原因，方便使用者改路徑後再勾選。
   - `matched_files` / `matched_bytes` 是唯讀估算：不 hash 檔案、不存檔名清單、跳過 symlink 與 `.savehub`，最多檢視 50,000 個目錄項目、計入 20,000 個匹配檔案與 16 層深度；超出或讀取失敗會設 `scan_truncated = true` 並在 `warnings` 說明。
   - `overlap_paths` 列出與目前 `existing` 綁定重疊（含祖孫目錄、大小寫折疊後比較，規則同 `Engine::check_path`）的路徑。

### 4.3 搜尋後手動選擇位置預覽

當自動偵測找不到（例如自訂 Wine prefix、自訂存檔目錄或路徑還沒建立），使用者可依名稱搜尋：

1. `let hits = catalog.search(&query);`
2. 使用者選擇 `CatalogGame` 與其 `profiles` 中的一個 `RuleProfile`。
3. 使用者透過系統資料夾選擇器選出 **anchor 目錄**：
   - 對 `anchorPath` 非空的 profile（例如 Cyberpunk），anchor 是該存檔資料夾本身。
   - 對 `anchorPath == ""` 且 `base == game_root` 的 profile（例如 MV / MZ / VX Ace），anchor 是遊戲根目錄。
4. 呼叫：

```rust
let suggestion = detector.preview_anchor(
    &game.id,
    &profile.id,
    context.platform, // 必須是 profile.platforms 允許的平台
    selected_anchor_dir,
    &existing,
)?;
```

- `preview_anchor` 允許 `missing_markers` 非空，只在每個目標的 `warnings` 標示缺少識別標記，仍計算實際路徑可用性與檔案統計。這讓使用者能處理非標準部署，同時看到明確警示。

### 4.4 草稿編輯、檢查與確認

`ConfirmationDraft::from_suggestion(&suggestion)` 建立可編輯草稿：

- `draft.game_name`：預設為 `suggested_name`（商業遊戲為清單名稱，引擎 helper 預設為遊戲根目錄名稱）；長度限制 1..=128 字元且不可含控制字元（與 server `readGameName` 相同上限）。
- `draft.set_target_selected(key, bool)?`：勾選或取消某個目標。
- `draft.update_target(key, local_path, include, exclude)?`：立即驗證 glob 語法與限制並更新路徑、patterns；`update_target` 不因目前路徑不存在而拒絕編輯（方便使用者先貼路徑或建立資料夾），路徑存在性由 `inspect` 與 `confirm` 檢查。
- `draft.inspect(&existing) -> Vec<TargetInspection>`：提供 UI 即時顯示每列是否可用、重疊路徑與錯誤訊息。
- `draft.confirm(&existing) -> Result<ConfirmedPlan>`：
  - 只把 `selected == true` 的目標放進計劃；未勾選的目標即使路徑不存在或 patterns 尚未修好也不影響確認。
  - 至少需勾選 1 個目標（最多 32 個）；所有勾選目標重新通過 key、patterns、路徑型態、絕對路徑、彼此不重疊、與 `existing` 不重疊檢查。
  - 回傳的 `ConfirmedPlan` 只實作 `Serialize`（不開放反序列化），欄位私有並附 SHA-256 `plan_token()`；`verify()` 會重算 token，防止計劃在傳遞或儲存後被竄改卻直接套用。

### 4.5 明確套用（使用者按下最終「建立並套用」按鈕後）

`ConfirmedPlan::apply(&self, engine: &Engine, existing_game_id: Option<&str>)`：

- `existing_game_id = None`：以 `game_name` 建立新遊戲，再加入所有確認目標。
- `existing_game_id = Some(id)`：加入既有的遊戲；先檢查本機 `engine.store.game(id)` 沒有未解決衝突、未確認上傳或待復原 journal（與 `Engine::configure` 一致），再呼叫 `api.targets(id)` 做 preflight，只要有任一 `key` 已存在就整批拒絕（在任何建立動作之前），不會自動覆寫既有目標或 patterns。也不會自動刪除或替換既有綁定。
- 會在背景使用 `engine.api` 與 `engine.bind`，因此**必須**與其他同步/設定操作一樣放在背景 worker 執行（例如 Tauri 的 blocking command helper），不要直接在 UI async runtime 執行緒上阻塞。

#### 為什麼 `apply` 不用單一 `engine.add_target`？

現有 `Engine::add_target` 只呼叫 `api.create_target`（server 預設 `include = ["**/*"]`、`exclude = [".savehub/**"]`）並立即綁定，沒有設定自訂 patterns；單獨呼叫 `engine.update_target` 也只改 server 端 patterns，本機 `game_paths.target` 快取未必立即更新。

`ConfirmedPlan::apply` 對每個目標的順序是：

1. `api.create_target(game_id, key, kind)`：先建立尚未在本機綁定的遠端目標。
2. `api.update_target(target_id, include, exclude)`：取得已套用正確 patterns 的 `SyncTarget`。
3. `engine.bind(game_id, &configured, path_str)`：在 Engine 的設定鎖、路徑重疊檢查與本地 store 寫入中，使用正確的 `SyncTarget` 設定綁定本機路徑；server 端 `linked` 維持 `false`。

由於新目標在第 3 步前沒有本機路徑綁定、且 server 端 `linked = false`，中途背景輪詢或同步都不會把這個目標當成已連結目標上傳或下載。

#### 首次連結與 UI 狀態更新（必接）

- `ApplyReport.requires_first_link_confirmation` 固定為 `true`。呼叫端在 `apply` 成功後應：
  1. 重新取得遠端遊戲清單與目標（例如 `api.games()` 或觸發現有輪詢），更新 Tauri `app.remote` 或 CLI 顯示快取。`apply` 不會自動更新 UI 的 remote 記憶體清單。
  2. 帶使用者進入既有的首次連結預覽（`Engine` 既有的首次連結比較、方向選擇流程）。在完成該步驟前不得把目標標為 `linked = true`，也不應直接呼叫 `sync` 期待上傳。
- 若目標位置本來就是空目錄或 0 個匹配檔案，確認後仍然成立，但 UI 應清楚提示首次連結時若遠端有檔案要選「下載/採用遠端」，避免以空目錄刪除遠端檔案；既有 server 的 `empty_target_unconfirmed` 保護仍會在同步階段生效。

#### `ApplyError` 與部分完成處理

`apply` 在預檢或中途失敗時回傳 `Err(ApplyError)`：

- `stage`：`validate` / `list_existing_targets` / `create_game` / `create_target` / `update_rules` / `bind_target`。
- `game_id: Option<String>`：建立後的遊戲 ID；若 `create_game` 本身失敗則為 `None`。
- `created_game: bool`：這次呼叫是否新建了遊戲（供 UI 顯示「新遊戲已建立，但部分目標未完成」）。
- `applied: Vec<AppliedTarget>`：已完整建立並在本機綁定成功的目標。
- `created_target_ids: Vec<String>`：這次在 server 上已建立的 target ID（包含已建立但規則更新或綁定失敗的目標）。
- `failed_target: Option<FailedTarget>`：失敗當下的 `key`、`local_path`、`remote_target_id`（`create_target` 失敗時為 `None`）。
- `pending: Vec<String>`：尚未完整套用的 `key`（包含失敗當下那一項）。
- `source: Error`：原始錯誤。

為了安全，**`apply` 不會在失敗時自動刪除已建立的遊戲或遠端目標**。呼叫端應重新載入 `api.targets(game_id)` 與本機 `store.paths(game_id)` 顯示目前真實狀態，讓使用者決定要補綁（例如針對 `remote_target_id` 呼叫 `engine.bind`）或手動刪除未使用的遠端目標後重試。特別注意 `bind_target` 階段若 `engine.bind` 回傳錯誤，有可能是遠端 `api.bind` 已成功但本機 store 寫入失敗，因此重試前務必重新讀取目標與本機綁定狀態。

## 5. 後續代理串接清單

### Windows Tauri GUI（後續代理）

1. 在 Tauri command 層包裝三組唯讀操作（或回傳給前端 JS）：
   - `catalog_search(query) -> Vec<CatalogGame>`（`CatalogGame` 已實作 `Serialize`，也可只回傳 UI 需要的摘要）。
   - `catalog_detect(context_overrides) -> DetectionReport` 與 `catalog_preview(game_id, profile_id, anchor) -> GameSuggestion`。
   - 若 context 由 Rust 持有，不必把使用者完整環境變數暴露給前端；只接收使用者挑選的 `library_roots` / `game_roots` / 手動 anchor 即可。
2. 草稿 `ConfirmationDraft` 可由前端持有並在每次編輯後傳回 Rust 呼叫 `inspect` / `confirm`；`ConfirmedPlan` 可序列化成 camelCase JSON 傳到前端，或更建議存放在 Rust state（`Mutex<Option<ConfirmedPlan>>`）避免前端改動。
3. 最終「確認建立並綁定」Tauri command 內：
   - 從 state 取出 `ConfirmedPlan`（用完即清或明確要求重新產生，避免重複點擊建立多個遊戲；`apply` 對既有遊戲有 key 檢查，但對 `NewGame` 重複點擊仍會建立新遊戲，UI 需在執行期間鎖住按鈕）。
   - 以 `blocking` worker 呼叫 `plan.apply(&engine, existing_game_id)`。
   - 成功後刷新 `app.remote.games` 快取與 UI 遊戲列表，接著開啟首次連結預覽畫面。
4. 顯示 `sources` 連結（使用者點擊才開瀏覽器，背景不自動抓取）、`note`、`warnings` 與 `requires_first_link_confirmation`，並提供「重設為內建清單 / 重新拉取自架伺服器已批准清單」選項。

### Linux CLI（後續代理）

1. `catalog search <關鍵字>`：顯示名稱、別名、引擎與平台。
2. `catalog detect`：顯示 `DetectionReport`，預設只列出計劃摘要，不寫任何設定。
3. `catalog suggest <catalog_id> --anchor <path>`：呼叫 `preview_anchor` 印出目標與 patterns。
4. 明確互動或加 `--confirm` 旗標才產生 `ConfirmationDraft` 並 `confirm`；真正建立與綁定需要另一個明確旗標（例如 `--apply`），不可在 `detect` 預設執行。完成後提示使用者執行既有首次連結流程。

### 自架伺服器清單與客戶端快取（Phase 5 後續）

- 伺服器維護全伺服器共用的「已批准清單」，不是每個 `user_id` 一份清單；一般登入裝置可讀取生效清單，只有 NAS 管理員可匯入、批准或拒絕。
- `revision` 由伺服器在批准時統一核發並保持單調遞增，不信任匯入檔自帶的 `revision`（原值另存 `upstream_revision` 供稽核）。
- 客戶端取得 `Catalog` JSON 後必須經 `Catalog::from_json_str`（或 `from_path`）驗證通過才採用；驗證失敗、網路失敗或 `schemaVersion` 不相容時，保留最後一次已驗證的本機快取或內建 `Catalog::builtin()`，絕不因清單拉取失敗阻擋手動同步。

### Android Kotlin（後續如需套用）

- 依 ADR-002 / ADR-006，Android 不直接呼叫 Rust core；若未來要在 Winlator / mtool 本地遊戲庫提示存檔位置，應由 Kotlin 解析相同 JSON（只支援 SAF 已授權根目錄內的相對路徑），並維持相同的「建議 → 使用者確認 → 手動同步」語意。商業 Windows 遊戲的 `Saved Games` / `Documents` 路徑不應直接套用到 Android 一般目錄。

## 6. 已知限制與驗證狀態

- 已撰寫單元測試原始碼（`catalog.rs`、`detection.rs`、`confirmation.rs` 的 `#[cfg(test)] mod tests`），涵蓋內建資料驗證、版本/未知欄位/危險路徑拒絕、搜尋排序、MV/MZ/VX Ace 過濾規則、VDF 次要 Steam 庫 Proton 路徑、symlink 不跟隨、重疊阻擋、計劃竄改偵測與既有 key 不覆寫。
- 本次工作依限制**未執行編譯、`cargo test`、lint 或任何測試**；後續可執行環境的代理需先跑 `cargo test -p savehub-core`，再串接 UI。

## 7. 自架伺服器清單 schema 與審核流程對齊

以下已實際檢視 `server/internal/server/migrations/0001_init.sql`、`server/internal/server/server.go` 與 `server/go.mod`，供實作伺服器清單的代理直接對齊。**本次未修改任何 `server/` 檔案。**

### 7.1 現有 server 狀態與必須補上的基礎

1. **目前 `users` 沒有管理員欄位**：`users` 只有 `id uuid PK`、`username`、`password_hash`、`created_at`，所有資源 API 都按 `r.user_id` 隔離。
   - 要落實「NAS 管理員審核」，需在 migration 新增 `users.is_admin boolean NOT NULL DEFAULT false`。
   - 由既有本機指令 `savehub-api user create`（ADR-017）建立的第一個帳號預設設為 `is_admin = true`；後續管理員權限也只能由 NAS 本機 CLI（或現有管理員明確授權流程）指派，不得開放一般登入 API 自我提升。
   - `users` migration 與 `0001_init.sql` 的一致性請依 server 既有 migration 機制處理。
2. **清單是伺服器全域資源，不是 `user_id` 私有資源**：清單表不可加上 `user_id` 過濾；一般已登入裝置讀取同一份已批准清單。`imported_by` / `reviewed_by` 只用於稽核記錄。
3. **種子 migration 時使用者可能尚未建立**：第一個帳號是安裝後由 NAS 本機指令建立，因此種子列的 `imported_by` 不可強制 `NOT NULL REFERENCES users(id)`；系統種子用 `imported_by = NULL` 搭配 `origin = 'seed'` 表示。
4. **Go `//go:embed` 不能引用套件外的 `../` 路徑**：種子正本在 `crates/savehub-core/data/game-catalog.json`。伺服器代理需將種子複製到 `server` 模組內的套件目錄再 `go:embed`（例如 `server/internal/catalog/seed/game-catalog.json`），並加一致性檢查或明確同步流程；不要從伺服器檔案系統執行期相對路徑讀取，也不要依賴容器內額外掛載。
   - Rust 端另已公開 `catalog::BUILTIN_CATALOG_JSON: &str`，與 `Catalog::builtin()` 使用完全相同的原始 JSON，方便工具或測試直接取出種子文字。
5. **離線與安全邊界**：
   - 匯入就是上傳一份離線 JSON，**不需要也不應在匯入或審核時存取外網**。Go 後端禁止對 `sources[].url` 發出 HTTP 請求（避免 SSRF、內網探測與外部追蹤），只把 URL 當字串驗證格式後保存。
   - 客戶端偵測完全不依賴伺服器連線；只有「取得已批准清單」是選擇性的背景更新，失敗時 fallback 本機已驗證快取或 `Catalog::builtin()`。

### 7.2 建議資料表結構

```sql
-- users 需另外加入：
-- ALTER TABLE users ADD COLUMN is_admin boolean NOT NULL DEFAULT false;

CREATE TABLE game_catalog_versions (
    id               uuid PRIMARY KEY DEFAULT uuidv7(),
    origin           text NOT NULL CHECK (origin IN ('seed', 'import')),
    schema_version   integer NOT NULL CHECK (schema_version = 1),
    revision         bigint CHECK (revision > 0),          -- 批准時才核發；pending / rejected 為 NULL
    upstream_revision bigint NOT NULL CHECK (upstream_revision > 0), -- 匯入 JSON 原 revision（種子為 1）
    payload          jsonb NOT NULL,                       -- 核發 revision 後的完整 Catalog JSON；審核欄位不放進這裡
    import_sha256    text NOT NULL CHECK (import_sha256 ~ '^[0-9a-f]{64}$'), -- 原始上傳 bytes 的 SHA-256（種子為原始檔 bytes）
    status           text NOT NULL DEFAULT 'pending_review'
                     CHECK (status IN ('pending_review', 'approved', 'rejected')),
    source_name      text NOT NULL,                        -- 檔名或管理員輸入標籤（1..=128 字元，勿存主機內部私密路徑）
    imported_by      uuid REFERENCES users(id),            -- NULL = 系統內建種子
    created_at       timestamptz NOT NULL DEFAULT now(),
    reviewed_by      uuid REFERENCES users(id),
    reviewed_at      timestamptz,
    review_note      text NOT NULL DEFAULT '',
    CHECK (
        (status = 'pending_review' AND reviewed_at IS NULL AND reviewed_by IS NULL AND revision IS NULL)
        OR
        (status = 'approved' AND reviewed_at IS NOT NULL AND revision IS NOT NULL
            AND (reviewed_by IS NOT NULL OR origin = 'seed'))
        OR
        (status = 'rejected' AND reviewed_at IS NOT NULL AND reviewed_by IS NOT NULL AND revision IS NULL)
    )
);
CREATE UNIQUE INDEX game_catalog_versions_revision_key
    ON game_catalog_versions (revision) WHERE revision IS NOT NULL;

CREATE TABLE game_catalog_state (
    only_row         smallint PRIMARY KEY DEFAULT 1 CHECK (only_row = 1),
    next_revision    bigint NOT NULL DEFAULT 2 CHECK (next_revision > 0),
    active_version_id uuid REFERENCES game_catalog_versions(id)
);
```

- 初始 migration 將內建種子直接寫入一筆 `origin='seed'`、`status='approved'`、`revision=1`、`reviewed_by=NULL`、`reviewed_at=now()` 的列（種子沒有人工審核者，因此允許 `origin='seed'` 時 `reviewed_by` 為 NULL）。`game_catalog_state` 初始 `next_revision = 2`、`active_version_id` 指向種子列。
- `payload` 必須是**核發 revision 後**的完整 `Catalog` JSON：例如匯入檔原本 `revision: 1`，核發伺服器 `revision = 2` 後，`payload` 內的 `"revision"` 也必須改成 `2`（且 `schemaVersion` 仍為 `1`），確保客戶端直接反序列化 `payload` 得到的 `catalog.revision` 等於版本列 `revision`。
- 批准時在同一 transaction 內鎖定 `game_catalog_state` 單例行：取 `next_revision`、遞增它、更新版本列 `revision` / `payload` / `status='approved'` / 審核欄位，並把 `active_version_id` 指向新版本。用 `MAX(approved revision)` 或 `active_version_id` 查詢都要以同一 transaction 更新為準；建議明確使用 `active_version_id` 並規定只有批准或明確管理員回復操作會改它。被拒絕的草稿 `revision` 保持 NULL，不消耗正式 revision。

### 7.3 API 契約建議（沿用現有 `/api/v1` 與 session 認證）

1. **一般登入裝置（Windows / Linux / Android 使用者）**
   - `GET /api/v1/catalog`
     - 回傳 `200`：直接回傳 `Catalog` 原始 JSON 物件（頂層就是 `schemaVersion`、`revision`、`games`，**不要**再包一層 `{"catalog": ...}`，這樣 Rust `Catalog::from_json_str` 可直接解析）。
     - 可加 `ETag`（例如 `"catalog-rev-<revision>"`）並支援 `If-None-Match` 回 `304 Not Modified`；這是可選最佳化。
     - 絕不回傳 `pending_review` 或 `rejected` 的 `payload`，也**不要**在 `Catalog` JSON 裡塞入 `status`、`reviewedBy`、`reviewNote` 等額外欄位（Rust 端 `deny_unknown_fields` 會拒絕含未知頂層欄位的清單）。審核資訊只出現在管理員 DTO。
2. **NAS 管理員專用**（session 驗證後必須查 `users.is_admin = true` 且裝置未撤銷；一般使用者回 `403`）
   - `GET /api/v1/admin/catalog/versions`：列出各版本摘要（`id`、`origin`、`status`、`revision`、`upstream_revision`、`sourceName`、`importedBy`、`createdAt`、`reviewedBy`、`reviewedAt`、`reviewNote`）與目前 `activeVersionId`。
   - `POST /api/v1/admin/catalog/import`
     - Body 直接是待匯入的 `Catalog` JSON 原始物件；`http.MaxBytesReader` 上限 **4 MiB**（對齊 `MAX_CATALOG_BYTES`）。
     - 使用 `json.NewDecoder` + `DisallowUnknownFields()`，並檢查第二次 `Decode` 必須回 `io.EOF`（避免檔案後面接第二段 JSON 被忽略）。
     - 驗證通過後以 `origin='import'`、`status='pending_review'`、`revision=NULL`、`upstream_revision=<輸入 revision>` 寫入，**不改變** `active_version_id`。回傳 `201` 與管理員版本摘要（含版本 `id`）。
     - 匯入內容需要管理員可讀的差異摘要時，可在管理員 GET 版本詳情或匯入回應附上 `gamesAdded` / `gamesChanged` / `gamesRemoved`（比對目前生效清單的 `id` 與規則內容）；這只是管理員 DTO，不改動 `Catalog` schema。
   - `POST /api/v1/admin/catalog/versions/{id}/approve`：body 可含 `{ "reviewNote": "" }`（`reviewNote` 屬於管理員表單，不寫進 `Catalog` payload）。僅 `pending_review` 可批准（重複批准已 `approved` 的版本建議回 `409` 或冪等回傳現況，請在 OpenAPI 固定其中一種行為）。在 transaction 內核發 `revision` 並設為 `active_version_id`。
   - `POST /api/v1/admin/catalog/versions/{id}/reject`：body `{ "reviewNote": "原因" }`；只允許 `pending_review -> rejected`，不改變目前生效清單。
   - 若提供回復舊版本：不要直接把舊列改成新的 active 而讓 `revision` 倒退；應以舊列 `payload` 複製出新草稿再批准（取得更大的 `revision`），確保客戶端單調比較正確。
3. OpenAPI 3.1 同步項目：
   - 新增 `GameCatalog`、`CatalogGame`、`CatalogSource`、`CatalogRuleProfile`、`CatalogTargetTemplate` 等 schema，或將 `payload` 註明為 `Catalog` schema（不可只寫無結構 `type: object`）。
   - 新增上述路徑、錯誤碼（沿用 server 現有 `error` 格式：`invalid`、`unauthorized`、`forbidden`、`catalog_version_conflict` / `not_found`）及 `sources[].kind` 與 `LocationBase` / `Runtime` 列舉值。`scanner.Kind` 在 JSON 是小寫 `"file"` / `"directory"`，其他列舉字串見第 2 節。

### 7.4 Go 匯入驗證與 Rust `Catalog::validate` 對齊清單

為避免待審清單批准後才被客戶端拒絕，Go 匯入時至少實作以下與 Rust 端相同的檢查：

- `schemaVersion == 1`；`revision > 0`（作為 `upstream_revision` 驗證）；`games` 數量 1..=10000。
- `id`：1..=64 bytes，開頭 `[a-z0-9]`，其餘 `[a-z0-9-]`，全清單唯一。
- `name` 1..=128 rune（trim 後非空）且不含 Unicode control char；`aliases` <=32 筆、每筆 1..=128 rune、不含 control char，且與 `name` 及其他別名折疊小寫後不重複；`engine` 選填 1..=64 rune；`steamAppId` 若存在必須 `> 0`。
- `sources` 1..=16 筆；`url` 必須 `https://` 開頭、長度 <=2048 且不含空白/control char（**不發網路請求**）；`title` 1..=200 rune；`verifiedAt` 必須是合法的 `YYYY-MM-DD`（10 字元、月份 01..=12、日 01..=31）。
- `profiles` 1..=16 個、id 為合法 slug 且同遊戲內唯一；`platforms` 非空（<=2 筆，只含 `windows` / `linux`，不重複）。
- `runtime` 與 `base` 組合限制：
  - `runtime='proton'`：`platforms` 必須恰好只有 `linux`、`base` 必須 `proton_user`、遊戲必須有 `steamAppId`。
  - `base='proton_user'` 時 `runtime` 必須是 `proton`。
  - `user_profile` / `documents` / `app_data` / `local_app_data` 不可配 `linux`；`home` / `xdg_data_home` 不可配 `windows`。
  - `installDirNames` <=8 筆、單一資料夾名（無 `/`、安全片段）且 `base` 必須為 `game_root`。
- `anchorPath`（可空）、`relativePath`（僅 `directory` 可空）、`markers`（<=16 筆且不可空）必須符合安全相對路徑：不含反斜線、開頭/結尾 `/`、空片段、`.`、`..`、control char、`< > : " | ? *`、`.savehub` 片段、以空白或 `.` 結尾的片段，單片段 <=255 bytes，總長 <=1024 bytes。
- `targets` 1..=32 個；`key` 符合 `^[a-z0-9][a-z0-9_-]{0,63}$` 且同 profile 唯一；同 profile 內不同 target 的相對路徑片段不得互為前綴（空 `relativePath` 代表整個 anchor，會與任何其他 target 重疊）。
- patterns：include **不可為空**（全涵蓋請用 `["**/*"]`）、include / exclude 各 <=100 筆、每筆 1..=256 rune 且 trim 非空、無 control char；禁止反斜線、開頭 `/`、開頭 `./`、空片段與 `..` 片段。
  - **直接重用 server 已有的 `portableGlob`**：目前 `master`（`fix/server-snapshot-integrity` 合入後）在 `server/internal/server/games.go` 已有 `portableGlob(p string) bool`，與 OpenAPI `GlobPattern` 及 Android `Scanner.kt` 對齊（每段最多一個 `*`，`**` 只用於開頭 `**/` 或結尾 `/**`，不支援 `?`、`[]`、`{}`、反斜線）。若清單匯入驗證放在同一個 `package server` 內，直接呼叫 `portableGlob(p)`；若放在獨立套件，將該小函式提取到共用套件或保持逐行相同實作（含 `strings.TrimSuffix(strings.TrimPrefix(p, "**/"), "/**")` 的處理順序），並加上 `!strings.HasPrefix(p, "./")` 與片段非 `..` 的檢查即可與本 crate 的 `validate_patterns` 完全一致。不要用 `path.Match` 取代它。
- `note` 選填 1..=512 rune 且不含 control char。
