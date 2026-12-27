# 已確認決策

## 2026-06-28 使用者確認

- 產品是個人自架工具。
- Server 使用 Go，client core 使用 Rust；Rust core 先服務 Windows 與後續 Linux，Android MVP 先用 Kotlin 實作相同協議，不導入 UniFFI。
- Storage 採 S3-compatible。（2026-12-24 已變更，見下）
- 部署目標是家用 NAS + Docker。
- 需要能直接公開 HTTPS 給外網。
- 帳號系統需要完整註冊 / 登入 / refresh token。
- 裝置加入採帳密登入。
- MVP 不做端對端加密。
- 第一版讓使用者自選同步檔案與目錄，可多選。
- 後期加入公共遊戲清單庫，保存遊戲引擎、存檔位置與同步規則。
- Android 不納入一般 Android 原生遊戲。
- Android 使用 SAF 選本地遊戲庫根目錄，預設建議 `/storage/emulated/0/Games`，不深度支援 `/Android/data`。
- Windows / Linux 預設自動同步。
- Android 預設手動同步。
- 衝突保留雙版本，由使用者選；標示時間、裝置、高亮最新版本。
- snapshot 保留版數由使用者設定，預設每款遊戲 20 版。
- 本地備份由系統決策：還原前備份，預設每款遊戲保留最近 5 份，可調。
- 需要支援大檔案。
- 離線時允許累積本地變更，恢復連線後同步。
- Windows GUI 是 MVP 一部分。
- Linux 第一版只做 CLI。
- 專案會開源，授權暫不決定。
- 實作順序：通訊架構完整規劃、Docker 伺服端、Windows 客戶端、Android 客戶端。

## 2026-12-24 使用者確認

- Storage 改為 Go API 直接存到 NAS 磁碟，不使用 S3 / MinIO。
- 技術棧更新：Go 1.27、PostgreSQL 18、Alpine 3.25，blob hash 改用 SHA-256。

## 2026-12-24 伺服器計劃審查後確認

- 保留策略在「每款遊戲 20 版」之外，加上「近 7 天每天保留最後一版」；被淘汰的版本先保留 7 天才真正刪除。
- 還原歷史版本預設只影響本機，另提供「發布為最新版」。
- Access token 改為查資料庫的隨機 token，不使用 JWT。
- WebSocket 延後，MVP 只用 polling。
- 外網經過 Cloudflare 代理或 Tunnel，因此大檔分段續傳上傳提前到 MVP。

## 2026-12-27 使用者確認（遊戲規則清單）

- 公共遊戲清單庫採「自架伺服器內建清單」：部署於本機 NAS 的 API server 與 PostgreSQL，不建置公有多租戶清單服務，server 不需外連即可離線運作。
- 支援由 NAS 管理者以本機管理指令匯入更新與匯出已核准清單；匯入以清單 `id`（slug）識別規則，同內容重複匯入為未變更，不同內容衝突提供覆寫更新（預設）、略過（skip）或整批拒絕（error）策略。
- 初始清單隨 server 內建。
- 已登入使用者可依名稱、別名、平台查詢已核准規則，投稿規則與查看本人投稿狀態；投稿預設一律 `pending`。
- 審核通過與駁回只能由 NAS 管理者使用本機管理指令執行，不提供 HTTP 審核端點；未審核或已駁回內容不得進入一般搜尋。
- 清單只含 metadata（名稱、別名、引擎、平台基底、存檔相對路徑與 glob、公開來源引用），不接受腳本、個人絕對路徑、憑證或真實存檔；規則只作提示，套用前須由使用者確認。
