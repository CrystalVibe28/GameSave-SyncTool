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
- access token 為查資料庫的隨機 token，同樣只存 hash；撤銷裝置立即生效。
- 帳號由 NAS 本機指令建立；HTTP 註冊預設關閉（`ALLOW_REGISTRATION`），沒有第一個帳號例外。
- Argon2id 同時計算數有上限，避免大量登入耗盡 NAS 記憶體。
- 登入次數依來源 IP 限制；來源 IP 由 Caddy 依 `TRUSTED_PROXIES` 判定。
- 存取其他使用者的資源一律回 404。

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

完整規則見[同步模型](../04-domain/sync-model.md#路徑規則)。

## Limits

- request body size limit。
- 單檔大小限制，可配置。
- 單 snapshot 檔案數限制。
- 磁碟保留空間（`MIN_FREE_BYTES`）。
- 同時上傳數。
- 使用者 quota，後期。
- rate limit。
