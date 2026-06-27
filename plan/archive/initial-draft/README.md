# SaveHub 項目計劃書

產出日期：2026-06-28  
來源：`D:\Project\chat-export-1782589774085.json` 的討論內容  
專案定位：跨 Windows / Linux / Android 的遊戲存檔同步與大量遊戲存檔管理系統

## 核心結論

SaveHub 不是重新做 Syncthing。第一版採「中心伺服器式同步」，把遊戲存檔整理成可追蹤、可還原、可跨裝置管理的 snapshot，而不是只同步資料夾。

第一版決策：

- Server：Go API server，Linux / Docker 部署。
- Client Core / CLI：Rust。
- Windows Desktop：Tauri + Rust + TypeScript，第一個圖形化客戶端。
- Linux：先 CLI，再 daemon / GUI。
- Android：Kotlin + Jetpack Compose，採手動同步 + WorkManager 排程，不追求即時同步。
- Database：PostgreSQL。
- Blob Storage：MVP 先 Local filesystem，透過 `BlobStorage` 介面保留 MinIO / S3-compatible 後續擴充。
- Protocol：REST + JSON，後續補 WebSocket 通知；暫不使用 gRPC。
- Sync Model：snapshot + manifest + blob storage，whole-file sync，BLAKE3 hash。
- Conflict：保留多版本，不自動合併，不直接覆蓋使用者存檔。
- Git：Monorepo，不使用 submodule。

## 文件導覽

- [01-product-brief.md](01-product-brief.md)：產品目標、使用者、MVP 範圍與非目標。
- [02-architecture.md](02-architecture.md)：整體架構、技術選型與部署形態。
- [03-sync-model.md](03-sync-model.md)：manifest、snapshot、blob、衝突與安全寫入策略。
- [04-api-data-model.md](04-api-data-model.md)：資料表、API 草案與儲存介面。
- [05-clients.md](05-clients.md)：Windows、Linux、Android 客戶端策略。
- [06-server-storage-security.md](06-server-storage-security.md)：伺服端、儲存、安全與營運要求。
- [07-roadmap.md](07-roadmap.md)：全體、伺服端與三個客戶端 RoadMap。
- [08-repo-ci-and-workflow.md](08-repo-ci-and-workflow.md)：Monorepo、CI、分支、版本與 commit 規範。
- [09-testing-and-acceptance.md](09-testing-and-acceptance.md)：測試案例、驗收標準與風險檢查。

## 第一個可展示版本

第一個 demo 不做 Android、不做 P2P、不做 delta sync。先完成：

- Docker Compose 啟動 API server + PostgreSQL。
- Rust CLI 可以登入、註冊裝置、加入遊戲、掃描 save path。
- 支援 RPG Maker MV / MZ 的 `www/save` 與 VX Ace 的 `*.rvdata2`。
- CLI 產生 manifest、計算 BLAKE3、上傳 blob、建立 snapshot。
- 第二台 Windows 或 Linux CLI 可以下載 snapshot 並還原。
- 本地還原前自動備份，衝突時保留兩份。

完成後再做 Windows Tauri GUI。這是最短可行路徑。
