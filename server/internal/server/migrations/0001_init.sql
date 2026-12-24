-- blob 儲存區 ID，與 BLOB_DIR 內的標記檔比對
CREATE TABLE instance (
    only_row   boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    storage_id text NOT NULL
);

CREATE TABLE users (
    id            uuid PRIMARY KEY DEFAULT uuidv7(),
    username      text NOT NULL,
    password_hash text NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX users_username ON users (lower(username));

CREATE TABLE devices (
    id              uuid PRIMARY KEY DEFAULT uuidv7(),
    user_id         uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    installation_id uuid NOT NULL,
    name            text NOT NULL,
    platform        text NOT NULL CHECK (platform IN ('windows', 'linux', 'android')),
    last_seen_at    timestamptz NOT NULL DEFAULT now(),
    created_at      timestamptz NOT NULL DEFAULT now(),
    revoked_at      timestamptz
);
CREATE UNIQUE INDEX devices_installation ON devices (user_id, installation_id) WHERE revoked_at IS NULL;

-- 每台裝置一個 session；只存 token 的 SHA-256
CREATE TABLE sessions (
    device_id          uuid PRIMARY KEY REFERENCES devices ON DELETE CASCADE,
    access_hash        bytea NOT NULL UNIQUE,
    access_expires_at  timestamptz NOT NULL,
    refresh_hash       bytea NOT NULL UNIQUE,
    refresh_expires_at timestamptz NOT NULL
);

CREATE TABLE games (
    id                 uuid PRIMARY KEY DEFAULT uuidv7(),
    user_id            uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    name               text NOT NULL,
    config_version     integer NOT NULL DEFAULT 1,
    latest_snapshot_id uuid,
    max_snapshots      integer NOT NULL DEFAULT 20 CHECK (max_snapshots >= 1),
    keep_daily_days    integer NOT NULL DEFAULT 7 CHECK (keep_daily_days >= 0),
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now(),
    deleted_at         timestamptz
);
CREATE INDEX games_user ON games (user_id);

CREATE TABLE sync_targets (
    id               uuid PRIMARY KEY DEFAULT uuidv7(),
    game_id          uuid NOT NULL REFERENCES games ON DELETE CASCADE,
    key              text NOT NULL,
    kind             text NOT NULL CHECK (kind IN ('file', 'directory')),
    include_patterns text[] NOT NULL,
    exclude_patterns text[] NOT NULL,
    created_at       timestamptz NOT NULL DEFAULT now(),
    UNIQUE (game_id, key)
);

CREATE TABLE target_bindings (
    target_id       uuid NOT NULL REFERENCES sync_targets ON DELETE CASCADE,
    device_id       uuid NOT NULL REFERENCES devices ON DELETE CASCADE,
    local_path_hint text NOT NULL,
    linked          boolean NOT NULL DEFAULT false,
    PRIMARY KEY (target_id, device_id)
);
CREATE INDEX target_bindings_device ON target_bindings (device_id);

CREATE SEQUENCE snapshot_seq;

CREATE TABLE snapshots (
    id                 uuid PRIMARY KEY DEFAULT uuidv7(),
    user_id            uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    game_id            uuid NOT NULL REFERENCES games ON DELETE CASCADE,
    device_id          uuid NOT NULL REFERENCES devices ON DELETE CASCADE,
    -- 刻意不設外鍵：離線很久的裝置，其 base 可能已被清除，仍須能上傳並進入衝突
    base_snapshot_id   uuid,
    source_snapshot_id uuid,
    operation_id       uuid,
    request_hash       bytea,
    status             text NOT NULL CHECK (status IN ('pending', 'completed', 'failed', 'conflicted')),
    -- 此 snapshot 涵蓋的目標；其他目標在發布時沿用最新版
    target_keys        text[] NOT NULL,
    pinned             boolean NOT NULL DEFAULT false,
    -- 完成順序；不用時間排序，避免校時造成錯亂
    seq                bigint,
    created_at         timestamptz NOT NULL DEFAULT now(),
    completed_at       timestamptz,
    expires_at         timestamptz,
    deleted_at         timestamptz,
    UNIQUE (device_id, operation_id)
);
CREATE INDEX snapshots_game ON snapshots (game_id, seq DESC);
ALTER TABLE games ADD FOREIGN KEY (latest_snapshot_id) REFERENCES snapshots;

CREATE TABLE snapshot_files (
    snapshot_id uuid NOT NULL REFERENCES snapshots ON DELETE CASCADE,
    target_key  text NOT NULL,
    path        text NOT NULL,
    hash        text NOT NULL,
    size        bigint NOT NULL,
    modified_at timestamptz NOT NULL,
    PRIMARY KEY (snapshot_id, target_key, path)
);
CREATE INDEX snapshot_files_hash ON snapshot_files (hash);

CREATE TABLE blobs (
    user_id            uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    hash               text NOT NULL,
    size               bigint NOT NULL,
    created_at         timestamptz NOT NULL DEFAULT now(),
    unreferenced_since timestamptz,
    -- 磁碟上的檔案遺失或損壞；視為不存在，等 client 補傳
    missing            boolean NOT NULL DEFAULT false,
    PRIMARY KEY (user_id, hash)
);

CREATE TABLE conflicts (
    id                 uuid PRIMARY KEY DEFAULT uuidv7(),
    game_id            uuid NOT NULL REFERENCES games ON DELETE CASCADE,
    device_id          uuid NOT NULL REFERENCES devices ON DELETE CASCADE,
    local_snapshot_id  uuid NOT NULL UNIQUE REFERENCES snapshots ON DELETE CASCADE,
    remote_snapshot_id uuid NOT NULL,
    resolution         text CHECK (resolution IN ('keep_local', 'keep_remote')),
    result_snapshot_id uuid,
    resolved_at        timestamptz,
    created_at         timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX conflicts_open ON conflicts (game_id, device_id) WHERE resolved_at IS NULL;
