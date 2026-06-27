# 01. Product Brief

## 問題

玩家在 Windows、Linux、Android 手機或 Winlator / mtool 等環境遊玩 RPG Maker、同人遊戲、模擬器或獨立遊戲時，常遇到以下問題：

- 每款遊戲存檔位置不同，難以找到。
- 大量遊戲時，逐一設定 Syncthing 或雲端同步很麻煩。
- PC 與 Android 路徑結構不同，無法直接一對一同步。
- Android 11+ 對 `/Android/data` 權限限制嚴格。
- 多裝置同時修改存檔時，可能覆蓋或產生衝突。
- 現有工具偏通用同步或 PC 遊戲備份，缺少針對 RPG Maker / Winlator 的大量管理層。

## 目標使用者

- 主要：有多款 RPG Maker / 同人遊戲，想在 PC 與 Android / Winlator 間同步存檔的玩家。
- 次要：使用 Windows / Linux / Steam Deck 管理大量遊戲存檔的玩家。
- 後續：需要自架同步伺服器、保留版本歷史與備份的進階使用者。

## 產品定位

SaveHub 是「遊戲存檔同步管理器」，不是單純同步工具。

它負責：

- 掃描遊戲資料夾。
- 辨識遊戲引擎與存檔路徑。
- 建立遊戲與裝置映射。
- 產生存檔 manifest。
- 把存檔保存成可追蹤 snapshot。
- 支援跨裝置上傳、下載、還原。
- 發生衝突時保留多版本，讓使用者選擇。

## MVP 範圍

MVP 只做能證明核心價值的最小版本：

- Server：Go + PostgreSQL + LocalStorage + Docker Compose。
- Client：Rust CLI，支援 Windows 與 Linux。
- 遊戲類型：RPG Maker MV / MZ / VX Ace。
- 同步方式：手動同步、whole-file upload。
- 資料模型：Game、Device、Snapshot、Manifest、Blob、Conflict。
- 安全策略：還原前本地備份、hash 驗證、staging 寫入、最後替換。

MVP 驗收句：

```text
兩台裝置可以透過 CLI 將同一款 RPG Maker 遊戲的存檔上傳、下載、還原，且不會因衝突或失敗同步造成本地存檔遺失。
```

## 暫不做

- P2P / NAT traversal。
- delta sync / chunk sync。
- 端對端加密。
- 所有遊戲引擎自動辨識。
- Google Drive / OneDrive / Dropbox 整合。
- Android 即時背景同步。
- 自動 merge 遊戲存檔。
- 多人共享遊戲庫。

這些會增加大量複雜度，等核心同步模型穩定後再評估。

## 成功指標

MVP：

- 一款 RPG Maker MV / MZ 遊戲可完整同步。
- 第二台裝置可下載並還原 snapshot。
- 發生 base snapshot 不一致時不覆蓋，能建立 conflict。
- 上傳中斷不會建立 completed snapshot。
- 下載失敗不會修改原始 save path。

Beta：

- Windows GUI 可管理 20 款以上遊戲。
- Linux CLI / daemon 可長時間背景運行。
- Android 可透過 SAF 選擇資料夾並手動同步。
- 使用者可以查看 snapshot history 並還原舊版本。

## 產品名

工作名稱：`SaveHub`

原因：

- 符合集中式存檔倉庫概念。
- 不綁定 RPG Maker，保留後續支援其他遊戲的空間。
- 適合作為 repo 與 CLI 名稱：`savehub`。
