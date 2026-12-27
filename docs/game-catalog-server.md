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

對齊基準是 `t3/game-catalog-detection` 的 `565b1591eb44486ff31ed722f4fe1f5ec31df8c6`（`crates/savehub-core/src/catalog.rs` 與 `data/game-catalog.json`）。本分支只以 `git show` 讀取，沒有合入該分支。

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
   - 原因：Rust `catalog.rs` 的 `Platform` enum 只有 `Windows`、`Linux`。若 server 接受 `android` 並匯出，Rust `Catalog::from_json_str` 會因未知 variant 而解析失敗。
   - Android（Winlator / mtool 本地遊戲庫）若要套用清單，需待後續 Rust `Platform` 擴充或整合階段定義對應關係（見第 7 節）。
2. **Glob**：與 Rust `validate_patterns` 相同，並直接呼叫同步目標使用的 `portableGlob`，因此規則轉成同步目標時不會被拒絕。
3. **路徑額外拒絕**：除 Rust `validate_rel_path` 規則（空字串 `""` 代表基底本身、拒絕 `.`/`..`、開頭結尾 `/`、反斜線、控制字元、`< > : " | ? *`、任何片段大小寫為 `.savehub`、片段以空白或 `.` 結尾、全長 1024 bytes、單片段 255 bytes）外，額外拒絕開頭 `~` 與 `$`、`%`（防止家目錄或環境變數路徑），且 `kind=file` 的 `relativePath` 不可是腳本或可執行檔副檔名（`.exe` `.bat` `.cmd` `.ps1` `.sh` `.bash` `.msi` `.dll` `.com` `.scr`）。
4. **文字欄位安全**：`name`、`aliases`、`engine`、`sources[].title`、`profiles[].note` 拒絕控制字元、反斜線、開頭 `/` 或 `~`、磁碟機路徑（如 `C:/`）、反引號 `` ` `` 或 `$(` 指令替換語法，以及疑似憑證標記（`-----BEGIN `、`password=`、`token=`、`api_key=`、`authorization:` 等，不分大小寫）。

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

Migration 檔案：`server/internal/server/migrations/0012_game_catalog.sql`（`Migrate` 透過 `//go:embed migrations/*.sql` 自動收錄）。

- `game_catalog_state`：單列資料表（`only_row`）。`revision` 是已核准清單的版本，內容有實際新增或更新時 +1；`seed_revision` 是已補入的內建種子版本。
- `game_catalog_entries`：已核准規則（一般搜尋唯一查詢來源）。
  - `id uuid`（server 內部 UUID）、`slug`（`CatalogGame.id`，UNIQUE）、`name`、`aliases`（`text[]`）、`data`（完整 `CatalogGame` JSONB）、`version`（同 slug 內容實際改變才 +1）、`created_at`、`updated_at`。
- `game_catalog_submissions`：投稿（與已核准表完全隔離）。
  - `id uuid`、`user_id`（`ON DELETE CASCADE`）、`slug`、`status`（`pending` / `approved` / `rejected`，預設 `pending`）、`data`（`CatalogGame` JSONB）、`review_note`、`catalog_entry_id`（核准後連結到 `game_catalog_entries`，可為 NULL）、`created_at`、`reviewed_at`。
  - `CHECK` 約束保證 `pending` 時 `reviewed_at IS NULL`，其餘狀態 `reviewed_at IS NOT NULL`。
  - 部分唯一索引保證同一使用者對同一 slug 最多一筆 `pending` 投稿，同時送出兩筆時也成立。

### 內建種子

Server 內嵌 `server/internal/server/seed/game-catalog.json`（目前 7 筆），`Migrate` 套用 migration 後補入，因此全新安裝不需任何操作就能搜尋。

- 同一個種子 `revision` 只處理一次；升級後種子 `revision` 變大時才會再補一次。
- 只新增缺少的規則，**不覆寫**清單中已有的同 slug 規則。升級後若要採用新版種子對既有規則的修正，由管理員以 `catalog import` 匯入該檔案。
- 補入失敗只記錄 `game catalog seed failed`，不會讓服務無法啟動，下次啟動時重試。

## 4. HTTP API（OpenAPI）

所有端點皆需 `Authorization: Bearer <access token>`（無公開端點）。契約見 `api/openapi.yaml` 的 `game-catalog` tag。

| 方法與路徑 | 說明 | 主要錯誤碼 |
| --- | --- | --- |
| `GET /api/v1/game-catalog/entries` | 查詢**已核准**規則；查詢參數 `q`（名稱、slug、引擎或別名子字串，不分大小寫）、`platform`（`windows` 或 `linux`）、`page`、`perPage` | 400 `validation_error`、401 |
| `GET /api/v1/game-catalog/bundle` | 下載完整的已核准清單，body 就是 Rust `Catalog` JSON，與 `catalog export` 相同 | 401 |
| `GET /api/v1/game-catalog/entries/{entryId}` | 依 server 規則 UUID 取得單筆已核准規則 | 401、404 `game_catalog_entry_not_found` |
| `POST /api/v1/game-catalog/submissions` | 投稿一筆 `CatalogGame`；**強制建立為 `pending`** | 400 `validation_error`、401、409 `game_catalog_duplicate_submission`（同使用者同 slug 已有 pending 投稿）、429 `rate_limited` |
| `GET /api/v1/game-catalog/submissions` | 列出**本人**投稿；查詢參數 `status`（選填 `pending`/`approved`/`rejected`）、`page`、`perPage`；新到舊排序 | 400、401 |
| `GET /api/v1/game-catalog/submissions/{submissionId}` | 取得本人單筆投稿；他人投稿 ID 一律 404 | 401、404 `game_catalog_submission_not_found` |

### 安全與隱私保證

- 投稿 body 直接 decode 進 `catalogGame`（不是外層包 `status` 的 DTO）並開啟 `DisallowUnknownFields()`，因此即使投稿者塞入 `"status": "approved"` 或 `"script": "..."` 也只會得到 400 `validation_error`，**永不可能由 client 指定審核狀態**。
- `game_catalog_submissions` 與 `game_catalog_entries` 是兩張表；只有內建種子與本機管理指令 `approve`、`import` 會寫入 `game_catalog_entries`。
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
savehub-api catalog approve <submissionId> [--note <文字>] [--on-conflict error|update]
savehub-api catalog reject <submissionId> --reason <文字>
savehub-api catalog import [--on-conflict update|skip|error] <Catalog JSON 路徑或 ->
savehub-api catalog export [Catalog JSON 路徑或 -]
```

- 旗標可放在位置參數前或後（自訂解析器，支援 `--flag value` 與 `--flag=value`）。
- `list` 預設列出 `pending` 投稿（`--limit` 預設 50、範圍 1–200），以 TSV 印出 `ID / STATUS / SLUG / NAME / USER / CREATED_AT`。
- `show` 印出投稿內容、`username` 與 `existingEntry`。`existingEntry` 是清單中同 slug 的現有規則，`null` 表示核准後為新增；不是 `null` 時請先比較兩者。
- `approve`：只能核准 `pending` 投稿。清單已有同 slug 且**內容不同**的規則時預設拒絕，投稿維持 `pending`；確認要覆寫才加 `--on-conflict update`，該規則 `version` +1。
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
| `update`（預設） | 以匯入內容覆寫既有已核准內容，`version` + 1，結果記為 `updated`，並印出被覆寫的 slug | 例行匯入更新清單版本 |
| `skip` | 保留本 NAS 既有已核准內容不變，結果記為 `skipped` | 只想補充新遊戲、不覆蓋本機已調整規則 |
| `error` | 立即回傳錯誤並讓**整個 transaction 回滾**（含本次已處理的其他筆也不會寫入） | 希望嚴格檢查本地自訂規則與外部更新是否衝突 |

- **全域 `revision` 遞增**：一次 `import` 或 `approve` 只要有任何一筆 `inserted` 或 `updated`（`inserted + updated > 0`），`game_catalog_state.revision` 就 +1（每次操作最多 +1，不是每筆 +1）；若全部為 `unchanged` / `skipped` 則不變。
- **匯入檔中的 `revision`**：只驗證 `>= 1` 格式，不直接採用為伺服器 revision（避免外部檔案把本機 revision 倒轉）；匯出時輸出的是本 NAS 目前的 `revision`。
- **大小保護**：核准或匯入後，整份清單若會超過 10,000 筆或 4 MiB 就整批回滾，否則所有 Rust client 都會拒絕載入。
- **原子性與檔案安全**：匯入在單一 transaction 中執行，任何失敗都整批回滾。匯出的 `revision` 與規則由同一個 SQL 讀出，不含 DB UUID 或投稿者身分；寫入檔案時先寫暫存檔（權限 `0600`）再改名，避免留下半個檔案。

## 7. 各端整合指南

### Rust 客戶端（Windows GUI / Linux CLI，`savehub-core`）

`GET /api/v1/game-catalog/bundle` 的 body 就是 `Catalog` JSON，沒有外層：

```rust
let text = /* GET /api/v1/game-catalog/bundle 的 body */;
let catalog = Catalog::from_json_str(&text)?;   // 驗證通過後才把 text 寫入本機快取
let detector = Detector::new(&catalog)?;
```

- **離線與失敗**：拉取或驗證失敗時沿用最後一份通過驗證的快取，沒有快取則用 `Catalog::builtin()`。清單問題不可擋住手動同步。
- **判斷更新**：以 `GET /game-catalog/entries?perPage=1` 的 `revision` 與快取比較，**不同就整份取代**，不要用「較大才取代」。快取須以 server 位址區分（Rust 實作另以帳號區分）。原因：
  - server 的 `revision` 是該台 NAS 自己的計數（全新安裝補入種子後為 2），與 Rust 內建清單的 `revision` 是兩套編號，不可互相比較；
  - NAS 從備份還原後，`revision` 可能變小。
- **搜尋**：離線用 `Catalog::search`；線上可用 `GET /game-catalog/entries?q=`。兩者比對的欄位相同（名稱、別名、`id`、引擎），但排序不同：Rust 依相符程度，server 依名稱。
- **套用規則**：沿用 `Detector` → `ConfirmationDraft` → `confirm` → `apply`，由使用者確認後才建立並綁定。清單的 glob 與同步目標用同一個 `portableGlob` 檢查，`update_target` 不會因格式被拒。
- **投稿**：把一筆 `CatalogGame` 直接 POST 到 `/game-catalog/submissions`，不要加外層。
- **`sources` URL**：只供使用者點擊，server 與 client 都不可自動抓取。

### 與 `docs/game-catalog.md` 第 7 節建議的差異

`t3/game-catalog-detection`（`565b159`）的文件第 7 節是實作前的建議。實際的管理方式以 NAS 本機指令為準，差異如下；串接時請依本文件：

| 第 7 節建議 | 實際實作 | 原因 |
| --- | --- | --- |
| `users.is_admin` 與 `/api/v1/admin/catalog/*` | 沒有管理員欄位，也沒有任何管理端點；能在 NAS 上執行 `savehub-api` 的人就是管理員 | 與 ADR-017 建立帳號的方式一致，審核入口不暴露到外網 |
| 匯入檔先存成 `pending_review`，再另外批准 | 匯入由管理員在本機執行，執行即代表已審核並立即生效；執行前請先檢查檔案，或先用 `--on-conflict error` 確認不會覆寫 | 匯入者與審核者是同一人，不需要兩段式流程 |
| 整份清單版本表 `game_catalog_versions` | 逐筆保存 `game_catalog_entries`，另有逐筆投稿的 `game_catalog_submissions` | 需要一般使用者逐筆投稿與審核 |
| `GET /api/v1/catalog` | `GET /api/v1/game-catalog/bundle`，body 同樣是未包裝的 `Catalog` | 與其他清單端點放在同一個路徑下 |
| `ETag` / `304` | 未實作，改以 `revision` 判斷 | 原本就列為選用 |

### Android

`platforms` 只有 `windows` 與 `linux`，查詢 `platform=android` 會回 400。Winlator / mtool 若要使用清單，可在 Kotlin 解析同一份 JSON，只取 `base=game_root` 的 profile（例如 RPG Maker），並限於 SAF 已授權的目錄；其他 `base` 沒有對應的 Android 位置。要新增平台值必須先改 Rust `Platform`，否則所有既有 Rust client 會拒絕整份清單。

## 8. 整合注意事項

1. **種子有兩份**：`server/internal/server/seed/game-catalog.json` 必須與 `crates/savehub-core/data/game-catalog.json` 逐位元組相同（Go 無法嵌入 module 外的檔案）。`TestCatalogSeedMatchesRust` 會比對兩者；本分支還沒有 Rust 那份，因此目前會略過該比對，合入 `t3/game-catalog-detection` 後自動生效。更新種子時兩份一起改，並遞增檔內 `revision`，否則既有安裝不會補入新規則。
2. **與 `t3/game-catalog-detection` 合併**：`docs/README.md` 與 `plan/07-decisions/confirmed-decisions.md` 會有文字衝突，兩邊都保留即可；該分支寫「匯入後先待審、再由管理員批准」的句子，請依 ADR-018 改為匯入即審核。
3. **migration 編號**：`Migrate` 依檔名套用尚未執行的檔案，因此 `0004`–`0011` 的分支比本分支晚合入也能正常套用。已套用 `0012` 的資料庫不可再用不含它的舊版程式啟動。曾以本分支較早的 commit 建立的測試資料庫需重建，因為 `0012` 在合入前仍有修改。
4. **Client 串接狀態**：Rust core 與 Windows 桌面版見 [game-catalog-windows.md](game-catalog-windows.md)，Android 見 [android-game-catalog.md](android-game-catalog.md)；Linux CLI 尚未呼叫這些端點。
5. **尚未執行任何驗證**：依任務限制，本分支沒有編譯、執行測試或跑 OpenAPI 驗證器。合回 `master` 前需執行 `go vet ./...` 與 `go test ./...`（須設定 `TEST_DATABASE_URL`）。
6. **沒有刪除指令**：已核准的規則可用匯入覆寫，但無法移除。
