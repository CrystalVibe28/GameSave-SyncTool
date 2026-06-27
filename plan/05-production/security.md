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

## E2EE

MVP 不做端對端加密。Server 可以看到 metadata 與 blob hash。正式資料傳輸仍必須透過 HTTPS。

## Object Storage

- 使用 S3-compatible storage。
- bucket 不公開。
- 由 API server 簽發 presigned URL。
- presigned URL 有短有效期。
- storage key 只能由 server 依 hash 產生。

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
