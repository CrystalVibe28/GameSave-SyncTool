# SaveHub 生產級項目計劃書

SaveHub 是一套面向 Windows、Android 與 Linux 的個人自架遊戲存檔同步管理系統。核心不是重新製作通用檔案同步工具，而是讓使用者自行選擇要同步的遊戲存檔檔案與目錄，並把每次同步保存成可追蹤、可還原、可跨裝置管理的 snapshot。

## 已確認決策摘要

- 產品定位：個人自架工具，不先做公有多租戶服務。
- 部署目標：家用 NAS + Docker，並可直接公開 HTTPS 給外網。
- 架構：中心伺服器式同步，MVP 不做 P2P。
- Server：Go + PostgreSQL + NAS 本機磁碟。
- Client Core：Rust，MVP 先服務 Windows；後續 Linux CLI 共用；Android 先以 Kotlin 實作相同協議，不在 MVP 導入 UniFFI。
- Storage：Go API 直接把 blob 存到 NAS 磁碟，不使用 S3 / MinIO（ADR-008）。
- 帳號：登入 / refresh token；第一個帳號由 NAS 本機指令建立，HTTP 註冊預設關閉（ADR-017）。
- Token：查資料庫的隨機 token，不使用 JWT（ADR-011）。
- 裝置加入：帳密登入，不做 pairing code / QR code。
- 加密：MVP 不做端對端加密；Production 仍必須 HTTPS。
- 同步目標：第一版由使用者自選多個檔案與目錄；遊戲偵測與公共遊戲清單庫放後期。
- Android 範圍：只服務 Winlator / mtool 相關本地遊戲庫，不納入一般 Android 原生遊戲。
- Android 路徑：使用 SAF 讓使用者選本地遊戲庫根目錄與同步目標；預設建議 `/storage/emulated/0/Games`，不深度支援 `/Android/data`。
- 預設同步：Windows / Linux 自動同步；Android 預設手動同步。
- 衝突：保留雙版本，由使用者選；必須標示時間、裝置，並高亮最新版本。
- 保留策略：預設每款遊戲 20 版，加上近 7 天每天最後一版；淘汰後再保留 7 天（ADR-014）。
- 還原：預設只影響本機，另可發布為最新版。
- 通知：以 polling 為準（ADR-016）；後期另有 WebSocket 提示 client 提早重讀（ADR-019）。
- 本地備份：還原前備份，預設每款遊戲保留最近 5 份，可調。
- 大檔：經 API server 串流收發，上傳與下載都可分段續傳；外網經過 Cloudflare（ADR-015）。
- 離線：允許離線累積本地變更，恢復連線後同步。
- Windows GUI：屬於 MVP。
- Linux 第一版：只做 CLI；常駐同步 `savehubd` 於 Phase 6 加入。
- 開源：會開源，授權暫不決定。

## 文件結構

- [產品願景與範圍](00-product/vision-and-scope.md)
- [需求與非功能需求](00-product/requirements.md)
- [系統總覽](01-architecture/system-overview.md)
- [元件邊界](01-architecture/components-and-boundaries.md)
- [資料與儲存架構](01-architecture/data-and-storage.md)
- [通訊架構總覽](02-communication/protocol-overview.md)
- [REST API 規格草案](02-communication/rest-api.md)
- [同步流程](02-communication/sync-flows.md)
- [即時通知與工作佇列](02-communication/realtime-and-jobs.md)
- [伺服端計劃](03-platforms/server.md)
- [Windows 客戶端計劃](03-platforms/client-windows.md)
- [Linux 客戶端計劃](03-platforms/client-linux.md)
- [Android 客戶端計劃](03-platforms/client-android.md)
- [共用客戶端核心](03-platforms/shared-client-core.md)
- [同步模型](04-domain/sync-model.md)
- [遊戲偵測規則](04-domain/game-detection-rules.md)
- [衝突、備份與復原](04-domain/conflict-recovery.md)
- [安全規劃](05-production/security.md)
- [部署規劃](05-production/deployment.md)
- [觀測性與營運](05-production/observability-operations.md)
- [RoadMap](06-delivery/roadmap.md)
- [跨裝置存檔安全、本機備份與操作體驗（提案）](06-delivery/save-safety.md)
- [實作 Backlog](06-delivery/implementation-backlog.md)
- [測試與驗收](06-delivery/testing-acceptance.md)
- [Repo、CI 與工作流程](06-delivery/repo-ci-workflow.md)
- [已確認決策](07-decisions/confirmed-decisions.md)
- [架構決策紀錄索引](07-decisions/adr-index.md)

## 目前實作順序

```text
0. 通訊架構完整規劃
1. Docker 伺服端
2. Windows 客戶端
3. Android 客戶端
4. Linux CLI
5. 公共遊戲清單庫與自動套用規則
```

## MVP 可交付版本

MVP 必須包含：

- Docker Compose：API Server、PostgreSQL、HTTPS reverse proxy。
- Go Server：auth、device、sync target、snapshot、blob、conflict、retention。
- Windows GUI：登入、自選同步檔案/目錄、自動同步、衝突處理、歷史與還原。
- Rust Client Core：Windows 掃描、manifest、hash、sync planner、備份、restore。

Android 是 MVP 後第一個平台擴充，Linux CLI 放在 Android 後。Android 第一版共用 API / manifest / sync 規則，不共用 Rust 程式碼。
