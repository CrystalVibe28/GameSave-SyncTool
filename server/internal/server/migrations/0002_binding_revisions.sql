-- 新建綁定、換路徑或重設連結時換新，用來分辨上傳途中綁定是否已改變
ALTER TABLE target_bindings ADD COLUMN revision uuid NOT NULL DEFAULT uuidv7();
-- 建立 snapshot 時的綁定；升級前建立的為 NULL，complete 時不標記任何綁定，頂多讓使用者再確認一次
ALTER TABLE snapshots ADD COLUMN binding_revisions uuid[];
