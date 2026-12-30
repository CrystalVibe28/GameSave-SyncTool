package io.savehub.android

import androidx.room.migration.Migration
import androidx.sqlite.db.SupportSQLiteDatabase

const val LIBRARY_DB_VERSION = 7

private val CACHED_SNAPSHOT_COLUMNS = setOf(
  "accountKey", "gameId", "filter", "snapshotId", "deviceName", "time", "savedAt",
  "fileCount", "status", "pinned", "purgeAt", "note", "totalBytes", "sortOrder"
)

private val HISTORY_CACHE_META_COLUMNS = setOf("accountKey", "gameId", "filter", "syncedAt")

private fun createHistoryCacheTables(db: SupportSQLiteDatabase) {
  db.execSQL("""
    CREATE TABLE IF NOT EXISTS `CachedSnapshot` (
      `accountKey` TEXT NOT NULL,
      `gameId` TEXT NOT NULL,
      `filter` TEXT NOT NULL,
      `snapshotId` TEXT NOT NULL,
      `deviceName` TEXT NOT NULL,
      `time` TEXT NOT NULL,
      `savedAt` TEXT,
      `fileCount` INTEGER NOT NULL,
      `status` TEXT NOT NULL,
      `pinned` INTEGER NOT NULL,
      `purgeAt` TEXT,
      `note` TEXT NOT NULL,
      `totalBytes` INTEGER NOT NULL,
      `sortOrder` INTEGER NOT NULL,
      PRIMARY KEY(`accountKey`, `gameId`, `filter`, `snapshotId`)
    )
  """)
  db.execSQL("""
    CREATE TABLE IF NOT EXISTS `HistoryCacheMeta` (
      `accountKey` TEXT NOT NULL,
      `gameId` TEXT NOT NULL,
      `filter` TEXT NOT NULL,
      `syncedAt` INTEGER NOT NULL,
      PRIMARY KEY(`accountKey`, `gameId`, `filter`)
    )
  """)
}

private fun tableColumns(db: SupportSQLiteDatabase, table: String): Set<String> {
  val columns = mutableSetOf<String>()
  db.query("PRAGMA table_info(`$table`)").use { cursor ->
    val nameIndex = cursor.getColumnIndexOrThrow("name")
    while (cursor.moveToNext()) {
      columns += cursor.getString(nameIndex)
    }
  }
  return columns
}

internal val MIGRATION_1_2 = object : Migration(1, 2) {
  override fun migrate(db: SupportSQLiteDatabase) {
    db.execSQL("""
      CREATE TABLE Backup (id TEXT NOT NULL PRIMARY KEY, gameId TEXT NOT NULL,
        created INTEGER NOT NULL, files INTEGER NOT NULL, digest TEXT NOT NULL)
    """)
    db.execSQL("""
      CREATE TABLE RestoreJob (slot INTEGER NOT NULL PRIMARY KEY, gameId TEXT NOT NULL,
        backupId TEXT NOT NULL, root TEXT NOT NULL, digest TEXT NOT NULL, started INTEGER NOT NULL,
        writing INTEGER NOT NULL)
    """)
  }
}

internal val MIGRATION_2_3 = object : Migration(2, 3) {
  override fun migrate(db: SupportSQLiteDatabase) {
    db.execSQL("ALTER TABLE UploadState ADD COLUMN linkingIds TEXT")
  }
}

internal val MIGRATION_3_4 = object : Migration(3, 4) {
  override fun migrate(db: SupportSQLiteDatabase) {
    db.execSQL("ALTER TABLE UploadState ADD COLUMN pendingSnapshot TEXT")
    db.execSQL("ALTER TABLE UploadState ADD COLUMN pendingCreateDigest TEXT")
    db.execSQL("ALTER TABLE UploadState ADD COLUMN pendingPublishSource TEXT")
    db.execSQL("ALTER TABLE UploadState ADD COLUMN pendingPublishExpected TEXT")
    db.execSQL("ALTER TABLE Game ADD COLUMN hasMissingBlobs INTEGER NOT NULL DEFAULT 0")
  }
}

// 只新增欄位與資料表，既有的待確認上傳、缺檔標記與備份都原樣保留。
internal val MIGRATION_4_5 = object : Migration(4, 5) {
  override fun migrate(db: SupportSQLiteDatabase) {
    db.execSQL("ALTER TABLE Game ADD COLUMN archivedAt TEXT")
    db.execSQL("ALTER TABLE Backup ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0")
    createHistoryCacheTables(db)
  }
}

// 相容開發期間曾存在、缺少 note 與 totalBytes 的 v5 快取結構：
// 完整快取直接保留；缺欄舊快取只重建可重新下載的快取與 meta，不動遊戲、綁定、備份、待確認上傳與待復原資料。
internal val MIGRATION_5_6 = object : Migration(5, 6) {
  override fun migrate(db: SupportSQLiteDatabase) {
    val snapshotColumns = tableColumns(db, "CachedSnapshot")
    val metaColumns = tableColumns(db, "HistoryCacheMeta")
    if (snapshotColumns == CACHED_SNAPSHOT_COLUMNS && metaColumns == HISTORY_CACHE_META_COLUMNS) return
    db.execSQL("DROP TABLE IF EXISTS `CachedSnapshot`")
    db.execSQL("DROP TABLE IF EXISTS `HistoryCacheMeta`")
    createHistoryCacheTables(db)
  }
}

internal val MIGRATION_6_7 = object : Migration(6, 7) {
  override fun migrate(db: SupportSQLiteDatabase) {
    db.execSQL("ALTER TABLE Game ADD COLUMN remoteMissing INTEGER NOT NULL DEFAULT 0")
  }
}

internal val ALL_LIBRARY_MIGRATIONS = arrayOf(
  MIGRATION_1_2,
  MIGRATION_2_3,
  MIGRATION_3_4,
  MIGRATION_4_5,
  MIGRATION_5_6,
  MIGRATION_6_7
)
