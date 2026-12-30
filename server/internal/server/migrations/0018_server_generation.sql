-- 還原備份後換發，讓 client 分辨資料庫回退與正常更新
ALTER TABLE instance ADD COLUMN generation uuid NOT NULL DEFAULT gen_random_uuid();

-- 每次更換最新版就加一，只增不減；既有遊戲從 1 起算
ALTER TABLE games ADD COLUMN latest_revision bigint NOT NULL DEFAULT 0;
UPDATE games SET latest_revision = 1 WHERE latest_snapshot_id IS NOT NULL;
