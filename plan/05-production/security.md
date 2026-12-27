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

## 即時通知

- WebSocket 握手只接受 `Authorization` 標頭，不接受 URL 中的 token，避免留在代理或存取記錄。
- 事件只送給資料擁有者的連線，內容只有事件類型與遊戲 ID。
- 連線不會比 access token 活得久；換新、登出、撤銷裝置或重設密碼後立即關閉，每 30 秒另外重查一次。
- 帶有 `Origin` 且與主機不符的握手一律拒絕。
- 每台裝置 1 條、每位使用者 16 條、全 server 256 條連線；client 不可送出資料訊息。

## 管理介面

- 建立帳號、重設密碼、配額與遊戲清單審核都只有 NAS 本機指令，沒有 HTTP 管理端點，也沒有管理員帳號。能在 NAS 執行 `savehub-api` 或操作 Docker 的人就是管理員。
- 遊戲清單投稿一律待審，內容只含 metadata；server 不抓取其中的網址（ADR-018）。
- 指標端點預設停用且沒有驗證，只可在內網監聽。
- Webhook 告警只接受 HTTPS，內容不含路徑、使用者或遊戲名稱，見 [NAS 監控](../../docs/nas-monitoring.md)。

## E2EE

目前不做端對端加密，評估與建議見 [E2EE 評估](../../docs/e2ee-evaluation.md)。Server 可以讀取 metadata、blob hash 與存檔內容。正式資料傳輸仍必須透過 HTTPS。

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
- 使用者儲存配額，由 NAS 管理員以本機指令設定，預設不限制，見[使用者儲存配額](../../docs/storage-quota.md)。
- 登入、註冊與改密碼依來源 IP 限制次數；遊戲清單投稿每位使用者每小時最多 60 筆。
