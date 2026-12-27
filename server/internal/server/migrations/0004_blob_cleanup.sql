-- 記錄已從 blobs 表移除、等待刪除磁碟檔案的項目，避免刪檔失敗或中斷後變成無法回收的孤兒檔案
CREATE TABLE blob_deletions (
    user_id    uuid NOT NULL,
    hash       text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, hash)
);
