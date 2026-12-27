# 系統總覽

## 高階架構

```mermaid
flowchart LR
  W["Windows GUI"] --> RP["HTTPS Reverse Proxy"]
  A["Android App"] --> RP
  L["Linux CLI"] --> RP
  RP --> API["SaveHub API"]
  API --> DB["PostgreSQL"]
  API --> FS["NAS 磁碟（blob）"]
```

## 部署目標

第一生產目標是家用 NAS + Docker，並可透過 HTTPS 直接公開到外網。

## 核心設計

- Server 是版本協調中心。
- Client 負責本地掃描、hash、備份、還原。
- Blob 由 API server 存放於 NAS 磁碟。
- 使用者第一版自行設定同步檔案與目錄。
- 公共遊戲清單庫屬於後期功能，內建於 API server（ADR-018），不阻塞 MVP。

## MVP 組成

```text
Caddy / Nginx
  -> Go API Server
      -> PostgreSQL
      -> NAS 磁碟

Windows GUI
  -> Rust Client Core
  -> REST API（含 blob 串流上傳 / 下載）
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
