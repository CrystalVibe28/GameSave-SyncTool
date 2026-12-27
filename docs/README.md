# Docs

實作文件放在這裡；產品與架構計劃目前放在 `../plan/`。

- [版本管理：備註、封存、匯出](version-management.md)
- [CI 維護](ci.md)：Forgejo workflow、手動觸發、E2E 與一般測試的差別、站內 artifact 與無 runner 限制。
- [發行與封裝](release.md)：各平台預定產物、本機封裝步驟與發行前檢查。這些步驟尚未在 runner 上驗證。
- [NAS 定期完整性巡檢、告警、稽核與維運指標](nas-monitoring.md)：背景 SHA-256 巡檢、選填 HTTPS Webhook 告警、稽核事件與內網維運指標設定。
- [遊戲規則清單後端](game-catalog-server.md)：內建種子、投稿審核、匯入匯出指令、API 與各端串接方式。
- [遊戲清單、存檔偵測與規則確認](game-catalog.md)：版本化清單格式、公開來源、平台偵測、建議確認 API 與後續 UI / CLI 串接說明。
- [Windows 遊戲規則清單與 Rust 串接](game-catalog-windows.md)：桌面版操作、離線快取、投稿，以及 Linux CLI 可用的 API。
- Android 單檔還原：見 [client-android/README.md](../client-android/README.md) 的「單檔還原」。
