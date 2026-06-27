# 05. Clients

## 共通原則

每個客戶端都要有：

- 本地狀態資料庫。
- hash cache。
- sync job queue。
- 手動同步。
- 還原前備份。
- temporary download + hash verify + staging replace。
- conflict 保留，不自動覆蓋。

Client 網路層用 job queue：

```text
sync_jobs
- id
- game_id
- type: upload / download
- status: pending / running / failed / done
- retry_count
- next_retry_at
```

失敗 retry 使用 exponential backoff：

```text
30 秒 -> 2 分鐘 -> 10 分鐘 -> 1 小時
```

## Windows

定位：第一個完整圖形化體驗，接近 Steam Cloud 的準即時同步。

技術：

- Tauri + TypeScript + Rust。
- Rust `notify` crate，底層使用 ReadDirectoryChangesW。
- SQLite local store。

預設策略：

```text
- 啟動時掃描已加入遊戲。
- 使用 file watcher 監控 save path。
- 變動後 debounce 10 秒。
- 檔案穩定後才 hash / upload。
- 每 30 分鐘輕量 rescan。
- 電池模式延後非必要同步。
- WebSocket 接收遠端變更通知。
```

需要處理：

- 遊戲 lock 檔案。
- temp file + rename 寫檔。
- 防毒軟體短暫佔用。
- OneDrive / Steam Cloud 同時改檔。
- metered network。

MVP GUI 功能：

- 登入 / 裝置綁定。
- 新增遊戲資料夾。
- RPG Maker 掃描結果確認。
- 遊戲清單。
- 本地 / 遠端 snapshot 狀態。
- 手動上傳 / 下載 / 還原。
- 版本歷史。
- 衝突提示。
- 設定頁。

## Linux

定位：先 CLI，再 daemon，支援 Linux 桌面與 Steam Deck 類場景。

技術：

- Rust CLI。
- `savehubd` background daemon。
- systemd user service。
- Unix socket local IPC。
- inotify / notify crate。
- SQLite local store。

預設策略：

```text
- 啟動時掃描一次。
- 使用 inotify / notify 監控。
- watch 數不足時切換 periodic scan。
- 每 30-60 分鐘 rescan。
- 遊戲執行中避免大量 hash / upload。
- WebSocket + polling fallback。
```

需要處理：

- `fs.inotify.max_user_watches` 不足。
- NFS / SMB 事件不可靠。
- Flatpak / Snap 權限。
- suspend / resume。
- NetworkManager / systemd-networkd 差異。
- Steam Deck / SD card 路徑。

不要自動修改系統設定。若 watch 不足，只提示：

```bash
sudo sysctl fs.inotify.max_user_watches=524288
```

## Android

定位：可靠的手動 / 排程同步，不追求背景即時。

技術：

- Kotlin + Jetpack Compose。
- Room local database。
- Storage Access Framework。
- DocumentFile。
- WorkManager。
- Foreground Service，僅大量同步使用。

預設策略：

```text
- 使用者手動選擇 save 資料夾。
- 保存 SAF persisted URI permission。
- 手動同步優先。
- WorkManager 每 3-6 小時檢查一次。
- 大量同步使用 Foreground Service。
- 預設 Wi-Fi only，可讓使用者修改。
- 不維持背景 WebSocket。
- 同步前提醒關閉遊戲。
```

引導使用者優先使用：

```text
/storage/emulated/0/Games/
```

避免依賴：

```text
/Android/data/...
/Android/obb/...
```

Android 不應照搬桌面端 watcher。SAF 的 DocumentFile 遍歷慢，必須降低掃描頻率：

- 只掃已啟用同步的遊戲。
- 最近玩過 / favorite games 優先。
- 手動同步按鈕放在每款遊戲頁。
- 大量同步顯示 foreground notification，可取消。

## 平台比較

| 項目 | Windows | Linux | Android |
|---|---|---|---|
| 即時監控 | 適合 | 適合但有 watch limit | 不依賴 |
| 定期掃描 | 輔助 | fallback | 主要策略之一 |
| 手動同步 | 必備 | 必備 | 核心流程 |
| 背景同步 | 可積極 | 中等 | 保守 |
| WebSocket | 適合 | 適合但需 polling fallback | 只在前景使用 |
| 電源策略 | 電池降頻 | UPower / 設定 | WorkManager 條件 |
| 大量遊戲 | 可批次 | 可批次 | 要限制掃描 |

## 遊戲執行中策略

Windows / Linux：

- 可透過 process detection 偵測遊戲或 Wine / Proton。
- 遊戲執行中只記錄 dirty，不立即 upload。
- 遊戲關閉後再同步。

Android：

- 不可靠偵測遊戲執行狀態。
- 手動同步時提醒關閉遊戲。
- 檔案變動後等待更久。

共同原則：

```text
不同步半寫入檔，不把下載中的資料直接覆蓋到 save path。
```
