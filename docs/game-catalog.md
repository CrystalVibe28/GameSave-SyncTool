# 公共遊戲清單、存檔路徑偵測與規則建議（Rust Core）

本文說明 `savehub-core` 新增的 `catalog`、`detection`、`confirmation` 三個模組，以及 GUI / CLI 串接自架伺服器清單時的介面與限制。

依 2026-12-27 正式決策（ADR-018），公共遊戲清單採**「自架伺服器內建清單，可匯入更新，由 NAS 管理員審核」**模式：不使用外部公共查詢服務，種子資料隨專案內建；一般使用者透過 HTTP 的投稿一律先進入 `pending` 待審，由 NAS 管理員在 NAS 本機以 CLI 核准後才生效；NAS 管理員在本機主動執行 `catalog import` 則執行即代表已審核並立即生效。審核與匯入**只提供 NAS 本機管理指令，不提供任何 HTTP 管理端點**。本 crate 的種子資料與偵測本身完全自給自足，沒有任何外部查詢或網路依賴。

## 1. 範圍與安全邊界

- 遵循 ADR-005 的原始精神擴充後期 Phase 5：自選同步目標仍是基礎，清單與自動偵測只提供**建議**，不取代使用者選擇。
- **不會自動綁定**：`detect`、`preview_anchor`、`confirm` 全部是純記憶體或唯讀檔案系統操作；即使呼叫 `ConfirmedPlan::apply`，也只在使用者明確確認後才由 UI / CLI 主動呼叫。
- **不改寫遊戲檔**：整個流程不建立、改名、覆寫或刪除任何遊戲存檔；`apply` 也不會觸發上傳、下載或 `sync`。
- **保留首次連結確認**：`apply` 建立的目標沿用 server 預設 `linked = false`，整款遊戲停在 `Status::AwaitingStart`，使用者以 `Engine::start_first_sync` 明確開始前，任何背景或手動同步都不會上傳或下載。開始後走既有首次連結流程，遠端與本機都有且不同時必須由使用者選擇方向，不會自動覆寫。
- **平台範圍**：Rust core 支援 `windows` 與 `linux`（含 Linux Steam Proton prefix）。依 ADR-002、ADR-006 與 `plan/03-platforms/shared-client-core.md`，Android 以 Kotlin + SAF 獨立實作，本階段不提供 Android 原生遊戲路徑，也不導入 UniFFI。
- **無外部查詢依賴**：`detect` / `preview_anchor` 只讀取本機檔案系統與 `DetectionContext` 給定的環境路徑；`sources[].url` 只是給 UI 顯示的出處文字，Rust core **絕不**自動請求這些 URL。
- **目前狀態**：Rust core 的清單格式、偵測、建議與確認核心，以及 server 的 `/api/v1/game-catalog/*` 端點與 `savehub-api catalog` 指令都已在 `master`。內建種子目前 7 筆。Rust core（`catalog_client`）與 Windows 桌面版已串接（見 [Windows 遊戲規則清單與 Rust 串接](game-catalog-windows.md)），Android 已用 Kotlin 獨立串接（見 [Android 自架遊戲清單介面](android-game-catalog.md)）。`master` 上的 Linux CLI 尚未串接；待審 `feat/linux-cli`（`7155ed5`）已有 `savehub catalog`，尚未合入。
- **正式契約**：以 [遊戲規則清單後端](game-catalog-server.md)、OpenAPI 的 `game-catalog` tag 與 ADR-018 為準；NAS 管理員的操作步驟見 [NAS 管理員操作指南](nas-operator-guide.md)。

## 2. 版本化資料格式與驗證

### 檔案與載入入口

- 內建資料：`crates/savehub-core/data/game-catalog.json`（透過 `include_str!` 內嵌進 crate）。
- `Catalog::builtin() -> Result<&'static Catalog>`：內建清單，執行緒安全共享並只驗證一次（`OnceLock`）。
- `Catalog::from_json_str(text: &str) -> Result<Catalog>`：從 JSON 字串載入（適合未來 API 回應或測試）。
- `Catalog::from_path(path) -> Result<Catalog>`：從本機 JSON 檔案載入（先檢查檔案大小再讀取）。

### 版本與大小限制

- `schemaVersion`：目前固定為 `1`（`CATALOG_SCHEMA_VERSION`），不相符直接拒絕，不做靜默降級。
- `revision`：必須 `> 0`（清單格式下限）。注意 server 下載的 bundle 其 `revision` 是該台 NAS 自己的計數，客戶端快取比較規則見第 7.7 節（對同一台 server 以「不同即整份取代」為準，不可與內建 `revision` 混比）。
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
  markers: [string]            0..=16 筆；相對於 anchor 的識別檔/目錄，非空時自動偵測必須全部存在（也可省略）
  installDirNames: [string]     選填；僅 game_root 可用，對應 steamapps/common/<name>
  targets: [TargetTemplate]    1..=32 個，key 唯一且同 profile 內本機相對位置不得互相重疊
  note?: string (1..=512)      顯示給使用者的限制或注意事項

TargetTemplate
  key: string                  ^[a-z0-9][a-z0-9_-]{0,63}$，與 server 契約相同
  kind: "directory" | "file"    沿用 scanner::Kind
  relativePath: string         相對於 anchor；空字串僅允許 directory
  includePatterns: [string]    不可為空（避免空陣列在 server/scanner 語意中等於全部涵蓋）
  excludePatterns: [string]    預設 []（代表無額外排除）；產生確認計劃時會自動補上預設 .savehub/**
```

### glob 與路徑驗證規則

- `includePatterns` / `excludePatterns` 各最多 100 筆，每筆 1..=256 字元、不含控制字元、非純空白，符合 server `checkPatterns` 與 OpenAPI 限制。
- 實際呼叫既有 `scanner::Rules::new` 編譯 `GlobSet`（不分大小寫、`*` 不跨 `/`、`.savehub` 永遠排除）。
- **對齊最新 server `portableGlob` / OpenAPI `GlobPattern`**：每段最多一個 `*`，`**` 只能用於開頭 `**/` 或結尾 `/**`，不支援 `?`、`[]`、`{}` 與反斜線；另外禁止開頭 `./` 與 `..` 片段。所有 catalog 與 `ConfirmationDraft` patterns 都必須通過此檢查，因此 `ConfirmedPlan::apply` 新建目標後呼叫 `api.update_target` 時不會觸發 server 的 `validation_error`，也不依賴舊規則豁免（與 `fix/server-snapshot-integrity` 合入後的 server 規則一致）。
- 若使用者想同步整個資料夾，必須明確使用 `["**/*"]`，不允許用空 `includePatterns` 隱含全選。
- `markers` 數量為 **0..=16 筆**（可為空或省略）：內建 Cyberpunk、Witcher、Factorio、Terraria 商業遊戲種子皆使用 `markers: []`（省略），只靠已授權基底下的 anchor 目錄存在作為依據；當 `markers` 非空時，自動偵測才要求全部 marker 存在。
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
3. 使用者透過系統資料夾選擇器選出目錄，該選哪一層由 `base` 決定：
   - `base == game_root`（例如 MV / MZ / VX Ace）：一律選**遊戲根目錄**，`preview_anchor` 會接上 `anchorPath`，結果與自動偵測一致。
   - 其他 `base`（例如 Cyberpunk）：選**存檔基準資料夾本身**，也就是 `anchorPath` 所指的那一層，不會再接上 `anchorPath`。
4. 呼叫：

```rust
let suggestion = detector.preview_anchor(
    &game.id,
    &profile.id,
    context.platform, // 必須是 profile.platforms 允許的平台
    selected_dir,
    &existing,
)?;
```

- `preview_anchor` 允許 `missing_markers` 非空，只在每個目標的 `warnings` 標示缺少識別標記，仍計算實際路徑可用性與檔案統計。這讓使用者能處理非標準部署，同時看到明確警示。

### 4.4 草稿編輯、檢查與確認

`ConfirmationDraft::from_suggestion(&suggestion)` 建立可編輯草稿：

- `draft.game_name`：預設為 `suggested_name`（商業遊戲為清單名稱，引擎 helper 預設為遊戲根目錄名稱）；長度限制 1..=128 字元且不可含控制字元（與 server `readGameName` 相同上限）。
- `draft.set_target_selected(key, bool)?`：勾選或取消某個目標。
- `draft.update_target(key, local_path, include, exclude)?`：立即驗證 glob 語法與限制並更新路徑、patterns；會自動確保 `exclude` 含有預設 `.savehub/**`。`update_target` 不因目前路徑不存在而拒絕編輯（方便使用者先貼路徑或建立資料夾），路徑存在性由 `inspect` 與 `confirm` 檢查。
- `draft.inspect(&existing) -> Vec<TargetInspection>`：提供 UI 即時顯示每列是否可用、重疊路徑與錯誤訊息（`messages`），並依草稿**目前**的路徑與規則重新統計 `matched_files`、`matched_bytes`、`scan_truncated`。`warnings` 只是提醒（例如沒有符合規則的檔案），不阻擋確認。使用者修改後不可再顯示 `SuggestedTarget` 的舊統計。
- `draft.confirm(&existing) -> Result<ConfirmedPlan>`：
  - 只把 `selected == true` 的目標放進計劃；未勾選的目標即使路徑不存在或 patterns 尚未修好也不影響確認。
  - **保留預設排除規則**：種子的 `excludePatterns` 是 `[]`（語意為「無額外排除」，不是清掉 server 預設），因此 `from_suggestion`、`update_target` 與 `confirm` 都會在缺少 `.savehub/**`（不分大小寫判斷）時自動補上 `.savehub/**`。這確保 `apply` 呼叫 `api.update_target` 時不會把 server 預設的 `[".savehub/**"]` 覆寫成 `[]`（scanner 本身也永遠忽略 `.savehub`）。若使用者原本就有 100 筆自訂排除且未含 `.savehub/**`，補上後超過 server 100 筆上限會在驗證階段明確報錯，請先減少一筆。
  - 至少需勾選 1 個目標（最多 32 個）；所有勾選目標重新通過 key、patterns、路徑型態、絕對路徑、彼此不重疊、與 `existing` 不重疊檢查。
  - 回傳的 `ConfirmedPlan` 只實作 `Serialize`（不開放反序列化），欄位私有並附 SHA-256 `plan_token()`；`verify()` 會重算 token，防止計劃在傳遞或儲存後被竄改卻直接套用。

### 4.5 明確套用（使用者按下最終「建立並套用」按鈕後）

`ConfirmedPlan::apply(&self, engine: &Engine, existing_game_id: Option<&str>)`：

- `existing_game_id = None`：以 `game_name` 建立新遊戲，再加入所有確認目標。
- `existing_game_id = Some(id)`：加入既有的遊戲；在執行鎖（對應 `Engine::pause()`）與該遊戲互斥鎖內先檢查本機沒有未解決衝突、未確認上傳、待復原 journal 或本機還原保留（`Held`），並向 server 確認未封存且無本裝置未解衝突，再呼叫 `api.targets(id)` 做 preflight，只要有任一 `key` 已存在就整批拒絕（在任何建立動作之前），不會自動覆寫既有目標或 patterns。也不會自動刪除或替換既有綁定。
- 會在背景使用 `engine.api` 並綁定路徑，因此**必須**與其他同步/設定操作一樣放在背景 worker 執行（例如 Tauri 的 blocking command helper），不要直接在 UI async runtime 執行緒上阻塞。

#### 為什麼 `apply` 不用單一 `engine.add_target`？

現有 `Engine::add_target` 只呼叫 `api.create_target`（server 預設 `include = ["**/*"]`、`exclude = [".savehub/**"]`）並立即綁定，沒有設定自訂 patterns；單獨呼叫 `engine.update_target` 也只改 server 端 patterns，本機 `game_paths.target` 快取未必立即更新。

`ConfirmedPlan::apply` 全程持有 `Engine` 的執行鎖（避免與 `Engine::pause()` 更新重啟競態），並在該遊戲的單一互斥鎖內依序完成所有目標（絕不巢狀取鎖）：

1. `api.create_target(game_id, key, kind)`：先建立尚未在本機綁定的遠端目標。新遊戲在這之前、既有遊戲在這之後，將本機的 `awaiting_start` 設為 true。
2. `api.update_target(target_id, include, exclude)`：寫入自訂 include 與「已含 `.savehub/**` 的 exclude」（`apply` 在送出前也會再保證一次），取得已套用正確 patterns 的 `SyncTarget`。
3. 在同一把遊戲鎖內再次確認 `awaiting_start`、檢查路徑重疊、更新 server 並寫入本機路徑；server 端 `linked` 維持 `false`。

套用期間背景同步會等待遊戲鎖釋放；鎖釋放後無論全部成功或中途部分失敗，背景同步看到 `awaiting_start` 就會直接回傳 `Status::AwaitingStart`，不連線也不傳輸，因此不會先上傳只含部分目標的版本。

#### 開始首次同步（必接）

`ApplyReport.requires_first_link_confirmation` 固定為 `true`。使用者按下「套用」只同意建立設定，不代表同意同步。呼叫端在 `apply` 之後（成功或部分失敗都一樣）應：

1. 重新取得遠端遊戲清單與目標（例如 `api.games()` 或觸發現有輪詢），更新 Tauri `app.remote` 或 CLI 顯示快取。`apply` 不會自動更新 UI 的 remote 記憶體清單。
2. 呼叫 `engine.first_sync(game_id) -> FirstSync` 並顯示全部內容。它不改變狀態：
   - `targets`：每個位置的 `key`、`path`、`files`、`bytes` 與 `action`（`none`、`upload`、`download`、`choose`、`confirmEmpty`、`conflict`）。
     - `choose`：首次連結或規則變更使兩邊不同，開始後先由使用者選擇，選擇前不傳輸也不覆蓋。
     - `confirmEmpty`：本機目標為空而遠端有檔案，開始後先要求清空確認，確認前不覆蓋。
     - `conflict`：既有目標落後且有本機變更，開始後會先上傳本機內容建立衝突版本，再由使用者比較選擇（不覆蓋遠端最新版）。
   - `unbound`：這台裝置還沒設定位置的目標（已排序），不包含在這次同步。部分失敗後特別需要提醒。
   - `held`：布林值；為 `true` 代表目前是本機還原保留狀態（例如等待期間執行過本機還原），此時所有目標 `action` 皆為 `none`，開始後只解除等待並進入 `Status::Held` 由使用者決定上傳或改回最新版，不立刻傳輸。
   - `token`：跨程序確定性雜湊（含版本前綴 `first-sync-v2`、遠端最新快照、設定版本與 `settled`、`held`、base 與各目標位置／`linked`／動作、未綁定目標與本機內容）；任何一項改變或已開始後就不能再用來開始。
3. 使用者以獨立的動作同意後，呼叫 `engine.start_first_sync(game_id, &token) -> Status`。若遊戲已非等待狀態（避免重放）或內容已改變，回傳錯誤並維持原狀；成功解除等待後即同步一次。

行為保證：

- `awaiting_start` 存在本機 `client.db`，重新啟動後仍有效；只有 `start_first_sync` 可以清除。`sync`、輪詢、即時通知、檔案變動、`set_options`、`restore` 與手動綁定都不會清除；等待期間呼叫 `upload_held` 與 `choose` 會被拒絕，不會靜默清除 `held` 或繞過下載／連結。
- 狀態優先序：`Syncing` > `Interrupted`（含重啟後從資料庫讀出）> `Archived` > `Conflict`（含重啟後從資料庫讀出）> `AwaitingStart`。對等待中的遊戲執行 `set_archived(game_id, true)` 會正確停在 `Status::Archived` 且保留等待旗標，解封後仍回到 `Status::AwaitingStart`。
- 等待期間整款遊戲暫停，包含既有位置：server 要求一次提交這台裝置所有已綁定的目標，不能只上傳其中幾個。其他裝置不受影響。
- 自動同步等既有設定不會被改動。自動同步關閉時，`start_first_sync` 只同步這一次。
- 使用者以 `Engine::add_target` 或 `bind` 自行設定的位置維持原本行為，不會進入等待；遊戲已在等待時，手動綁定也不算開始。
- 封存、替換存檔中斷、未解決衝突或上次上傳結果未確認時不能開始，要先處理。等待期間若曾執行本機還原進入 `Held`，`first_sync` 會以 `held = true` 與 `none` 誠實預覽，解除等待後直接進入 `Status::Held` 讓使用者決定去留，不會產生死路。

補充：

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
- `source: Error`：原始錯誤。`create_game` 或 `create_target` 階段若是網路錯誤或 5xx，請求可能已在 server 生效，此時 `created_game`、`created_target_ids` 不會包含該項目；呼叫端必須標示「結果不明」並重新讀取，不可宣稱沒有變更。

失敗時不會解除 `awaiting_start`，已綁定的位置繼續等待使用者開始。唯一的例外是既有遊戲連第一個目標都沒有建立成功：這次沒有綁定任何位置，也就不會進入等待，原本的同步照常。呼叫端以 `engine.store.game(game_id)?.awaiting_start` 判斷，不可自行假設。

為了安全，**`apply` 不會在失敗時自動刪除已建立的遊戲或遠端目標**。呼叫端應重新載入 `api.targets(game_id)` 與本機 `store.paths(game_id)` 顯示目前真實狀態，讓使用者決定要補綁（例如針對 `remote_target_id` 呼叫 `engine.bind`）或手動刪除未使用的遠端目標後重試。特別注意 `bind_target` 階段若 `engine.bind` 回傳錯誤，有可能是遠端 `api.bind` 已成功但本機 store 寫入失敗，因此重試前務必重新讀取目標與本機綁定狀態。

## 5. 各端串接狀態與清單

### Windows Tauri GUI（已串接，見 [game-catalog-windows.md](game-catalog-windows.md)）

1. 在 Tauri command 層包裝三組唯讀操作（或回傳給前端 JS）：
   - `catalog_search(query) -> Vec<CatalogGame>`（`CatalogGame` 已實作 `Serialize`，也可只回傳 UI 需要的摘要）。
   - `catalog_detect(context_overrides) -> DetectionReport` 與 `catalog_preview(game_id, profile_id, anchor) -> GameSuggestion`。
   - 若 context 由 Rust 持有，不必把使用者完整環境變數暴露給前端；只接收使用者挑選的 `library_roots` / `game_roots` / 手動 anchor 即可。
2. 草稿 `ConfirmationDraft` 可由前端持有並在每次編輯後傳回 Rust 呼叫 `inspect` / `confirm`；`ConfirmedPlan` 可序列化成 camelCase JSON 傳到前端，或更建議存放在 Rust state（`Mutex<Option<ConfirmedPlan>>`）避免前端改動。
3. 最終「確認建立並綁定」Tauri command 內：
   - 從 state 取出 `ConfirmedPlan`（用完即清或明確要求重新產生，避免重複點擊建立多個遊戲；`apply` 對既有遊戲有 key 檢查，但對 `NewGame` 重複點擊仍會建立新遊戲，UI 需在執行期間鎖住按鈕）。
   - 以 `blocking` worker 呼叫 `plan.apply(&engine, existing_game_id)`。
   - 成功後刷新 `app.remote.games` 快取與 UI 遊戲列表，並提供前往該遊戲開始首次同步的按鈕。遊戲頁的「檢視並開始首次同步…」依序呼叫 `first_sync` 與 `start_first_sync` 命令。
4. 顯示 `sources` 連結（使用者點擊才開瀏覽器，背景不自動抓取）、`note`、`warnings` 與 `requires_first_link_confirmation`，並提供「重設為內建清單 / 重新拉取自架伺服器已批准清單」選項。

### Linux CLI（`master` 尚未串接；待審 `feat/linux-cli` `7155ed5`）

`master` 的 `savehub` 仍無 `catalog` 子命令。可用的 Rust API 見 [game-catalog-windows.md](game-catalog-windows.md#linux-cli-可用的-api)。待審分支上的命令如下，尚未合入，不得寫成已交付：

1. `catalog search <關鍵字>`：顯示名稱、別名、引擎與平台。
2. `catalog detect`：顯示 `DetectionReport`，預設只列出計劃摘要，不寫任何設定。
3. `catalog suggest <catalog_id> --anchor <path>`：呼叫 `preview_anchor` 印出目標與 patterns。
4. `--confirm` 產生確認計劃；`--apply` 必須同時有 `--confirm`，非互動還要 `--plan-token`。
5. 開始首次同步與 `--apply` 分開。`savehub sync <遊戲>` 遇到 `AwaitingStart` 時印出 `Engine::first_sync` 的內容與 token，並以退出碼 `3` 結束；非互動模式要求另一次 `--start-token <token>` 才呼叫 `Engine::start_first_sync`。
6. `savehub watch` 與 `savehubd` 只提示一次，不代替使用者開始。

### 自架伺服器清單與客戶端快取

- 自架 server 已交付的正式清單端點在 `/api/v1/game-catalog/*`（**不是**先前建議稿寫的 `GET /api/v1/catalog`）；下載完整清單用 **`GET /api/v1/game-catalog/bundle`**，body 直接是 Rust `Catalog` JSON，可用 `Catalog::from_json_str` 解析。
- 一般使用者只能查詢已核准清單、投稿與查看本人投稿；核准、駁回、匯入與匯出**沒有 HTTP 端點**，只能由 NAS 管理員在 NAS 本機執行 `savehub-api catalog`。
- 客戶端拉取或驗證失敗時，沿用最後一次通過驗證的本機快取（以 server 位址區分），沒有快取則用 `Catalog::builtin()`，絕不因清單問題阻擋手動同步。`revision` 比較規則見第 7.7 節（與同一台 server 比「不同就換」，不是只收更大值）。

### Android Kotlin（已串接）

- 依 ADR-002 / ADR-006，Android 不呼叫 Rust core，而是在 Kotlin 解析 `GET /game-catalog/bundle` 的 JSON 並自行快取。清單 `platforms` 只定義 `windows`、`linux`（server 查詢 `platform=android` 會回 400）。
- 只有 `base = game_root` 的 profile 可直接對應，且限於 SAF 已授權的遊戲庫；`Saved Games`、`Documents` 等其他 `base` 不自動對應，由使用者自行指定位置。流程維持「建議 → 使用者確認 → 手動同步」，細節見 [Android 自架遊戲清單介面](android-game-catalog.md)。若未來要在清單 schema 加入 `android` 平台值，必須先同步擴充 Rust `Platform` enum，否則 Rust `Catalog::from_json_str` 會拒絕整份清單。

## 6. 已知限制與驗證狀態

- 已撰寫單元測試原始碼（`catalog.rs`、`detection.rs`、`confirmation.rs` 的 `#[cfg(test)] mod tests`），涵蓋內建資料驗證、版本/未知欄位/危險路徑拒絕、跨平台 glob 子集、搜尋排序、MV/MZ/VX Ace 過濾規則、VDF 次要 Steam 庫 Proton 路徑、symlink 不跟隨、重疊阻擋、計劃竄改偵測、既有 key 不覆寫、衝突遊戲 preflight 不連網、手動選遊戲根目錄時接上 `anchorPath`、編輯後重新統計，以及確認／更新時保留 `.savehub/**` 預設排除規則。
- 撰寫這些模組時**未執行編譯、`cargo test`、lint 或任何測試**，本文件也沒有後續的測試結果；串接 UI 前需先跑 `cargo test -p savehub-core`。

## 7. 自架伺服器清單正式契約與本機審核

> 本節是 server 的實際契約。早期建議稿中的 `users.is_admin`、`/api/v1/admin/catalog/*`、`GET /api/v1/catalog`、`game_catalog_versions` 表、匯入先進 `pending_review`、ETag 方案**均未採用、請勿實作**。

### 7.1 對齊基準

- 本節依後端交付 commit `682124836e4cea2a513ec9519f057fd0b56cb021`（已合入 `master`）核對。
- 對應檔案：`docs/game-catalog-server.md`、ADR-018（`plan/07-decisions/adr-index.md`）、`server/internal/server/migrations/0012_game_catalog.sql`、`catalog.go`、`catalog_admin.go` 與 OpenAPI 的 `game-catalog` tag。OpenAPI 中完整清單 schema 名稱為 `CatalogBundle`，形狀即本 crate 的 `Catalog`。

### 7.2 權限模型、投稿審核與管理員匯入

1. **不新增 `users.is_admin`，完全沒有 HTTP 管理／審核端點**：
   - NAS 管理員的定義與 ADR-017 一致：能在 NAS 主機或 Docker 容器本機執行 `savehub-api` 的人即為管理員。
   - `main.go` 在 `Migrate` 之後、`AttachStorage` 之前處理 `catalog` 子指令，所以執行管理指令不需要 blob 目錄可用，也不會啟動 HTTP 監聽或 cleanup worker；對外開放 HTTPS 也不會暴露審核面。
2. **一般使用者的 HTTP 投稿一律需要審核**：
   - 已登入使用者可呼叫 `POST /api/v1/game-catalog/submissions` 投稿一筆 `CatalogGame`（或查詢已核准規則、查看本人投稿狀態）。
   - 投稿 body 直接反序列化為 `CatalogGame`（開啟 `DisallowUnknownFields`），因此夾帶 `"status": "approved"` 會因未知欄位回 400；伺服器強制建立 `status = 'pending'`。
   - 未審核或已駁回的投稿保存在獨立的 `game_catalog_submissions` 表，**絕不進入**一般搜尋 `game_catalog_entries` 或完整清單下載。
   - 只有 NAS 本機指令 `catalog approve` / `catalog reject` 能改變投稿狀態。回應中的投稿物件不含 `userId`，查本人投稿也只會回自己的資料；他人的投稿 ID 一律回 404。
3. **NAS 管理員主動匯入＝已審核並立即生效**：
   - 管理員在 NAS 本機執行 `catalog import` 時，匯入者與審核者就是同一人；檔案通過驗證後在單一 transaction 內直接寫入已核准的 `game_catalog_entries`（依 `--on-conflict` 處理衝突），**不會**存成待審投稿。
   - 操作前建議先檢視檔案，或用 `--on-conflict error` 在遇到衝突時整批取消（它不是試跑，沒有衝突就會直接匯入）；需要覆寫更新時預設策略即為 `--on-conflict update`。

### 7.3 已交付資料表與內建種子（`0012_game_catalog.sql`）

- `game_catalog_state`（單列，`only_row boolean PK CHECK (only_row)`）：
  - `revision bigint NOT NULL DEFAULT 1`：本 NAS **已核准清單的全域 revision**；只有當一次操作實際造成至少一筆 `inserted` 或 `updated` 時才 `+1`（一次指令最多 +1，全部 `unchanged` / `skipped` 則不變）。
  - `seed_revision bigint NOT NULL DEFAULT 0`：已補入的內建種子 `revision`；只有程式帶有更大的種子 `revision` 時才會再補一次。
- `game_catalog_entries`（已核准規則，一般搜尋與下載唯一來源）：
  - `id uuid`（server 內部 UUID，**不是** slug）、`slug text UNIQUE`（對應 `CatalogGame.id`）、`name`、`aliases text[]`、`data jsonb`（完整 `CatalogGame` JSON）、`version integer`（同 slug 內容實際變更才 +1）、`created_at`、`updated_at`。
- `game_catalog_submissions`（投稿，與已核准表分開）：
  - `id uuid`、`user_id uuid REFERENCES users ON DELETE CASCADE`、`slug`、`status`（`pending` / `approved` / `rejected`，預設 `pending`）、`data jsonb`、`review_note`（<=500 字）、`catalog_entry_id uuid`（可 NULL，`ON DELETE SET NULL`）、`created_at`、`reviewed_at`。
  - CHECK 保證 `pending` 時 `reviewed_at IS NULL`，其餘狀態 `reviewed_at IS NOT NULL`。
  - 部分唯一索引保證同一使用者對同一 slug 最多一筆 `pending` 投稿。
- **審核欄位不進 `Catalog` / `CatalogGame` JSON**：`status`、`reviewNote` 等只出現在 `game_catalog_submissions` 欄位與 HTTP 的 `GameCatalogSubmission` 包裝物件；`bundle` / `export` 輸出的 `Catalog` 與其中的 `CatalogGame` 不夾帶審核欄位，符合 Rust `deny_unknown_fields`。
- **內建種子**：
  - Server embed `server/internal/server/seed/game-catalog.json`，與 `crates/savehub-core/data/game-catalog.json` 內容相同，目前 7 筆。
  - 因 Go `//go:embed` 無法引用 `../` 路徑，種子有這兩份檔案；後端測試 `TestCatalogSeedMatchesRust` 會比對兩者**逐位元組相同**。預設 `.savehub/**` 是在 Rust 確認層補入，不寫進種子 JSON。修改種子時必須兩份一起改並遞增種子 `revision`；Android 的備援種子 `client-android/app/src/main/assets/game-catalog.json` 也要同步更新。
  - `Migrate` 後補入種子：同一 `seed_revision` 只處理一次，**只新增缺少的 slug，不覆寫** NAS 上既有的同 slug 已核准規則；若種子升級後要套用對既有項目的修正，由管理員用 `catalog import` 匯入。補入失敗只記錄 log，不讓服務啟動失敗，下次啟動重試。全新安裝補入種子後 server `revision` 為 `2`（初始 `1` + 首次種子寫入 +1）。

### 7.4 已交付 HTTP API（全部需登入 Bearer token，無公開或 HTTP 管理端點）

| 方法與路徑 | 用途與參數 | 回應與重要錯誤 |
| --- | --- | --- |
| `GET /api/v1/game-catalog/entries` | 查已核准規則；query `q`（<=128 字，比對 `name`、`slug`、`engine`、`aliases` 子字串）、`platform`（`windows` 或 `linux`，其他值含 `android` 回 400）、`page`、`perPage`（1..=100） | `200 { entries: [GameCatalogEntry], revision: int64, meta }`。`GameCatalogEntry` 為 `{ id: server UUID, version, game: CatalogGame, createdAt, updatedAt }` |
| `GET /api/v1/game-catalog/bundle` | 下載完整已核准清單（與 `catalog export` 相同） | `200`，body 就是 `{ schemaVersion, revision, games }` 的 `Catalog` JSON（OpenAPI `CatalogBundle`），沒有外層，可直接給 `Catalog::from_json_str` |
| `GET /api/v1/game-catalog/entries/{entryId}` | 取單筆已核准規則；`entryId` 是包裝上的 server UUID，不是 slug | `200 GameCatalogEntry`；`404 game_catalog_entry_not_found` |
| `POST /api/v1/game-catalog/submissions` | 投稿一筆 `CatalogGame`（body 直接是 `CatalogGame`，不加外層；HTTP 上限 **256 KiB**） | `201 GameCatalogSubmission`（`{ id, game, status: "pending", reviewNote: "", catalogEntryId: null, createdAt, reviewedAt: null }`）。`400 validation_error`（含超過 256 KiB）、`409 game_catalog_duplicate_submission`（同使用者同 slug 已有 pending）、`429 rate_limited`（每小時 60 筆）、`401` |
| `GET /api/v1/game-catalog/submissions` | 列出**本人**投稿；query `status`（選填 `pending`/`approved`/`rejected`）、`page`、`perPage` | `200 { submissions: [GameCatalogSubmission], meta }`（新到舊排序） |
| `GET /api/v1/game-catalog/submissions/{submissionId}` | 取本人單筆投稿 | `200 GameCatalogSubmission`；他人或不存在一律 `404 game_catalog_submission_not_found` |

- JSON 嚴格解碼已在 server 實作：`DisallowUnknownFields()` 並檢查解碼後必須立即到 EOF（拒絕 JSON 後面接額外內容）；HTTP body 超過上限回 400 `validation_error`。
- `GameCatalogSubmission.reviewNote` 在駁回時顯示管理員用 `--reason` 寫入的原因；`catalogEntryId` 在核准後指向對應的 `GameCatalogEntry.id`（未核准為 `null`）。

### 7.5 已交付 NAS 本機管理 CLI（`savehub-api catalog`）

```text
savehub-api catalog list [--status pending|approved|rejected|all] [--limit N]
savehub-api catalog show <submissionId>
savehub-api catalog approve <submissionId> [--note <文字>] [--on-conflict error|update]
savehub-api catalog reject <submissionId> --reason <文字>
savehub-api catalog import [--on-conflict update|skip|error] <Catalog JSON 路徑或 ->
savehub-api catalog export [Catalog JSON 路徑或 -]
```

- 旗標可放在位置參數前或後，支援 `--flag value` 與 `--flag=value`。
- `list`：預設列出 `pending`，`--limit` 預設 50（1..=200），TSV 輸出 `ID / STATUS / SLUG / NAME / USER / CREATED_AT`。
- `show <submissionId>`：印出投稿內容、`username` 與 `existingEntry`（清單中同 slug 的現有已核准規則；`null` 表示核准後是新增，非 `null` 時管理員應先比較內容）。
- `approve <submissionId>`：只能核准 `pending` 投稿（其他狀態回錯誤，投稿維持原狀）。若清單已有同 slug 且內容不同，預設 `--on-conflict error` 拒絕核准（投稿仍維持 `pending`）；加 `--on-conflict update` 才會覆寫既有規則（該條目 `version` +1）。若內容完全相同（`unchanged`），仍會把投稿標記為 `approved` 但不增加條目 `version`，也不 bump 全域 `revision`。
- `reject <submissionId> --reason <文字>`：必須提供非空白 `--reason`（1..=500 字），寫入 `reviewNote` 供投稿者在 HTTP 查詢本人投稿時看到。
- `import [--on-conflict update|skip|error] <路徑或 ->`（預設 `--on-conflict update`，`-` 代表 stdin）：
  - 檔案大小上限 **4 MiB**；匯入格式就是 Rust `Catalog` JSON（`schemaVersion` 必為 `1`、`revision` 必須 `>= 1`、1..=10000 個 `games` 且 `id` 不重複，每筆 `CatalogGame` 通過 server 驗證）。**在開啟寫入交易前**完成全部驗證，任何一筆失敗即整批拒絕，資料庫不變。
  - 在單一 transaction 內逐筆鎖定 slug：不存在則新增（`version=1`，`inserted`）；正規化後 `CatalogGame` 完全相同則 `unchanged`（不寫入、不增 `version`）；內容不同依策略處理：`update` 覆寫並 `version` +1（`updated`）、`skip` 保留既有（`skipped`）、`error` 立即報錯並**整個 transaction 回滾**（包含本次較早處理的其他筆）。
  - 完成後若有任何 `inserted` 或 `updated`（`inserted + updated > 0`），`game_catalog_state.revision` 才 `+1`；匯入檔的 `revision` 只用於驗證格式與 log 記錄 `upstream_revision`，**不直接採用為 server 的 `revision`**。
  - 操作後整份清單若超過 10,000 筆或 bundle 超過 4 MiB 也會整批回滾，確保任何 Rust client 都能載入。stdout 印出新增／更新／未變更／略過筆數與 `updated`、`skipped` 的 slug 清單。
- `export [路徑或 -]`（預設 stdout）：輸出純 `Catalog` JSON（`revision` 與 `games` 由同一個 SQL 查詢讀取），不含 DB UUID、投稿者身分或未審內容，可用於備份或匯入另一台 NAS。寫檔時先寫暫存檔（權限 `0600`）再改名；`stdout` 為純 JSON，`slog` 日誌走 `stderr`。
- 目前 CLI **沒有刪除已核准規則的子指令**；可用 `import` 覆寫，但不能用 CLI 移除某個 slug（若未來需要下架規則需另立需求）。
- Docker 操作範例（在含 `deploy/compose.yaml` 的目錄執行，`-T` 用於避免管道 JSON 被 TTY 影響）：

```bash
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog list
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog show <submissionId>
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog approve <submissionId> --note "已確認"
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog reject <submissionId> --reason "包含個人絕對路徑"
docker compose -f deploy/compose.yaml exec -T savehub-api savehub-api catalog import - < my-catalog.json
docker compose -f deploy/compose.yaml exec -T savehub-api savehub-api catalog export - > approved-catalog.json
```

### 7.6 Server 驗證與 Rust `Catalog::validate` 的關係（含 `markers` 0..=16）

後端 `validateCatalogGame` / `parseCatalogBundle` 已對齊本 crate 的驗證，並且**只嚴不寬**——所有通過 server 驗證並由 `bundle` / `export` 輸出的 JSON，必定通過 Rust `Catalog::from_json_str`。整合時不需要再實作一套 Go 驗證器，只要注意兩邊對規則作者顯示的錯誤差異：

- **與 Rust 相同的核心檢查**：
  - `schemaVersion == 1`、`revision >= 1`、1..=10000 筆 `games`、`id` 全檔唯一；`markers` 為 **0..=16 筆（可以為空）**、每筆都是安全相對路徑，非空時自動偵測要求全部存在。
  - `id` / `profiles[].id` slug 格式（1..=64 bytes，`^[a-z0-9][a-z0-9-]{0,63}$`）、target `key`（`^[a-z0-9][a-z0-9_-]{0,63}$`）與唯一性、`relativePath` 前綴不可重疊（不分大小寫）。
  - `platforms` 只接受 `windows` / `linux`（1–2 個且不重複）；`runtime` 與 `base` 的 Proton / 作業系統組合限制；`installDirNames` 0..=8 筆且只在 `base = game_root` 允許單一資料夾名。
  - `includePatterns` 明確傳 `[]` 會被拒絕（省略時 server 預設 `["**/*"]`）；`excludePatterns` 省略或 `[]` 代表無額外排除。include / exclude 各最多 100 筆、每筆 1..=256 字，並直接呼叫 server 的 `portableGlob` 加 Rust 端的 `./`、`..` 相對片段限制，與 `GlobPattern` 子集一致。導出到 `bundle` 的 `CatalogGame` 會是補好預設值的結構，因此 Rust 反序列化（`includePatterns` 必填）不會缺欄位。
- **Server 比 Rust `validate` 額外嚴格的限制**（寫投稿或匯入 CLI 的產生器／UI 需事先告知使用者）：
  - `kind = file` 的 `relativePath` 不可是腳本或可執行檔副檔名（`.exe`、`.bat`、`.cmd`、`.ps1`、`.sh`、`.bash`、`.msi`、`.dll`、`.com`、`.scr`）。
  - 相對路徑額外拒絕開頭 `~`、`$`、`%`（避免家目錄或環境變數路徑）。
  - `name`、`aliases`、`engine`、`sources[].title`、`note` 等文字額外拒絕反斜線、開頭 `/` 或 `~`、磁碟機路徑（如 `C:/`）、反引號、`$(` 指令替換語法，以及疑似憑證標記（如 `-----BEGIN `、`password=`、`token=`、`api_key=`、`authorization:`，不分大小寫）。
  - `sources[].url` 額外拒絕 URL userinfo（帳密）；`note` 若存在必須 1..=512 字（空字串不合法）。

### 7.7 客戶端拉取、快取 `revision` 與投稿串接

Rust core（`catalog_client`）、桌面 GUI 與 Android 已依下列規則串接。`master` 的 Linux CLI 尚未呼叫；待審 `feat/linux-cli`（`7155ed5`）依同樣規則實作，尚未合入：

1. **拉取完整清單**：呼叫 `GET /api/v1/game-catalog/bundle` 取得 body 文字，先執行 `let catalog = Catalog::from_json_str(&text)?;` 驗證通過後，才將 `text` 寫入本機快取檔。不要直接信任未驗證的字串。
2. **`revision` 比較規則（與種子 `revision` 不同！）**：
   - Server 的 `revision` 是**該台 NAS 自己的計數**（全新安裝種子補入後為 `2`），與 Rust 內建 `Catalog::builtin().revision` 是兩套獨立編號，**絕不可互相用大小比較**。
   - 只想檢查是否有更新時，可呼叫 `GET /api/v1/game-catalog/entries?perPage=1` 讀取頂層 `revision`，或在下載 `bundle` 後直接讀 `catalog.revision`。
   - 快取必須以 **server 位址**區分，並記錄上次從該 server 取得的 `revision`。判斷更新用 **`新 revision != 快取 revision`（不同就整份取代）**，**不要寫成 `新 revision > 快取 revision`**——因為 NAS 從備份還原資料庫後 `revision` 可能變小。不同台 NAS 之間的 `revision` 也沒有可比性。
   - 該端點**沒有 ETag / 304**，靠 `revision` 比較即可。
3. **離線與失敗降級**：清單拉取或驗證失敗時使用最後一份通過驗證的快取，沒有快取則用 `Catalog::builtin()`。清單功能不可用不能擋住使用者的手動同步。
4. **線上搜尋 vs 離線搜尋**：離線用 `Catalog::search`；線上可用 `GET /game-catalog/entries?q=...&platform=...`。兩者比對欄位相近（名稱、slug、別名、引擎），但排序不同：Rust 依相符程度排序，server 依 `lower(name)` / `slug` 排序；回傳的 `entries[].game` 是單筆 `CatalogGame`，不是 `Catalog` bundle，需轉給 `Detector` 時應先組成 `Catalog { schema_version: 1, revision, games: ... }` 再 `Detector::new(&catalog)?`（或下載 bundle 後本地搜尋）。
5. **使用者投稿流程**：UI 可讓使用者把自訂規則整理成單筆 `CatalogGame`（只含 metadata、相對路徑與 glob，不含個人絕對路徑或憑證），直接 `POST /api/v1/game-catalog/submissions`（無外層包裝）。投稿成功後顯示「待 NAS 管理員審核」，可在「我的投稿」查看 `pending` / `approved` / `rejected` 與 `reviewNote`；核准生效後下一次刷新清單才會在公開搜尋看到。使用者自己的本機同步不需要等投稿核准，仍可走原本的 `ConfirmationDraft` 確認流程。
