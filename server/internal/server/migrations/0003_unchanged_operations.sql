-- 內容與最新版相同、因此沒有建立 snapshot 的操作；重送時才能回傳同一個結果。隨所指的版本一起清除
CREATE TABLE unchanged_operations (
    device_id    uuid NOT NULL REFERENCES devices ON DELETE CASCADE,
    operation_id uuid NOT NULL,
    game_id      uuid NOT NULL REFERENCES games ON DELETE CASCADE,
    request_hash bytea NOT NULL,
    snapshot_id  uuid NOT NULL REFERENCES snapshots ON DELETE CASCADE,
    PRIMARY KEY (device_id, operation_id)
);
CREATE INDEX unchanged_operations_snapshot ON unchanged_operations (snapshot_id);
