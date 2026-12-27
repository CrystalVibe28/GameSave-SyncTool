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

## 後期方向

- 公共遊戲清單庫：儲存遊戲名稱、引擎、存檔位置、建議同步 patterns。
- 使用者可透過遊戲名稱搜尋並套用同步設定。
- 社群提交與審核遊戲規則。
- Linux daemon。
- Android 排程同步。
- 更完整的 Winlator / mtool 引導；MVP 先提供遊戲庫內的選路說明。
