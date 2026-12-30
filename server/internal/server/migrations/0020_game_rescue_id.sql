-- 每次成功救回軟刪除遊戲時換發，讓離線期間錯過刪除又救回的 client 得以察覺
ALTER TABLE games ADD COLUMN rescue_id uuid NOT NULL DEFAULT gen_random_uuid();
