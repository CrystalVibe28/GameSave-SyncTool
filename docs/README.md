# Docs

實作文件放在這裡；產品與架構計劃目前放在 `../plan/`。

- [NAS 管理員操作指南](nas-operator-guide.md)：部署、升級與 migration、備份還原、HTTPS 與可信代理、巡檢告警、配額、清單更新與審核、排障的入口。
- [版本管理：備註、封存、匯出](version-management.md)
- [CI 維護](ci.md)：GitHub Actions 觸發時機、Forgejo 手動 workflow、E2E 與一般測試的差別、站內 artifact 與無 runner 限制。
- [發行與封裝](release.md)：以 tag 發布 GitHub Release、本機封裝步驟與發行前檢查。
- [NAS 定期完整性巡檢、告警、稽核與維運指標](nas-monitoring.md)：背景 SHA-256 巡檢、選填 HTTPS Webhook 告警、稽核事件與內網維運指標設定。
- [使用者儲存配額](storage-quota.md)：計算方式、本機管理指令與上傳時的檢查。
- [遊戲規則清單後端](game-catalog-server.md)：內建 7 筆種子、投稿審核、離線匯入匯出指令、API 與各端串接方式。
- [遊戲清單、存檔偵測與規則確認](game-catalog.md)：版本化清單格式、公開來源、平台偵測、建議確認 API，以及 Windows、Android 與 Linux CLI 串接範圍。
- [Windows 遊戲規則清單與 Rust 串接](game-catalog-windows.md)：桌面版操作、離線快取、投稿、套用後由使用者開始首次同步，以及 Linux CLI 可用的 API。
- [Android 自架遊戲清單介面](android-game-catalog.md)：依引擎建議路徑、搜尋、離線快取、套用預覽、投稿與舊版 server 相容行為。遊戲庫與清單套用頁共用 SAF 選擇器。
- [Linux CLI 自架遊戲清單](game-catalog-linux.md)：搜尋、偵測預覽、確認套用、首次同步 token、一般檔案投稿限制與投稿查詢。
- [端對端加密（E2EE）評估](e2ee-evaluation.md)：只有評估與建議，尚未決定實作。
- Android 單檔還原：見 [client-android/README.md](../client-android/README.md) 的「單檔還原」。
- Linux CLI：見 [client-cli/README.md](../client-cli/README.md)，含安全確認、JSON 輸出、遊戲改名、`history --status`、清單命令與 daemon 交接。
- Android 背景同步：配額超額後暫停自動重送，見 [client-android/README.md](../client-android/README.md)。
