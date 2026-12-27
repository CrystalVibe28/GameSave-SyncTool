-- Phase 5 遊戲規則清單：只存 metadata（與 Rust savehub-core catalog::CatalogGame 對齊的結構），不存腳本或真實存檔。
-- data 欄位保存完整的 CatalogGame JSON；slug、name、aliases 為搜尋與去重的冗餘欄位，由程式與 data 同步寫入。
CREATE TABLE game_catalog_state (
    only_row boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision >= 1),
    -- 已套用的內建種子 revision；程式帶有更新的種子時才會再補入一次
    seed_revision bigint NOT NULL DEFAULT 0
);
INSERT INTO game_catalog_state DEFAULT VALUES;

CREATE TABLE game_catalog_entries (
    id         uuid PRIMARY KEY DEFAULT uuidv7(),
    slug       text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,63}$'),
    name       text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 128),
    aliases    text[] NOT NULL DEFAULT '{}' CHECK (cardinality(aliases) <= 32),
    data       jsonb NOT NULL CHECK (jsonb_typeof(data) = 'object'),
    version    integer NOT NULL DEFAULT 1 CHECK (version >= 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX game_catalog_entries_lower_name ON game_catalog_entries (lower(name));

CREATE TABLE game_catalog_submissions (
    id               uuid PRIMARY KEY DEFAULT uuidv7(),
    user_id          uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    slug             text NOT NULL CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,63}$'),
    status           text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'rejected')),
    data             jsonb NOT NULL CHECK (jsonb_typeof(data) = 'object'),
    review_note      text NOT NULL DEFAULT '' CHECK (char_length(review_note) <= 500),
    catalog_entry_id uuid REFERENCES game_catalog_entries ON DELETE SET NULL,
    created_at       timestamptz NOT NULL DEFAULT now(),
    reviewed_at      timestamptz,
    CHECK ((status = 'pending' AND reviewed_at IS NULL) OR (status <> 'pending' AND reviewed_at IS NOT NULL))
);
CREATE INDEX game_catalog_submissions_user ON game_catalog_submissions (user_id, created_at DESC);
CREATE INDEX game_catalog_submissions_status ON game_catalog_submissions (status, created_at);
CREATE UNIQUE INDEX game_catalog_submissions_pending ON game_catalog_submissions (user_id, slug) WHERE status = 'pending';
