package io.savehub.android

import android.app.Application
import android.database.sqlite.SQLiteDatabase
import androidx.room.Room
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import java.io.File
import java.util.concurrent.Callable
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class LibraryStorageTest {
  private val app: Application = RuntimeEnvironment.getApplication()
  private val account = Account("https://save.example.com", "tester", "u1", "d1")
  private val game = Game("g1", "Fake RPG", 1, 0, "v2", "desktop", "2026-01-02T00:00:00Z", 1)
  private val pending = UploadState(
    "g1", base = "v1", operation = "op", digest = "d", linkingIds = "t1", pendingSnapshot = "v2",
    pendingCreateDigest = "c", pendingPublishSource = "v0", pendingPublishExpected = "v1"
  )

  // Library 與正式環境一樣禁止在主執行緒存取 Room。
  private fun <T> withLibrary(work: (Library) -> T): T {
    val executor = Executors.newSingleThreadExecutor()
    try {
      return executor.submit(Callable {
        val library = Library(app, account, Api(SessionStore(app)))
        try {
          work(library)
        } finally {
          library.close()
        }
      }).get()
    } catch (e: ExecutionException) {
      throw checkNotNull(e.cause)
    } finally {
      executor.shutdown()
    }
  }

  private fun oldDatabase(version: Int, vararg statements: String) {
    val file = app.getDatabasePath("library-${account.scope}.db")
    checkNotNull(file.parentFile).mkdirs()
    SQLiteDatabase.openOrCreateDatabase(file, null).use { db ->
      statements.forEach(db::execSQL)
      db.version = version
    }
  }

  private val target = """
    CREATE TABLE Target (id TEXT NOT NULL PRIMARY KEY, gameId TEXT NOT NULL, `key` TEXT NOT NULL,
      directory INTEGER NOT NULL, includes TEXT NOT NULL, excludes TEXT NOT NULL, hint TEXT)
  """
  private val binding = """
    CREATE TABLE Binding (targetId TEXT NOT NULL PRIMARY KEY, root TEXT NOT NULL, relativePath TEXT NOT NULL,
      documentId TEXT NOT NULL, hint TEXT NOT NULL)
  """

  // Room 開啟時會核對遷移後的結構，結構不符會直接失敗。
  @Test
  fun version4KeepsPendingWorkAndMissingBlobFlag() {
    oldDatabase(
      4, target, binding,
      """CREATE TABLE Game (id TEXT NOT NULL PRIMARY KEY, name TEXT NOT NULL, configVersion INTEGER NOT NULL,
        conflicts INTEGER NOT NULL, latestId TEXT, latestDevice TEXT, latestAt TEXT, fileCount INTEGER NOT NULL,
        hasMissingBlobs INTEGER NOT NULL DEFAULT 0)""",
      """CREATE TABLE UploadState (gameId TEXT NOT NULL PRIMARY KEY, base TEXT, operation TEXT, digest TEXT,
        linkingIds TEXT, pendingSnapshot TEXT, pendingCreateDigest TEXT, pendingPublishSource TEXT,
        pendingPublishExpected TEXT)""",
      """CREATE TABLE Backup (id TEXT NOT NULL PRIMARY KEY, gameId TEXT NOT NULL, created INTEGER NOT NULL,
        files INTEGER NOT NULL, digest TEXT NOT NULL)""",
      """CREATE TABLE RestoreJob (slot INTEGER NOT NULL PRIMARY KEY, gameId TEXT NOT NULL, backupId TEXT NOT NULL,
        root TEXT NOT NULL, digest TEXT NOT NULL, started INTEGER NOT NULL, writing INTEGER NOT NULL)""",
      "INSERT INTO Game VALUES ('g1', 'Fake RPG', 1, 0, 'v2', 'desktop', '2026-01-02T00:00:00Z', 1, 1)",
      "INSERT INTO UploadState VALUES ('g1', 'v1', 'op', 'd', 't1', 'v2', 'c', 'v0', 'v1')",
      "INSERT INTO Backup VALUES ('b1', 'g1', 10, 2, 'digest')",
      "INSERT INTO RestoreJob VALUES (1, 'g1', 'b2', 'content://root', 'digest', 1, -1)"
    )
    withLibrary {
      assertEquals(listOf(game.copy(hasMissingBlobs = true)), it.dao.games())
      assertEquals(pending, it.dao.upload("g1"))
      assertEquals(listOf(Backup("b1", "g1", 10, 2, "digest", pinned = false)), it.dao.backups("g1"))
      assertEquals(RestoreJob(1, "g1", "b2", "content://root", "digest", 1, -1), it.dao.pending())
      assertNull(it.cachedHistory("g1", HistoryFilter.COMPLETED))
    }
  }

  @Test
  fun version1UpgradesThroughEveryMigration() {
    oldDatabase(
      1, target, binding,
      """CREATE TABLE Game (id TEXT NOT NULL PRIMARY KEY, name TEXT NOT NULL, configVersion INTEGER NOT NULL,
        conflicts INTEGER NOT NULL, latestId TEXT, latestDevice TEXT, latestAt TEXT, fileCount INTEGER NOT NULL)""",
      "CREATE TABLE UploadState (gameId TEXT NOT NULL PRIMARY KEY, base TEXT, operation TEXT, digest TEXT)",
      "INSERT INTO UploadState VALUES ('g1', 'v1', 'op', 'd')"
    )
    withLibrary { assertEquals(UploadState("g1", "v1", "op", "d"), it.dao.upload("g1")) }
  }

  @Test
  fun archivingDropsTheOldUploadButKeepsBaseLinksAndPublish() = withLibrary {
    it.dao.saveUpload(pending)
    val request = File(it.gameDirectory("g1"), "pending-create.json")
    it.savePendingCreate("g1", "{}")

    it.saveGames(listOf(game))
    assertEquals(pending, it.dao.upload("g1"))

    // 由其他裝置封存再解封，也不可沿用封存前的 operationId。
    it.saveGames(listOf(game.copy(archivedAt = "2026-01-03T00:00:00Z")))
    it.saveGames(listOf(game))
    val expected = UploadState(
      "g1", base = "v1", linkingIds = "t1", pendingPublishSource = "v0", pendingPublishExpected = "v1"
    )
    assertEquals(expected, it.dao.upload("g1"))
    assertFalse(request.exists())
  }

  @Test
  fun archivedGamesRefuseServerWritesAndOldServersNeverLookArchived() {
    val data = JSONObject("""{"id":"g1","name":"Fake RPG","configVersion":1,"openConflictCount":0}""")
    assertFalse(parseGame(data).isArchived)
    assertFalse(parseGame(data.put("archivedAt", JSONObject.NULL)).isArchived)
    val archived = parseGame(data.put("archivedAt", "2026-01-03T00:00:00Z"))
    assertEquals("game_archived", assertThrows(ApiError::class.java) { archived.requireActive() }.code)
    game.requireActive()
  }

  @Test
  fun pinnedBackupsAreNeverPrunedNorCounted() {
    val backups = List(5) { Backup("b$it", "g1", 100L - it, 1, "digest", pinned = it == 1 || it == 4) }
    assertEquals(listOf("b3"), backupsToPrune(backups, 2).map { it.id })
    assertTrue(backupsToPrune(backups, 3).isEmpty())
    // 設定值損毀時也至少保留一份。
    assertEquals(listOf("b2", "b3"), backupsToPrune(backups, 0).map { it.id })
  }

  @Test
  fun backupLimitIsValidatedAndRemembered() {
    withLibrary {
      assertEquals(DEFAULT_BACKUP_LIMIT, it.backupLimit)
      it.setBackupLimit(12)
      assertThrows(IllegalArgumentException::class.java) { it.setBackupLimit(0) }
    }
    withLibrary { assertEquals(12, it.backupLimit) }
  }

  @Test
  fun cachedHistoryIsSeparatedByAccountAndFilterAndClearedOnLogout() {
    val db = Room.inMemoryDatabaseBuilder(app, LibraryDatabase::class.java).allowMainThreadQueries().build()
    try {
      val mine = HistoryCache(db, account)
      val others = listOf(
        HistoryCache(db, account.copy(userId = "u2")),
        HistoryCache(db, account.copy(server = "https://other.example.com"))
      )
      val versions = listOf(
        Version("v2", "desktop", "2026-01-02T00:00:00Z", null, 1, pinned = true),
        Version("v1", "phone", "2026-01-01T00:00:00Z", "2025-12-31T00:00:00Z", 2, "conflicted", purgeAt = "2026-01-09T00:00:00Z")
      )
      db.dao().saveGames(listOf(game))
      mine.save("g1", HistoryFilter.COMPLETED, versions, syncedAt = 7)
      assertEquals(CachedHistory(versions, 7), mine.load("g1", HistoryFilter.COMPLETED))
      assertNull(mine.load("g1", HistoryFilter.TRASHED))
      others.forEach { assertNull(it.load("g1", HistoryFilter.COMPLETED)) }

      others[0].save("g1", HistoryFilter.COMPLETED, versions, syncedAt = 8)
      mine.save("g1", HistoryFilter.COMPLETED, emptyList(), syncedAt = 9)
      assertEquals(CachedHistory(emptyList(), 9), mine.load("g1", HistoryFilter.COMPLETED))
      mine.clear()
      assertNull(mine.load("g1", HistoryFilter.COMPLETED))
      assertEquals(CachedHistory(versions, 8), others[0].load("g1", HistoryFilter.COMPLETED))

      db.dao().clearGames()
      others[0].prune()
      assertNull(others[0].load("g1", HistoryFilter.COMPLETED))
    } finally {
      db.close()
    }
  }
}
