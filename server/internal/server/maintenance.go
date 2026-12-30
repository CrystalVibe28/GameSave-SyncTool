package server

import (
	"context"
	"embed"
	"errors"
	"fmt"
	"log/slog"
	"time"
	"uuid"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"savehub/server/internal/blobstore"
)

//go:embed migrations/*.sql
var migrations embed.FS

// Migrate 依檔名順序套用尚未執行的 migration；同時啟動多個程序時只有一個會執行。
func Migrate(ctx context.Context, db *pgxpool.Pool) error {
	files, err := migrations.ReadDir("migrations")
	if err != nil {
		return err
	}
	return pgx.BeginFunc(ctx, db, func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, `SELECT pg_advisory_xact_lock(7283482)`); err != nil {
			return err
		}
		if _, err := tx.Exec(ctx, `CREATE TABLE IF NOT EXISTS schema_migrations (name text PRIMARY KEY, applied_at timestamptz NOT NULL DEFAULT now())`); err != nil {
			return err
		}
		known := []string{}
		for _, f := range files {
			known = append(known, f.Name())
			tag, err := tx.Exec(ctx, `INSERT INTO schema_migrations (name) VALUES ($1) ON CONFLICT DO NOTHING`, f.Name())
			if err != nil {
				return err
			}
			if tag.RowsAffected() == 0 {
				continue
			}
			sql, err := migrations.ReadFile("migrations/" + f.Name())
			if err != nil {
				return err
			}
			if _, err := tx.Exec(ctx, string(sql)); err != nil {
				return fmt.Errorf("migration %s: %w", f.Name(), err)
			}
			slog.Info("migration applied", "name", f.Name())
		}
		// 舊版程式不可在較新的 schema 上執行
		var unknown int
		if err := tx.QueryRow(ctx, `SELECT count(*) FROM schema_migrations WHERE name <> ALL($1)`, known).Scan(&unknown); err != nil {
			return err
		}
		if unknown > 0 {
			return errors.New("資料庫由較新的版本建立，不支援降版")
		}
		// 清單只是輔助功能，補入失敗時以 savepoint 復原並於下次啟動重試，不可讓整個服務無法啟動
		if err := pgx.BeginFunc(ctx, tx, func(tx pgx.Tx) error { return seedCatalog(ctx, tx) }); err != nil {
			slog.Error("game catalog seed failed", "error", err)
		}
		return nil
	})
}

// AttachStorage 把 blob 目錄與資料庫綁定。首次啟動時建立標記；之後不符也不視為啟動失敗，由 readiness 與各請求回報。
func AttachStorage(ctx context.Context, db *pgxpool.Pool, blobs *blobstore.Store) error {
	var id string
	err := db.QueryRow(ctx, `SELECT storage_id FROM instance`).Scan(&id)
	if err != nil && !errors.Is(err, pgx.ErrNoRows) {
		return err
	}
	first := id == ""
	if id, err = blobs.Attach(id, uuid.New().String()); err != nil {
		return fmt.Errorf("無法初始化 blob 目錄: %w", err)
	}
	if first {
		_, err = db.Exec(ctx, `INSERT INTO instance (storage_id) VALUES ($1)`, id)
	}
	return err
}

// FinishRestore 在還原備份後、重新開放前執行：換發世代識別碼，讓 client 停止自動覆寫並重新比對。
// 備份中的寬限期可能早已過去，因此一併重新起算，才不會一啟動就清除還能救回的項目。
func (s *Server) FinishRestore(ctx context.Context) (generation string, err error) {
	err = s.tx(ctx, func(tx pgx.Tx) error {
		if err := tx.QueryRow(ctx, `UPDATE instance SET generation = gen_random_uuid() RETURNING generation`).Scan(&generation); err != nil {
			return err
		}
		for _, sql := range []string{
			// 舊世代尚未完成的操作只供查證。即使舊 complete 遲到也不能發布。
			`UPDATE snapshots SET status = 'failed', expires_at = GREATEST(expires_at, now()) WHERE status = 'pending'`,
			`UPDATE games SET deleted_at = now() WHERE deleted_at IS NOT NULL`,
			`UPDATE snapshots SET deleted_at = now() WHERE deleted_at IS NOT NULL`,
			`UPDATE blobs SET unreferenced_since = now() WHERE unreferenced_since IS NOT NULL`,
		} {
			if _, err := tx.Exec(ctx, sql); err != nil {
				return err
			}
		}
		return nil
	})
	if errors.Is(err, pgx.ErrNoRows) {
		err = errors.New("資料庫尚未初始化，請確認備份已還原")
	}
	return generation, err
}

// RunCleanup 啟動時與之後每小時清理一次，直到 ctx 結束。
func (s *Server) RunCleanup(ctx context.Context) {
	t := time.NewTicker(time.Hour)
	defer t.Stop()
	for {
		if err := s.Cleanup(ctx); err != nil && ctx.Err() == nil {
			slog.Error("cleanup failed", "error", err)
		}
		select {
		case <-ctx.Done():
			return
		case <-t.C:
		}
	}
}

func (s *Server) Cleanup(ctx context.Context) error {
	// 一次鎖定多列 pending 時一律依 id 順序，才不會與 extendPendingSnapshots 互相死結；等到鎖之後會重查條件，剛延長的不受影響
	tag, err := s.db.Exec(ctx, `WITH expired AS MATERIALIZED (
			SELECT id FROM snapshots WHERE status = 'pending' AND expires_at < now() ORDER BY id FOR NO KEY UPDATE)
		UPDATE snapshots s SET status = 'failed' FROM expired e WHERE s.id = e.id`)
	if err != nil {
		return err
	}
	s.recordSnapshotsExpired(tag.RowsAffected())
	// 失敗的 snapshot 多留一個 TTL，讓 client 重試時能得到明確結果
	if _, err := s.db.Exec(ctx, `DELETE FROM snapshots WHERE status = 'failed' AND expires_at < now() - $1::interval`, pendingTTL); err != nil {
		return err
	}

	// 每日一版會隨時間過期，因此要定期重算
	rows, err := s.db.Query(ctx, `SELECT id, user_id FROM games WHERE deleted_at IS NULL AND archived_at IS NULL`)
	if err != nil {
		return err
	}
	type ref struct{ ID, User string }
	games, err := pgx.CollectRows(rows, pgx.RowToStructByPos[ref])
	if err != nil {
		return err
	}
	for _, g := range games {
		var trashed, purged []deletedSnapshot
		err := s.tx(ctx, func(tx pgx.Tx) (err error) {
			if _, err = lockGame(ctx, tx, g.User, g.ID); err != nil {
				return err
			}
			if trashed, err = applyRetention(ctx, tx, g.ID); err != nil {
				return err
			}
			// 必須持有遊戲鎖才刪除，否則會清掉剛封存的遊戲的版本
			purged, err = collect[deletedSnapshot](ctx, tx, `DELETE FROM snapshots WHERE game_id = $1 AND deleted_at < now() - make_interval(days => $2)
				RETURNING id, user_id, game_id, 'grace_expired'::text`, g.ID, s.cfg.GraceDays)
			return err
		})
		if err != nil && !errors.Is(err, errGameNotFound) && !errors.Is(err, errGameArchived) {
			return err
		}
		s.recordSnapshotsDeleted("trashed", trashed)
		s.recordSnapshotsDeleted("purged", purged)
	}

	if _, err := s.db.Exec(ctx, `DELETE FROM games WHERE deleted_at < now() - make_interval(days => $1)`, s.cfg.GraceDays); err != nil {
		return err
	}
	return s.collectBlobs(ctx)
}

const blobReferenced = `EXISTS (SELECT 1 FROM snapshot_files f JOIN snapshots s ON s.id = f.snapshot_id
	WHERE f.hash = b.hash AND s.user_id = b.user_id)`

func (s *Server) collectBlobs(ctx context.Context) error {
	if err := s.checkStorage(); err != nil {
		return err
	}
	if err := s.blobs.CleanTemp(pendingTTL); err != nil {
		if errors.Is(err, blobstore.ErrUnavailable) {
			s.reportStorageUnavailable("cleanup")
			return errStorageUnavailable
		}
		return err
	}
	var errs []error
	if err := s.drainBlobDeletions(ctx); err != nil {
		if errors.Is(err, errStorageUnavailable) || errors.Is(err, blobstore.ErrUnavailable) {
			return errStorageUnavailable
		}
		errs = append(errs, err)
	}
	// 兩階段：先標記時間，超過寬限期後鎖定並重新確認才刪除
	for _, sql := range []string{
		`UPDATE blobs b SET unreferenced_since = NULL WHERE unreferenced_since IS NOT NULL AND ` + blobReferenced,
		`UPDATE blobs b SET unreferenced_since = now() WHERE unreferenced_since IS NULL AND NOT ` + blobReferenced,
	} {
		if _, err := s.db.Exec(ctx, sql); err != nil {
			return err
		}
	}
	rows, err := s.db.Query(ctx, `SELECT user_id, hash FROM blobs WHERE unreferenced_since < now() - make_interval(days => $1)
		ORDER BY unreferenced_since, user_id, hash`, s.cfg.GraceDays)
	if err != nil {
		return err
	}
	expired, err := pgx.CollectRows(rows, pgx.RowToStructByPos[blobstore.Key])
	if err != nil {
		return err
	}
	for _, k := range expired {
		if err := s.removeBlob(ctx, k); err != nil {
			if errors.Is(err, errStorageUnavailable) || errors.Is(err, blobstore.ErrUnavailable) {
				return errStorageUnavailable
			}
			slog.Error("remove expired blob failed", "user_id", k.User, "hash", k.Hash, "error", err)
			errs = append(errs, err)
		}
	}
	return errors.Join(errs...)
}

func (s *Server) drainBlobDeletions(ctx context.Context) error {
	rows, err := s.db.Query(ctx, `SELECT user_id, hash FROM blob_deletions ORDER BY created_at, user_id, hash`)
	if err != nil {
		return err
	}
	pending, err := pgx.CollectRows(rows, pgx.RowToStructByPos[blobstore.Key])
	if err != nil {
		return err
	}
	var errs []error
	for _, k := range pending {
		if err := s.purgeBlobDeletion(ctx, k); err != nil {
			if errors.Is(err, errStorageUnavailable) || errors.Is(err, blobstore.ErrUnavailable) {
				return errStorageUnavailable
			}
			slog.Error("purge queued blob deletion failed", "user_id", k.User, "hash", k.Hash, "error", err)
			errs = append(errs, err)
		}
	}
	return errors.Join(errs...)
}

func (s *Server) removeBlob(ctx context.Context, k blobstore.Key) error {
	unlock, ok := s.blobs.TryLock(k)
	if !ok {
		return nil // 正在上傳，下次再處理
	}
	defer unlock()
	if err := s.checkStorage(); err != nil {
		return err
	}
	removed := false
	err := s.tx(ctx, func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, `SELECT 1 FROM blobs WHERE user_id = $1 AND hash = $2 FOR UPDATE`, k.User, k.Hash); err != nil {
			return err
		}
		if err := s.checkStorage(); err != nil {
			return err
		}
		// 必須是獨立的一句，才看得到等待鎖期間提交的引用
		tag, err := tx.Exec(ctx, `DELETE FROM blobs b WHERE user_id = $1 AND hash = $2
			AND unreferenced_since < now() - make_interval(days => $3) AND NOT `+blobReferenced, k.User, k.Hash, s.cfg.GraceDays)
		if err != nil {
			return err
		}
		if tag.RowsAffected() != 1 {
			return nil
		}
		// 同一個 transaction 記下待刪檔項目，刪檔失敗或崩潰後下次清理可安全重試回收
		if _, err := tx.Exec(ctx, `INSERT INTO blob_deletions (user_id, hash) VALUES ($1, $2) ON CONFLICT DO NOTHING`, k.User, k.Hash); err != nil {
			return err
		}
		removed = true
		return nil
	})
	if err != nil || !removed {
		return err
	}
	return s.purgeBlobDeletionLocked(ctx, k)
}

func (s *Server) purgeBlobDeletion(ctx context.Context, k blobstore.Key) error {
	unlock, ok := s.blobs.TryLock(k)
	if !ok {
		return nil // 正在上傳，下次再處理
	}
	defer unlock()
	return s.purgeBlobDeletionLocked(ctx, k)
}

func (s *Server) purgeBlobDeletionLocked(ctx context.Context, k blobstore.Key) error {
	if err := s.checkStorage(); err != nil {
		return err
	}
	return s.tx(ctx, func(tx pgx.Tx) error {
		// 上傳請求逾時後，登記 blob 的 COMMIT 仍可能在進行；先鎖定待刪記錄等它結束，記錄已消失就代表登記成功
		tag, err := tx.Exec(ctx, `SELECT 1 FROM blob_deletions WHERE user_id = $1 AND hash = $2 FOR UPDATE`, k.User, k.Hash)
		if err != nil || tag.RowsAffected() == 0 {
			return err
		}
		// 若同一個 hash 已在 blobs（含標記遺失者），絕不刪磁碟檔，只清除過時的待刪記錄。
		// 必須是獨立的一句，才看得到等待鎖期間提交的登記
		var exists bool
		if err := tx.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM blobs WHERE user_id = $1 AND hash = $2)`, k.User, k.Hash).Scan(&exists); err != nil {
			return err
		}
		if !exists {
			if err := s.blobs.Remove(k); err != nil {
				if errors.Is(err, blobstore.ErrUnavailable) {
					s.reportStorageUnavailable("cleanup")
					return errStorageUnavailable
				}
				return err
			}
		}
		_, err = tx.Exec(ctx, `DELETE FROM blob_deletions WHERE user_id = $1 AND hash = $2`, k.User, k.Hash)
		return err
	})
}

// Verify 比對資料庫與磁碟，更新每個 blob 的遺失標記，回傳檢查數與問題數。
// 讀取失敗的 blob 狀態未知：不變更標記，全部檢查完後回傳錯誤。
func (s *Server) Verify(ctx context.Context, checksum bool) (checked, bad int, err error) {
	if err := s.blobs.Check(); err != nil {
		return 0, 0, err
	}
	keys, err := collect[blobstore.Key](ctx, s.db, `SELECT user_id, hash FROM blobs ORDER BY user_id, hash`)
	if err != nil {
		return 0, 0, err
	}
	unreadable := 0
	for _, k := range keys {
		if s.onPatrolBeforeBlob != nil {
			s.onPatrolBeforeBlob(k)
		}
		verr, err := s.verifyBlob(ctx, k, checksum)
		var damage *blobstore.DamageError
		switch {
		case errors.Is(err, pgx.ErrNoRows): // 已被清理程序移除，不視為損壞
			continue
		case err != nil:
			return checked, bad, err
		case errors.As(verr, &damage):
			bad++
			slog.Error("blob damaged", "user_id", k.User, "hash", k.Hash, "error", verr)
		case verr != nil:
			unreadable++
			slog.Error("blob unreadable", "user_id", k.User, "hash", k.Hash, "error", verr)
			continue
		}
		checked++
	}
	if unreadable > 0 {
		return checked, bad, fmt.Errorf("已檢查 %d 個 blob，%d 個有問題；另有 %d 個讀取失敗，未變更標記", checked, bad, unreadable)
	}
	return checked, bad, nil
}

// verifyBlob 檢查一個 blob 並更新標記，verr 是檢查結果；資料列已不存在時 err 為 pgx.ErrNoRows。
// 手動 verify 與 API 是不同程序，TryLock 擋不住 API 的補傳、清理與巡檢，因此改以 xmin（每次寫入該列都會改變）當版本：
// 讀檔期間該列有任何寫入，舊判定就作廢並重新檢查。讀檔時不佔用資料庫連線或鎖。
func (s *Server) verifyBlob(ctx context.Context, k blobstore.Key, checksum bool) (verr, err error) {
	for {
		var size int64
		var missing bool
		var version uint32
		if err := s.db.QueryRow(ctx, `SELECT size, missing, xmin FROM blobs WHERE user_id = $1 AND hash = $2`, k.User, k.Hash).
			Scan(&size, &missing, &version); err != nil {
			return nil, err
		}
		verr = s.blobs.Verify(k, size, checksum)
		if s.onVerifyBeforeMark != nil {
			s.onVerifyBeforeMark(k)
		}
		if verr != nil {
			// 若在檢查途中儲存區掛載消失，立刻中止，避免把完好的 blob 全數誤標為 missing
			if err := s.blobs.Check(); err != nil {
				return nil, err
			}
			var damage *blobstore.DamageError
			if !errors.As(verr, &damage) {
				return verr, nil
			}
		} else if !missing || !checksum {
			return nil, nil // 只做快速檢查時，不能清除先前由 checksum 發現的損壞標記
		}
		// 已標記遺失者仍要寫入，才能得知損壞的判定是否已因補傳而過時
		tag, err := s.db.Exec(ctx, `UPDATE blobs SET missing = $3 WHERE user_id = $1 AND hash = $2 AND xmin = $4`,
			k.User, k.Hash, verr != nil, version)
		if err != nil || tag.RowsAffected() == 1 {
			return verr, err
		}
	}
}
