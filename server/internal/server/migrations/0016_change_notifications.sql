-- 即時通知的來源。由觸發器送出，才能涵蓋所有寫入路徑（含 CLI 與清理程序），且只在 commit 後送達；
-- 同一 transaction 內相同的提示由 PostgreSQL 合併。payload 只有 ID：「事件 使用者 遊戲」或「session 裝置」。
CREATE FUNCTION notify_change() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    rec    record;
    v_game uuid;
    v_user uuid;
BEGIN
    -- 內容沒變就不提示，避免 client 因自己的重送而反覆重讀
    IF TG_OP = 'UPDATE' AND OLD IS NOT DISTINCT FROM NEW THEN
        RETURN NULL;
    END IF;
    IF TG_OP = 'DELETE' THEN
        rec := OLD;
    ELSE
        rec := NEW;
    END IF;
    IF TG_TABLE_NAME = 'games' THEN
        v_game := rec.id;
        v_user := rec.user_id;
    ELSE
        IF TG_TABLE_NAME = 'target_bindings' THEN
            SELECT t.game_id INTO v_game FROM sync_targets t WHERE t.id = rec.target_id;
        ELSE
            v_game := rec.game_id;
        END IF;
        SELECT g.user_id INTO v_user FROM games g WHERE g.id = v_game;
    END IF;
    -- 隨遊戲或同步目標連帶刪除時查不到擁有者，由上層資料列的觸發器負責提示
    IF v_user IS NOT NULL THEN
        PERFORM pg_notify('savehub_events', concat_ws(' ', TG_ARGV[0], v_user, v_game));
    END IF;
    RETURN NULL;
END
$$;

CREATE TRIGGER notify_change AFTER INSERT OR UPDATE OR DELETE ON games
    FOR EACH ROW EXECUTE FUNCTION notify_change('game.changed');
CREATE TRIGGER notify_change AFTER INSERT OR UPDATE OR DELETE ON sync_targets
    FOR EACH ROW EXECUTE FUNCTION notify_change('target.changed');
CREATE TRIGGER notify_change AFTER INSERT OR UPDATE OR DELETE ON target_bindings
    FOR EACH ROW EXECUTE FUNCTION notify_change('target.changed');
CREATE TRIGGER notify_change AFTER INSERT OR UPDATE OR DELETE ON conflicts
    FOR EACH ROW EXECUTE FUNCTION notify_change('conflict.changed');
-- 上傳中與失敗的 snapshot 不會出現在歷史，不必提示；完成與發布最後都會經過 UPDATE
CREATE TRIGGER notify_change AFTER UPDATE ON snapshots
    FOR EACH ROW WHEN (NEW.status IN ('completed', 'conflicted')) EXECUTE FUNCTION notify_change('snapshot.changed');
CREATE TRIGGER notify_change_deleted AFTER DELETE ON snapshots
    FOR EACH ROW WHEN (OLD.status IN ('completed', 'conflicted')) EXECUTE FUNCTION notify_change('snapshot.changed');

-- token 換新、登出或撤銷後，重新檢查該裝置的連線
CREATE FUNCTION notify_session() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('savehub_events', 'session ' || OLD.device_id);
    RETURN NULL;
END
$$;
CREATE TRIGGER notify_session AFTER UPDATE OR DELETE ON sessions
    FOR EACH ROW EXECUTE FUNCTION notify_session();
