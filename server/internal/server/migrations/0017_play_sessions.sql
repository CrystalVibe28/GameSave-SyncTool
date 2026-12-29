-- 每款遊戲只保存最後一個遊玩階段。結束後仍保留版號，避免延遲送達的開始請求重新取得占用。
CREATE TABLE play_sessions (
    game_id    uuid PRIMARY KEY REFERENCES games ON DELETE CASCADE,
    revision   bigint NOT NULL CHECK (revision > 0),
    session_id uuid NOT NULL,
    device_id  uuid NOT NULL REFERENCES devices ON DELETE CASCADE,
    expires_at timestamptz
);

-- 續期只延長時間，不必讓其他裝置重新掃描。逾時由查詢時的伺服器時間判定。
CREATE TRIGGER notify_change AFTER INSERT OR UPDATE OF revision ON play_sessions
    FOR EACH ROW EXECUTE FUNCTION notify_change('game.changed');
