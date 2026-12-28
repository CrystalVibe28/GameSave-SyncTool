# 產品願景與範圍

## 願景

SaveHub 要做成個人自架的遊戲存檔同步管理工具。第一版不假設系統能自動知道所有遊戲的存檔位置，而是讓使用者可以為每款遊戲自選多個要同步的檔案與目錄，系統負責版本化、同步、衝突保留與安全還原。

## 主要使用者

- 在 Windows 與 Android / Winlator / mtool 間遊玩同一批遊戲的玩家。
- 使用家用 NAS + Docker 自架服務的使用者。
- 有大量遊戲存檔，需要版本、備份與跨裝置同步的玩家。
- 後期希望透過公共遊戲清單庫自動套用存檔設定的使用者。

## 產品定位

- 個人自架，不先做公有多租戶 SaaS。
- 支援外網 HTTPS 存取。
- 優先支援 Windows GUI 與 Android / Winlator 使用情境。
- Linux 第一版只做 CLI。

## MVP 範圍

- 通訊架構完整規劃。
- Docker 伺服端：Go API、PostgreSQL、HTTPS reverse proxy。
- 帳號系統：本機指令建立帳號、登入、access token、refresh token。
- 使用者自選同步目標：每款遊戲可設定多個檔案與目錄。
- Windows GUI：登入、設定同步目標、自動同步、版本歷史、衝突處理。
- Rust client core：manifest、SHA-256、sync planner、備份與還原；MVP 先服務 Windows，Android 先用 Kotlin 實作相同規則。
- Blob 由 Go API 串流存放於 NAS 磁碟。
- Server snapshot retention：預設每款遊戲 20 版加近 7 天每日一版，可由使用者設定。
- 本地還原備份：預設每款遊戲保留 5 份，可由使用者設定。
- 大檔案支援：串流收發，上傳與下載皆可分段續傳。

## MVP 不做

- P2P。
- 端對端加密。
- 一般 Android 原生遊戲同步。
- 深度支援 `/Android/data`。
- 公共遊戲清單庫。
- WebSocket 即時通知。
- 自動合併二進位存檔。
- Linux daemon / systemd service。

## 後期方向（MVP 之後）

以下項目不屬於 MVP；其中標註「程式碼已合入 `master`」者係靜態確認已實作，不代表已完成全平台實測或正式發布：

- 自架遊戲規則清單庫（ADR-018）：內建於自架 NAS server，儲存遊戲名稱、引擎、存檔位置與建議 patterns，支援使用者投稿並由 NAS 管理員本機審核與匯入更新（server、Rust 偵測核心、Windows、Android 與 Linux CLI 程式碼已合入 `master`；不另建公有社群服務）。
- Linux daemon（`savehubd` 與 systemd user unit，程式碼已合入 `master`）。
- Android 選用排程同步（WorkManager 背景同步與前景服務，程式碼已合入 `master`）。
- WebSocket 即時通知（ADR-019，程式碼已合入 `master`，輪詢仍為必要 fallback）、版本管理（備註、封存、單檔還原、匯出）、NAS 巡檢告警與儲存配額（程式碼已合入 `master`）。
- 端對端加密（E2EE）：僅完成架構評估（[E2EE 評估](../../docs/e2ee-evaluation.md)），尚未決定是否實作。
- Winlator / mtool 引導與依引擎路徑建議（原始碼已實作，驗收尚未執行）：已有遊戲庫可展開選路引導與自架清單搜尋，並可依已核准清單與已授權 SAF 內實際結構提供建議預覽，由使用者明確確認後才以未連結狀態綁定，不自動同步；未涵蓋位置仍用手動選路（見 [Android 客戶端計劃](../03-platforms/client-android.md#依引擎建議路徑)）。
