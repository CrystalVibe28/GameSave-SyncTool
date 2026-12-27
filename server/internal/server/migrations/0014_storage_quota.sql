-- 使用者儲存配額（位元組）；NULL 表示無限制，0 以上表示上限
ALTER TABLE users
    ADD COLUMN quota_bytes bigint CHECK (quota_bytes IS NULL OR quota_bytes >= 0);
