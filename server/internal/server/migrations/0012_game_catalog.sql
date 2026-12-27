-- Phase 5 遊戲規則清單：只存 metadata（名稱、別名、平台、引擎與同步目標規則），不存腳本或真實存檔。
CREATE TABLE game_catalog_entries (
    id         uuid PRIMARY KEY DEFAULT uuidv7(),
    name       text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 128),
    aliases    text[] NOT NULL DEFAULT '{}' CHECK (cardinality(aliases) <= 32),
    platform   text NOT NULL CHECK (platform IN ('windows', 'linux', 'android')),
    engine     text NOT NULL DEFAULT '' CHECK (char_length(engine) <= 64),
    targets    jsonb NOT NULL CHECK (jsonb_typeof(targets) = 'array' AND jsonb_array_length(targets) BETWEEN 1 AND 32),
    version    integer NOT NULL DEFAULT 1 CHECK (version >= 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX game_catalog_entries_platform_name ON game_catalog_entries (platform, lower(name));

CREATE TABLE game_catalog_submissions (
    id               uuid PRIMARY KEY DEFAULT uuidv7(),
    user_id          uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    status           text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'rejected')),
    name             text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 128),
    aliases          text[] NOT NULL DEFAULT '{}' CHECK (cardinality(aliases) <= 32),
    platform         text NOT NULL CHECK (platform IN ('windows', 'linux', 'android')),
    engine           text NOT NULL DEFAULT '' CHECK (char_length(engine) <= 64),
    targets          jsonb NOT NULL CHECK (jsonb_typeof(targets) = 'array' AND jsonb_array_length(targets) BETWEEN 1 AND 32),
    review_note      text NOT NULL DEFAULT '' CHECK (char_length(review_note) <= 500),
    catalog_entry_id uuid REFERENCES game_catalog_entries ON DELETE SET NULL,
    created_at       timestamptz NOT NULL DEFAULT now(),
    reviewed_at      timestamptz,
    CHECK ((status = 'pending' AND reviewed_at IS NULL) OR (status <> 'pending' AND reviewed_at IS NOT NULL))
);
CREATE INDEX game_catalog_submissions_user ON game_catalog_submissions (user_id, created_at DESC);
CREATE INDEX game_catalog_submissions_status ON game_catalog_submissions (status, created_at);
