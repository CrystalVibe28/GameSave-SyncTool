# Android 客戶端計劃

## 定位

Android 只服務 Winlator / mtool 相關本地遊戲庫，不納入一般 Android 原生遊戲。預設只手動同步。

## 技術棧

- Kotlin。
- Jetpack Compose。
- Room。
- Storage Access Framework。
- DocumentFile。
- WorkManager，後期。
- Foreground Service，後期大量同步。

## 路徑策略

MVP 採使用者自選本地遊戲庫根目錄與同步目標。

建議預設：

```text
/storage/emulated/0/Games
```

此路徑只是建議。實際位置依內部儲存、SD 卡或其他掛載點，以及 Android / Winlator / mtool 版本為準。

原則：

- 透過 SAF 選擇目錄。
- 保存 persisted URI permission。
- 不深度支援 `/Android/data`。
- 不要求 `MANAGE_EXTERNAL_STORAGE` 或同等過廣權限。
- 不同步一般 Android 原生遊戲資料。
- Winlator / mtool 由使用者自行指到可被 SAF 存取的遊戲庫。
- 遊戲庫畫面提供可展開的 Winlator / mtool 選路引導，說明共享 Games 目錄、遊戲資料夾、RPG Maker `www/save` 等適用例與 SAF 限制。

## MVP 功能

- 帳密登入。
- 裝置註冊：首次啟動產生並保存 `installationId`。
- 選擇本地遊戲庫根目錄。
- 遊戲庫畫面提供可展開的 Winlator / mtool 選路引導。
- 為遊戲選擇同步檔案與目錄。
- 手動 scan；SAF 權限失效或任何檔案讀取失敗就中止，不得提交不完整的清單。
- 手動 upload / download。
- Room 保存 games、targets、jobs、snapshots。
- conflict 顯示時間、裝置、高亮最新版本。
- 還原前備份，預設保留 5 份。
- 歷史快照可選擇單一 `(targetKey, path)` 只還原該檔到本機：預覽與確認、綁定與排除規則保護、確認前後核對、SAF 不完整或權限失效時停止、先備份、驗證 blob、中斷可恢復。不寫未選擇檔案，不推進整體 base，不自動發布。

## 後期

- WorkManager 排程。
- Foreground Service 大量同步。
- 更完整的 Winlator / mtool 引導，例如依引擎自動建議路徑。
- 公共遊戲清單庫套用。

## 驗收

- App 重啟後 SAF permission 仍可用。
- Android 可手動同步使用者選定目標。
- 不依賴背景常駐連線。
- 不要求 `/Android/data` 權限。
