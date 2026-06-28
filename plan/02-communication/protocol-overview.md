# 通訊架構總覽

> **狀態：已實現於 `api/openapi.yaml`。**

## 目標

通訊架構是第 0 階段，必須先完整規劃再寫 server 與 client。它要支援外網 HTTPS、S3-compatible storage、大檔案、離線 job retry，以及 Windows 自動同步 / Android 手動同步兩種節奏。

## 分層

```text
REST + JSON
  -> auth、device、game、sync target、snapshot、conflict

Presigned URL
  -> blob upload / download
  -> 大檔案避免經過 API server

WebSocket
  -> Windows / Linux 前景或常駐通知
  -> snapshot_created、conflict_created

Polling
  -> Android 背景與 WebSocket fallback
```

## 認證

- 帳密登入。
- access token + refresh token。
- refresh token rotation。
- 裝置透過登入後註冊或更新 device record。

## 大檔案策略

MVP 支援 whole-file large object：

- presigned PUT。
- upload timeout。
- retry job。
- hash 驗證。

後續再加：

- multipart upload。
- resumable upload。
- chunk sync。

## 離線策略

Client 離線時：

- 保存 pending local changes。
- 建立 local manifest record。
- 網路恢復後排入 upload job。
- 如果 remote latest 已變更，進入 conflict。
