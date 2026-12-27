# 伺服端計劃

## 定位

Server 是部署在家用 NAS / Docker 上的個人自架同步服務，必須能透過 HTTPS 安全公開到外網。

## 技術棧

- Go。
- PostgreSQL。
- NAS 本機磁碟存放 blob。
- Caddy reverse proxy，前面可接 Cloudflare 代理或 Tunnel。
- Docker Compose。

## MVP 功能

- 登入 / refresh token / 修改密碼；註冊預設關閉。
- 帳密登入裝置，以 `installationId` 辨識。
- device list / revoke（立即生效）。
- game CRUD，刪除有 7 天寬限期。
- sync target CRUD 與裝置綁定。
- snapshot create / complete / fail / publish，可安全重試。
- blob 串流上傳（分段續傳）/ 下載（Range）。
- snapshot pin。
- conflict detection / resolve。
- retention policy，預設每款遊戲 20 版加近 7 天每日一版。
- 儲存空間狀態與掛載檢查。
- cleanup worker。

## 已加入的後期功能

以下不屬於 MVP，但程式碼已在 `master`：

- WebSocket 即時通知（ADR-019），輪詢仍是必要的 fallback。
- snapshot 備註、遊戲封存、整款遊戲匯出，見[版本管理](../../docs/version-management.md)。
- 遊戲規則清單與投稿（ADR-018），見[遊戲規則清單後端](../../docs/game-catalog-server.md)。
- 使用者儲存配額，見[使用者儲存配額](../../docs/storage-quota.md)。
- 定期完整性巡檢、Webhook 告警、稽核事件與 Prometheus 指標，見 [NAS 監控](../../docs/nas-monitoring.md)。

## 本機管理指令

```text
savehub-api                               啟動服務，並自動套用 migration
savehub-api user create <名稱>            建立帳號，印出隨機密碼
savehub-api user reset-password <名稱>    重設密碼並登出所有裝置
savehub-api user quota <名稱>             查詢儲存配額與已用量
savehub-api user set-quota <名稱> <大小>  設定儲存配額
savehub-api user clear-quota <名稱>       解除儲存配額
savehub-api migrate                       只套用 migration
savehub-api verify [--checksum]           比對資料庫與磁碟上的 blob
savehub-api catalog <子指令>              審核、匯入與匯出遊戲規則清單
```

操作步驟見 [NAS 管理員操作指南](../../docs/nas-operator-guide.md)。

## 執行限制

只支援單一 API 實例；blob 的上傳與清理以程序內的鎖互斥。

即時通知（ADR-019）另佔一條資料庫連線接收 `NOTIFY`；資料庫連線不可經過 transaction pooling 的連線池。

## 不做

- 不做 S3 / MinIO。
- 不做 E2EE；目前只有[評估文件](../../docs/e2ee-evaluation.md)，未決定實作。
- 不做 P2P。
- 不自動 merge 存檔。

## 驗收

- Docker Compose 可啟動 API、PostgreSQL、HTTPS proxy。
- Windows client 可透過外網 HTTPS 登入。
- 大檔案可串流上傳，記憶體用量不隨檔案大小成長。
- base mismatch 產生 conflict。
- retention worker 會清理未 pin 的舊 snapshot。
- blob 目錄不是原本的儲存區時，拒絕讀寫。
