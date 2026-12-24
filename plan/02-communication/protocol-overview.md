# 通訊架構總覽

> **狀態：已實現於 `api/openapi.yaml`。**

## 目標

通訊架構是第 0 階段，必須先完整規劃再寫 server 與 client。它要支援外網 HTTPS、大檔案、離線 job retry，以及 Windows 自動同步 / Android 手動同步兩種節奏。

## 分層

```text
REST + JSON
  -> auth、device、game、sync target、snapshot、conflict

HTTP 串流（同一個 API server）
  -> blob upload / download
  -> 不整檔載入記憶體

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

- 串流 PUT，server 邊寫邊驗 SHA-256。
- 下載支援 `Range` 續傳。
- upload timeout。
- retry job。

後續再加：

- resumable upload。
- chunk sync。

## 離線策略

Client 離線時：

- 保存 pending local changes。
- 建立 local manifest record。
- 網路恢復後排入 upload job。
- 如果 remote latest 已變更，進入 conflict。
