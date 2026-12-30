-- 空目標沒有檔案可辨別種類，且 key 可在刪除後重用。只記錄建立時能證明的目標 ID，
-- 不以目前的綁定推測舊快照的身分，也不隨 sync_targets 刪除紀錄。
ALTER TABLE snapshots ADD COLUMN target_ids uuid[] NOT NULL DEFAULT '{}';
