# 通訊架構總覽

> **狀態：已實現於 `api/openapi.yaml`。**

## 目標

通訊架構是第 0 階段，必須先完整規劃再寫 server 與 client。它要支援經 Cloudflare 的外網 HTTPS、大檔案、離線 job retry，以及 Windows 自動同步 / Android 手動同步兩種節奏。

## 分層

```text
REST + JSON
  -> auth、device、game、sync target、snapshot、conflict

HTTP 串流（同一個 API server）
  -> blob upload / download
  -> 不整檔載入記憶體

Polling
  -> GET /games 一次取得所有遊戲的最新版、設定版本與衝突數

WebSocket（後期，選用）
  -> 提示有資料變更，client 提早 polling；不帶存檔內容
```

## 認證

- 帳密登入。
- access token（15 分鐘）+ refresh token（90 天），皆為查資料庫的隨機 token。
- refresh token rotation；client 同一時間只能有一個 refresh 請求。
- 登入時帶 `installationId`（安裝時產生並保存），server 以此辨識裝置；重灌視為新裝置。
- 裝置撤銷立即生效。

## 大檔案策略

外網經過 Cloudflare，單次請求上限 100 MB（Free / Pro），origin 125 秒內必須回應。

- 建立 snapshot 的回應提供 `maxUploadBytes`（預設 64 MiB）；超過的檔案以 `Content-Range` 依序分段 PUT。
- `HEAD /blobs/{hash}` 的 `Upload-Offset` 告知續傳位置。
- Server 逐段累積 SHA-256，最後一段不需重讀整個檔案。
- 下載支援 `Range` 續傳：200 表示要重新開始，206 才可接續，完成後仍須驗證整檔 SHA-256。
- 逾時以「多久沒有資料」計算，不限制總時間。

後續再評估 chunk sync。

## 離線策略

Client 離線時：

- 保存 pending local changes。
- 建立 local manifest record。
- 網路恢復後排入 upload job。
- 尚未開始的 job 合併成最後狀態，但保留最早的 `baseSnapshotId`。
- 如果 remote latest 已變更，進入 conflict。
