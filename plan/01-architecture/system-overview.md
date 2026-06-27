# 系統總覽

## 高階架構

```mermaid
flowchart LR
  W["Windows GUI"] --> API["SaveHub API"]
  A["Android App"] --> API
  L["Linux CLI"] --> API
  API --> DB["PostgreSQL"]
  API --> S3["S3-compatible Storage / MinIO"]
  API --> RP["HTTPS Reverse Proxy"]
```

## 部署目標

第一生產目標是家用 NAS + Docker，並可透過 HTTPS 直接公開到外網。

## 核心設計

- Server 是版本協調中心。
- Client 負責本地掃描、hash、備份、還原。
- Blob 存放於 S3-compatible storage。
- 使用者第一版自行設定同步檔案與目錄。
- 公共遊戲清單庫屬於後期獨立服務，不阻塞 MVP。

## MVP 組成

```text
Caddy / Nginx
  -> Go API Server
      -> PostgreSQL
      -> MinIO

Windows GUI
  -> Rust Client Core
  -> REST API
  -> presigned upload / download URL
```

## 平台優先序

```text
0. 通訊架構完整規劃
1. Docker 伺服端
2. Windows 客戶端
3. Android 客戶端
4. Linux CLI
5. 公共遊戲清單庫
```
