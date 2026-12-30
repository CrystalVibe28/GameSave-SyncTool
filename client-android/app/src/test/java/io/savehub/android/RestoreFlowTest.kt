package io.savehub.android

import android.app.Application
import android.app.Notification
import android.database.Cursor
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.DocumentsProvider
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.Implementation
import org.robolectric.annotation.Implements
import org.robolectric.annotation.RealObject
import java.io.File
import java.io.IOException
import java.util.concurrent.Callable
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors

private const val CREATED = "2026-01-01T00:00:00Z"
private const val SAVE = "root/saves/slot1.sav"
private const val KEEP = "root/saves/keep.sav"

// Robolectric 仍以舊參數查詢供應者，實機會走 Bundle 版本，在此轉過去。
@Implements(DocumentsProvider::class)
class ShadowDocumentsProvider {
  @RealObject lateinit var provider: DocumentsProvider

  @Suppress("UNUSED_PARAMETER")
  @Implementation
  fun query(uri: Uri, columns: Array<String>?, selection: String?, args: Array<String>?, order: String?): Cursor? =
    provider.query(uri, columns, null, null)
}

// 走正式的 SAF、Room 與檔案流程，只替換伺服器回應和等待時鐘。假供應者的修改時間固定，因此改寫只能靠內容發現。
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], shadows = [ShadowDocumentsProvider::class])
class RestoreFlowTest {
  private val app: Application = RuntimeEnvironment.getApplication()
  private val tree = FakeDocumentsProvider.tree
  private val root = DocumentsContract.buildTreeDocumentUri(FakeDocumentsProvider.AUTHORITY, FakeDocumentsProvider.ROOT_ID)
  private val executor = Executors.newSingleThreadExecutor()
  private var remote = mapOf("slot1.sav" to "2222", "keep.sav" to "keep")
  private var generation = "55555555-5555-4555-8555-555555555555"
  private var lease: (JSONObject?) -> JSONObject = { error("未預期的遊玩請求") }
  private var slept = 0L
  private var onSleep: (Long) -> Unit = {}
  private lateinit var library: Library
  private lateinit var documents: Documents

  private var missing = false
  private var archived = false
  private var gone = false
  private var listed = false
  private var offline = false
  // null 代表舊伺服器沒有這個欄位；Any? 同時覆蓋非法型別與非 UUID 字串。
  private var rescueId: Any? = "77777777-7777-4777-8777-777777777777"
  private var puts = 0
  private var allowComplete = false
  private var onOffset: () -> Unit = {}
  private var onPut: () -> Unit = {}
  private val api = object : Api(SessionStore(app)) {
    override fun offset(hash: String, expectedSize: Long?): Long {
      onOffset()
      return 0L
    }

    override fun putBlob(
      hash: String, chunk: ByteArray, start: Long, size: Long, beforeSend: () -> Unit
    ): Boolean {
      beforeSend()
      puts++
      onPut()
      return start + chunk.size == size
    }

    override fun json(method: String, path: String, body: JSONObject?): JSONObject = when {
      offline -> throw IOException("離線")
      else -> online(method, path, body)
    }

    private fun online(method: String, path: String, body: JSONObject?): JSONObject = when (path) {
      "/games?page=1&perPage=100" -> JSONObject().put("meta", JSONObject().put("totalPages", 1))
        .put("games", JSONArray().apply { if (listed) put(json("GET", "/games/g", null)) })
      "/games/g/play-session" -> lease(body)
      "/games/g" -> if (gone) throw ApiError(404, "game_not_found", "遊戲不存在") else
        JSONObject().put("id", "g").put("name", "Fake RPG").put("configVersion", 1)
        .put("hasMissingBlobs", missing).put("archivedAt", if (archived) CREATED else JSONObject.NULL)
        .put("serverGeneration", generation).put("latestRevision", 2).put("rescueId", rescueId)
        .put("openConflictCount", 0).put("latest", snapshot())
      "/snapshots/v1" -> snapshot().put("id", "v1")
      "/games/g/sync-targets" -> JSONObject().put("syncTargets", JSONArray().put(
        JSONObject().put("id", "t").put("gameId", "g").put("key", "saves").put("kind", "directory")
          .put("includePatterns", JSONArray().put("**/*.sav")).put("excludePatterns", JSONArray().put("cache/**"))
          .put("bindings", JSONArray().put(
            JSONObject().put("deviceId", "d1").put("localPathHint", "SAF/saves").put("linked", true)))
      ))
      "/games/g/snapshots" -> JSONObject().put("snapshotId", "pending").put("status", "pending")
        .put("missingBlobHashes", JSONArray().put("1111".sha256())).put("maxUploadBytes", 2)
      "/snapshots/pending/complete" -> if (allowComplete) snapshot().put("id", "pending") else error("未預期的請求 $method $path")
      "/games/g/latest", "/snapshots/v2" -> snapshot()
      "/sync-targets/t/binding" -> JSONObject()
      else -> error("未預期的請求 $method $path")
    }
  }

  private fun snapshot(): JSONObject {
    val entries = JSONArray()
    for ((path, text) in remote) entries.put(JSONObject().put("targetKey", "saves").put("path", path)
      .put("hash", text.sha256()).put("size", text.length).put("modifiedAt", CREATED))
    return JSONObject().put("id", "v2").put("gameId", "g").put("status", "completed").put("deviceName", "desktop")
      .put("createdAt", CREATED).put("completedAt", CREATED).put("latestFileModifiedAt", CREATED)
      .put("fileCount", entries.length()).put("targetKeys", JSONArray().put("saves"))
      .put("manifest", JSONObject().put("entries", entries))
  }

  @Before
  fun setUp() = background {
    tree.attach(app.cacheDir)
    tree.seedLibrary()
    tree.write(SAVE, "1111".toByteArray())
    documents = Documents(app.contentResolver, root)
    documents.authorize()
    library = Library(app, Account("https://save.example.com", "tester", "u1", "d1"), api)
    library.setRoot(root.toString())
    library.dao.saveUpload(UploadState("g", base = "v1"))
    library.dao.bind(Binding("t", root.toString(), "saves", "root/saves", "SAF/saves"))
  }

  @After
  fun tearDown() {
    background { library.close() }
    executor.shutdown()
  }

  // Library 與正式環境一樣禁止在主執行緒存取 Room。
  private fun <T> background(work: () -> T): T = try {
    executor.submit(Callable(work)).get()
  } catch (e: ExecutionException) {
    throw checkNotNull(e.cause)
  }

  private val restore get() = Restore(library, api, documents) {
    slept += it
    // AssertionError 不會被還原流程攔截，避免持續寫入時測試無限等待。
    if (slept > 300_000L) throw AssertionError("等待沒有上限")
    onSleep(slept)
  }
  private val directory get() = library.gameDirectory("g")
  private fun game() = library.refreshGame("g")
  private fun save() = tree.read(SAVE).toString(Charsets.UTF_8)

  // 預先放入已下載的內容，測試不需連線。
  private fun downloaded(vararg texts: String) = texts.forEach {
    File(directory, "stage").mkdirs()
    File(directory, "stage/${it.sha256()}").writeText(it)
  }

  private fun assertUntouched(expected: String) {
    assertEquals(expected, save())
    assertEquals("v1", library.dao.upload("g")?.base)
    assertTrue(library.dao.backups("g").isEmpty())
    assertNull(library.dao.pending())
    assertTrue(File(directory, "backups").list().orEmpty().isEmpty())
  }

  @Test
  fun resumeCannotClearPauseWhilePlayingOrBeforeCheckingAnOfflineEnd() = background {
    val game = game()
    library.setDeferred("g", true)
    offline = true
    val play = PlayProtection(library, api, documents)
    play.start(play.preview(game), takeOver = false)
    assertThrows(IllegalStateException::class.java) { library.setDeferred("g", false) }
    play.end(game)
    assertThrows(IllegalStateException::class.java) { library.setDeferred("g", false) }
    reopen()
    assertTrue(library.deferred("g"))
    assertEquals("v1", library.dao.upload("g")?.base)
    assertEquals("1111", save())
  }

  @Test
  fun resumeRequiresTheSameFilesAndRescueRecordAndPreservesTheBase() = background {
    val game = game()
    val upload = Upload(library, api, documents)
    library.setDeferred("g", true)
    val before = library.previewResume(game, upload)
    assertTrue(library.deferred("g"))
    offline = true
    assertThrows(IOException::class.java) { library.confirmResume(before, upload) }
    offline = false
    tree.write(SAVE, "3333".toByteArray())
    assertThrows(IllegalStateException::class.java) { library.confirmResume(before, upload) }
    val after = library.previewResume(game, upload)
    rescueId = "88888888-8888-4888-8888-888888888888"
    assertThrows(IllegalStateException::class.java) { library.confirmResume(after, upload) }
    assertTrue(library.deferred("g"))
    library.confirmResume(library.previewResume(game, upload), upload)
    assertFalse(library.deferred("g"))
    assertEquals(UploadState("g", base = "v1"), library.dao.upload("g"))
    assertEquals("3333", save())
    assertEquals(0, puts)
  }

  @Test
  fun resumeCannotAcknowledgeANasRollback() = background {
    val game = game()
    val upload = Upload(library, api, documents)
    library.setDeferred("g", true)
    val before = library.previewResume(game, upload)
    generation = "66666666-6666-4666-8666-666666666666"
    assertThrows(IllegalStateException::class.java) { library.confirmResume(before, upload) }
    assertThrows(IllegalStateException::class.java) { library.previewResume(game, upload) }
    assertTrue(library.deferred("g"))
    assertEquals("v1", library.dao.upload("g")?.base)
  }

  @Test
  fun emulatorRestartAndFailedRenewalKeepTheOriginalBaseAndLocalProtection() = background {
    val game = game()
    lease = { body ->
      if (body == null) JSONObject().put("revision", 7)
        .put("session", JSONObject().put("sessionId", "peer").put("deviceName", "desktop"))
      else {
        assertEquals("start", body.getString("action"))
        assertEquals("peer", body.getString("expectedSessionId"))
        assertEquals(7L, body.getLong("expectedRevision"))
        assertEquals("v2", body.getString("expectedLatestSnapshotId"))
        JSONObject().put("revision", 8)
          .put("session", JSONObject().put("sessionId", body.getString("sessionId")))
      }
    }
    val play = PlayProtection(library, api, documents)
    val plan = play.preview(game)
    assertThrows(IllegalStateException::class.java) { play.start(plan, takeOver = false) }
    assertNull(library.playing("g"))
    assertTrue(play.start(plan, takeOver = true))
    val account = library.account
    library.close()
    library = Library(app, account, api)
    assertEquals("v1", library.playing("g")!!.getString("baseId"))
    tree.write(SAVE, "3333".toByteArray())
    lease = { body ->
      assertEquals("renew", body!!.getString("action"))
      assertEquals(8L, body.getLong("expectedRevision"))
      throw ApiError(409, "play_session_changed", "已逾時")
    }
    PlayProtection(library, api, documents).renew(game)
    assertTrue(library.playing("g")!!.getBoolean("unconfirmed"))
    assertThrows(IllegalStateException::class.java) { library.requireWritable("g") }
    assertEquals("v1", library.dao.upload("g")?.base)
    val backup = library.dao.backups("g").single()
    assertEquals("3333", File(directory, "backups/${backup.id}/${"3333".sha256()}").readText())
    assertEquals("3333", save())
  }

  @Test
  fun deletedRemoteGameKeepsOnlyLocalPlayActionsAcrossRestart() = background {
    val game = game()
    lease = { body ->
      if (body == null) JSONObject().put("revision", 1)
      else JSONObject().put("revision", 2).put("session", JSONObject().put("sessionId", body.getString("sessionId")))
    }
    val play = PlayProtection(library, api, documents)
    assertTrue(play.start(play.preview(game), takeOver = false))
    tree.write(SAVE, "3333".toByteArray())
    library.refreshGames()
    val account = library.account
    library.close()
    library = Library(app, account, api)
    assertTrue("遠端清單不能繼續排程這款遊戲", library.dao.games().isEmpty())
    assertEquals(listOf("g"), library.shownGames().map { it.id })
    assertTrue(library.deferred("g"))
    assertThrows(IllegalStateException::class.java) { library.setDeferred("g", false) }
    val kept = library.refreshGame("g")
    assertEquals(game.name, kept.name)
    val fresh = Screen(games = listOf(kept), game = kept, playing = true,
      activity = library.gameActivity(listOf(kept), library.dao.bindings()))
    val prior = Screen(game = game, playing = true, versions = VersionList(Source.HISTORY, emptyList()))
    val updated = prior.withGame(fresh)
    assertNull(updated.versions)
    assertEquals("遠端已找不到遊戲", updated.issue(kept, BackgroundState(), 0))
    assertEquals(listOf(kept), updated.filteredGames("需要處理", BackgroundState(), 0))
    assertThrows(IllegalStateException::class.java) { library.setRoot("content://other") }
    assertThrows(IllegalStateException::class.java) { library.requireWritable("g") }
    lease = { throw AssertionError("遠端遊戲消失後不可再發送遊玩請求") }
    val resumed = PlayProtection(library, api, documents)
    resumed.renew(kept)
    val rows = library.dao.backups("g")
    val exported = OfflineBackups(library).load(rows).single()
    assertEquals(game.name, exported.gameName)
    assertEquals("3333", File(directory, "backups/${rows.single().id}/${"3333".sha256()}").readText())
    resumed.end(kept)
    assertNull(library.playing("g"))
    assertTrue(library.dao.games().isEmpty())
    assertTrue(library.shownGames().isEmpty())
    assertEquals("v1", library.dao.upload("g")?.base)
    assertEquals("3333", save())
    assertRescuedGameStaysPaused()
  }

  // 其他裝置救回後，只有手動比對選版或明確恢復才會繼續同步。
  private fun assertRescuedGameStaysPaused() {
    val account = library.account
    library.close()
    library = Library(app, account, api)
    gone = false
    listed = true
    library.refreshGames()
    assertEquals(listOf("g"), library.dao.games().map { it.id })
    assertTrue(library.deferred("g"))
    val upload = Upload(library, api, documents)
    val review = upload.review(upload.scan(game()), settleConfig = false)
    assertThrows(IllegalStateException::class.java) { upload.submit(review, settleConfig = false) }
    assertEquals(0, puts)
    assertTrue(library.deferred("g"))
    assertEquals("v1", library.dao.upload("g")?.base)
    library.setDeferred("g", false)
    library.requireWritable("g")
  }

  @Test
  fun deletionFoundOnlyWhenEndingPlayStillPausesTheRescuedGame() = background {
    for (leased in listOf(true, false)) {
      val game = game()
      lease = { body ->
        when {
          gone -> throw ApiError(404, "game_not_found", "遊戲不存在")
          !leased -> throw ApiError(404, "not_found", "舊伺服器")
          body == null -> JSONObject().put("revision", 1)
          else -> JSONObject().put("revision", 2)
            .put("session", JSONObject().put("sessionId", body.getString("sessionId")))
        }
      }
      val play = PlayProtection(library, api, documents)
      assertEquals(leased, play.start(play.preview(game), takeOver = false))
      gone = true
      play.end(game)
      assertNull(library.playing("g"))
      assertTrue(library.remoteMissing("g"))
      assertRescuedGameStaysPaused()
    }
  }

  @Test
  fun gameRescuedDuringPlayIsStillPausedAfterPlayEnds() = background {
    val game = game()
    lease = { body ->
      if (body == null) JSONObject().put("revision", 1)
      else JSONObject().put("revision", 2).put("session", JSONObject().put("sessionId", body.getString("sessionId")))
    }
    val play = PlayProtection(library, api, documents)
    play.start(play.preview(game), takeOver = false)
    library.refreshGames()
    assertTrue(library.remoteMissing("g"))
    listed = true
    library.refreshGames()
    assertFalse(library.remoteMissing("g"))
    play.end(game)
    assertRescuedGameStaysPaused()
  }

  private fun reopen() {
    val account = library.account
    library.close()
    library = Library(app, account, api)
  }

  private fun leased() {
    lease = { body ->
      if (body == null) JSONObject().put("revision", 1)
      else JSONObject().put("revision", 2).put("session", JSONObject().put("sessionId", body.getString("sessionId")))
    }
  }

  private fun assertPausedUntilResumed() {
    assertTrue(library.deferred("g"))
    val upload = Upload(library, api, documents)
    val review = upload.review(upload.scan(game()), settleConfig = false)
    assertThrows(IllegalStateException::class.java) { upload.submit(review, settleConfig = false) }
    assertEquals("v1", library.dao.upload("g")?.base)
    assertNull(library.dao.upload("g")?.pendingCreateDigest)
    assertEquals(0, puts)
    library.setDeferred("g", false)
    library.requireWritable("g")
    upload.review(upload.scan(game()))
    assertFalse("明確恢復後不可再次暫停", library.deferred("g"))
  }

  @Test
  fun rescueDuringOfflinePlayPausesAfterRestartAndAnotherOfflinePlay() = background {
    val game = game()
    offline = true
    repeat(2) {
      val play = PlayProtection(library, api, documents)
      play.start(play.preview(game), takeOver = false)
      tree.write(SAVE, "333$it".toByteArray())
      play.end(game)
      reopen()
    }
    assertFalse(library.deferred("g"))
    offline = false
    rescueId = "88888888-8888-4888-8888-888888888888"
    val upload = Upload(library, api, documents)
    // 發現當下就停止，使用者必須再比對一次。
    assertThrows(IllegalStateException::class.java) { upload.review(upload.scan(game)) }
    reopen()
    assertPausedUntilResumed()
    assertEquals("3331", save())
  }

  @Test
  fun rescueFoundByPollingPausesBeforeAnySync() = background {
    val game = game()
    offline = true
    val play = PlayProtection(library, api, documents)
    play.start(play.preview(game), takeOver = false)
    play.end(game)
    offline = false
    listed = true
    rescueId = "88888888-8888-4888-8888-888888888888"
    library.refreshGames()
    assertPausedUntilResumed()
  }

  @Test
  fun rescueFoundWhileReplayingOrPublishingKeepsTheRequestAndBase() = background {
    val game = game()
    offline = true
    val play = PlayProtection(library, api, documents)
    play.start(play.preview(game), takeOver = false)
    play.end(game)
    offline = false
    val original = rescueId
    rescueId = "88888888-8888-4888-8888-888888888888"
    val source = Version("v1", "desktop", CREATED, null, 1)
    // 假伺服器沒有發布端點，送出就會以其他錯誤失敗。
    val error = assertThrows(IllegalStateException::class.java) { library.publish(game, source) }
    assertTrue(error.message, error.message!!.contains("救回"))
    assertEquals(UploadState("g", base = "v1"), library.dao.upload("g"))
    assertTrue(library.deferred("g"))

    library.setDeferred("g", false)
    offline = true
    play.start(play.preview(game), takeOver = false)
    play.end(game)
    offline = false
    rescueId = original
    val pending = UploadState("g", base = "v1", pendingSnapshot = "pending")
    library.dao.saveUpload(pending)
    library.reconcilePendingUpload("g")
    assertEquals(pending, library.dao.upload("g"))
    assertTrue(library.deferred("g"))
  }

  @Test
  fun serverWithoutRescueIdCannotProveTheGameWasNeverRescued() = background {
    for (bad in listOf<Any?>(
      null, JSONObject.NULL, "", "not-a-uuid", "1-2-3-4-5", 123, true,
      JSONObject().put("id", "77777777-7777-4777-8777-777777777777")
    )) {
      rescueId = bad
      val game = game()
      offline = true
      val play = PlayProtection(library, api, documents)
      play.start(play.preview(game), takeOver = false)
      play.end(game)
      offline = false
      val upload = Upload(library, api, documents)
      assertThrows(IllegalStateException::class.java) { upload.review(upload.scan(game)) }
      assertPausedUntilResumed()
    }
  }

  @Test
  fun staleListPollCannotClearPendingRescueCheck() = background {
    val game = game()
    offline = true
    val play = PlayProtection(library, api, documents)
    play.start(play.preview(game), takeOver = false)
    play.end(game)
    offline = false
    listed = true
    // 清單輪詢若遲到並帶回舊的 rescueId，不可解除待核對紀錄。
    library.refreshGames()
    assertFalse(library.deferred("g"))
    rescueId = "88888888-8888-4888-8888-888888888888"
    val upload = Upload(library, api, documents)
    assertThrows(IllegalStateException::class.java) { upload.review(upload.scan(game)) }
    assertPausedUntilResumed()
  }

  @Test
  fun playStartedBeforeUpgradeHasNoProofAndPauses() = background {
    val game = game()
    library.settings.edit().putString("play:g", JSONObject().put("sessionId", "old").put("baseId", "v1").toString()).commit()
    PlayProtection(library, api, documents).end(game)
    assertThrows(IllegalStateException::class.java) { library.refreshGame("g") }
    assertPausedUntilResumed()
  }

  @Test
  fun unchangedRescueIdKeepsNormalSyncAfterOnlineAndOfflinePlay() = background {
    leased()
    for (away in listOf(false, true)) {
      val game = game()
      val play = PlayProtection(library, api, documents)
      play.start(play.preview(game), takeOver = false)
      offline = away
      listed = true
      if (!away) library.refreshGames()
      play.end(game)
      offline = false
      val upload = Upload(library, api, documents)
      upload.review(upload.scan(game()), settleConfig = false)
      assertFalse(library.deferred("g"))
      library.requireWritable("g")
    }
    // 沒有遊玩過就不受救回影響，維持原本的比對。
    rescueId = "88888888-8888-4888-8888-888888888888"
    library.refreshGame("g")
    assertFalse(library.deferred("g"))
  }

  @Test
  fun libraryRecordsPlayOnlyOnManualStartAndComparisonOnlyAfterReadingBothSides() = background {
    val game = game()
    val local = library.settings
    val play = PlayProtection(library, api, documents)
    lease = { throw ApiError(404, "not_found", "舊伺服器") }
    assertTrue(!local.contains("last-compared:g"))
    val preview = play.preview(game)
    assertTrue(local.getLong("last-compared:g", 0) > 0)
    assertTrue(!local.contains("last-played:g"))
    assertTrue(!play.start(preview, takeOver = false))
    val started = java.time.Instant.parse(library.playing("g")!!.getString("startedAt"))
    assertEquals(started.toEpochMilli(), local.getLong("last-played:g", 0))
  }

  @Test
  fun backgroundOnlyKeepsTheNeededVerifiedStage() = background {
    remote = remote + ("fresh.sav" to "4444")
    downloaded("2222", "4444", "過期版本")
    val transfer = Transfer("背景同步")
    api.track(transfer) {
      restore.prefetch(restore.preview(game(), Source.LATEST, stageOnly = true))
    }
    assertUntouched("1111")
    assertNull(tree.node("root/saves/fresh.sav"))
    assertEquals(setOf("2222".sha256(), "4444".sha256()), File(directory, "stage").list()?.toSet())
    // 已暫存完成就沒有待傳輸的內容，不可每次排程都再啟動前景服務。
    assertEquals(0L, transfer.progress.value.total)
  }

  @Test
  fun rollbackDuringRestoreRequiresAnotherPreviewAndOnlyConfirmedSelectionClearsWarning() = background {
    downloaded("2222")
    val plan = restore.preview(game(), Source.LATEST)
    generation = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
    assertThrows(IllegalStateException::class.java) { restore.apply(plan) }
    assertUntouched("1111")
    assertTrue(library.historyWarning("g") != null)
    restore.apply(restore.preview(game(), Source.LATEST))
    assertEquals("2222", save())
    assertNull(library.historyWarning("g"))
    assertEquals("v2", library.dao.upload("g")?.base)
  }

  @Test
  fun manualApplyWaitsTenThenTwoSecondsAndAdvancesTheBaseOnce() = background {
    downloaded("2222")
    restore.apply(restore.preview(game(), Source.LATEST))
    assertEquals(12_000L, slept)
    assertEquals("2222", save())
    assertEquals("v2", library.dao.upload("g")?.base)
    assertEquals(1, library.dao.backups("g").size)
  }

  @Test
  fun writeDuringTheQuietPeriodStopsBothManualAndBackupRestoreWithoutWaitingForever() = background {
    downloaded("2222")
    restore.apply(restore.preview(game(), Source.LATEST))
    val backup = library.dao.backups("g").single()
    for ((source, id) in listOf(Source.HISTORY to "v2", Source.BACKUP to backup.id)) {
      for (at in listOf(5_000L, 11_000L)) {
        tree.write(SAVE, "1212".toByteArray())
        downloaded("2222")
        val plan = restore.preview(game(), source, id)
        slept = 0
        // 大小與修改時間都不變，而且遊戲持續寫入。
        onSleep = { if (it >= at) tree.write(SAVE, "%04d".format(it / 250 % 10_000).toByteArray()) }
        val error = assertThrows(IllegalStateException::class.java) { restore.apply(plan) }
        assertTrue(error.message.orEmpty(), error.message.orEmpty().contains("已變更"))
        assertTrue("$source 等了 $slept", slept <= 12_000L)
        assertEquals("%04d".format(slept / 250), save())
        assertEquals(listOf(backup.id), library.dao.backups("g").map { it.id })
        assertNull(library.dao.pending())
        onSleep = {}
      }
    }
  }

  @Test
  fun recoveryWithUnknownProgressStaysProtectedEvenAfterAnotherWrite() = background {
    downloaded("2222")
    restore.apply(restore.preview(game(), Source.LATEST))
    val backup = library.dao.backups("g").single()
    library.dao.forgetBackup(backup.id)
    val job = RestoreJob(gameId = "g", backupId = backup.id, root = root.toString(), digest = backup.digest, started = 1)
    library.dao.begin(job)
    tree.write(SAVE, "3333".toByteArray())
    assertEquals(1, Backups(library, documents, "g").recover(job, keepUnknown = true))
    assertEquals("3333", save())
    val uploader = Upload(library, api, documents)
    for (value in listOf("3333", "4444")) {
      tree.write(SAVE, value.toByteArray())
      val review = uploader.review(uploader.scan(game()), settleConfig = false)
      assertEquals(Attention.PROTECTED, assertThrows(NeedsUser::class.java) { autoStep(review) }.attention)
    }
  }

  @Test
  fun recoveryChecksFilesOutsideTheInterruptedWrite() = background {
    downloaded("2222")
    restore.apply(restore.preview(game(), Source.LATEST))
    val backup = library.dao.backups("g").single()
    library.dao.forgetBackup(backup.id)
    val job = RestoreJob(gameId = "g", backupId = backup.id, root = root.toString(), digest = backup.digest, started = 1)
    library.dao.begin(job)
    tree.write(KEEP, "mine".toByteArray())
    Backups(library, documents, "g").recover(job, keepUnknown = true)
    assertEquals("1111", save())
    assertEquals("mine", tree.read(KEEP).toString(Charsets.UTF_8))
    assertTrue(library.needsRecoveryChoice("g"))
    assertTrue(library.dao.backups("g").any { it.id == backup.id })
  }

  @Test
  fun stagingDoesNotRemoveUntrackedBackups() = background {
    val unknown = File(directory, "backups/untracked/slot")
    unknown.parentFile!!.mkdirs()
    unknown.writeText("mine")
    downloaded("2222")
    restore.prefetch(restore.preview(game(), Source.LATEST, stageOnly = true))
    assertEquals("mine", unknown.readText())
  }

  private fun fastUpload() = object : Upload(library, api, documents) {
    override fun pause(millis: Long) = Unit
  }

  private fun submitLocal() {
    val upload = fastUpload()
    upload.submit(upload.review(upload.scan(game())))
  }

  @Test
  fun cancelledBlobUploadAfterChoosingLocalKeepsDeferredAndResumableState() = background {
    library.setDeferred("g", true)
    val transfer = Transfer("上傳")
    onPut = {
      transfer.cancel()
      transfer.check()
    }
    val upload = fastUpload()
    val review = upload.review(upload.scan(game()))
    assertThrows(TransferCancelled::class.java) {
      api.track(transfer) { upload.submit(review) }
    }
    assertEquals(1, puts)
    reopen()
    assertTrue("取消傳輸後應維持稍後決定暫停", library.deferred("g"))
    val state = checkNotNull(library.dao.upload("g"))
    assertTrue("取消後應保留可續傳操作資訊", state.resumableUpload())
    assertFalse(state.awaitingConfirm())
    assertEquals("v1", state.base)
    val resumed = fastUpload()
    val autoReview = resumed.review(resumed.scan(game()), settleConfig = false)
    assertThrows(IllegalStateException::class.java) { resumed.submit(autoReview, settleConfig = false) }
    // 使用者重新比對並明確上傳成功後才解除暫停。
    onPut = {}
    allowComplete = true
    resumed.submit(resumed.review(resumed.scan(game())))
    assertFalse(library.deferred("g"))
    assertEquals("pending", library.dao.upload("g")?.base)
  }

  @Test
  fun rescuedGameRejectsStaleUploadReviewAndRetriesUntilRefreshed() = background {
    val upload = fastUpload()
    val stale = upload.review(upload.scan(game()))
    rescueId = "88888888-8888-4888-8888-888888888888"
    repeat(2) {
      assertThrows(IllegalStateException::class.java) { upload.submit(stale) }
    }
    assertEquals(0, puts)
    // 建立版本後、首段送出前被救回。
    val beforeFirstChunk = upload.review(upload.scan(game()))
    onOffset = { rescueId = "99999999-9999-4999-8999-999999999999" }
    assertThrows(IllegalStateException::class.java) { upload.submit(beforeFirstChunk) }
    assertEquals(0, puts)
    // 分段之間被救回。
    onOffset = {}
    val betweenChunks = upload.review(upload.scan(game()))
    onPut = { rescueId = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa" }
    assertThrows(IllegalStateException::class.java) { upload.submit(betweenChunks) }
    assertEquals(1, puts)
    // 重新預覽後允許上傳。
    onPut = {}
    allowComplete = true
    upload.submit(upload.review(upload.scan(game())))
    assertEquals("pending", library.dao.upload("g")?.base)
  }

  @Test
  fun rescuedGameRejectsStaleRestorePlansAndRetriesUntilRefreshed() = background {
    downloaded("2222")
    tree.write(SAVE, "0000".toByteArray())
    Backups(library, documents, "g").saveProgress(fastUpload().scan(game())) {}
    val backupId = library.dao.backups("g").single().id
    tree.write(SAVE, "1111".toByteArray())
    val staleReview = fastUpload().review(fastUpload().scan(game()))
    val staleLatest = restore.preview(game(), Source.LATEST)
    val staleHistory = restore.preview(game(), Source.HISTORY, "v2")
    val staleFile = restore.previewFile(game(), FilePick("v2", "saves", "slot1.sav"))
    val backupPlan = restore.preview(game(), Source.BACKUP, backupId)

    rescueId = "88888888-8888-4888-8888-888888888888"
    repeat(2) {
      assertThrows(IllegalStateException::class.java) {
        restore.preview(game(), Source.LATEST, review = staleReview)
      }
      assertThrows(IllegalStateException::class.java) { restore.apply(staleLatest) }
      assertThrows(IllegalStateException::class.java) { restore.apply(staleHistory) }
      assertThrows(IllegalStateException::class.java) { restore.apply(staleFile) }
    }
    assertEquals("1111", save())
    assertEquals("v1", library.dao.upload("g")?.base)

    // 本機備份排除救回識別碼檢查，救回後仍可套用先前的備份預覽。
    restore.apply(backupPlan)
    assertEquals("0000", save())
    // 重新預覽單檔、歷史與最新版皆允許。
    downloaded("2222")
    restore.apply(restore.previewFile(game(), FilePick("v2", "saves", "slot1.sav")))
    assertEquals("2222", save())
    tree.write(SAVE, "1111".toByteArray())
    downloaded("2222")
    restore.apply(restore.preview(game(), Source.HISTORY, "v2"))
    assertEquals("2222", save())
    tree.write(SAVE, "1111".toByteArray())
    downloaded("2222")
    val freshReview = fastUpload().review(fastUpload().scan(game()))
    restore.apply(restore.preview(game(), Source.LATEST, review = freshReview))
    assertEquals("2222", save())
    assertEquals("v2", library.dao.upload("g")?.base)
  }

  @Test
  fun checkRescueRejectsMismatchedGameIdWithoutClearingPendingCheck() = background {
    val game = game()
    offline = true
    val play = PlayProtection(library, api, documents)
    play.start(play.preview(game), takeOver = false)
    play.end(game)
    offline = false
    assertThrows(IllegalStateException::class.java) {
      library.checkRescue("g", JSONObject().put("id", "other").put("rescueId", rescueId))
    }
    rescueId = "88888888-8888-4888-8888-888888888888"
    assertThrows(IllegalStateException::class.java) { library.refreshGame("g") }
    assertPausedUntilResumed()
  }

  @Test
  fun regularUploadRechecksGenerationAfterOffsetAndBeforeFirstChunk() = background {
    onOffset = { generation = "33333333-3333-4333-8333-333333333333" }
    assertThrows(IllegalStateException::class.java) { submitLocal() }
    assertTrue(library.historyWarning("g") != null)
    assertEquals(0, puts)
    assertUntouched("1111")
  }

  @Test
  fun regularUploadStopsBeforeSendingAnotherChunkAfterRollback() = background {
    onPut = { generation = "33333333-3333-4333-8333-333333333333" }
    assertThrows(IllegalStateException::class.java) { submitLocal() }
    assertTrue(library.historyWarning("g") != null)
    assertEquals(1, puts)
    assertUntouched("1111")
  }

  @Test
  fun regularUploadStopsBeforeSendingAnotherChunkAfterArchive() = background {
    onPut = { archived = true }
    val error = assertThrows(ApiError::class.java) { submitLocal() }
    assertEquals("game_archived", error.code)
    assertEquals(1, puts)
    assertUntouched("1111")
  }

  @Test
  fun missingRepairStopsIfGenerationChangesBeforeFirstPut() = background {
    val request = game()
    remote = mapOf("slot1.sav" to "1111")
    missing = true
    onOffset = { generation = "33333333-3333-4333-8333-333333333333" }
    assertThrows(IllegalStateException::class.java) { MissingRepair(library, api, documents).repair(request) }
    assertEquals(0, puts)
    assertTrue(library.historyWarning("g") != null)
  }

  @Test
  fun missingRepairCannotReportSuccessOnAnotherGeneration() = background {
    val request = game()
    remote = mapOf("slot1.sav" to "1111")
    missing = true
    onPut = {
      missing = false
      generation = "33333333-3333-4333-8333-333333333333"
    }
    assertThrows(IllegalStateException::class.java) { MissingRepair(library, api, documents).repair(request) }
    assertEquals(1, puts)
    assertTrue(library.historyWarning("g") != null)
  }

  @Test
  fun missingRepairStopsIfArchivedBetweenChunks() = background {
    val request = game()
    val text = "x".repeat(1024 * 1024 + 1)
    tree.write(SAVE, text.toByteArray())
    remote = mapOf("slot1.sav" to text)
    missing = true
    onPut = { archived = true }
    val error = assertThrows(ApiError::class.java) { MissingRepair(library, api, documents).repair(request) }
    assertEquals("game_archived", error.code)
    assertEquals(1, puts)
  }

  @Test
  fun newEmptyTargetMustBeRecordedInTheNextPlayBackup() = background {
    val scan = Upload(library, api, documents).scan(game())
    val backup = Backups(library, documents, "g")
    backup.saveProgress(scan) {}
    val first = library.dao.backups("g").single()
    val part = scan.targets.single()
    val empty = part.copy(target = part.target.copy(id = "extra", key = "extra"),
      binding = part.binding.copy(targetId = "extra"), entries = emptyList())
    val extended = scan.copy(targets = scan.targets + empty)
    backup.saveProgress(extended) {}
    backup.saveProgress(extended.copy(targets = extended.targets.reversed())) {}
    val newer = library.dao.backups("g").single { it.id != first.id }
    val keys = backup.manifest(newer).getJSONArray("targetKeys")
    assertEquals(setOf("saves", "extra"), List(keys.length()) { keys.getString(it) }.toSet())
    assertEquals("1111", save())
  }

  @Test
  fun playBackupRotatesOnlyVerifiedDuplicatesWithoutDiscardingTheStage() = background {
    library.setBackupLimit(1)
    val backup = Backups(library, documents, "g")
    downloaded("staged")
    fun saveProgress(text: String) {
      tree.write(SAVE, text.toByteArray())
      backup.saveProgress(Upload(library, api, documents).scan(game())) {}
    }
    saveProgress("1111")
    val first = library.dao.backups("g").single()
    saveProgress("2222")
    val unique = library.dao.backups("g").single { it.id != first.id }
    saveProgress("1111")
    val kept = library.dao.backups("g")
    assertTrue(first !in kept && unique in kept)
    assertEquals(2, kept.size)
    assertEquals("staged", File(directory, "stage/${"staged".sha256()}").readText())
    assertEquals("1111", save())
  }

  @Test
  fun rotationLeavesAnAlteredBackupAloneEvenIfItsIndexMatches() = background {
    library.setBackupLimit(1)
    val altered = seedBackup(library, mapOf("slot" to "save"), "g", created = 1)
    seedBackup(library, mapOf("slot" to "save"), "g", created = 2, pinned = true)
    val changed = File(directory, "backups/${altered.id}/${"save".sha256()}")
    changed.writeText("mine")
    downloaded("2222")
    restore.apply(restore.preview(game(), Source.LATEST))
    assertTrue(altered in library.dao.backups("g"))
    assertEquals("mine", changed.readText())
  }

  @Test
  fun backupLimitProtectsUniqueProgressAndRequiresAnIntactCopy() = background {
    library.setBackupLimit(1)
    val unique = seedBackup(library, mapOf("save" to "only"), "g", created = 1)
    val older = seedBackup(library, mapOf("save" to "both"), "g", created = 2)
    val pinned = seedBackup(library, mapOf("save" to "both"), "g", created = 3, pinned = true)
    val good = seedBackup(library, mapOf("slot" to "mine"), "g", created = 4)
    val broken = seedBackup(library, mapOf("slot" to "mine"), "g", created = 5, pinned = true)
    File(directory, "backups/${broken.id}/${"mine".sha256()}").writeText("bad!")
    downloaded("2222")
    restore.apply(restore.preview(game(), Source.LATEST))
    val kept = library.dao.backups("g")
    assertTrue(unique in kept && good in kept && pinned in kept && broken in kept)
    assertTrue(older !in kept)
    assertEquals("mine", File(directory, "backups/${good.id}/${"mine".sha256()}").readText())
  }

  @Test
  fun localBackupRestoreWaitsAndKeepsTheBase() = background {
    downloaded("2222")
    restore.apply(restore.preview(game(), Source.LATEST))
    val backup = library.dao.backups("g").single()
    slept = 0
    restore.apply(restore.preview(game(), Source.BACKUP, backup.id))
    assertEquals(12_000L, slept)
    assertEquals("1111", save())
    assertEquals("v2", library.dao.upload("g")?.base)
  }

  @Test
  fun replaceShowsWaitingAndRejectsLateCancellation() = background {
    downloaded("2222")
    val transfer = Transfer("還原")
    val notices = SyncNotices(app)
    assertEquals(1, notices.foreground(transfer).notification.actions.size)
    var writing: Notification? = null
    tree.onOpenForWrite = {
      writing = notices.foreground(transfer).notification
      // 使用者可能剛好在換檔前點擊舊的取消按鈕。
      transfer.cancel()
    }
    try {
      api.track(transfer) { restore.apply(restore.preview(game(), Source.LATEST)) }
    } finally {
      tree.onOpenForWrite = null
    }
    val notice = checkNotNull(writing)
    assertEquals("正在換檔，請稍候", notice.extras.getCharSequence(Notification.EXTRA_TEXT)?.toString())
    assertTrue(notice.actions.isNullOrEmpty())
    transfer.check()
    assertEquals("2222", save())
    assertNull(library.dao.pending())
  }

  @Test
  fun cancellingWhileBackingUpStopsAtTheCurrentFile() = background {
    remote = remote + ("keep.sav" to "5555")
    downloaded("2222", "5555")
    var most = 0
    val transfer = Transfer("還原", {
      val copied = File(directory, "backups").walk().count { it.isFile && it.length() > 0 }
      most = maxOf(most, copied)
      copied > 0
    })
    assertThrows(TransferCancelled::class.java) {
      api.track(transfer) { restore.apply(restore.preview(game(), Source.LATEST)) }
    }
    assertEquals("備份第一個檔案時就該停下", 1, most)
    assertUntouched("1111")
    assertEquals("keep", tree.read(KEEP).toString(Charsets.UTF_8))
  }

  @Test
  fun unreadableSaveBacksOffThenLeavesEverythingInPlace() = background {
    downloaded("2222")
    val plan = restore.preview(game(), Source.LATEST)
    slept = 0
    onSleep = { tree.failOpen = true }
    assertThrows(IllegalStateException::class.java) { restore.apply(plan) }
    tree.failOpen = false
    assertEquals(10_000L + 15_000 + 30_000 + 60_000 + 120_000, slept)
    assertUntouched("1111")
  }
}
