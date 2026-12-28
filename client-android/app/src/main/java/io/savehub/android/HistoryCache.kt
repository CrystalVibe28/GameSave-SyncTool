package io.savehub.android

import androidx.room.Dao
import androidx.room.Entity
import androidx.room.Insert
import androidx.room.OnConflictStrategy.Companion.REPLACE
import androidx.room.Query

@Entity(primaryKeys = ["accountKey", "gameId", "filter", "snapshotId"])
data class CachedSnapshot(
  val accountKey: String,
  val gameId: String,
  val filter: String,
  val snapshotId: String,
  val deviceName: String,
  val time: String,
  val savedAt: String?,
  val fileCount: Int,
  val status: String,
  val pinned: Boolean,
  val purgeAt: String?,
  val note: String,
  val totalBytes: Long,
  val sortOrder: Int
)

// 獨立記錄讀取時間，才能區分「確定沒有版本」與「從未讀取」。
@Entity(primaryKeys = ["accountKey", "gameId", "filter"])
data class HistoryCacheMeta(
  val accountKey: String,
  val gameId: String,
  val filter: String,
  val syncedAt: Long
)

@Dao
interface HistoryCacheDao {
  @Query("""
    SELECT * FROM CachedSnapshot
    WHERE accountKey = :accountKey AND gameId = :gameId AND `filter` = :filter
    ORDER BY sortOrder
  """)
  fun snapshots(accountKey: String, gameId: String, filter: String): List<CachedSnapshot>

  @Query("""
    SELECT * FROM HistoryCacheMeta
    WHERE accountKey = :accountKey AND gameId = :gameId AND `filter` = :filter
  """)
  fun meta(accountKey: String, gameId: String, filter: String): HistoryCacheMeta?

  @Query("DELETE FROM CachedSnapshot WHERE accountKey = :accountKey AND gameId = :gameId AND `filter` = :filter")
  fun clearSnapshots(accountKey: String, gameId: String, filter: String)

  @Insert(onConflict = REPLACE)
  fun saveSnapshots(items: List<CachedSnapshot>)

  @Insert(onConflict = REPLACE)
  fun saveMeta(meta: HistoryCacheMeta)

  @Query("DELETE FROM CachedSnapshot WHERE gameId NOT IN (SELECT id FROM Game)")
  fun pruneSnapshots()

  @Query("DELETE FROM HistoryCacheMeta WHERE gameId NOT IN (SELECT id FROM Game)")
  fun pruneMeta()

  @Query("DELETE FROM CachedSnapshot WHERE accountKey = :accountKey")
  fun clearAccountSnapshots(accountKey: String)

  @Query("DELETE FROM HistoryCacheMeta WHERE accountKey = :accountKey")
  fun clearAccountMeta(accountKey: String)
}

data class CachedHistory(val versions: List<Version>, val syncedAt: Long)

/**
 * 歷史版本摘要的離線快取，只供瀏覽。資料庫檔已依伺服器、使用者與裝置分開，
 * 每列再記下所屬的伺服器與使用者，讀取時必須相符。
 */
class HistoryCache(private val db: LibraryDatabase, account: Account) {
  private val dao = db.historyCacheDao()
  private val accountKey = "${account.server}\u0000${account.userId}".sha256()

  fun save(gameId: String, filter: HistoryFilter, versions: List<Version>, syncedAt: Long = System.currentTimeMillis()) {
    val rows = versions.mapIndexed { index, version ->
      CachedSnapshot(
        accountKey, gameId, filter.wire, version.id, version.device, version.time, version.savedAt,
        version.count, version.status, version.pinned, version.purgeAt, version.note, version.totalBytes, index
      )
    }
    db.runInTransaction {
      dao.clearSnapshots(accountKey, gameId, filter.wire)
      dao.saveSnapshots(rows)
      dao.saveMeta(HistoryCacheMeta(accountKey, gameId, filter.wire, syncedAt))
    }
  }

  fun load(gameId: String, filter: HistoryFilter): CachedHistory? {
    val meta = dao.meta(accountKey, gameId, filter.wire) ?: return null
    val versions = dao.snapshots(accountKey, gameId, filter.wire).map {
      Version(
        it.snapshotId, it.deviceName, it.time, it.savedAt, it.fileCount, it.status, it.pinned, it.purgeAt,
        it.note, it.totalBytes
      )
    }
    return CachedHistory(versions, meta.syncedAt)
  }

  // 已從伺服器清單消失的遊戲不留下歷史。
  fun prune() {
    dao.pruneSnapshots()
    dao.pruneMeta()
  }

  fun clear() {
    db.runInTransaction {
      dao.clearAccountSnapshots(accountKey)
      dao.clearAccountMeta(accountKey)
    }
  }
}
