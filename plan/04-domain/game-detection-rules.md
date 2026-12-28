# 遊戲偵測與公共遊戲清單庫

## MVP 策略

第一版不以自動遊戲偵測作為核心。使用者可以自行建立遊戲，並為該遊戲選擇多個同步檔案與目錄。

這樣可以先支援：

- RPG Maker。
- Winlator 遊戲。
- mtool 使用情境。
- 任意使用者知道位置的存檔資料夾。
- 大檔案存檔。

## 使用者自訂同步目標

每個遊戲可有多個 sync target：

```text
Game A
  - www/save/
  - config.rpgsave
  - global.rpgsave
```

## 公共遊戲清單庫（自架模式，Phase 5）

依 2026-12-27 已確認決策（ADR-018），清單由**自架伺服器內建**並支援匯入更新，不依賴外部公共查詢服務。一般使用者透過 HTTP 投稿的規則一律先進入 `pending` 待審，由 **NAS 管理員在 NAS 本機以 `savehub-api catalog` 指令**核准後才生效（不提供任何 HTTP 審核端點）；NAS 管理員在本機主動執行 `catalog import` 則執行即代表已審核並立即生效。清單保存：

- 遊戲名稱。
- 遊戲別名。
- 遊戲引擎。
- 常見存檔位置。
- include / exclude patterns。
- 平台差異。
- 使用者提交的規則。

使用者可以透過遊戲名稱搜尋並套用建議設定。

### 已確認的部署與審核方式（ADR-018）

依 2026-12-27 決策，清單採自架 NAS 伺服器內建模組，不建公有多租戶服務、不外連，可離線查詢與由 client 快取使用。資料格式與 Rust `savehub-core` 的 `Catalog` 對齊；已登入使用者可查詢已核准規則與投稿（預設 `pending`），只有 NAS 管理者以本機指令 `savehub-api catalog` 審核、駁回、匯入更新與匯出，未審或駁回內容不進入一般搜尋。後端與整合細節見 [`docs/game-catalog-server.md`](../../docs/game-catalog-server.md)。

## 初始內建規則

即使 MVP 不依賴自動偵測，也可內建少量 helper：

- RPG Maker MV：`www/save`、`*.rpgsave`。
- RPG Maker MZ：遊戲根目錄下的 `save`、`*.rmmzsave`（MZ 桌面版 `package.json` 的 `main` 是根目錄 `index.html`，存檔副檔名為 `.rmmzsave`；不含 `*.rmmzsave_` 寫入暫存檔）。
- RPG Maker VX Ace：`Save*.rvdata2`。

這些只作提示，不自動套用。先前文件把 MZ 與 MV 合併寫成 `www/save` / `*.rpgsave`，已依公開 `rmmz_managers.js` 的 `StorageManager` 路徑與副檔名更正。

## 核心實作與確認流程（Phase 5）

Rust `savehub-core` 提供三個模組（`catalog`、`detection`、`confirmation`），詳見 [對接文件](../../docs/game-catalog.md)：

- 版本化 JSON（`schemaVersion`、`revision`）、`deny_unknown_fields`、glob / 相對路徑 / target key / server 長度上限驗證，以及公開來源 URL 與查證日期。
- 內建 7 筆經公開官方支援、官方 wiki 或核心腳本核對的引擎與遊戲規則；不臆造未確認商業遊戲資料。Android 原生遊戲路徑與 Steam Cloud `userdata/<userID>` 路徑不納入自動建議。離線或清單更新失敗時，客戶端可改用這份內建清單。
- 支援 Windows、Linux 原生與 Linux Steam Proton（含 `libraryfolders.vdf` 次要遊戲庫）路徑偵測，以及按名稱 / 別名搜尋後指定位置預覽。
- 流程固定為：`偵測 / 搜尋` → `顯示建議、來源與警告` → `使用者編輯並勾選目標` → `confirm` 產生帶完整性 token 的計劃 → 使用者明確觸發 `apply`。
- `apply` 只建立遊戲、更新目標 patterns 並以 `linked = false` 綁定路徑，不觸發同步、不改寫遊戲檔；後續必須由使用者完成既有首次連結流程才開始同步。Rust core 以保存在本機的等待狀態落實，見[套用清單規則後](../02-communication/sync-flows.md#套用清單規則後)。
- `apply` 寫入 `excludePatterns` 時會保留 server 預設的 `.savehub/**`（若尚未存在則自動補上），避免把預設排除覆寫成空陣列。
- 自架伺服器的本機管理指令（`savehub-api catalog`）與查詢、投稿、完整清單下載 API 已在 `master`（ADR-018），端點為 `/api/v1/game-catalog/*`。

### 各端狀態（以 `master` 為準）

| 元件 | 狀態 |
| --- | --- |
| Server 清單 API 與本機審核、匯入匯出 | 已實作，見[遊戲規則清單後端](../../docs/game-catalog-server.md)；操作見 [NAS 管理員操作指南](../../docs/nas-operator-guide.md#離線更新遊戲規則清單) |
| Rust 偵測、建議、確認與清單 API 客戶端 | 已實作，見[對接文件](../../docs/game-catalog.md) |
| Android 搜尋、套用與投稿 | 已實作，見 [Android 自架遊戲清單介面](../../docs/android-game-catalog.md) |
| Windows GUI 搜尋、套用、投稿與首次同步 | 已實作，見 [Windows 遊戲規則清單](../../docs/game-catalog-windows.md)。套用後進入等待，須由使用者開始首次同步 |
| Linux CLI 搜尋、套用、投稿與首次同步 | 已實作，見 [Linux CLI 自架遊戲清單](../../docs/game-catalog-linux.md)。套用後須另以首次同步 token 開始；投稿檔須為一般檔案 |

「已實作」指程式碼已合入，不代表已完成測試或發布。
