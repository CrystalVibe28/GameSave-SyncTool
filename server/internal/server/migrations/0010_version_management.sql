-- 使用者對版本的說明；空字串表示沒有備註
ALTER TABLE snapshots ADD COLUMN note text NOT NULL DEFAULT '';

-- 封存的遊戲唯讀且不清理。刪除會在寬限期後清掉所有版本，因此兩種狀態不可並存
ALTER TABLE games ADD COLUMN archived_at timestamptz,
    ADD CONSTRAINT games_archived_not_deleted CHECK (archived_at IS NULL OR deleted_at IS NULL);
