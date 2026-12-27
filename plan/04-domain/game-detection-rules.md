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

## 後期：公共遊戲清單庫（自架模式）

依 2026-12-27 已確認決策，清單由**自架伺服器內建**並支援匯入更新，匯入內容由 **NAS 管理員審核**批准後才生效，不依賴外部公共查詢服務。清單保存：

- 遊戲名稱。
- 遊戲別名。
- 遊戲引擎。
- 常見存檔位置。
- include / exclude patterns。
- 平台差異。
- 使用者提交的規則。

使用者可以透過遊戲名稱搜尋並套用建議設定。

## 初始內建規則

即使 MVP 不依賴自動偵測，也可內建少量 helper：

- RPG Maker MV：`www/save`、`*.rpgsave`。
- RPG Maker MZ：遊戲根目錄下的 `save`、`*.rmmzsave`（MZ 桌面版 `package.json` 的 `main` 是根目錄 `index.html`，存檔副檔名為 `.rmmzsave`；不含 `*.rmmzsave_` 寫入暫存檔）。
- RPG Maker VX Ace：`Save*.rvdata2`。

這些只作提示，不自動套用。先前文件把 MZ 與 MV 合併寫成 `www/save` / `*.rpgsave`，已依公開 `rmmz_managers.js` 的 `StorageManager` 路徑與副檔名更正。

## 後期核心實作與確認流程（Phase 5 前置）

Rust `savehub-core` 先提供新模組（`catalog`、`detection`、`confirmation`），詳見 [對接文件](../../docs/game-catalog.md)：

- 版本化 JSON（`schemaVersion`、`revision`）、`deny_unknown_fields`、glob / 相對路徑 / target key / server 長度上限驗證，以及公開來源 URL 與查證日期。
- 內建少量經公開官方支援、官方 wiki 或核心腳本核對的引擎與遊戲規則；不臆造未確認商業遊戲資料。Android 原生遊戲路徑與 Steam Cloud `userdata/<userID>` 路徑不納入自動建議。
- 支援 Windows、Linux 原生與 Linux Steam Proton（含 `libraryfolders.vdf` 次要遊戲庫）路徑偵測，以及按名稱 / 別名搜尋後指定位置預覽。
- 流程固定為：`偵測 / 搜尋` → `顯示建議、來源與警告` → `使用者編輯並勾選目標` → `confirm` 產生帶完整性 token 的計劃 → 使用者明確觸發 `apply`。
- `apply` 只建立遊戲、更新目標 patterns 並以 `linked = false` 綁定路徑，不觸發同步、不改寫遊戲檔；後續必須由使用者完成既有首次連結流程才開始同步。
- 自架伺服器種子／匯入驗證、NAS 管理員審核 API 與 UI、一般客戶端拉取已批准清單的串接，以及 UI / CLI / Android Kotlin 對接由後續工作完成（schema 對齊清單見 [對接文件](../../docs/game-catalog.md#7-自架伺服器清單-schema-與審核流程對齊)）。
