package io.savehub.android

import android.app.Application
import android.database.sqlite.SQLiteDatabase
import androidx.room.Room
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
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

  private val archived = game.copy(archivedAt = "2026-01-03T00:00:00Z")

  // 與伺服器相同：封存期間的寫入一律先回 game_archived，連已有結果的重送也不例外。
  private inner class ArchivedServer(private val result: () -> JSONObject) : Api(SessionStore(app)) {
    private var closed = true
    val writes = mutableListOf<String>()

    override fun json(method: String, path: String, body: JSONObject?): JSONObject {
      if (method == "GET" && path == "/games/g1") return JSONObject("""{"id":"g1","name":"Fake RPG","configVersion":1,"openConflictCount":0,"serverGeneration":"55555555-5555-4555-8555-555555555555","latestRevision":1,"latest":{"id":"v1"}}""")
      if (path == "/games/g1/unarchive") {
        closed = false
        return json("GET", "/games/g1").put("latest", JSONObject("""
          {"id":"v1","deviceName":"desktop","completedAt":"2026-01-01T00:00:00Z","fileCount":1}
        """))
      }
      writes += "$path ${body?.optString("expectedLatestSnapshotId").orEmpty()}".trim()
      if (closed) throw ApiError(409, "game_archived", "遊戲已封存")
      return result()
    }
  }

  // Library 與正式環境一樣禁止在主執行緒存取 Room。
  private fun <T> withLibrary(api: Api = Api(SessionStore(app)), work: (Library) -> T): T {
    val executor = Executors.newSingleThreadExecutor()
    try {
      return executor.submit(Callable {
        val library = Library(app, account, api)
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
  fun legacyVersion5InvalidatesIncompleteCacheWithoutLosingUserData() {
    val accountKey = "${account.server}\u0000${account.userId}".sha256()
    oldDatabase(
      5, target, binding,
      """CREATE TABLE Game (id TEXT NOT NULL PRIMARY KEY, name TEXT NOT NULL, configVersion INTEGER NOT NULL,
        conflicts INTEGER NOT NULL, latestId TEXT, latestDevice TEXT, latestAt TEXT, fileCount INTEGER NOT NULL,
        hasMissingBlobs INTEGER NOT NULL DEFAULT 0, archivedAt TEXT)""",
      """CREATE TABLE UploadState (gameId TEXT NOT NULL PRIMARY KEY, base TEXT, operation TEXT, digest TEXT,
        linkingIds TEXT, pendingSnapshot TEXT, pendingCreateDigest TEXT, pendingPublishSource TEXT,
        pendingPublishExpected TEXT)""",
      """CREATE TABLE Backup (id TEXT NOT NULL PRIMARY KEY, gameId TEXT NOT NULL, created INTEGER NOT NULL,
        files INTEGER NOT NULL, digest TEXT NOT NULL, pinned INTEGER NOT NULL DEFAULT 0)""",
      """CREATE TABLE RestoreJob (slot INTEGER NOT NULL PRIMARY KEY, gameId TEXT NOT NULL, backupId TEXT NOT NULL,
        root TEXT NOT NULL, digest TEXT NOT NULL, started INTEGER NOT NULL, writing INTEGER NOT NULL)""",
      """CREATE TABLE CachedSnapshot (accountKey TEXT NOT NULL, gameId TEXT NOT NULL, filter TEXT NOT NULL,
        snapshotId TEXT NOT NULL, deviceName TEXT NOT NULL, time TEXT NOT NULL, savedAt TEXT,
        fileCount INTEGER NOT NULL, status TEXT NOT NULL, pinned INTEGER NOT NULL, purgeAt TEXT,
        sortOrder INTEGER NOT NULL, PRIMARY KEY(accountKey, gameId, filter, snapshotId))""",
      """CREATE TABLE HistoryCacheMeta (accountKey TEXT NOT NULL, gameId TEXT NOT NULL, filter TEXT NOT NULL,
        syncedAt INTEGER NOT NULL, PRIMARY KEY(accountKey, gameId, filter))""",
      "INSERT INTO Game VALUES ('g1', 'Fake RPG', 1, 0, 'v2', 'desktop', '2026-01-02T00:00:00Z', 1, 1, '2026-01-03T00:00:00Z')",
      "INSERT INTO Target VALUES ('t1', 'g1', 'save', 1, '[\"**/*\"]', '[\".savehub/**\"]', 'SAF/save')",
      "INSERT INTO Binding VALUES ('t1', 'content://root', 'save', 'doc-1', 'SAF/save')",
      "INSERT INTO UploadState VALUES ('g1', 'v1', 'op', 'd', 't1', 'v2', 'c', 'v0', 'v1')",
      "INSERT INTO Backup VALUES ('b1', 'g1', 10, 2, 'digest', 1)",
      "INSERT INTO RestoreJob VALUES (1, 'g1', 'b2', 'content://root', 'digest', 1, -1)",
      "INSERT INTO CachedSnapshot VALUES ('$accountKey', 'g1', 'completed', 'v2', 'desktop', '2026-01-02T00:00:00Z', NULL, 1, 'completed', 1, NULL, 0)",
      "INSERT INTO HistoryCacheMeta VALUES ('$accountKey', 'g1', 'completed', 7)"
    )
    withLibrary {
      assertEquals(listOf(archived.copy(hasMissingBlobs = true)), it.dao.games())
      assertEquals(listOf(Target("t1", "g1", "save", true, "[\"**/*\"]", "[\".savehub/**\"]", "SAF/save")), it.dao.targets("g1"))
      assertEquals(listOf(Binding("t1", "content://root", "save", "doc-1", "SAF/save")), it.dao.bindings())
      assertEquals(pending, it.dao.upload("g1"))
      assertEquals(listOf(Backup("b1", "g1", 10, 2, "digest", pinned = true)), it.dao.backups("g1"))
      assertEquals(RestoreJob(1, "g1", "b2", "content://root", "digest", 1, -1), it.dao.pending())
      // 缺少 note 與 totalBytes 的舊快取必須連同 meta 一併失效，不可誤判為確定 0 筆。
      assertNull(it.cachedHistory("g1", HistoryFilter.COMPLETED))
    }
  }

  @Test
  fun completeVersion5PreservesCachedHistoryAndUserData() {
    val accountKey = "${account.server}\u0000${account.userId}".sha256()
    oldDatabase(
      5, target, binding,
      """CREATE TABLE Game (id TEXT NOT NULL PRIMARY KEY, name TEXT NOT NULL, configVersion INTEGER NOT NULL,
        conflicts INTEGER NOT NULL, latestId TEXT, latestDevice TEXT, latestAt TEXT, fileCount INTEGER NOT NULL,
        hasMissingBlobs INTEGER NOT NULL DEFAULT 0, archivedAt TEXT)""",
      """CREATE TABLE UploadState (gameId TEXT NOT NULL PRIMARY KEY, base TEXT, operation TEXT, digest TEXT,
        linkingIds TEXT, pendingSnapshot TEXT, pendingCreateDigest TEXT, pendingPublishSource TEXT,
        pendingPublishExpected TEXT)""",
      """CREATE TABLE Backup (id TEXT NOT NULL PRIMARY KEY, gameId TEXT NOT NULL, created INTEGER NOT NULL,
        files INTEGER NOT NULL, digest TEXT NOT NULL, pinned INTEGER NOT NULL DEFAULT 0)""",
      """CREATE TABLE RestoreJob (slot INTEGER NOT NULL PRIMARY KEY, gameId TEXT NOT NULL, backupId TEXT NOT NULL,
        root TEXT NOT NULL, digest TEXT NOT NULL, started INTEGER NOT NULL, writing INTEGER NOT NULL)""",
      """CREATE TABLE CachedSnapshot (accountKey TEXT NOT NULL, gameId TEXT NOT NULL, filter TEXT NOT NULL,
        snapshotId TEXT NOT NULL, deviceName TEXT NOT NULL, time TEXT NOT NULL, savedAt TEXT,
        fileCount INTEGER NOT NULL, status TEXT NOT NULL, pinned INTEGER NOT NULL, purgeAt TEXT,
        note TEXT NOT NULL, totalBytes INTEGER NOT NULL, sortOrder INTEGER NOT NULL,
        PRIMARY KEY(accountKey, gameId, filter, snapshotId))""",
      """CREATE TABLE HistoryCacheMeta (accountKey TEXT NOT NULL, gameId TEXT NOT NULL, filter TEXT NOT NULL,
        syncedAt INTEGER NOT NULL, PRIMARY KEY(accountKey, gameId, filter))""",
      "INSERT INTO Game VALUES ('g1', 'Fake RPG', 1, 0, 'v2', 'desktop', '2026-01-02T00:00:00Z', 1, 0, NULL)",
      "INSERT INTO Target VALUES ('t1', 'g1', 'save', 1, '[\"**/*\"]', '[\".savehub/**\"]', 'SAF/save')",
      "INSERT INTO Binding VALUES ('t1', 'content://root', 'save', 'doc-1', 'SAF/save')",
      "INSERT INTO UploadState VALUES ('g1', 'v1', 'op', 'd', 't1', 'v2', 'c', 'v0', 'v1')",
      "INSERT INTO Backup VALUES ('b1', 'g1', 10, 2, 'digest', 1)",
      "INSERT INTO RestoreJob VALUES (1, 'g1', 'b2', 'content://root', 'digest', 1, -1)",
      "INSERT INTO CachedSnapshot VALUES ('$accountKey', 'g1', 'completed', 'v2', 'desktop', '2026-01-02T00:00:00Z', '2026-01-01T12:00:00Z', 3, 'completed', 1, NULL, '打王前', 5000000000, 0)",
      "INSERT INTO HistoryCacheMeta VALUES ('$accountKey', 'g1', 'completed', 42)"
    )
    withLibrary {
      assertEquals(listOf(game), it.dao.games())
      assertEquals(listOf(Binding("t1", "content://root", "save", "doc-1", "SAF/save")), it.dao.bindings())
      assertEquals(pending, it.dao.upload("g1"))
      assertEquals(listOf(Backup("b1", "g1", 10, 2, "digest", pinned = true)), it.dao.backups("g1"))
      assertEquals(RestoreJob(1, "g1", "b2", "content://root", "digest", 1, -1), it.dao.pending())
      assertEquals(
        CachedHistory(
          listOf(
            Version(
              "v2", "desktop", "2026-01-02T00:00:00Z", "2026-01-01T12:00:00Z", 3, "completed",
              pinned = true, purgeAt = null, note = "打王前", totalBytes = 5_000_000_000L
            )
          ),
          42L
        ),
        it.cachedHistory("g1", HistoryFilter.COMPLETED)
      )
    }
  }

  @Test
  fun archivingDropsResumableOperationButKeepsUnconfirmedComplete() = withLibrary {
    val completing = pending.copy(pendingCreateDigest = null)
    it.dao.saveUpload(completing)
    it.saveGames(listOf(archived))
    it.saveGames(listOf(game))
    assertEquals(completing.copy(operation = null, digest = null), it.dao.upload("g1"))
    it.dao.saveUpload(completing.copy(pendingSnapshot = null))
    it.saveGames(listOf(archived))
    assertEquals(completing.settled(linkingIds = "t1"), it.dao.upload("g1"))
  }

  @Test
  fun archivedReplayKeepsUnknownCreateUntilUnarchived() {
    for (status in listOf("completed", "pending")) {
      val server = ArchivedServer { JSONObject("""{"snapshotId":"v2","status":"$status"}""") }
      withLibrary(server) {
        it.saveGames(listOf(game))
        val digest = it.savePendingCreate("g1", """{"operationId":"op","baseSnapshotId":"v1"}""")
        val creating = UploadState("g1", base = "v1", operation = "op", digest = "d", pendingCreateDigest = digest)
        it.dao.saveUpload(creating)
        it.reconcilePendingUpload("g1")
        assertEquals(creating, it.dao.upload("g1"))
        it.saveGames(listOf(archived))
        it.reconcilePendingUpload("g1")
        assertEquals(creating, it.dao.upload("g1"))
        assertEquals(1, server.writes.size)
        it.setArchived("g1", false)
        it.reconcilePendingUpload("g1")
        val completed = status == "completed"
        assertEquals(UploadState("g1", base = if (completed) "v2" else "v1"), it.dao.upload("g1"))
        assertEquals(2, server.writes.count { path -> path == "/games/g1/snapshots" })
        assertEquals(!completed, "/snapshots/v2/fail" in server.writes)
        assertFalse(File(it.gameDirectory("g1"), "pending-create.json").exists())
      }
    }
  }

  @Test
  fun createRejectedByArchivingDropsRequestAndDoesNotResendAfterUnarchive() {
    val server = ArchivedServer {
      JSONObject("""{"snapshotId":"v2","status":"pending","missingBlobHashes":[],"maxUploadBytes":1048576}""")
    }
    withLibrary(server) {
      it.saveGames(listOf(game))
      val body = JSONObject("""{"operationId":"op","configVersion":1,"baseSnapshotId":"v1","targets":[]}""")
      val digest = it.savePendingCreate("g1", body.toString())
      val state = UploadState(
        "g1", base = "v1", operation = "op", digest = "d", linkingIds = "t1", pendingCreateDigest = digest,
        pendingPublishSource = "v0", pendingPublishExpected = "v1"
      )
      it.dao.saveUpload(state)
      val request = File(it.gameDirectory("g1"), "pending-create.json")
      assertTrue(request.isFile)

      val error = assertThrows(ApiError::class.java) { it.create(state, body) }
      assertEquals("game_archived", error.code)
      assertEquals(
        UploadState("g1", base = "v1", linkingIds = "t1", pendingPublishSource = "v0", pendingPublishExpected = "v1"),
        it.dao.upload("g1")
      )
      assertFalse(request.exists())

      // 解封後不再誤重送已被封存拒絕的舊建立請求。
      it.setArchived("g1", false)
      it.reconcilePendingUpload("g1")
      assertEquals(listOf("/games/g1/snapshots"), server.writes)
    }
  }

  @Test
  fun createSoftDeleteAndUnknownOutcomeKeepPendingRequest() {
    var status = 404
    var code = "game_not_found"
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject =
        throw ApiError(status, code, "error")
    }
    withLibrary(server) {
      it.saveGames(listOf(game))
      val body = JSONObject("""{"operationId":"op","configVersion":1,"baseSnapshotId":"v1","targets":[]}""")
      val digest = it.savePendingCreate("g1", body.toString())
      val state = UploadState(
        "g1", base = "v1", operation = "op", digest = "d", linkingIds = "t1", pendingCreateDigest = digest
      )
      it.dao.saveUpload(state)
      val request = File(it.gameDirectory("g1"), "pending-create.json")

      assertEquals(404, assertThrows(ApiError::class.java) { it.create(state, body) }.status)
      assertEquals(state, it.dao.upload("g1"))
      assertTrue(request.isFile)
      assertEquals(404, assertThrows(ApiError::class.java) { it.reconcilePendingUpload("g1") }.status)
      assertEquals(state, it.dao.upload("g1"))
      assertTrue(request.isFile)

      status = 503
      code = "server_busy"
      assertEquals(503, assertThrows(ApiError::class.java) { it.create(state, body) }.status)
      assertEquals(state, it.dao.upload("g1"))
      assertTrue(request.isFile)
    }
  }

  @Test
  fun missingSnapshotOnRestoredNasKeepsUnconfirmedRequestsAcrossRestart() {
    val original = "55555555-5555-4555-8555-555555555555"
    var generation = original
    var writes = 0
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject {
        if (path.startsWith("/games/")) return JSONObject().put("id", path.substringAfterLast('/'))
          .put("name", "Fake RPG").put("latest", JSONObject().put("id", "v1"))
          .put("serverGeneration", generation).put("latestRevision", 1)
        writes++
        generation = "11111111-1111-4111-8111-111111111111"
        throw ApiError(404, "snapshot_not_found", "找不到版本")
      }
    }
    val complete = UploadState("g1", base = "v1", pendingSnapshot = "pending")
    val publish = UploadState("g2", base = "v1", pendingPublishSource = "v0", pendingPublishExpected = "v1")
    val source = Version("v0", "desktop", "2026-01-01T00:00:00Z", null, 1)
    val selected = game.copy(id = "g2", latestId = "v1")
    withLibrary(server) {
      it.dao.saveUpload(complete)
      assertThrows(ApiError::class.java) { it.reconcilePendingUpload("g1") }
      generation = original
      it.dao.saveUpload(publish)
      assertThrows(ApiError::class.java) { it.publish(selected, source) }
    }
    generation = original
    withLibrary(server) {
      it.reconcilePendingUpload("g1")
      assertThrows(IllegalStateException::class.java) { it.publish(selected, source) }
      assertEquals(2, writes)
      for (state in listOf(complete, publish)) {
        assertEquals(state, it.dao.upload(state.gameId))
        assertNotNull(it.historyWarning(state.gameId))
        assertTrue(File(it.gameDirectory(state.gameId), "archived-requests").listFiles().orEmpty().isNotEmpty())
      }
    }
  }

  @Test
  fun rejectedEmptyTargetPublishKeepsBaseWithoutPendingReplay() {
    val server = ArchivedServer { throw ApiError(409, "empty_target_identity_unknown", "無法確認空目標身分") }
    val source = Version("v0", "desktop", "2026-01-01T00:00:00Z", null, 0)
    withLibrary(server) {
      val current = it.setArchived("g1", false)
      val state = UploadState("g1", base = "v1")
      it.dao.saveUpload(state)
      val error = assertThrows(ApiError::class.java) { it.publish(current, source) }
      assertEquals("empty_target_identity_unknown", error.code)
      assertEquals("無法確認空目標身分", error.message)
      assertEquals(state, it.dao.upload("g1"))
    }
  }

  @Test
  fun freshArchiveStopsReplayAndPublishEvenWithAnActiveCachedGame() {
    val writes = mutableListOf<String>()
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject {
        if (method == "GET" && path == "/games/g1") return JSONObject("""
          {"id":"g1","name":"Fake RPG","archivedAt":"2026-01-03T00:00:00Z",
           "serverGeneration":"55555555-5555-4555-8555-555555555555","latestRevision":1,"latest":{"id":"v1"}}
        """)
        writes += path
        throw ApiError(409, "game_archived", "遊戲已封存")
      }
    }
    val old = UploadState("g1", base = "v1", pendingSnapshot = "v2",
      pendingPublishSource = "v0", pendingPublishExpected = "v1")
    withLibrary(server) {
      it.saveGames(listOf(game))
      it.dao.saveUpload(old)
      it.reconcilePendingUpload("g1")
      val source = Version("v0", "desktop", "2026-01-01T00:00:00Z", null, 1)
      assertEquals("game_archived", assertThrows(ApiError::class.java) { it.publish(game, source) }.code)
      val conflict = Conflict("c1", "g1", false, false, source, source.copy(id = "v1"), listOf("save"))
      assertEquals("game_archived", assertThrows(ApiError::class.java) {
        Conflicts(it, server).resolve(conflict, Resolution.LATEST)
      }.code)
      assertEquals(emptyList<String>(), writes)
      assertEquals(old, it.dao.upload("g1"))
    }
  }

  @Test
  fun freshArchiveStillRecordsAnUntrustedGenerationBeforeUnarchive() {
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject {
        if (path == "/games/g1/sync-targets") return JSONObject("""{"syncTargets":[]}""")
        check(method == "GET" && path == "/games/g1")
        return JSONObject("""
          {"id":"g1","name":"Fake RPG","archivedAt":"2026-01-03T00:00:00Z","configVersion":1,"openConflictCount":0,
           "serverGeneration":"55555555-5555-4555-8555-555555555555","latestRevision":1,
           "latest":{"id":"v1","deviceName":"desktop","completedAt":"2026-01-01T00:00:00Z","fileCount":1}}
        """)
      }
    }
    withLibrary(server) {
      val original = JSONObject("""{"id":"g1","serverGeneration":"11111111-1111-4111-8111-111111111111","latestRevision":1,"latest":{"id":"v1"}}""")
      assertTrue(it.checkHistory("g1", original, server))
      it.dao.saveUpload(UploadState("g1", base = "v1", pendingSnapshot = "v2"))
      assertTrue(it.refreshGame("g1").isArchived)
      assertFalse(it.checkHistory("g1", original, server))
      assertEquals("v2", it.dao.upload("g1")?.pendingSnapshot)
      assertTrue(File(it.gameDirectory("g1"), "archived-requests").listFiles().orEmpty().isNotEmpty())
    }
  }

  @Test
  fun comparingBackupsUsesOneLatestReadAndLeavesUploadsAndBackupsAlone() {
    val calls = mutableListOf<String>()
    val latest = JSONObject("""
      {"id":"v1","gameId":"g1","status":"completed","fileCount":1,"totalBytes":1,
       "targetKeys":["config","save"],"manifest":{"entries":[
         {"targetKey":"save","path":"a","size":1,"hash":"${"1".sha256()}","modifiedAt":"2026-02-20T00:00:00Z"}
       ]}}
    """)
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject {
        calls += "$method $path"
        return latest
      }
    }
    withLibrary(server) { library ->
      library.saveGames(listOf(game))
      library.setDeferred("g1", true)
      val old = UploadState("g1", base = "v0", pendingSnapshot = "v2")
      library.dao.saveUpload(old)
      val backups = OfflineBackups(library)
      val same = seedBackup(library, mapOf("a" to "1"))
      val different = seedBackup(library, mapOf("a" to "2"))
      val broken = seedBackup(library, mapOf("a" to "1"))
      File(backups.directory("g1", broken.id), "1".sha256()).writeText("x")
      val before = library.dao.backups("g1")
      val result = backups.compareLatest("g1", server)
      assertEquals(mapOf(same.id to true, different.id to false, broken.id to null), result)
      assertEquals(listOf("GET /games/g1/latest"), calls)
      latest.getJSONArray("targetKeys").remove(0)
      assertEquals(false, backups.compareLatest("g1", server)[same.id])
      latest.put("totalBytes", 0)
      assertThrows(IllegalArgumentException::class.java) { backups.compareLatest("g1", server) }
      assertEquals(old, library.dao.upload("g1"))
      assertEquals(before, library.dao.backups("g1"))
      assertTrue(library.deferred("g1"))
      assertNull(library.historyWarning("g1"))
      library.settings.edit().putString("play:g1", "{}").commit()
      assertThrows(IllegalStateException::class.java) { backups.compareLatest("g1", server) }
      assertEquals(List(3) { "GET /games/g1/latest" }, calls)
    }
  }

  @Test
  fun refreshingDuringPlayCannotReleaseAnActiveLocation() {
    val calls = mutableListOf<String>()
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject {
        calls += path
        if (path == "/games/g1/sync-targets") return JSONObject("""{"syncTargets":[]}""")
        check(method == "GET" && path == "/games/g1")
        return JSONObject("""
          {"id":"g1","name":"Fake RPG","configVersion":2,"openConflictCount":0,
           "serverGeneration":"55555555-5555-4555-8555-555555555555","latestRevision":1,
           "latest":{"id":"v1","deviceName":"desktop","completedAt":"2026-01-01T00:00:00Z","fileCount":1}}
        """)
      }
    }
    withLibrary(server) { library ->
      val target = Target("t1", game.id, "save", true, "[]", "[]", "SAF/save")
      val binding = Binding(target.id, "content://root", "save", "doc-1", "SAF/save")
      library.dao.saveGames(listOf(game))
      library.dao.saveTargets(listOf(target))
      library.dao.bind(binding)
      library.settings.edit().putString("play:g1", "{}").commit()
      library.refreshGame(game.id)
      assertEquals(listOf(target), library.dao.targets(game.id))
      assertEquals(listOf(binding), library.dao.bindings())
      assertTrue(calls.isEmpty())
      assertThrows(IllegalStateException::class.java) { library.refreshConfig(game.id) }
      library.settings.edit().remove("play:g1").commit()
      library.refreshGame(game.id)
      assertTrue(library.dao.targets(game.id).isEmpty())
      assertTrue(library.dao.bindings().isEmpty())
    }
  }

  @Test
  fun pollingRejectsFractionalAndStringRevisionsWithoutReplaying() {
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject =
        error("不可重送原請求")
    }
    withLibrary(server) { library ->
      for ((index, invalid) in listOf(3.9, "3").withIndex()) {
        val id = "game$index"
        val game = JSONObject().put("id", id).put("serverGeneration", "55555555-5555-4555-8555-555555555555")
          .put("latestRevision", 1).put("latest", JSONObject().put("id", "v1"))
        assertTrue(library.checkHistory(id, game, server))
        val pending = UploadState(id, base = "v1", pendingSnapshot = "unknown")
        library.dao.saveUpload(pending)
        library.observeHistory(id, game.put("latestRevision", invalid), server)
        assertNotNull(library.historyWarning(id))
        assertEquals(pending, library.dao.upload(id))
      }
    }
  }

  @Test
  fun failedRequestArchiveCannotForgetTheRollbackOrDiscardThePendingOperation() {
    withLibrary { library ->
      val id = "g1"
      val original = JSONObject("""{"id":"g1","serverGeneration":"55555555-5555-4555-8555-555555555555","latestRevision":2,"latest":{"id":"v2"}}""")
      val older = JSONObject(original.toString()).put("latestRevision", 1).put("latest", JSONObject().put("id", "v1"))
      val server = Api(SessionStore(app))
      assertTrue(library.checkHistory(id, original, server))
      val pending = UploadState(id, base = "v2", pendingSnapshot = "pending")
      library.dao.saveUpload(pending)
      val dir = File(library.gameDirectory(id), "archived-requests")
      dir.parentFile!!.mkdirs()
      dir.writeText("cannot create archive here")
      assertThrows(IllegalStateException::class.java) { library.observeHistory(id, older, server) }
      val warning = library.historyWarning(id)
      assertNotNull(warning)
      assertThrows(IllegalStateException::class.java) { library.acceptHistory(id, warning!!) }
      assertEquals(pending, library.dao.upload(id))
      assertTrue(dir.delete())
      assertFalse(library.checkHistory(id, original, server))
      assertTrue(dir.listFiles().orEmpty().isNotEmpty())
      assertEquals(pending, library.dao.upload(id))
      library.acceptHistory(id, library.historyWarning(id)!!)
      assertEquals("v2", library.dao.upload(id)?.base)
      assertNull(library.dao.upload(id)?.pendingSnapshot)
    }
  }

  @Test
  fun pollingRemembersTheHighestRevisionWithoutChangingTheBase() {
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject =
        error("只觀察清單不可發出請求")
    }
    withLibrary(server) { library ->
      for ((game, revision) in listOf("g1" to 2, "g2" to 3)) {
        fun marker(n: Int, id: String) = JSONObject().put("id", game)
          .put("serverGeneration", "55555555-5555-4555-8555-555555555555")
          .put("latestRevision", n).put("latest", JSONObject().put("id", id))
        assertTrue(library.checkHistory(game, marker(1, "v1"), server))
        val pending = UploadState(game, base = "v1", pendingSnapshot = "pending")
        library.dao.saveUpload(pending)
        library.observeHistory(game, marker(3, "v3"), server)
        assertNull(library.historyWarning(game))
        assertEquals(pending, library.dao.upload(game))
        library.observeHistory(game, marker(revision, "v2"), server)
        assertNotNull(library.historyWarning(game))
        assertEquals(pending, library.dao.upload(game))
        assertTrue(File(library.gameDirectory(game), "archived-requests").listFiles().orEmpty().isNotEmpty())
      }
    }
  }

  @Test
  fun pollingAnArchivedGameRemembersTheGenerationEvenIfTheOriginalServerReturns() {
    val generation = "55555555-5555-4555-8555-555555555555"
    val original = JSONObject("""{"id":"g1","serverGeneration":"$generation","latestRevision":1,"latest":{"id":"v1"}}""")
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject {
        check(method == "GET" && path.startsWith("/games?"))
        return JSONObject("""
          {"games":[{"id":"g1","name":"Fake RPG","archivedAt":"2026-01-03T00:00:00Z","configVersion":1,
           "openConflictCount":0,"serverGeneration":"11111111-1111-4111-8111-111111111111","latestRevision":1,
           "latest":{"id":"v1","deviceName":"desktop","completedAt":"2026-01-01T00:00:00Z","fileCount":1}}],
           "meta":{"totalPages":1}}
        """)
      }
    }
    withLibrary(server) {
      assertTrue(it.checkHistory("g1", original, server))
      it.dao.saveUpload(UploadState("g1", base = "v1", pendingSnapshot = "v2"))
      it.refreshGames()
      assertFalse(it.checkHistory("g1", original, server))
      assertEquals("v2", it.dao.upload("g1")?.pendingSnapshot)
      assertTrue(File(it.gameDirectory("g1"), "archived-requests").listFiles().orEmpty().isNotEmpty())
    }
  }

  @Test
  fun pollingAnArchivedGameAlsoChecksHistoryReturnedByUnarchive() {
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject {
        check(method == "POST" && path == "/games/g1/unarchive")
        return JSONObject("""
          {"id":"g1","name":"Fake RPG","configVersion":1,"openConflictCount":0,
           "serverGeneration":"11111111-1111-4111-8111-111111111111","latestRevision":1,
           "latest":{"id":"v1","deviceName":"desktop","completedAt":"2026-01-01T00:00:00Z","fileCount":1}}
        """)
      }
    }
    withLibrary(server) {
      val original = JSONObject("""{"id":"g1","serverGeneration":"55555555-5555-4555-8555-555555555555","latestRevision":1,"latest":{"id":"v1"}}""")
      assertTrue(it.checkHistory("g1", original, server))
      it.dao.saveUpload(UploadState("g1", base = "v1", pendingSnapshot = "v2"))
      it.setArchived("g1", false)
      assertFalse(it.checkHistory("g1", original, server))
      assertEquals("v2", it.dao.upload("g1")?.pendingSnapshot)
    }
  }

  @Test
  fun comparingBackupsRequiresValidModificationTimesButComparesContentOnly() {
    val latest = JSONObject("""
      {"id":"v1","gameId":"g1","status":"completed","fileCount":1,"totalBytes":1,
       "targetKeys":["save","config"],"manifest":{"entries":[
         {"targetKey":"save","path":"a","size":1,"hash":"${"1".sha256()}"}
       ]}}
    """)
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?) = latest
    }
    withLibrary(server) { library ->
      val backup = seedBackup(library, mapOf("a" to "1"))
      val backups = OfflineBackups(library)
      val entry = latest.getJSONObject("manifest").getJSONArray("entries").getJSONObject(0)
      assertThrows(IllegalArgumentException::class.java) { backups.compareLatest("g1", server) }
      entry.put("modifiedAt", "not-a-date")
      assertThrows(IllegalArgumentException::class.java) { backups.compareLatest("g1", server) }
      entry.put("modifiedAt", "2026-02-20T08:00:00+08:00")
      // 清單摘要相符但缺少時間時，只有這份備份無法核對。
      val broken = seedBackup(library, mapOf("a" to "1"), register = false)
      val manifest = File(backups.directory("g1", broken.id), "manifest.json")
      val data = JSONObject(manifest.readText())
      data.getJSONObject("manifest").getJSONArray("entries").getJSONObject(0).remove("modifiedAt")
      manifest.writeText(data.toString())
      library.dao.saveBackup(broken.copy(digest = manifest.readText().sha256()))
      assertEquals(mapOf(backup.id to true, broken.id to null), backups.compareLatest("g1", server))
    }
  }

  @Test
  fun comparisonRejectsFractionalNumbersInsteadOfRoundingToMatchingContent() {
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?) = JSONObject("""
        {"id":"v1","gameId":"g1","status":"completed","fileCount":1.9,"totalBytes":1.9,
         "targetKeys":["save","config"],"manifest":{"entries":[
           {"targetKey":"save","path":"a","size":1.9,"hash":"${"1".sha256()}","modifiedAt":"2026-02-20T00:00:00Z"}
         ]}}
      """)
    }
    withLibrary(server) {
      seedBackup(it, mapOf("a" to "1"))
      assertThrows(IllegalArgumentException::class.java) { OfflineBackups(it).compareLatest("g1", server) }
    }
  }

  @Test
  fun passiveRefreshDiscardsComparisonWhenLatestChangesOrDisappears() {
    val list = VersionList(Source.BACKUP, emptyList(), backupComparison = mapOf("b" to true))
    val before = Screen(game = game, versions = list)
    assertEquals(list, before.withGame(Screen(game = game)).versions)
    assertNull(before.withGame(Screen(game = game), "warning").versions!!.backupComparison)
    for (latest in listOf("another", null)) {
      val after = before.withGame(Screen(game = game.copy(latestId = latest)))
      assertNull(after.versions!!.backupComparison)
    }
  }

  @Test
  fun completedUploadIsConfirmedOnlyAfterUnarchiving() {
    val server = ArchivedServer { JSONObject("""{"id":"v2","status":"completed"}""") }
    val kept = UploadState("g1", base = "v1", linkingIds = "t1", pendingSnapshot = "v2")
    withLibrary(server) {
      it.saveGames(listOf(game))
      it.dao.saveUpload(kept.copy(operation = "op", digest = "d"))

      // 本機還不知道已封存：被拒絕時不可報錯擋住重新整理，也不可清除記錄。
      it.reconcilePendingUpload("g1")
      assertEquals("v2", it.dao.upload("g1")?.pendingSnapshot)

      // 得知封存後不再重送。
      it.saveGames(listOf(archived))
      it.reconcilePendingUpload("g1")
      assertEquals(kept, it.dao.upload("g1"))
      assertEquals(1, server.writes.size)

      it.setArchived("g1", false)
      assertEquals(kept, it.dao.upload("g1"))
      it.reconcilePendingUpload("g1")
      assertEquals(UploadState("g1", base = "v2"), it.dao.upload("g1"))
      assertEquals(List(2) { "/snapshots/v2/complete" }, server.writes)
    }
  }

  @Test
  fun uploadFailedByArchivingKeepsBaseAndFirstLink() {
    val server = ArchivedServer { throw ApiError(409, "snapshot_already_failed", "已失敗") }
    withLibrary(server) {
      it.saveGames(listOf(archived))
      it.dao.saveUpload(UploadState("g1", base = "v1", linkingIds = "t1", pendingSnapshot = "v2"))
      it.setArchived("g1", false)
      it.reconcilePendingUpload("g1")
      assertEquals(UploadState("g1", base = "v1", linkingIds = "t1"), it.dao.upload("g1"))
    }
  }

  @Test
  fun publishRejectedByArchivingKeepsTheOriginalExpectedLatest() {
    val server = ArchivedServer {
      JSONObject("""{"id":"v3","status":"completed","gameId":"g1","sourceSnapshotId":"v0","baseSnapshotId":"v1"}""")
    }
    val source = Version("v0", "desktop", "2026-01-01T00:00:00Z", null, 1)
    withLibrary(server) {
      val error = assertThrows(ApiError::class.java) { it.publish(game.copy(latestId = "v1"), source) }
      assertEquals("game_archived", error.code)
      it.saveGames(listOf(archived))
      it.setArchived("g1", false)

      // 解封後最新版已推進，仍須送出原本的 expectedLatest 才能取得原結果。
      assertEquals("v3", it.publish(game.copy(latestId = "v9"), source))
      assertEquals(List(2) { "/snapshots/v0/publish v1" }, server.writes)
      assertEquals(UploadState("g1"), it.dao.upload("g1"))
    }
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
  fun archivedGamesAllowExportButNotNotes() {
    for (status in listOf("completed", "conflicted")) {
      val version = Version("v1", "desktop", "2026-01-01T00:00:00Z", null, 1, status)
      assertTrue(noteWritable(game, version))
      assertFalse(noteWritable(archived, version))
      assertTrue(exportable(version))
    }
    val trashed = Version("v1", "desktop", "2026-01-01T00:00:00Z", null, 1, "trashed")
    assertFalse(noteWritable(game, trashed))
    assertFalse(exportable(trashed))
  }

  // 畫面依原始錯誤代碼判斷是否剛被封存，以重讀遊戲並停用儲存。
  @Test
  fun noteRejectedByArchivingKeepsTheServerCode() {
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject =
        throw ApiError(409, "game_archived", "遊戲已封存")
    }
    val error = assertThrows(VersionActionException::class.java) { SnapshotNotes(server).update("g1", "v1", "草稿") }
    assertEquals("game_archived", (error.cause as ApiError).code)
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
  fun reducingBackupLimitRequiresTheCurrentPreviewAndPinsBeforeChangingRetention() {
    withLibrary { library ->
      val backups = (1..3).map { Backup("b$it", "g", 100L - it, 1, "digest") }
      library.dao.saveBackups(backups)
      val shown = backups.drop(1)
      library.dao.pinBackup("b2", true)
      assertThrows(IllegalStateException::class.java) {
        library.confirmBackupLimit(1, shown, setOf("b3"))
      }
      assertEquals(DEFAULT_BACKUP_LIMIT, library.backupLimit)
      assertFalse(library.dao.allBackups().last().pinned)
      library.confirmBackupLimit(1, shown.takeLast(1), setOf("b3"))
      assertEquals(1, library.backupLimit)
      assertEquals(listOf(false, true, true), library.dao.allBackups().map { it.pinned })
    }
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
        Version(
          "v2", "desktop", "2026-01-02T00:00:00Z", null, 1, pinned = true,
          note = "打王前\n記得換裝", totalBytes = 5_000_000_000
        ),
        Version(
          "v1", "phone", "2026-01-01T00:00:00Z", "2025-12-31T00:00:00Z", 2, "conflicted",
          purgeAt = "2026-01-09T00:00:00Z", note = "支線", totalBytes = 4096
        )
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

  @Test
  fun interruptedNewPeriodDoesNotReuseThePreviousFailedIds() {
    val schedule = BackgroundSync(app, { _, _ -> }, {}, {}, {})
    schedule.enable(account, false, false)
    val old = schedule.batch(account.scope, false)
    old.transient("a")
    schedule.finish(account.scope, emptyList(), true, old)
    schedule.batch(account.scope, false)
    assertTrue(schedule.batch(account.scope, true).shouldRun("b"))
    schedule.disable()
  }

  @Test
  fun upgradingAnExistingScheduleStartsOnePersistentDeadline() {
    val prefs = app.getSharedPreferences("background-sync", android.content.Context.MODE_PRIVATE)
    prefs.edit().clear().putString("scope", account.scope).apply()
    val schedule = BackgroundSync(app, { _, _ -> }, {}, {}, {})
    val first = schedule.state().enabledAt
    assertTrue(first > 0)
    assertEquals(first, prefs.getLong("enabledAt", 0))
    schedule.enable(account, true, true)
    assertEquals(first, schedule.state().enabledAt)
    schedule.disable()
  }

  @Test
  fun foregroundComparisonOnlyClearsOverdueUntilTheVersionIsActuallyApplied() {
    val notices = mutableListOf<List<String>>()
    val schedule = BackgroundSync(app, { _, _ -> }, {}, { notices += it }, {})
    schedule.enable(account, false, false)
    val game = Game("a", "A", 1, 0, null, null, null, 0)
    val batch = schedule.batch(account.scope, false)
    batch.issues["a"] = "A：已暫存"
    batch.issues["b"] = "B：衝突"
    val all = batch.issues.values + "A：超過 24 小時未成功比對"
    schedule.finish(account.scope, all, false, batch)
    schedule.compared("other", game, synced = true)
    assertEquals(all.joinToString("\n"), schedule.state().attention)
    schedule.compared(account.scope, game, synced = false)
    assertEquals("A：已暫存\nB：衝突", schedule.state().attention)
    schedule.compared(account.scope, game, synced = true)
    assertEquals("B：衝突", schedule.state().attention)
    assertEquals(mapOf("b" to "B：衝突"), schedule.batch(account.scope, false).issues)
    schedule.finish(account.scope, batch.issues.values.toList(), false, batch)
    assertEquals(listOf("A：已暫存"), notices.last())
    schedule.disable()
  }

  @Test
  fun retriesSurviveWorkerRestartButNotAccountChanges() {
    fun worker() = BackgroundSync(app, { _, _ -> }, {}, {}, {})
    val schedule = worker()
    schedule.enable(account, unmetered = false, charging = false)
    val batch = schedule.batch(account.scope, false)
    batch.transient("a")
    batch.issues["b"] = "B：衝突"
    schedule.finish(account.scope, batch.issues.values.toList(), true, batch)
    val retry = worker().batch(account.scope, true)
    assertTrue(retry.shouldRun("a"))
    assertFalse(retry.shouldRun("b"))
    assertEquals("B：衝突", retry.issues["b"])
    assertTrue(worker().batch(account.scope, false).shouldRun("b"))
    val other = account.copy(userId = "someone")
    schedule.enable(other, false, false)
    assertTrue(worker().batch(other.scope, true).issues.isEmpty())
    schedule.disable()
  }

  @Test
  fun backgroundNoticesIgnoreReorderingAndOnlyRepeatAfterRecovery() {
    val notices = mutableListOf<List<String>>()
    val schedule = BackgroundSync(app, { _, _ -> }, {}, { notices += it }, {})
    schedule.enable(account, unmetered = false, charging = false)
    fun finish(vararg items: String) = schedule.finish(account.scope, items.toList(), retrying = false)
    finish("A：衝突", "B：缺檔")
    finish("B：缺檔", "A：衝突")
    finish("A：衝突")
    assertEquals(1, notices.size)
    finish("A：衝突", "B：缺檔")
    assertEquals(listOf("B：缺檔"), notices.last())
    assertTrue(schedule.state().attention.contains("A：衝突"))
    schedule.disable()
  }

  @Test
  fun backgroundSyncStateAndNoticesNeverLeakAcrossLogoutOrAccountSwitch() {
    val accountB = account.copy(userId = "u2")
    val notices = mutableListOf<List<String>>()
    var cleared = 0
    var cancelled = 0
    val schedule = BackgroundSync(
      context = app,
      enqueueWork = { _, _ -> },
      cancelWork = { cancelled++ },
      onAttention = { notices += it },
      onClearAttention = { cleared++ }
    )

    schedule.enable(account, unmetered = true, charging = false)
    assertTrue(schedule.finish(account.scope, listOf("GameA：衝突"), retrying = true))
    assertEquals(1, notices.size)
    assertEquals("GameA：衝突", schedule.state().attention)

    // 登出後，原本正在結束的背景作業不可再回寫舊帳號狀態或送出通知。
    schedule.disable()
    val noticesAfterDisable = notices.size
    assertFalse(schedule.finish(account.scope, listOf("GameA：遲到通知"), retrying = true))
    assertFalse(schedule.disableFor(account.scope, "登入已失效"))
    assertEquals(noticesAfterDisable, notices.size)
    assertEquals("", schedule.state().attention)
    assertNull(schedule.state().lastRun)
    assertFalse(schedule.state().retrying)

    // 切換帳號登入並啟用背景同步時，不繼承前帳號殘留狀態，也不受前帳號過期作業影響。
    schedule.keepOnly(accountB)
    schedule.enable(accountB, unmetered = false, charging = true)
    assertFalse(schedule.finish(account.scope, listOf("GameA：跨帳號"), retrying = true))
    assertFalse(schedule.disableFor(account.scope, "前帳號失效"))
    assertTrue(schedule.state().enabled)
    assertEquals(accountB.scope, schedule.scope)
    assertEquals("", schedule.state().attention)
    assertNull(schedule.state().lastRun)
    assertFalse(schedule.state().retrying)
    assertEquals(noticesAfterDisable, notices.size)
    assertTrue(cancelled >= 1 && cleared >= 2)
  }

  @Test
  fun quotaExceededKeepsPendingCreateAndCompleteResults() {
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject =
        throw ApiError(403, "quota_exceeded", "超過配額")
    }
    withLibrary(server) {
      it.saveGames(listOf(game))
      val body = JSONObject("""{"operationId":"op","configVersion":1,"baseSnapshotId":"v1","targets":[]}""")
      val digest = it.savePendingCreate("g1", body.toString())
      val creating = UploadState("g1", base = "v1", operation = "op", digest = "d", pendingCreateDigest = digest)
      it.dao.saveUpload(creating)
      val request = File(it.gameDirectory("g1"), "pending-create.json")
      assertEquals("quota_exceeded", assertThrows(ApiError::class.java) { it.create(creating, body) }.code)
      assertEquals(creating, it.dao.upload("g1"))
      assertTrue(request.isFile)

      val completing = UploadState("g1", base = "v1", operation = "op", digest = "d", pendingSnapshot = "v2")
      it.dao.saveUpload(completing)
      assertEquals("quota_exceeded", assertThrows(ApiError::class.java) { it.complete(completing) }.code)
      assertEquals(completing, it.dao.upload("g1"))
    }
  }

  @Test
  fun quotaPauseIsStoredPerAccountAndGame() {
    val pause = QuotaPause(app)
    pause.pause(account.scope, "g1", "fp-a")
    pause.pause(account.scope, "g2", "fp-b")
    pause.pause(account.copy(userId = "u2").scope, "g1", "fp-other")
    assertEquals("fp-a", pause.stored(account.scope, "g1"))
    assertTrue(pause.paused(account.scope, "g2"))
    pause.clear(account.scope, "g1")
    assertFalse(pause.paused(account.scope, "g1"))
    assertEquals("fp-b", pause.stored(account.scope, "g2"))
    pause.clearAccount(account.scope)
    assertFalse(pause.paused(account.scope, "g2"))
    assertEquals("fp-other", pause.stored(account.copy(userId = "u2").scope, "g1"))
  }
}
