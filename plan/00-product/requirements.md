# 需求與非功能需求

## 功能需求

### 帳號與裝置

- 使用者可以註冊、登入、登出。
- 系統使用 access token + refresh token。
- 裝置透過帳密登入加入，不做 pairing code / QR code。
- 使用者可以查看與撤銷裝置。

### 同步目標

- 使用者可以建立遊戲項目。
- 每款遊戲可以設定多個同步目標。
- 同步目標可以是檔案或目錄。
- 同步目標以使用者本地路徑設定，但 server 只保存 metadata，不信任絕對路徑。
- Windows / Linux 預設自動同步。
- Android 預設手動同步。

### 同步與版本

- Client 產生 manifest。
- Client 上傳 server 缺少的 blob。
- Server 建立 snapshot。
- Client 可下載並還原 snapshot。
- Server snapshot 保留版數可設定，預設每款遊戲 20 版。
- 離線時允許累積本地變更，恢復連線後同步。

### 衝突

- base snapshot 不一致時不可覆蓋。
- 衝突時保留雙版本。
- UI 必須顯示版本時間、裝置名稱、是否為最新版本。
- 最新版本需要高亮提示。

### 備份

- 還原前必須備份目前本地存檔。
- 本地備份預設每款遊戲保留最近 5 份，可調。
- 還原失敗不得破壞原始存檔。

## 非功能需求

- 家用 NAS + Docker 可部署。
- 可公開 HTTPS 給外網。
- S3-compatible storage，建議 MinIO。
- 大檔案需可同步；MVP 用 presigned URL + whole-file upload。
- Android 不頻繁背景掃描。
- Linux 第一版只要求 CLI。
- 專案會開源，授權暫不決定。
