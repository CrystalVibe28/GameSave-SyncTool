# 衝突、備份與復原

## 衝突策略

衝突時保留雙版本，由使用者選擇。不可用最新修改時間自動覆蓋。

UI 必須顯示：

- snapshot 時間。
- 裝置名稱。
- 是否為 server 最新版本。
- 是否為本機版本。

最新版本必須高亮提示。

## 本地備份策略

還原遠端 snapshot 前必須先備份目前本地同步目標。

預設：

- 每款遊戲保留最近 5 份本地備份。
- 使用者可調整。
- 手動 pin 的本地備份不自動刪。

## Server Snapshot Retention

預設：

- 每款遊戲保留最近 20 版。
- 使用者可調整。
- conflict snapshot 先不自動清理。
- pinned snapshot 不自動清理。

## 離線變更

Client 離線時允許累積本地變更：

- 保存 local manifest。
- 建立 pending upload job。
- 連線恢復後查 server latest。
- 若 base 不一致，進入 conflict。
