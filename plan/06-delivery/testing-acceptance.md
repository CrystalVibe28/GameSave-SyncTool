# 測試與驗收

## MVP 驗收

- Docker Compose 可啟動 Caddy、API、PostgreSQL、MinIO。
- Windows GUI 可透過外網 HTTPS 登入。
- 使用者可為一款遊戲選擇多個檔案與目錄。
- Windows 預設自動同步。
- 大檔案可透過 presigned URL 上傳。
- Server snapshot 預設保留 20 版。
- 本地備份預設保留 5 份。
- 衝突 UI 顯示時間、裝置，並高亮最新版本。

## Server Tests

- register / login / refresh。
- revoked device cannot sync。
- sync target CRUD。
- presigned URL requires auth。
- pending snapshot not latest。
- base mismatch creates conflict。
- retention worker does not delete pinned snapshot。

## Windows Tests

- selected file target enters manifest。
- selected directory target enters manifest recursively。
- `.savehub` excluded。
- offline change creates pending job。
- restore creates backup。
- conflict shows both versions.

## Android Tests

- SAF permission persists after restart。
- user can select local game library root。
- manual upload / download works。
- app does not require `/Android/data`。

## Large File Scenario

```text
1. Select a large save file.
2. Generate manifest.
3. Request presigned URL.
4. Upload blob.
5. Complete snapshot.
6. Download and verify hash.
```
