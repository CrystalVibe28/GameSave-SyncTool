-- 記錄磁碟上可能有檔案、但 blobs 表沒有對應列的項目：已移除 blobs 列而等待刪檔，或上傳即將落盤但尚未登記。
-- 清理時只要 blobs 有對應列就不刪檔，因此失敗或中斷都不會留下無法回收的孤兒檔案
CREATE TABLE blob_deletions (
    user_id    uuid NOT NULL,
    hash       text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, hash)
);
