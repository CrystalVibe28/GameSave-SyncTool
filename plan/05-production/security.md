# 安全規劃

## 部署安全

SaveHub 需要支援直接公開 HTTPS 給外網。Production 部署必須使用 Caddy 或 Nginx reverse proxy。

## Auth

- 帳密登入。
- Argon2id 密碼雜湊。
- access token 短期有效。
- refresh token rotation。
- refresh token 只存 hash。
- 支援裝置撤銷。
- 第一個帳號之後預設關閉註冊（`ALLOW_REGISTRATION`）。
- WebSocket 使用 `Authorization` header，token 不放在網址。
- `JWT_SECRET` 沒有預設值，未設定時拒絕啟動。

## E2EE

MVP 不做端對端加密。Server 可以看到 metadata 與 blob hash。正式資料傳輸仍必須透過 HTTPS。

## Blob Storage

- Blob 目錄不對外公開，只能經由已登入的 API 存取。
- 使用者只能存取自己上傳過的 blob。
- 上傳內容必須與宣告的 SHA-256 相符。
- 檔案路徑只能由 server 依使用者 ID 與驗證過格式的 hash 產生。

## Path Safety

Server 拒絕：

```text
..
/absolute/path
C:\absolute\path
\\server\share
empty path
null byte
```

## Limits

- request body size limit。
- 單檔大小限制，可配置。
- 單 snapshot 檔案數限制。
- 使用者 quota，後期。
- rate limit。
