# 遊戲規則清單後端（Phase 5）設計與整合文件

本文記錄 SaveHub 自架 NAS 內建遊戲規則清單（game catalog）的後端實作、OpenAPI 契約、本機管理指令、匯入格式，以及與各客戶端（Rust core、CLI、Windows GUI、Android）的整合方式。

## 1. 已確認決策與定位

依 2026-12-27 使用者正式決策（已寫入 `plan/07-decisions/confirmed-decisions.md`、`plan/07-decisions/adr-index.md` 的 ADR-018 與 `plan/04-domain/game-detection-rules.md`）：

- **自架伺服器內建清單**：清單直接建在 NAS 的 Go API server 與 PostgreSQL 內，不另建公有多租戶服務，也不用 S3/外部資料庫。
- **可匯入更新**：NAS 管理者以本機管理指令匯入 `Catalog` JSON 更新已核准清單，也可匯出已核准清單供備份或複製到其他自架 NAS。
- **由 NAS 管理員審核**：
  - 已登入使用者可查詢已核准規則、投稿規則、查看本人投稿狀態。
  - 投稿預設一律 `pending`，**未審核或已駁回內容絕不進入一般搜尋**。
  - 核准與駁回**只能由 NAS 管理者在本機執行 CLI**，不提供任何 HTTP 審核端點，因此對外網公開 HTTPS 也不會暴露審核面。
- **離線可用**：server 模組本身**不發出任何外連請求**（無外部 HTTP client、無 DNS 查詢、無遠端清單同步），所有功能只需本機 PostgreSQL 與本機檔案/stdin/stdout。客戶端可將已核准規則連同 `revision` 快取在本地，斷網時直接用 Rust `Catalog::from_json_str` 與 `Detector` 離線偵測（Rust crate 另有內建清單可用）。

## 2. 與 Rust 遊戲清單格式的對齊

本分支開發過程中，透過 `git show` 讀取本地 `t3/game-catalog-detection` 分支的提交（**未合併其分支、未修改其工作區**）：

- `23106e2` `feat(core): 新增版本化公共遊戲清單與載入驗證`（`crates/savehub-core/src/catalog.rs`、`data/game-catalog.json`）
- `653d7a8` `feat(core): 實作平台存檔偵測與規則建議`（`detection.rs`）
- `0dcb191` `feat(core): 實作建議確認與同步目標套用介面`（`confirmation.rs`，讀取時分支 HEAD 為 `0dcb191061f3b25ff84a11388d585745d0442b8c`）

後端資料結構與該分支 `catalog.rs` 的 serde 結構**逐欄位對齊**（camelCase、`deny_unknown_fields` 對應 Go `DisallowUnknownFields`、OpenAPI `additionalProperties: false`）：

| Rust 型別（`catalog.rs`） | Server / OpenAPI 結構 | 說明 |
| --- | --- | --- |
| `Catalog` | `CatalogBundle` | `{ schemaVersion, revision, games }`，匯入/匯出檔案格式；可直接交給 `Catalog::from_json_str` |
| `CatalogGame` | `CatalogGame` | 投稿 body 與 `entries[].game` 的內容；`id` 為 slug（JSON 的 `kind` 欄位對應 Rust `entry_kind`） |
| `RuleProfile` | `CatalogProfile` | 一個遊戲可有多個平台 / runtime 的 profile |
| `TargetTemplate` | `CatalogTarget` | `key`、`kind`（`file`/`directory`）、`relativePath`、`includePatterns`、`excludePatterns` |
| `SourceReference` | `CatalogSourceReference` | `url`、`title`、`kind`（`SourceKind` snake_case）、`verifiedAt`（`YYYY-MM-DD`） |
| `LocationBase` / `Runtime` / `EntryKind` / `SourceKind` | 同名 enum 值 | snake_case / lowercase 字串完全一致 |

### 與 Rust `validate` 的差異（只嚴不寬，保證匯出可被 Rust 載入）

Server 驗證以 Rust `Catalog.validate()` / `validate_game` / `validate_profile` / `validate_patterns` 為基準，並額外加上安全限制。因此**所有通過 server 驗證並匯出的規則，必定通過 Rust `Catalog::from_json_str` 驗證**。額外限制如下：

1. **平台值**：`profiles[].platforms` 與查詢參數 `platform` 只接受 `windows`、`linux`。
   - 原因：Rust `catalog.rs` 的 `Platform` enum 在 `0dcb191` 只有 `Windows`、`Linux`。若 server 接受 `android` 並匯出，Rust `Catalog::from_json_str` 會因未知 variant 而解析失敗。
   - Android（Winlator / mtool 本地遊戲庫）若要套用清單，需待後續 Rust `Platform` 擴充或整合階段定義對應關係（見第 9 節）。
2. **Glob 取交集**：pattern 同時須符合 Rust `validate_patterns`（相對路徑、無空片段或 `..`、非 `./` 開頭、非絕對路徑、`includePatterns` 非空）與跨平台 `portableGlob` 子集（對齊 `b24a8fe` / `dbf9a8f`：每段最多一個 `*`、開頭 `**/`、結尾 `/**`，不含 `?` `[]` `{}` `\`，不分大小寫）。
   - 這保證規則之後轉成伺服器 `sync_targets` 時，不論 `fix/server-snapshot-integrity` 是否已合入，`POST /sync-targets` 與 `PUT /sync-targets/{id}` 都不會因 glob 格式回 400。
   - Rust 內建 `game-catalog.json` 中使用的所有 pattern（`*.rpgsave`、`*.rmmzsave`、`Save*.rvdata2`、`*.zip`、`*.sav`、`*.plr` 等）都已在此交集內。
3. **路徑額外拒絕**：除 Rust `validate_rel_path` 規則（空字串 `""` 代表基底本身、拒絕 `.`/`..`、開頭結尾 `/`、反斜線、控制字元、`< > : " | ? *`、任何片段大小寫為 `.savehub`、全長 1024 bytes、單片段 255 bytes）外，額外拒絕開頭 `~` 與 `$`、`%`（防止家目錄或環境變數路徑），且 `kind=file` 的 `relativePath` 不可是腳本或可執行檔副檔名（`.exe` `.bat` `.cmd` `.ps1` `.sh` `.bash` `.msi` `.dll` `.com` `.scr`）。
4. **文字欄位安全**：`name`、`aliases`、`engine`、`sources[].title`、`profiles[].note` 拒絕控制字元、反斜線、開頭 `/` 或 `~`、磁碟機前綴（如 `C:`）、反引號 `` ` `` 或 `$(` 指令替換語法，以及疑似憑證標記（`-----BEGIN `、`password=`、`token=`、`api_key=`、`authorization:` 等，不分大小寫）。

### 大小與數量上限總表

| 項目 | 上限 / 範圍 |
| --- | --- |
| HTTP 投稿 request body | **256 KiB**（`MaxBytesReader` 強制限制，超限回 400 `validation_error`） |
| CLI 匯入 JSON 大小 | **4 MiB**（與 Rust `MAX_CATALOG_BYTES` 相同） |
| `CatalogBundle.schemaVersion` / `revision` | `1`（`const`）/ `>= 1` 整數 |
| `CatalogBundle.games` | 1 到 10,000 筆，`id` 不可重複 |
| `id`（slug）與 `profiles[].id` | 1–64 bytes，`^[a-z0-9][a-z0-9-]{0,63}$`；`profiles[].id` 在同一遊戲內唯一 |
| `name` / `aliases` / `engine` | `name` 1–128 字；`aliases` 0–32 筆（每筆 1–128 字，不可與 `name` 或其他別名不分大小寫重複）；`engine` 選填 1–64 字 |
| `kind` | `game` 或 `engine`（JSON 欄位名固定為 `kind`） |
| `steamAppId` | 選填整數 `1` 到 `4294967295`（u32 正整數）；Proton profile 必填 |
| `sources` | 1–16 筆；`url` 為 `https://`（9–2048 字、不含空白或帳密 userinfo）、`title` 1–200 字、`verifiedAt` `YYYY-MM-DD`（月 1–12、日 1–31） |
| `profiles` | 1–16 個；`platforms` 1–2 個且不重複（`windows`/`linux`） |
| `markers` / `installDirNames` | 各最多 16 / 8 筆；`installDirNames` 只能是單一資料夾名稱且 `base` 必須為 `game_root` |
| `targets` | 1–32 筆；`key` 同 `SyncTargetKey`（`^[a-z0-9][a-z0-9_-]{0,63}$`）且同 profile 內唯一；`relativePath` 前綴不可重疊（不分大小寫） |
| `includePatterns` / `excludePatterns` | 各最多 100 筆、每筆 1–256 字。`includePatterns` 省略時預設 `["**/*"]`，明確傳 `[]` 會被拒絕；`excludePatterns` 省略或 `[]` 代表無額外排除 |
| `note` / `reviewNote` | `note` 選填 1–512 字（空字串會被拒絕，不會輸出空 `note`）；管理員備註 / 駁回原因最多 500 字 |
| 投稿頻率與查詢 | 每位使用者每小時最多 60 筆投稿（超過回 429 `rate_limited`）；`q` 最多 128 字；分頁 `perPage` 1–100 |

### Profile 跨欄位限制（與 Rust `validate_profile` 相同）

- `runtime=proton`：必須 `base=proton_user`、`platforms=["linux"]`（僅此一個元素），且遊戲有 `steamAppId`。
- `runtime=native`：不可使用 `base=proton_user`。
- `base` 為 `user_profile`、`documents`、`app_data`、`local_app_data`：不可包含 `linux`。
- `base` 為 `home`、`xdg_data_home`：不可包含 `windows`。

## 3. 資料表與 migration

Migration 檔案：`server/internal/server/migrations/0012_game_catalog.sql`（`Migrate` 透過 `//go:embed migrations/*.sql` 自動收錄，無須修改 `maintenance.go`）。

- `game_catalog_state`：單列資料表（`only_row`），保存全域已核准清單 `revision`（初始 1，內容有實際新增/更新時 +1）。
- `game_catalog_entries`：已核准規則（一般搜尋唯一查詢來源）。
  - `id uuid`（server 內部 UUID）、`slug`（`CatalogGame.id`，UNIQUE）、`name`、`aliases`（`text[]`）、`data`（完整 `CatalogGame` JSONB）、`version`（同 slug 內容實際改變才 +1）、`created_at`、`updated_at`。
- `game_catalog_submissions`：投稿（與已核准表完全隔離）。
  - `id uuid`、`user_id`（`ON DELETE CASCADE`）、`slug`、`status`（`pending` / `approved` / `rejected`，預設 `pending`）、`data`（`CatalogGame` JSONB）、`review_note`、`catalog_entry_id`（核准後連結到 `game_catalog_entries`，可為 NULL）、`created_at`、`reviewed_at`。
  - `CHECK` 約束保證 `pending` 時 `reviewed_at IS NULL`，其餘狀態 `reviewed_at IS NOT NULL`。

### 與其他分支 migration 的交界（整合時注意）

- 本 migration 依任務指定編號為 `0012_game_catalog.sql`。`Migrate` 依檔名排序執行，並檢查 `schema_migrations` 內是否存在本次 binary 未收錄的 migration 名稱（存在則回報「資料庫由較新的版本建立，不支援降版」）。
- 若合入含有 `0002`–`0011` migration 的其他分支，**最終合入 `master` 的 `migrations/` 目錄必須完整包含所有先前已套用過的 migration 檔案**，不可只留 `0001` 與 `0012` 就對已套用其他 migration 的資料庫啟動舊 binary。

## 4. HTTP API（OpenAPI）

所有端點皆需 `Authorization: Bearer <access token>`（無公開端點）。契約見 `api/openapi.yaml` 的 `game-catalog` tag。

| 方法與路徑 | 說明 | 主要錯誤碼 |
| --- | --- | --- |
| `GET /api/v1/game-catalog/entries` | 查詢**已核准**規則；查詢參數 `q`（名稱、slug、引擎或別名子字串，不分大小寫）、`platform`（`windows` 或 `linux`）、`page`、`perPage` | 400 `validation_error`、401 |
| `GET /api/v1/game-catalog/entries/{entryId}` | 依 server 規則 UUID 取得單筆已核准規則 | 401、404 `game_catalog_entry_not_found` |
| `POST /api/v1/game-catalog/submissions` | 投稿一筆 `CatalogGame`；**強制建立為 `pending`** | 400 `validation_error`、401、409 `game_catalog_duplicate_submission`（同使用者同 slug 已有 pending 投稿）、429 `rate_limited` |
| `GET /api/v1/game-catalog/submissions` | 列出**本人**投稿；查詢參數 `status`（選填 `pending`/`approved`/`rejected`）、`page`、`perPage`；新到舊排序 | 400、401 |
| `GET /api/v1/game-catalog/submissions/{submissionId}` | 取得本人單筆投稿；他人投稿 ID 一律 404 | 401、404 `game_catalog_submission_not_found` |

### 安全與隱私保證

- 投稿 body 直接 decode 進 `catalogGame`（不是外層包 `status` 的 DTO）並開啟 `DisallowUnknownFields()`，因此即使投稿者塞入 `"status": "approved"` 或 `"script": "..."` 也只會得到 400 `validation_error`，**永不可能由 client 指定審核狀態**。
- `game_catalog_submissions` 與 `game_catalog_entries` 是兩張表；只有本機管理指令 `approve` 與 `import` 會寫入 `game_catalog_entries`。
- 查詢與投稿回應不暴露他人身分（`GameCatalogSubmission` 不含 `userId`）。

### 回應範例

`GET /api/v1/game-catalog/entries?platform=windows&q=rpg` 回傳 `200`：

```json
{
  "entries": [
    {
      "id": "019b...-server-uuid",
      "version": 1,
      "game": {
        "id": "rpg-maker-mv",
        "name": "RPG Maker MV",
        "aliases": ["RPGMV"],
        "engine": "RPG Maker MV",
        "kind": "engine",
        "sources": [
          {
            "url": "https://example.com/rpg-maker-mv",
            "title": "公開來源說明",
            "kind": "official_wiki",
            "verifiedAt": "2026-12-27"
          }
        ],
        "profiles": [
          {
            "id": "local-game-dir",
            "platforms": ["windows", "linux"],
            "runtime": "native",
            "base": "game_root",
            "anchorPath": "",
            "markers": ["www/js/rpg_core.js"],
            "installDirNames": [],
            "targets": [
              {
                "key": "save",
                "kind": "directory",
                "relativePath": "www/save",
                "includePatterns": ["*.rpgsave"],
                "excludePatterns": []
              }
            ]
          }
        ]
      },
      "createdAt": "2026-12-27T13:00:00Z",
      "updatedAt": "2026-12-27T13:00:00Z"
    }
  ],
  "revision": 3,
  "meta": { "total": 1, "page": 1, "perPage": 20, "totalPages": 1 }
}
```

`POST /api/v1/game-catalog/submissions` 回傳 `201`，外層為 `id`（投稿 UUID）、`game`（完整 `CatalogGame`）、`status`（`pending`）、`reviewNote`（`""`）、`catalogEntryId`（`null`）、`createdAt`、`reviewedAt`（`null`）。

## 5. NAS 本機管理指令

管理者在 NAS 本機（Docker 容器內或主機上的 `savehub-api`）執行；不開放 HTTP。`main.go` 在 `Migrate` 之後、`AttachStorage` 之前執行此子指令，因此管理清單不需要 blob 目錄可用，也不會啟動 API 監聽或觸發 cleanup。

```text
savehub-api catalog list [--status pending|approved|rejected|all] [--limit N]
savehub-api catalog show <submissionId>
savehub-api catalog approve <submissionId> [--note <文字>]
savehub-api catalog reject <submissionId> --reason <文字>
savehub-api catalog import [--on-conflict update|skip|error] <Catalog JSON 路徑或 ->
savehub-api catalog export [Catalog JSON 路徑或 -]
```

- 旗標可放在位置參數前或後（自訂解析器，支援 `--flag value` 與 `--flag=value`）。
- `list` 預設列出 `pending` 投稿（`--limit` 預設 50、範圍 1–200），以 TSV 印出 `ID / STATUS / SLUG / NAME / USER / CREATED_AT`。
- `show` 以美化 JSON 印出投稿內容、`username`，並附 `existingEntryVersion`：
  - `null` 表示此 slug 尚未在已核准清單中（核准後為新增）；
  - 數字表示已存在同 slug 已核准規則（目前版本），核准將會覆寫其內容並使版本 +1。管理者應先 `show` 檢視再決定核准或駁回。
- `approve`：只在 `pending` 狀態可執行（transaction 內 `FOR UPDATE` 鎖定）。核准後將規則 upsert 至已核准表（此時視為同樣更新已核准內容），投稿狀態改 `approved`、記錄 `catalog_entry_id` 與 `reviewed_at`。非 `pending` 投稿重複核准或駁回會回錯。
- `reject`：必須提供非空白 `--reason`（1–500 字），投稿者可在 `GET /game-catalog/submissions` 的 `reviewNote` 看到原因。

### Docker Compose 操作範例

在專案根目錄（含 `deploy/compose.yaml`）操作。管道傳輸 JSON 時建議加 `-T` 關閉 TTY：

```bash
# 查看待審投稿並檢視內容
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog list
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog show <submissionId>

# 核准或駁回
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog approve <submissionId> --note "已確認"
docker compose -f deploy/compose.yaml exec savehub-api savehub-api catalog reject <submissionId> --reason "包含個人絕對路徑"

# 從 NAS 主機檔案匯入（stdin 方式避免容器內掛載路徑問題）
docker compose -f deploy/compose.yaml exec -T savehub-api savehub-api catalog import - < my-catalog.json

# 匯出已核准清單到 NAS 主機檔案（stdout 為純 JSON，slog 日誌走 stderr）
docker compose -f deploy/compose.yaml exec -T savehub-api savehub-api catalog export - > approved-catalog.json
```

## 6. 匯入格式與識別、重複、衝突處理

匯入檔案就是 Rust `Catalog` 結構（可直接匯入 Rust `data/game-catalog.json` 這類檔案）：

```json
{
  "schemaVersion": 1,
  "revision": 1,
  "games": [
    {
      "id": "rpg-maker-vx-ace",
      "name": "RPG Maker VX Ace",
      "aliases": ["VX Ace", "RPGMVXAce"],
      "engine": "RPG Maker VX Ace",
      "kind": "engine",
      "sources": [
        {
          "url": "https://example.com/vxace-save-info",
          "title": "VX Ace 存檔位置公開說明",
          "kind": "community_reference",
          "verifiedAt": "2026-12-27"
        }
      ],
      "profiles": [
        {
          "id": "local-game-dir",
          "platforms": ["windows", "linux"],
          "runtime": "native",
          "base": "game_root",
          "anchorPath": "",
          "markers": ["Data/System.rvdata2"],
          "installDirNames": [],
          "targets": [
            {
              "key": "save",
              "kind": "directory",
              "relativePath": "",
              "includePatterns": ["Save*.rvdata2"],
              "excludePatterns": []
            }
          ],
          "note": "預設在遊戲根目錄存檔"
        }
      ]
    }
  ]
}
```

### 識別與重複規則

1. **識別鍵**：已核准規則以 `games[].id`（slug）識別，對應 `game_catalog_entries.slug` 的 UNIQUE 約束。不同 `id` 即使 `name` 相同也是不同清單項目。
2. **匯入前驗證（在開啟寫入交易前完成）**：
   - 檔案大小 ≤ 4 MiB；JSON 結構與未知欄位嚴格檢查（含任何一層多出欄位即拒絕，與 Rust `deny_unknown_fields` 對齊）。
   - `schemaVersion == 1`、`revision >= 1`、`games` 數量 1–10000。
   - 逐筆執行 `validateCatalogGame`，並檢查整個檔案內 `id` 不重複。
   - **任何一筆失敗即整批拒絕，資料庫完全不改動**。
3. **與既有已核准內容比對**（在單一 transaction 內逐筆以 `FOR UPDATE` 鎖定 slug）：
   - 不存在該 slug → 新增（`version = 1`），結果記為 `inserted`。
   - 已存在且內容完全相同（以正規化後的 `CatalogGame` 結構比較）→ `unchanged`，不改寫、不遞增 `version`。
   - 已存在但內容不同 → **依 `--on-conflict` 策略處理衝突**：

| `--on-conflict` | 不同內容衝突時行為 | 適用情境 |
| --- | --- | --- |
| `update`（預設） | 以匯入內容覆寫既有已核准內容，`version` + 1，結果記為 `updated` | 例行匯入更新清單版本 |
| `skip` | 保留本 NAS 既有已核准內容不變，結果記為 `skipped` | 只想補充新遊戲、不覆蓋本機已調整規則 |
| `error` | 立即回傳錯誤並讓**整個 transaction 回滾**（含本次已處理的其他筆也不會寫入） | 希望嚴格檢查本地自訂規則與外部更新是否衝突 |

- **全域 `revision` 遞增**：一次 `import` 或 `approve` 只要有任何一筆 `inserted` 或 `updated`（`inserted + updated > 0`），`game_catalog_state.revision` 就 +1（每次操作最多 +1，不是每筆 +1）；若全部為 `unchanged` / `skipped` 則不變。
- **匯入檔中的 `revision`**：只驗證 `>= 1` 格式，不直接採用為伺服器 revision（避免外部檔案把本機 revision 倒轉）；匯出時輸出的是本 NAS 目前的 `revision`。
- **原子性與檔案安全**：匯入在單一 DB transaction 中執行（任何寫入失敗整批回滾）。匯出以單一唯讀 transaction 讀取 `revision` 與所有規則，按 `slug` 排序後輸出（不含任何本機 DB UUID 或投稿者身分），寫入指定檔案時先寫同目錄暫存檔（權限 `0600`）再原子 rename，避免留下半個檔案。匯出時若已核准清單為 0 筆會回錯（因 Rust `Catalog` 要求至少 1 筆 `games`）。

## 7. 各端整合指南

### Rust 客戶端（Windows GUI / Linux CLI，`savehub-core`）

`GET /game-catalog/entries` 回傳的每個 `entry.game` 就是一個完整的 `CatalogGame` JSON。要把多筆結果餵給現成的 `Detector`（其建構子會呼叫 `catalog.validate()`），只需組成 `Catalog` JSON：

```rust
use serde_json::json;
use savehub_core::catalog::Catalog;
use savehub_core::detection::Detector;

// 建議以 perPage=100 逐頁拉取，並確認每一頁回傳的 revision 相同（若中途 revision 變了，重拉一次即可）：
let entries_json = json!({
    "schemaVersion": 1,
    "revision": page_revision, // GET /entries 回應頂層的 revision
    "games": collected_entries.iter().map(|e| e["game"].clone()).collect::<Vec<_>>(),
})
.to_string();

// 這一步同時完成完整驗證與載入；之後可將此 JSON 存到本機 cache 供離線使用
let catalog = Catalog::from_json_str(&entries_json)?;
let detector = Detector::new(&catalog)?;
```

- **查詢後使用**：`Catalog::search(query)` 本身就能依名稱、別名、`id`、引擎搜尋；離線時直接對快取的 `Catalog` 呼叫 `search` 或 `Detector::detect` 即可，不需聯網。
- **套用規則**：沿用 `t3/game-catalog-detection` 的 `Detector` → `ConfirmationDraft` → `confirm` → `apply` 流程（使用者明確確認後才建立遊戲/同步目標並以 `linked=false` 綁定，不會自動同步）。因為 server 已用 portable glob 子集驗證過 `includePatterns`/`excludePatterns`，`confirmation.rs` 呼叫 server `update_target` 時不會觸發 portable glob 400。
- **`sources` URL**：只供 UI 顯示「來源參考」連結，由使用者點擊才開啟瀏覽器；server 與 client core 都不應自動抓取這些 URL 的內容當成規則或腳本。

### OpenAPI 契約對應

- `api/openapi.yaml` 新增 tag `game-catalog`、4 個路徑（共 5 個 method-path 端點）與 schema：`CatalogSlug`、`CatalogGlobPattern`、`CatalogSourceKind`、`CatalogSourceReference`、`CatalogTarget`、`CatalogProfile`、`CatalogGame`、`CatalogBundle`、`GameCatalogEntry`、`GameCatalogEntryListResponse`、`GameCatalogSubmissionStatus`、`GameCatalogSubmission`、`GameCatalogSubmissionListResponse`。
- 所有 `Catalog*` 物件都設了 `additionalProperties: false`，與 server 的 `DisallowUnknownFields()` 一致；產生 OpenAPI client 時可對應到含 `deny_unknown_fields` 的模型。
- `ErrorCode` enum 新增：`game_catalog_entry_not_found`、`game_catalog_submission_not_found`、`game_catalog_duplicate_submission`。
- 既有 `TestRoutesMatchOpenAPI` 會比對 `routes()` 與 YAML 路徑，兩者已同步新增相同 5 條 method-path。

## 8. 程式交界與未竟整合事項

### 對既有檔案的最小修改

- `server/internal/server/server.go`：`routes()` 只在回傳 slice 尾端接上 `s.catalogRoutes()...`（2 行 diff）。新增路由全部定義於新檔 `catalog.go`。
- `server/cmd/savehub-api/main.go`：新增 `catalog` 子指令白名單與分派到 `srv.RunCatalogAdmin(ctx, args, os.Stdin, os.Stdout)`，並在 `usage` 字串加一行說明（約 10 行 diff）。所有 CLI 邏輯都在新檔 `catalog_admin.go`。
- `server/internal/server/migrations/0012_game_catalog.sql`：獨立 migration；`0001_init.sql` 與 `maintenance.go` 未更動。
- `server/internal/server/games.go` 與 `paths.go`：**未更動**（重用同 package 既有的 `targetKeyRE` 與 `checkPath` 概念，其中 catalog 相對路徑改用與 Rust 完全對齊的 `checkCatalogRelPath`；`catalogPortableGlob` 採獨立函式名，避免與 `b24a8fe` 的 `portableGlob` 在合併時重複定義）。

### 未竟整合事項（後續另派整合或驗證）

1. **Rust / 其他客戶端 API 呼叫層**：本任務只實作後端、migration、OpenAPI 與文件；`crates/savehub-core/src/api.rs` 的 HTTP client method（如 `catalog_entries` / `submit_catalog`）與 GUI / CLI UI 接入尚未實作（屬於 `t3/game-catalog-detection` 或後續 client 整合工作）。Rust 端的 `catalog.rs` 目前也還沒有「從 server 拉取並合併本機快取」的專用函式，客戶端可依第 7 節片段先組出 `Catalog` JSON 再交給 `Catalog::from_json_str`。
2. **Android / 平台列舉**：Rust `catalog::Platform` 目前只有 `windows`、`linux`，本後端為保持匯入/匯出 100% 相容而同步限制為這兩種平台值；Android 若要正式支援清單搜尋與規則套用，需先由核心整合決定 `Platform`（及 Android `LocationBase` / SAF 基底）的擴充方式。
3. **本分支後的本地 `master` 變動與 migration 順序**：開發開始時已合併本地 `master`（當時 `f111607`，Already up to date）；開發期間本地 `master` 已被其他工作推進，且其他分支有 `0002`–`0011` 等 migration 與 `portableGlob`。合回 `master` 前需由整合者確認所有 migration 檔案齊全（見第 3 節），並以 `git merge --no-ff` 合併。
4. **尚未執行任何編譯或測試**：依任務硬性限制（禁止編譯、建置、測試、lint、執行程式與驗證器），本次只做了靜態審查並撰寫測試原始碼（`server/internal/server/catalog_test.go`，含不需 DB 的純單元測試與使用 `TEST_DATABASE_URL` 的整合測試）。後續整合時需由有執行權限的環境跑 `go test ./...`（含 `TEST_DATABASE_URL`）與 OpenAPI 驗證器檢查 YAML。
