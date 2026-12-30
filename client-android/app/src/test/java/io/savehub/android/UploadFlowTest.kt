package io.savehub.android

import android.app.Application
import android.content.Context
import android.provider.DocumentsContract
import org.json.JSONArray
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
import java.io.IOException
import java.util.concurrent.Callable
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors

private const val TIME = "2026-01-01T00:00:00Z"

private fun files(vararg contents: Pair<String, String>) = mapOf(*contents).mapValues { it.value.sha256() }

private class FakeTarget(var linked: Boolean, var excludes: List<String>)

// 只模擬判斷基準、衝突與重送所需的伺服器行為，規則與 server/internal/server/snapshots.go 相同。
private class FakeServer(context: Context) : Api(SessionStore(context)) {
  var configVersion = 1
  private var revision = 0L
  var latest: String? = null
    set(value) { field = value; if (value != null) revision++ }
  var deleted = false
  var lose: String? = null
  var missing = emptyList<String>()
  val targets = sortedMapOf<String, FakeTarget>()
  val snapshots = mutableMapOf<String, Map<String, Map<String, String>>>()
  val creates = mutableListOf<JSONObject>()
  val conflicted = mutableListOf<String>()
  val calls = mutableListOf<String>()
  private val replies = mutableMapOf<String, JSONObject>()
  private val pending = mutableMapOf<String, Pair<String?, Map<String, Map<String, String>>>>()

  fun publish(id: String, vararg contents: Pair<String, Map<String, String>>) {
    snapshots[id] = mapOf(*contents)
    latest = id
  }

  override fun json(method: String, path: String, body: JSONObject?): JSONObject {
    calls += "$method $path"
    if (deleted) throw ApiError(404, "game_not_found", "找不到遊戲")
    val reply = runCatching { handle(method, path, body) }
    // 伺服器已處理（包含判定為衝突），但手機沒收到回應。
    if (method == "POST" && lose?.let { path.endsWith(it) } == true) {
      lose = null
      throw IOException("回應遺失")
    }
    return reply.getOrThrow()
  }

  private fun handle(method: String, path: String, body: JSONObject?): JSONObject {
    val id = path.split('/').getOrNull(2).orEmpty()
    return when {
      path.startsWith("/games?") ->
        JSONObject().put("games", JSONArray().put(game())).put("meta", JSONObject().put("totalPages", 1))
      path == "/games/g" -> game()
      path == "/games/g/sync-targets" -> JSONObject().put("syncTargets", targetList())
      path == "/games/g/latest" -> snapshot(checkNotNull(latest))
      path == "/games/g/snapshots" -> create(checkNotNull(body))
      method == "GET" && path.startsWith("/snapshots/") -> snapshot(id)
      path.endsWith("/complete") -> complete(id)
      path.endsWith("/fail") -> JSONObject()
      path.endsWith("/resolve") -> resolve(id.removePrefix("c-"), checkNotNull(body).getString("resolution"))
      method == "PUT" && path.endsWith("/binding") -> {
        targets.getValue(id.removePrefix("t-")).linked = checkNotNull(body).getBoolean("linked")
        JSONObject()
      }
      else -> error("未預期的請求 $method $path")
    }
  }

  private fun game() = JSONObject().put("id", "g").put("name", "Fake RPG").put("configVersion", configVersion)
    .put("serverGeneration", "55555555-5555-4555-8555-555555555555").put("latestRevision", revision)
    .put("openConflictCount", 0).put("latest", latest?.let(::snapshot) ?: JSONObject.NULL)

  private fun targetList() = JSONArray().also { list ->
    for ((key, target) in targets) {
      val binding = JSONObject().put("deviceId", "d1").put("localPathHint", "SAF/$key").put("linked", target.linked)
      list.put(JSONObject().put("id", "t-$key").put("gameId", "g").put("key", key).put("kind", "directory")
        .put("includePatterns", JSONArray().put("**/*")).put("excludePatterns", JSONArray(target.excludes))
        .put("bindings", JSONArray().put(binding)))
    }
  }

  fun snapshot(id: String): JSONObject {
    val contents = snapshots[id] ?: throw ApiError(404, "snapshot_not_found", "找不到版本")
    val entries = JSONArray()
    for ((key, files) in contents) for ((path, hash) in files) {
      entries.put(JSONObject().put("targetKey", key).put("path", path).put("hash", hash).put("size", 4)
        .put("modifiedAt", TIME))
    }
    return JSONObject().put("id", id).put("gameId", "g").put("status", "completed").put("deviceName", "desktop")
      .put("createdAt", TIME).put("completedAt", TIME).put("latestFileModifiedAt", TIME)
      .put("fileCount", entries.length()).put("targetKeys", JSONArray(contents.keys.toList()))
      .put("manifest", JSONObject().put("entries", entries))
  }

  private fun create(body: JSONObject): JSONObject {
    creates += body
    return replies.getOrPut(body.getString("operationId")) {
      if (body.getInt("configVersion") != configVersion) throw ApiError(409, "config_outdated", "設定已改變")
      val contents = body.getJSONArray("targets").objects().associate { target ->
        target.getString("key") to
          target.getJSONArray("entries").objects().associate { it.getString("path") to it.getString("hash") }
      }
      val current = latest?.let { snapshots.getValue(it) }
      val same = current != null && contents.all { (key, files) -> current[key].orEmpty() == files }
      val id = if (same) checkNotNull(latest) else "new-${pending.size + 1}"
      if (!same) {
        val base = if (body.isNull("baseSnapshotId")) null else body.getString("baseSnapshotId")
        pending[id] = base to contents
      }
      JSONObject().put("snapshotId", id).put("status", if (same) "completed" else "pending")
        .put("missingBlobHashes", JSONArray(missing)).put("maxUploadBytes", 1 shl 20)
    }
  }

  private fun complete(id: String): JSONObject {
    if (id !in snapshots) {
      val (base, contents) = pending[id] ?: throw ApiError(404, "snapshot_not_found", "找不到版本")
      if (latest != null && base != latest) {
        conflicted += id
        throw ApiError(409, "snapshot_conflict", "兩個版本都已保存")
      }
      snapshots[id] = latest?.let { snapshots.getValue(it) }.orEmpty() + contents
      latest = id
      targets.values.forEach { it.linked = true }
    }
    return snapshot(id)
  }

  private fun resolve(submitted: String, resolution: String): JSONObject {
    if (resolution == "keep_local") {
      val kept = "kept-$submitted"
      snapshots[kept] = snapshots.getValue(checkNotNull(latest)) + pending.getValue(submitted).second
      latest = kept
    }
    return JSONObject().put("id", "c-$submitted").put("gameId", "g").put("localSnapshotId", submitted)
      .put("status", "resolved").put("resolution", resolution).put("resultSnapshotId", checkNotNull(latest))
  }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class UploadFlowTest {
  private val app: Application = RuntimeEnvironment.getApplication()
  private val account = Account("https://save.example.com", "tester", "u1", "d1")
  private var server = FakeServer(app)
  private var local = emptyMap<String, Map<String, String>>()

  private var scans = 0
  private var onScan: () -> Unit = {}

  // 沿用正式的比對與上傳流程，只把 SAF 掃描換成 local 的內容。
  private inner class LocalUpload(private val source: Library) : Upload(
    source, server, Documents(app.contentResolver, DocumentsContract.buildTreeDocumentUri("io.savehub.test", "root"))
  ) {
    override fun pause(millis: Long) = Unit
    override fun scan(game: Game) = Scan(game.also { scans++; onScan() }, source.dao.targets(game.id).filter { it.hint != null }.map { target ->
      val rules = TargetRules(target)
      val binding = Binding(target.id, "content://root", target.key, "doc-${target.key}", checkNotNull(target.hint))
      val entries = local[target.key].orEmpty().filterKeys { rules.allows(it, false) }
        .map { (path, hash) -> Entry(path, hash, 4, TIME, "doc-$path") }
      ScannedTarget(target, binding, entries.sortedBy { it.path })
    })
  }

  // Library 與正式環境一樣禁止在主執行緒存取 Room。
  private fun withLibrary(account: Account = this.account, work: (Library) -> Unit) {
    val executor = Executors.newSingleThreadExecutor()
    try {
      executor.submit(Callable {
        val library = Library(app, account, server)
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

  private fun target(key: String, linked: Boolean = true, excludes: List<String> = emptyList()) {
    server.targets[key] = FakeTarget(linked, excludes)
  }

  private fun Library.start(base: String?, confirmed: Int) {
    dao.saveUpload(UploadState("g", base = base))
    confirmConfig("g", confirmed)
  }

  private fun Library.compare(settleConfig: Boolean = true): Review {
    val upload = LocalUpload(this)
    return upload.review(upload.scan(refreshGame("g")), settleConfig)
  }

  private fun Library.send(review: Review, settleConfig: Boolean = true) =
    LocalUpload(this).submit(review, settleConfig)

  // 內容相同時不寫入檔案，只檢查保護與基準的變化。
  private fun Library.applyUnchanged(source: Source, id: String, advance: Boolean = true) {
    val scan = LocalUpload(this).scan(refreshGame("g"))
    val plan = RestorePlan(scan, source, versionOf(server.snapshot(id)), scan.targets, emptyList(), advance)
    val documents = Documents(app.contentResolver, DocumentsContract.buildTreeDocumentUri("io.savehub.test", "root"))
    Backups(this, documents, "g").apply(plan, id.takeIf { advance }) {}
  }

  private fun needs(expected: Attention, review: Review) {
    assertEquals(expected, assertThrows(NeedsUser::class.java) { autoStep(review) }.attention)
  }

  private fun assertBase(expected: String?) {
    val body = server.creates.last()
    assertEquals(expected, if (body.isNull("baseSnapshotId")) null else body.getString("baseSnapshotId"))
  }

  private fun sharedCases(group: String): List<JSONObject> =
    checkNotNull(javaClass.getResourceAsStream("/sync.json")).bufferedReader().use {
      JSONObject(it.readText()).getJSONArray(group).objects()
    }

  private fun protection() = app.getSharedPreferences("library-${account.scope}", Context.MODE_PRIVATE)

  @Test
  fun activePlayPreventsManualAndBackgroundUploadEvenAfterRestart() {
    target("save")
    local = mapOf("save" to files("a" to "mine"))
    server.publish("s1", "save" to files("a" to "old"))
    withLibrary { it.start("s1", 1) }
    val session = JSONObject().put("sessionId", "local").put("baseId", "s1").put("startedAt", TIME)
    protection().edit().putString("play:g", session.toString()).commit()
    withLibrary { library ->
      for (manual in listOf(false, true)) {
        assertThrows(IllegalStateException::class.java) { library.send(library.compare(manual), manual) }
        assertEquals("s1", library.dao.upload("g")?.base)
        assertTrue(server.creates.isEmpty())
      }
    }
  }

  @Test
  fun fixedLocalGameDoesNotPublishAfterNewProgress() = withLibrary { library ->
    target("save")
    local = mapOf("save" to files("a" to "new"))
    server.publish("s1", "save" to files("a" to "old"))
    library.start("s1", 1)
    protection().edit().putBoolean("fixed:g", true).commit()
    assertThrows(IllegalStateException::class.java) { library.send(library.compare(false), false) }
    assertTrue(server.creates.isEmpty())
    assertEquals("s1", library.dao.upload("g")?.base)
  }

  // 「保留兩份，稍後決定」記在這個鍵，與固定版本一樣依帳號與裝置隔離。
  private fun postpone() = protection().edit().putBoolean("deferred:g", true).commit()
  private fun postponed() = protection().getBoolean("deferred:g", false)

  @Test
  fun cancelledBeforeLinkDoesNotOfferAnUploadThatNeverStarted() = withLibrary { library ->
    target("save", linked = false)
    local = mapOf("save" to files("a" to "mine"))
    server.publish("s1", "save" to files("a" to "old"))
    library.start("s1", 1)
    val review = library.compare()
    val transfer = Transfer("上傳", stopped = { server.calls.last() == "GET /games/g" })
    assertThrows(TransferCancelled::class.java) {
      server.track(transfer) { library.send(review) }
    }
    assertFalse(server.targets.getValue("save").linked)
    assertTrue(server.creates.isEmpty())
    assertEquals(UploadState("g", base = "s1"), library.dao.upload("g"))
  }

  @Test
  fun cancelledBeforeCreateDoesNotReplayAnUnsentRequest() {
    target("save", linked = false)
    local = mapOf("save" to files("a" to "mine"))
    server.publish("s1", "save" to files("a" to "old"))
    withLibrary { library ->
      library.start("s1", 1)
      postpone()
      val review = library.compare()
      val transfer = Transfer("上傳", stopped = { "PUT /sync-targets/t-save/binding" in server.calls })
      assertThrows(TransferCancelled::class.java) {
        server.track(transfer) { library.send(review) }
      }
      assertTrue(server.creates.isEmpty())
    }
    withLibrary { library ->
      val review = library.compare()
      assertTrue("重新比對不可送出已取消的 create", server.creates.isEmpty())
      assertTrue(postponed())
      assertEquals(setOf("save"), review.first)
      assertEquals(UploadState("g", base = "s1", linkingIds = "t-save"), library.dao.upload("g"))
    }
  }

  @Test
  fun cancelledBeforeCompleteDoesNotPublishOnNextComparison() {
    target("save")
    local = mapOf("save" to files("a" to "mine"))
    server.publish("s1", "save" to files("a" to "old"))
    withLibrary { library ->
      library.start("s1", 1)
      val review = library.compare()
      // 最後一次檢查遠端歷史時收到取消。create 已成功，complete 尚未送出。
      val transfer = Transfer("上傳", stopped = {
        server.creates.isNotEmpty() && server.calls.last() == "GET /games/g"
      })
      assertThrows(TransferCancelled::class.java) {
        server.track(transfer) { library.send(review) }
      }
      assertEquals(1, server.creates.size)
      assertEquals("s1", server.latest)
    }
    withLibrary { library ->
      library.compare()
      assertFalse("重新比對不可送出已取消的 complete", server.calls.any { it.endsWith("/complete") })
      assertTrue(checkNotNull(library.dao.upload("g")).resumableUpload())
      assertEquals("s1", library.dao.upload("g")?.base)
      assertEquals("s1", server.latest)
    }
  }

  @Test
  fun postponedChoiceKeepsThePendingRequestAcrossRestartUntilResumed() {
    target("save")
    local = mapOf("save" to files("a" to "mine"))
    server.publish("s1", "save" to files("a" to "old"))
    var pending: UploadState? = null
    withLibrary { library ->
      library.start("s1", 1)
      server.lose = "/snapshots"
      assertThrows(IOException::class.java) { library.send(library.compare()) }
      pending = library.dao.upload("g")
      assertTrue(checkNotNull(pending).awaitingConfirm())
    }
    postpone()
    withLibrary { library ->
      library.reconcilePendingUpload("g")
      for (manual in listOf(false, true)) {
        assertThrows(IllegalStateException::class.java) { library.send(library.compare(manual), manual) }
      }
      // 改綁會讓舊請求標記到新位置，套用遠端則會清掉待確認紀錄。
      val target = library.dao.targets("g").single()
      assertThrows(IllegalStateException::class.java) {
        library.bind(target, Binding(target.id, "content://root", "save", "doc-save", "SAF/save"))
      }
      assertThrows(IllegalStateException::class.java) { library.applyUnchanged(Source.LATEST, "s1") }
      server.conflicted += "new-1"
      assertThrows(IllegalStateException::class.java) { library.resolve(Resolution.LATEST) }
      assertEquals(1, server.creates.size)
      assertTrue(server.calls.none { it.startsWith("PUT") || it.endsWith("/resolve") })
      assertEquals(pending, library.dao.upload("g"))
      assertTrue(postponed())
    }
    protection().edit().remove("deferred:g").commit()
    withLibrary { library ->
      library.reconcilePendingUpload("g")
      assertEquals(2, server.creates.size)
      assertEquals(server.creates.first().toString(), server.creates.last().toString())
      assertFalse(checkNotNull(library.dao.upload("g")).awaitingConfirm())
    }
  }

  @Test
  fun comparingDoesNotEndThePostponedChoiceOrConfirmConfig() = withLibrary { library ->
    server.configVersion = 2
    target("save")
    local = mapOf("save" to files("a" to "same"))
    server.publish("s1", "save" to files("a" to "same"))
    library.start("s1", 1)
    postpone()
    library.compare()
    assertEquals(1, library.confirmedConfigVersion("g"))
    assertThrows(IllegalStateException::class.java) { library.applyUnchanged(Source.HISTORY, "s1") }
    assertThrows(IllegalStateException::class.java) {
      library.publish(library.refreshGame("g"), versionOf(server.snapshot("s1")))
    }
    assertTrue(postponed())
    assertEquals(UploadState("g", base = "s1"), library.dao.upload("g"))
  }

  @Test
  fun uploadingAfterAFreshComparisonEndsThePostponedChoice() = withLibrary { library ->
    target("save")
    local = mapOf("save" to files("a" to "mine"))
    server.publish("s1", "save" to files("a" to "old"))
    server.publish("s2", "save" to files("a" to "other"))
    library.start("s1", 1)
    postpone()
    assertThrows(IllegalStateException::class.java) { library.send(library.compare(false), false) }
    // 固定與遊玩保護各自獨立，選版不能代為解除。
    protection().edit().putBoolean("fixed:g", true).commit()
    assertThrows(IllegalStateException::class.java) { library.send(library.compare()) }
    assertTrue(postponed() && library.fixed("g"))
    protection().edit().remove("fixed:g").commit()
    // 本機在比對後又變更就不算選定，仍維持暫停。
    val stale = library.compare()
    local = mapOf("save" to files("a" to "newer"))
    assertThrows(IllegalStateException::class.java) { library.send(stale) }
    assertTrue(postponed())
    assertTrue(server.creates.isEmpty())
    assertEquals("s1", library.dao.upload("g")?.base)

    val error = assertThrows(ApiError::class.java) { library.send(library.compare()) }
    assertEquals("snapshot_conflict", error.code)
    assertFalse(postponed())
    assertEquals("s2", server.latest)
  }

  @Test
  fun lostResponseAfterChoosingLocalKeepsDeferredUntilExplicitlyResumed() = withLibrary { library ->
    target("save")
    local = mapOf("save" to files("a" to "mine"))
    server.publish("s1", "save" to files("a" to "old"))
    library.start("s1", 1)
    postpone()
    server.lose = "/complete"
    assertThrows(IOException::class.java) { library.send(library.compare()) }
    // 回應遺失尚未確認成功或衝突，須維持暫停，不可自動重送。
    assertTrue(postponed())
    library.reconcilePendingUpload("g")
    assertTrue(checkNotNull(library.dao.upload("g")).awaitingConfirm())
    // 使用者明確恢復同步後，可完成原待確認請求的協調。
    library.setDeferred("g", false)
    library.reconcilePendingUpload("g")
    assertEquals(UploadState("g", base = "new-1"), library.dao.upload("g"))
  }

  @Test
  fun lostCreateResponseAfterChoosingLocalKeepsDeferredUntilExplicitlyResumed() = withLibrary { library ->
    target("save")
    local = mapOf("save" to files("a" to "mine"))
    server.publish("s1", "save" to files("a" to "old"))
    library.start("s1", 1)
    postpone()
    server.lose = "/snapshots"
    assertThrows(IOException::class.java) { library.send(library.compare()) }
    assertTrue(postponed())
    library.reconcilePendingUpload("g")
    assertTrue(checkNotNull(library.dao.upload("g")).awaitingConfirm())
    library.setDeferred("g", false)
    library.reconcilePendingUpload("g")
    assertFalse(checkNotNull(library.dao.upload("g")).awaitingConfirm())
  }

  @Test
  fun downloadingLatestEndsThePostponedChoiceOnlyWhenTheBaseAdvances() = withLibrary { library ->
    target("save")
    local = mapOf("save" to files("a" to "same"))
    server.publish("s1", "save" to files("a" to "old"))
    server.publish("s2", "save" to files("a" to "same"))
    library.start("s1", 1)
    postpone()
    library.applyUnchanged(Source.LATEST, "s2", advance = false)
    assertTrue(postponed())
    assertEquals("s1", library.dao.upload("g")?.base)
    library.applyUnchanged(Source.LATEST, "s2")
    assertFalse(postponed())
    assertEquals("s2", library.dao.upload("g")?.base)
  }

  @Test
  fun resolvingAConflictEndsThePostponedChoiceOnlyForTheAdoptedLocalVersion() {
    for (choice in Resolution.entries) {
      server = FakeServer(app)
      target("save")
      server.publish("s1", "save" to files("a" to "old"))
      server.publish("s2", "save" to files("a" to "other"))
      local = mapOf("save" to files("a" to "mine"))
      withLibrary { library ->
        library.start("s1", 1)
        assertThrows(ApiError::class.java) { library.send(library.compare()) }
        postpone()
        library.resolve(choice)
        // 選遠端後還要確認套用到本機，取消預覽時兩邊仍應保留。
        assertEquals(choice == Resolution.LATEST, postponed())
      }
      protection().edit().clear().commit()
    }
  }

  @Test
  fun unverifiedServerCannotAutomaticallyAcceptLocalChanges() = withLibrary { library ->
    target("save")
    local = mapOf("save" to files("a" to "new"))
    server.publish("s1", "save" to files("a" to "old"))
    library.start("s1", 1)
    val old = JSONObject().put("generation", "previous").put("revision", 8).put("latest", "s1")
    protection().edit().putString("history:g", old.toString()).commit()
    assertThrows(IllegalStateException::class.java) { library.send(library.compare(false), false) }
    assertTrue(server.creates.isEmpty())
    assertEquals("s1", library.dao.upload("g")?.base)
  }

  @Test
  fun changedGenerationBlocksReplayEvenIfTheOriginalServerReturns() = withLibrary { library ->
    target("save")
    server.publish("s1", "save" to files("a" to "old"))
    local = mapOf("save" to files("a" to "mine"))
    library.start("s1", 1)
    server.lose = "/snapshots"
    assertThrows(IOException::class.java) { library.send(library.compare()) }
    val first = server.creates.single().getString("operationId")
    val settings = protection()
    val old = checkNotNull(settings.getString("history:g", null))
    settings.edit().putString("history:g", JSONObject(old).put("generation", "other").toString()).commit()
    library.reconcilePendingUpload("g")
    assertEquals(1, server.creates.size)
    settings.edit().putString("history:g", old).commit()
    val review = library.compare(false)
    assertEquals(1, server.creates.size)
    assertTrue(review.historyWarning != null)
    val archive = File(library.gameDirectory("g"), "archived-requests").listFiles().orEmpty()
    assertTrue(archive.any { it.readText().contains(first) })
    library.send(review)
    assertEquals(2, server.creates.size)
    assertTrue(first != server.creates.last().getString("operationId"))
  }

  @Test
  fun changedPreviewStopsUploadWithoutWaitingForContinuousWrites() = withLibrary { library ->
    target("save")
    local = mapOf("save" to files("a" to "new"))
    library.start(null, 1)
    val review = library.compare()
    val before = scans
    onScan = { if (scans < before + 5) local = mapOf("save" to files("a" to "v$scans")) }
    assertThrows(IllegalStateException::class.java) { library.send(review) }
    assertEquals(1, scans - before)
    assertTrue(server.creates.isEmpty())
  }

  @Test
  fun temporaryProgressOrUnboundTargetDoesNotReleaseHeldSave() = withLibrary { library ->
    target("save")
    target("other")
    server.publish("s1", "save" to files("a" to "live"), "other" to files("b" to "live"))
    library.start("s1", 1)
    val original = mapOf("save" to files("a" to "held"), "other" to files("b" to "held"))
    local = original
    library.hold(library.compare().scan)
    local = original + ("save" to files("a" to "temp"))
    assertFalse(library.compare(false).held)
    local = original
    assertTrue(library.compare(false).held)
    server.targets.remove("other")
    assertTrue(library.compare(false).held)
  }

  @Test
  fun failedPublicationDoesNotReleaseRestoredProgress() = withLibrary { library ->
    target("save")
    local = mapOf("save" to files("a" to "new"))
    library.start(null, 1)
    library.hold(library.compare().scan)
    server.lose = "/snapshots"
    assertThrows(IOException::class.java) { library.send(library.compare()) }
    assertTrue(library.compare(false).held)
  }

  @Test
  fun rehashesAfterQuietPeriodBeforeCreatingVersion() = withLibrary { library ->
    target("save")
    local = mapOf("save" to files("a" to "new"))
    library.start(null, 1)
    val review = library.compare()
    val before = scans
    library.send(review)
    assertTrue("等待後須重掃兩次，另在 complete 前驗證", scans - before >= 3)
  }

  @Test
  fun sharedSyncDecisions() = withLibrary { library ->
    for (case in sharedCases("compare")) {
      fun contents(field: String) = case.getJSONObject(field).run {
        keys().asSequence().associateWith { getString(it).sha256() }
      }
      val name = case.getString("name")
      target("save", case.optBoolean("linked", true), listOfNotNull(case.optString("exclude").ifEmpty { null }))
      val base = if (case.has("base")) "s1" else null
      if (base != null) server.publish(base, "save" to contents("base"))
      val remote = contents("remote")
      if (base == null || contents("base") != remote) server.publish("s2", "save" to remote)
      local = mapOf("save" to contents("local"))
      library.start(base, if (case.optBoolean("configChanged")) 0 else 1)
      val review = library.compare(settleConfig = false)
      assertEquals(name, base, library.dao.upload("g")?.base)
      assertTrue(name, server.creates.isEmpty())
      val direction = with(review) {
        when {
          downloadOnly -> "download"
          first.isNotEmpty() || (configChanged && willConflict) -> "choose"
          emptied.isNotEmpty() -> "confirmEmpty"
          willConflict -> "conflict"
          changed > 0 || removed.isNotEmpty() -> "upload"
          unlinked.isNotEmpty() || base != server.latest -> "adopt"
          else -> "synced"
        }
      }
      assertEquals(name, case.getString("expect"), direction)
      if (direction in setOf("choose", "conflict", "confirmEmpty")) {
        assertThrows(NeedsUser::class.java) { autoStep(review) }
      }
      if (name == "case-first") {
        val before = server.latest
        library.send(review)
        assertEquals(name, before, server.latest)
        assertEquals(name, before, library.dao.upload("g")?.base)
      }
      if (direction == "download") {
        val plan = planRestore(review.scan, Source.LATEST, server.snapshot(checkNotNull(server.latest)), review)
        assertEquals(name, 1, plan.changes.size)
        if (name == "remote-deletion") {
          assertEquals(listOf("save/b"), review.downloadRemoved)
          assertNull(plan.changes.single().new)
          assertEquals(AutoStep.STAGE, autoStep(review))
        } else if (review.first.isEmpty()) {
          assertEquals(name, contents("local").keys.single(), plan.changes.single().location.path)
        }
      }
    }
  }

  @Test
  fun sharedOfflineReplay() {
    for (case in sharedCases("replay")) {
      val lost = case.getString("lost")
      server = FakeServer(app)
      protection().edit().remove("history:g").remove("review-history:g").commit()
      target("save")
      server.publish("s1", "save" to files("a" to "1"))
      local = mapOf("save" to files("a" to case.getString("local")))
      withLibrary { library ->
        library.start("s1", 1)
        server.lose = lost
        assertThrows(IOException::class.java) { library.send(library.compare()) }
        assertEquals("s1", library.dao.upload("g")?.base)
        assertTrue(checkNotNull(library.dao.upload("g")).awaitingConfirm())
      }
      if (case.has("remote")) server.publish("s2", "save" to files("a" to case.getString("remote")))
      local = mapOf("save" to files("a" to case.getString("after")))
      withLibrary { library ->
        val review = library.compare()
        if (lost == "/snapshots") assertEquals(server.creates.first().toString(), server.creates.last().toString())
        else assertEquals(2, server.calls.count { it == "POST /snapshots/new-1/complete" })
        assertEquals(case.getString("expect"), if (review.willConflict) "conflict" else "upload")
        if (review.willConflict) {
          assertThrows(ApiError::class.java) { library.send(review) }
          assertBase(if (lost == "/complete") "new-1" else "s1")
          assertEquals("s2", server.latest)
          assertEquals(1, server.conflicted.size)
        } else {
          library.send(review)
          assertBase("new-1")
          assertEquals(local, server.snapshots[server.latest])
        }
        assertEquals(2, server.creates.map { it.getString("operationId") }.distinct().size)
        assertFalse(checkNotNull(library.dao.upload("g")).awaitingConfirm())
      }
    }
  }

  // cfg.sav 在 v2 被排除，遠端與本機內容不同。
  private fun Library.startWithExcludedDifference() {
    server.configVersion = 2
    target("save", excludes = listOf("cfg.sav"))
    server.publish("s1", "save" to files("a.sav" to "a1", "cfg.sav" to "remote"))
    local = mapOf("save" to files("a.sav" to "a2", "cfg.sav" to "mine"))
    start(base = "s1", confirmed = 2)
  }

  // 與重新開啟 app 相同：先更新遊戲清單，快取已是新設定，之後才重送舊請求。
  private fun Library.widenThenReopen() {
    server.configVersion = 3
    server.targets.getValue("save").excludes = emptyList()
    refreshGames()
    assertEquals(3, dao.games().single().configVersion)
    reconcilePendingUpload("g")
  }

  private fun Library.assertWidenedFileIsProtected() {
    assertEquals(2, confirmedConfigVersion("g"))
    needs(Attention.CONFIG, compare(settleConfig = false))
    val review = compare()
    assertEquals(setOf("save"), review.remoteChanges)
    assertTrue(review.willConflict)
    assertEquals(2, confirmedConfigVersion("g"))
  }

  @Test
  fun lostCompleteFromOldConfigDoesNotConfirmTheWidenedOne() {
    withLibrary { library ->
      library.startWithExcludedDifference()
      val review = library.compare()
      assertFalse(review.configChanged)
      server.lose = "/complete"
      assertThrows(IOException::class.java) { library.send(review) }
      assertEquals("new-1", library.dao.upload("g")?.pendingSnapshot)

      library.widenThenReopen()
      assertEquals(UploadState("g", base = "new-1"), library.dao.upload("g"))
      assertEquals("remote".sha256(), server.snapshots.getValue("new-1").getValue("save")["cfg.sav"])
      library.assertWidenedFileIsProtected()
    }
  }

  @Test
  fun lostUnchangedCreateFromOldConfigDoesNotConfirmTheWidenedOne() {
    withLibrary { library ->
      library.startWithExcludedDifference()
      server.publish("s2", "save" to files("a.sav" to "a2", "cfg.sav" to "remote"))
      server.lose = "/snapshots"
      assertThrows(IOException::class.java) { library.send(library.compare()) }
      assertNotNull(library.dao.upload("g")?.pendingCreateDigest)

      library.widenThenReopen()
      assertEquals(UploadState("g", base = "s2"), library.dao.upload("g"))
      assertEquals(listOf(2, 2), server.creates.map { it.getInt("configVersion") })
      assertEquals(1, server.creates.map { it.getString("operationId") }.toSet().size)
      library.assertWidenedFileIsProtected()
    }
  }

  // 設定剛變成 v2，cfg.sav 在兩邊的內容不同，只能下載或保留兩版。
  private fun Library.startWithUnsettledDifference() {
    server.configVersion = 2
    target("save")
    server.publish("s1", "save" to files("a.sav" to "a1", "cfg.sav" to "remote"))
    local = mapOf("save" to files("a.sav" to "a1", "cfg.sav" to "mine"))
    start(base = "s1", confirmed = 1)
  }

  private fun Library.resolve(choice: Resolution) {
    val id = server.conflicted.last()
    val submitted = Version(id, "phone", TIME, TIME, 2, "conflicted")
    val latest = versionOf(server.snapshot(checkNotNull(server.latest)))
    Conflicts(this, server).resolve(Conflict("c-$id", "g", true, false, submitted, latest, listOf("save")), choice)
  }

  @Test
  fun editingAfterAdoptingLocalIsAPlainUpload() {
    withLibrary { library ->
      library.startWithUnsettledDifference()
      assertThrows(ApiError::class.java) { library.send(library.compare()) }
      library.resolve(Resolution.SUBMITTED)
      assertEquals(2, library.confirmedConfigVersion("g"))
      assertEquals(UploadState("g", base = "kept-new-1"), library.dao.upload("g"))

      // 解決後沒有先比對就繼續玩，手動與背景都不可再當成設定變更。
      local = mapOf("save" to files("a.sav" to "a2", "cfg.sav" to "mine"))
      assertEquals(AutoStep.UPLOAD, autoStep(library.compare(settleConfig = false)))
      val review = library.compare()
      assertFalse(review.configChanged || review.willConflict)
      library.send(review)
      assertBase("kept-new-1")
      assertEquals(listOf("new-1"), server.conflicted)
      assertEquals(local, server.snapshots.getValue(checkNotNull(server.latest)))
    }
  }

  @Test
  fun adoptingRemoteDoesNotConfirmConfigBeforeItIsApplied() {
    withLibrary { library ->
      library.startWithUnsettledDifference()
      assertThrows(ApiError::class.java) { library.send(library.compare()) }
      library.resolve(Resolution.LATEST)
      assertEquals(1, library.confirmedConfigVersion("g"))
      assertEquals(UploadState("g", base = "s1"), library.dao.upload("g"))
    }
  }

  @Test
  fun adoptingAPartiallyCoveringSubmissionDoesNotConfirmConfig() {
    withLibrary { library ->
      library.startWithUnsettledDifference()
      assertThrows(ApiError::class.java) { library.send(library.compare()) }
      // 提交後才綁定的目標不在該版本內。
      target("extra", linked = false)
      library.refreshGame("g")
      library.resolve(Resolution.SUBMITTED)
      assertEquals(1, library.confirmedConfigVersion("g"))
      assertEquals(UploadState("g", base = "s1"), library.dao.upload("g"))
    }
  }

  @Test
  fun adoptingAnOldSubmissionDoesNotConfirmTheNewerConfig() {
    withLibrary { library ->
      library.startWithUnsettledDifference()
      val review = library.compare()
      server.lose = "/complete"
      assertThrows(IOException::class.java) { library.send(review) }

      server.configVersion = 3
      library.refreshGames()
      library.reconcilePendingUpload("g")
      assertEquals(1, library.confirmedConfigVersion("g"))
      library.resolve(Resolution.SUBMITTED)
      assertEquals(2, library.confirmedConfigVersion("g"))

      local = mapOf("save" to files("a.sav" to "a2", "cfg.sav" to "mine"))
      needs(Attention.CONFIG, library.compare(settleConfig = false))
      assertTrue(library.compare().willConflict)
    }
  }

  @Test
  fun adoptingABackgroundSubmissionDoesNotConfirmConfig() {
    withLibrary { library ->
      library.startWithUnsettledDifference()
      // 先前的手動提交只對應它自己的版本。
      library.rememberSubmission("g", "earlier", 2)
      assertThrows(ApiError::class.java) { library.send(library.compare(settleConfig = false), settleConfig = false) }
      library.resolve(Resolution.SUBMITTED)
      assertEquals("kept-new-1", library.dao.upload("g")?.base)
      assertEquals(1, library.confirmedConfigVersion("g"))
    }
  }

  @Test
  fun keepingBothVersionsReallyCreatesAConflict() {
    withLibrary { library ->
      library.startWithUnsettledDifference()

      val review = library.compare()
      assertTrue(review.configChanged && review.willConflict)
      assertEquals(listOf("save/cfg.sav"), review.changedPaths)
      val error = assertThrows(ApiError::class.java) { library.send(review) }
      assertEquals("snapshot_conflict", error.code)
      // 原基準就是最新版，照送會被伺服器直接接受。
      assertBase(null)
      assertEquals("s1", server.latest)
      assertEquals(listOf("new-1"), server.conflicted)
      assertEquals(UploadState("g", base = "s1"), library.dao.upload("g"))
      assertEquals(1, library.confirmedConfigVersion("g"))
    }
  }

  @Test
  fun olderBaseIsKeptWhenBothSidesChanged() {
    withLibrary { library ->
      target("save")
      server.publish("s1", "save" to files("a.sav" to "a1"))
      server.publish("s2", "save" to files("a.sav" to "a2"))
      local = mapOf("save" to files("a.sav" to "a3"))
      library.start(base = "s1", confirmed = 1)

      assertThrows(ApiError::class.java) { library.send(library.compare()) }
      assertBase("s1")
      assertEquals("s2", server.latest)
    }
  }

  private fun addingATargetIsAPlainUpload(vararg remoteExtra: Pair<String, Map<String, String>>) {
    withLibrary { library ->
      server.configVersion = 2
      target("save")
      target("extra", linked = false)
      server.publish("s1", "save" to files("a.sav" to "a1"), *remoteExtra)
      local = mapOf("save" to files("a.sav" to "a1"), "extra" to files("x.sav" to "x1"))
      library.start(base = "s1", confirmed = 1)

      needs(Attention.FIRST_LINK, library.compare(settleConfig = false))
      val review = library.compare()
      assertTrue(review.configChanged)
      assertEquals(emptySet<String>(), review.remoteChanges + review.first + review.downloadKeys)
      library.send(review)
      assertBase("s1")
      assertEquals(local, server.snapshots.getValue("new-1"))
      assertEquals(2, library.confirmedConfigVersion("g"))
    }
  }

  @Test
  fun newTargetMissingFromRemoteIsNotARemoteChange() = addingATargetIsAPlainUpload()

  @Test
  fun newTargetEmptyOnRemoteIsNotARemoteChange() = addingATargetIsAPlainUpload("extra" to emptyMap())

  @Test
  fun firstLinkUsesTheLatestVersionWhenLocalIsChosen() {
    withLibrary { library ->
      server.configVersion = 2
      target("save")
      target("extra", linked = false)
      server.publish("s1", "save" to files("a.sav" to "a1"))
      server.publish("s2", "save" to files("a.sav" to "a1"), "extra" to files("x.sav" to "x0"))
      local = mapOf("save" to files("a.sav" to "a1"), "extra" to files("x.sav" to "x1"))
      library.start(base = "s1", confirmed = 1)

      val review = library.compare()
      assertEquals(setOf("extra"), review.first)
      assertEquals(emptySet<String>(), review.remoteChanges)
      assertFalse(review.willConflict)
      library.send(review)
      assertBase("s2")
      assertTrue("PUT /sync-targets/t-extra/binding" in server.calls)
      assertEquals(local, server.snapshots.getValue("new-1"))
      assertEquals(UploadState("g", base = "new-1"), library.dao.upload("g"))
    }
  }

  @Test
  fun firstLinkMixedWithAnUnconfirmedTargetKeepsBothProtected() {
    withLibrary { library ->
      server.configVersion = 2
      target("save")
      target("extra", linked = false)
      server.publish(
        "s1", "save" to files("a.sav" to "a1", "cfg.sav" to "remote"), "extra" to files("x.sav" to "x0")
      )
      local = mapOf("save" to files("a.sav" to "a1", "cfg.sav" to "mine"), "extra" to files("x.sav" to "x1"))
      library.start(base = "s1", confirmed = 1)

      val review = library.compare()
      assertEquals(setOf("extra"), review.first)
      assertEquals(setOf("save"), review.remoteChanges)
      // 採用遠端只處理首次連結的目標，不可順帶推進基準或確認設定。
      val plan = planRestore(review.scan, Source.LATEST, server.snapshot("s1"), review)
      assertEquals(listOf("extra"), plan.selected.map { it.target.key })
      assertFalse(plan.advanceBase)
      // 採用本機時，另一個目標的遠端內容仍須以衝突保留。
      assertThrows(ApiError::class.java) { library.send(review) }
      assertBase(null)
      assertEquals("s1", server.latest)
      assertEquals(1, library.confirmedConfigVersion("g"))
    }
  }

  @Test
  fun configChangeWithoutALatestVersionCanStillUpload() {
    withLibrary { library ->
      server.configVersion = 2
      target("save")
      local = mapOf("save" to files("a.sav" to "a1"))
      library.start(base = "gone", confirmed = 1)

      needs(Attention.PROTECTED, library.compare(settleConfig = false))
      val review = library.compare()
      assertNull(review.latest)
      assertFalse(canPreviewRemote(review))
      assertEquals(emptySet<String>(), review.downloadKeys)
      library.send(review)
      assertBase(null)
      assertEquals("new-1", server.latest)
    }
  }

  @Test
  fun filesUnknownToRemoteDoNotForceAConflictButStopBackground() {
    withLibrary { library ->
      server.configVersion = 2
      target("save")
      server.publish("s1", "save" to files("a.sav" to "a1"))
      local = mapOf("save" to files("a.sav" to "a1", "b.sav" to "b1"))
      library.start(base = "s1", confirmed = 1)

      needs(Attention.CONFIG, library.compare(settleConfig = false))
      val review = library.compare()
      assertFalse(review.willConflict)
      library.send(review)
      assertBase("s1")
      assertEquals(local, server.snapshots.getValue("new-1"))
    }
  }

  @Test
  fun backgroundAdvancesTheBaseWithoutConfirmingConfig() {
    withLibrary { library ->
      server.configVersion = 2
      target("save")
      server.publish("s1", "save" to files("a.sav" to "a1"))
      server.publish("s2", "save" to files("a.sav" to "a2"))
      local = mapOf("save" to files("a.sav" to "a2"))
      library.start(base = "s1", confirmed = 1)

      val review = library.compare(settleConfig = false)
      assertEquals(AutoStep.UPLOAD, autoStep(review))
      library.send(review, settleConfig = false)
      assertEquals("s2", library.dao.upload("g")?.base)
      assertEquals(1, library.confirmedConfigVersion("g"))
      library.compare()
      assertEquals(2, library.confirmedConfigVersion("g"))
    }
  }

  @Test
  fun softDeletedGameKeepsPendingUntilRestored() {
    withLibrary { library ->
      library.startWithExcludedDifference()
      server.lose = "/complete"
      assertThrows(IOException::class.java) { library.send(library.compare()) }
      val pending = library.dao.upload("g")

      server.deleted = true
      assertEquals(404, assertThrows(ApiError::class.java) { library.reconcilePendingUpload("g") }.status)
      assertEquals(pending, library.dao.upload("g"))

      server.deleted = false
      library.reconcilePendingUpload("g")
      assertEquals(UploadState("g", base = "new-1"), library.dao.upload("g"))
    }
  }

  @Test
  fun missingSnapshotOfALiveGameClearsPendingButKeepsBase() {
    withLibrary { library ->
      target("save")
      server.publish("s1", "save" to files("a" to "old"))
      library.dao.saveUpload(UploadState("g", base = "s1", pendingSnapshot = "purged"))
      library.reconcilePendingUpload("g")
      assertEquals(UploadState("g", base = "s1"), library.dao.upload("g"))
    }
  }

  @Test
  fun missingExcludedBlobAbandonsTheVersionAndKeepsBase() {
    withLibrary { library ->
      library.startWithExcludedDifference()
      server.missing = listOf("remote".sha256())
      assertThrows(IllegalStateException::class.java) { library.send(library.compare()) }
      assertTrue("POST /snapshots/new-1/fail" in server.calls)
      assertEquals("s1", server.latest)
      assertEquals(UploadState("g", base = "s1"), library.dao.upload("g"))
    }
  }

  @Test
  fun confirmedConfigIsSeparatedByAccount() {
    withLibrary { it.confirmConfig("g", 3) }
    withLibrary(account.copy(userId = "u2")) { assertNull(it.confirmedConfigVersion("g")) }
    withLibrary { assertEquals(3, it.confirmedConfigVersion("g")) }
  }

  @Test
  fun rememberedSubmissionIsSeparatedByAccount() {
    withLibrary { it.rememberSubmission("g", "new-1", 2) }
    withLibrary(account.copy(userId = "u2")) {
      it.confirmSubmission("g", "new-1")
      assertNull(it.confirmedConfigVersion("g"))
    }
    withLibrary {
      it.confirmSubmission("g", "new-1")
      assertEquals(2, it.confirmedConfigVersion("g"))
    }
  }
}
