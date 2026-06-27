# 09. Testing And Acceptance

## 測試原則

同步工具的測試重點不是 UI，而是避免丟檔。

優先測：

- manifest 是否正確。
- hash cache 是否會漏更新。
- snapshot 狀態是否安全。
- conflict 是否保留雙方版本。
- 還原失敗是否不破壞原始存檔。
- path traversal 是否被擋。

## MVP 必要測試

### Core

- 掃描 RPG Maker MV / MZ `www/save`。
- 掃描 VX Ace `Save*.rvdata2`。
- 產生 manifest，檔案 path 必須是相對路徑。
- 同一檔案內容相同時 hash 相同。
- `path + size + mtime` 未變時可使用 hash cache。
- size 或 mtime 變更時必須重新 hash。
- debounce 後只產生一次 sync job。

### Server

- 註冊 / 登入成功。
- refresh token 可換 access token。
- revoked device 不可上傳。
- 上傳 path 包含 `..` 時拒絕。
- 上傳絕對路徑時拒絕。
- blob 已存在時不重複寫入。
- snapshot blob 未全部存在時不可 complete。
- base snapshot 不一致時不可覆蓋 latest。
- conflict 建立後 latest snapshot 不被錯誤替換。

### CLI

- `login` 保存 token。
- `device register` 建立裝置。
- `add-game` 保存 save path。
- `scan` 顯示偵測到的 RPG Maker 遊戲。
- `upload` 建立 snapshot。
- `pull` 下載遠端 snapshot。
- `restore` 還原前建立 backup。
- 下載 hash 不符時中止，不覆蓋本地。

## 整合測試場景

### 場景 1：正常同步

```text
1. Windows CLI 加入 Game A。
2. 上傳 snapshot A1。
3. Linux CLI pull A1。
4. Linux save path 出現相同檔案。
5. hash 與 manifest 一致。
```

驗收：兩端存檔一致。

### 場景 2：本地修改後上傳

```text
1. Linux 修改 Save01。
2. Linux 上傳 snapshot A2，base=A1。
3. Windows pull A2。
```

驗收：Windows 還原前有 backup，套用後 hash 等於 A2。

### 場景 3：衝突

```text
1. Windows 與 Linux 都從 A1 開始。
2. Windows 修改並上傳 A2。
3. Linux 未 pull A2，也修改本地後嘗試上傳。
```

驗收：server 不覆蓋 A2，建立 conflict，Linux 版本仍被保存。

### 場景 4：上傳中斷

```text
1. Client 建立 pending snapshot。
2. blob 只上傳一半。
3. 連線中斷。
```

驗收：snapshot 不可成為 completed，latest 不變，重試可繼續或重新上傳。

### 場景 5：還原失敗

```text
1. Client 下載 snapshot。
2. 寫入 staging 前或 hash verify 時失敗。
```

驗收：原 save path 完全不變，metadata 不更新。

## 平台驗收

### Windows Beta

- 20 款 RPG Maker 遊戲可掃描。
- watcher 偵測變更後 10-30 秒內排入 job。
- 遊戲寫檔未穩定時不 upload。
- 電池模式降低掃描頻率。
- tray 可暫停同步。

### Linux Beta

- CLI 與 Windows CLI 同步能力一致。
- inotify watch 不足時會提示並 fallback。
- systemd user service 可啟停。
- suspend / resume 後會重新掃描。
- polling fallback 可在無 WebSocket 時工作。

### Android Beta

- SAF 選擇資料夾後權限重啟仍有效。
- 手動同步可成功上傳 / 下載。
- WorkManager 可在條件符合時檢查遠端。
- Foreground Service 同步大量檔案可取消。
- 不依賴 `/Android/data` 直接讀寫。

## 發布前檢查

- Docker Compose 可從空資料庫啟動。
- migration 可重跑且不破壞資料。
- 所有 API 都有 body size limit。
- 所有檔案 path 都經過 canonical validation。
- 測試 fixtures 不包含真實遊戲或大型資料。
- 文件包含自架步驟與備份還原方式。

## 已知風險

- Android SAF 效能差，不能頻繁全庫掃描。
- 遊戲寫檔方式不一，watcher 只能當提示，不能當唯一真相。
- 二進位存檔不可自動 merge，必須保留多版本。
- LocalStorage MVP 需小心 Docker volume 備份。
- MinIO / S3 presigned flow 會改變上傳流程，需等核心穩定後做。
