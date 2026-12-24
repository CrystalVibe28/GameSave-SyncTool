# 伺服端計劃

## 定位

Server 是部署在家用 NAS / Docker 上的個人自架同步服務，必須能透過 HTTPS 安全公開到外網。

## 技術棧

- Go。
- PostgreSQL。
- NAS 本機磁碟存放 blob。
- Caddy 或 Nginx HTTPS reverse proxy。
- Docker Compose。

## MVP 功能

- 註冊 / 登入 / refresh token。
- 帳密登入裝置。
- device list / revoke。
- game CRUD。
- sync target CRUD。
- snapshot create / complete / fail。
- blob 串流上傳 / 下載。
- snapshot pin。
- conflict detection。
- retention policy，預設每款遊戲 20 版。
- cleanup worker。

## 不做

- 不做 S3 / MinIO。
- 不做 E2EE。
- 不做 P2P。
- 不自動 merge 存檔。

## 驗收

- Docker Compose 可啟動 API、PostgreSQL、HTTPS proxy。
- Windows client 可透過外網 HTTPS 登入。
- 大檔案可串流上傳，記憶體用量不隨檔案大小成長。
- base mismatch 產生 conflict。
- retention worker 會清理未 pin 的舊 snapshot。
