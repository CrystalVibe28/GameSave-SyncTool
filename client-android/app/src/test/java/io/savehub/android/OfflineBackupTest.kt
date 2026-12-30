package io.savehub.android

import android.app.Application
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.time.Instant
import java.util.UUID
import java.util.concurrent.Callable
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors
import java.util.zip.ZipEntry
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream

internal val OFFLINE_GAME = Game("g1", "測試 RPG", 1, 0, "v2", "desktop", "2026-01-02T00:00:00Z", 1)

// Library 與正式環境一樣禁止在主執行緒存取 Room。
internal fun <T> onLibrary(app: Application, account: Account, api: Api = Api(SessionStore(app)), work: (Library) -> T): T {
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

internal fun backupDirectory(library: Library, gameId: String, id: String) =
  File(library.gameDirectory(gameId), "backups/$id")

// 與 Backups.save 相同的格式，包含不可匯出的本機位置。
internal fun seedBackup(
  library: Library, files: Map<String, String>, gameId: String = "g1", id: String = UUID.randomUUID().toString(),
  created: Long = 1_760_000_000_123, pinned: Boolean = false, note: String? = null, register: Boolean = true,
  change: JSONObject = JSONObject().put("rootPath", "Secret/Location").put("rootId", "primary:Secret/Location").put("path", "a.sav")
): Backup {
  val dir = backupDirectory(library, gameId, id).apply { check(mkdirs()) }
  val entries = JSONArray()
  for (text in files.values.toSet()) File(dir, text.sha256()).writeText(text)
  for ((path, text) in files) {
    val key = if (path == ".") "config" else "save"
    entries.put(JSONObject().put("hash", text.sha256()).put("size", text.toByteArray().size.toLong())
      .put("path", path).put("targetKey", key).put("modifiedAt", "2026-01-01T00:00:00Z"))
  }
  val manifest = JSONObject().put("id", id).put("gameId", gameId).put("deviceName", "本機備份")
    .put("completedAt", Instant.ofEpochMilli(created).toString()).put("latestFileModifiedAt", "2026-01-01T00:00:00Z")
    .put("status", "completed").put("fileCount", entries.length()).put("targetKeys", JSONArray(listOf("save", "config")))
    .put("targetIds", JSONObject().put("save", "t1").put("config", "t2"))
    .put("manifest", JSONObject().put("entries", entries)).put("changes", JSONArray().put(change))
  if (note != null) manifest.put("note", note)
  val text = manifest.toString()
  File(dir, "manifest.json").writeText(text)
  return Backup(id, gameId, created, entries.length(), text.sha256(), pinned)
    .also { if (register) library.dao.saveBackup(it) }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class OfflineBackupTest {
  private val app: Application = RuntimeEnvironment.getApplication()
  private val source = Account("https://save.example.com", "tester", "u1", "d1")
  private val clean = source.copy(deviceId = "clean")
  private val staging = File(app.cacheDir, "offline-test")

  @Before
  fun setUp() {
    staging.deleteRecursively()
    onLibrary(app, clean) { it.dao.saveGames(listOf(OFFLINE_GAME)) }
  }

  @After
  fun tearDown() {
    staging.deleteRecursively()
  }

  private fun export(vararg files: Map<String, String>): ByteArray = onLibrary(app, source) { library ->
    library.dao.saveGames(listOf(OFFLINE_GAME))
    val rows = files.mapIndexed { index, it ->
      seedBackup(library, it, created = 1_760_000_000_123 + index, pinned = index == 0, note = "打王前\n第 $index 份")
    }
    zip(library, rows)
  }

  private fun zip(library: Library, rows: List<Backup>) = ByteArrayOutputStream().also {
    val offline = OfflineBackups(library)
    offline.export(offline.load(rows), it)
  }.toByteArray()

  private fun <T> import(bytes: ByteArray, limits: OfflineLimits = OfflineLimits(), work: (Library, OfflineBackups, StagedImport) -> T): T =
    onLibrary(app, clean) { library ->
      val offline = OfflineBackups(library, limits = limits)
      work(library, offline, offline.stage(ByteArrayInputStream(bytes), staging))
    }

  private fun entries(bytes: ByteArray): MutableMap<String, ByteArray> {
    val found = linkedMapOf<String, ByteArray>()
    ZipInputStream(ByteArrayInputStream(bytes)).use { zip ->
      while (true) found[(zip.nextEntry ?: break).name] = zip.readBytes()
    }
    return found
  }

  private fun pack(entries: Map<String, ByteArray>, level: Int = 0): ByteArray = ByteArrayOutputStream().also { output ->
    ZipOutputStream(output).use { zip ->
      zip.setLevel(level)
      for ((name, bytes) in entries) {
        zip.putNextEntry(ZipEntry(name))
        zip.write(bytes)
      }
    }
  }.toByteArray()

  private fun edited(bytes: ByteArray, edit: (JSONObject) -> Unit): ByteArray {
    val entries = entries(bytes)
    val manifest = JSONObject(entries.getValue("manifest.json").toString(Charsets.UTF_8))
    edit(manifest)
    entries["manifest.json"] = manifest.toString().toByteArray()
    return pack(entries)
  }

  private fun JSONObject.backup(index: Int = 0) = getJSONArray("backups").getJSONObject(index)
  private fun JSONObject.file(index: Int = 0) = backup().getJSONArray("files").getJSONObject(index)

  private fun assertNothingImported(existing: List<Backup> = emptyList()) = onLibrary(app, clean) { library ->
    assertEquals(existing, library.dao.allBackups())
    val kept = File(library.gameDirectory("g1"), "backups").list().orEmpty().toSet()
    assertEquals(existing.map { it.id }.toSet(), kept)
  }

  private fun assertRejected(bytes: ByteArray, reason: String, limits: OfflineLimits = OfflineLimits()) {
    val error = assertThrows(Exception::class.java) { import(bytes, limits) { _, offline, staged -> offline.import(staged) } }
    assertTrue("${error.message} 應包含「$reason」", error.message.orEmpty().contains(reason))
    assertTrue("失敗後不可留下暫存", staging.list().isNullOrEmpty())
    assertNothingImported()
  }

  @Test
  fun missingIndexNeverAuthorizesReplacingAnExistingDirectory() {
    val bytes = export(mapOf("a.sav" to "one"))
    import(bytes) { library, offline, staged ->
      val backup = staged.items.single().backup
      val dir = offline.directory(backup.gameId, backup.id)
      dir.mkdirs()
      val slot = File(dir, "slot")
      slot.writeText("only")
      assertEquals(0, offline.import(staged))
      assertEquals("only", slot.readText())
      assertTrue(library.dao.allBackups().isEmpty())
    }
  }

  @Test
  fun sameLengthCorruptionDoesNotCountAsADuplicate() {
    val bytes = export(mapOf("a.sav" to "one"))
    import(bytes) { _, offline, staged ->
      val backup = staged.items.single().backup
      offline.import(staged)
      File(offline.directory(backup.gameId, backup.id), "one".sha256()).writeText("bad")
    }
    import(bytes) { _, _, staged -> assertEquals(ImportStatus.BLOCKED, staged.items.single().status) }
  }

  @Test
  fun roundTripKeepsContentPinAndNoteWithoutTouchingSyncState() {
    val bytes = export(mapOf("slot/一.sav" to "one", "slot/二.sav" to "one", "." to "config"), mapOf("a.sav" to ""))
    val text = entries(bytes).getValue("manifest.json").toString(Charsets.UTF_8)
    for (secret in listOf("Secret", "rootId", "content://", "save.example.com", "tester", "changes", "deviceId")) {
      assertFalse("ZIP 不可包含 $secret", text.contains(secret))
    }
    val games = onLibrary(app, clean) { it.dao.games() }
    import(bytes) { library, offline, staged ->
      assertEquals(listOf(ImportStatus.NEW, ImportStatus.NEW), staged.items.map { it.status })
      assertEquals(2, offline.import(staged))
      assertTrue(staging.list().isNullOrEmpty())
      val (second, first) = library.dao.backups("g1")
      assertEquals(listOf(true, false), listOf(first.pinned, second.pinned))
      val (restored) = offline.load(listOf(first))
      assertEquals("打王前\n第 0 份", restored.note)
      assertEquals(setOf("slot/一.sav", "slot/二.sav", "."), restored.files.map { it.path }.toSet())
      assertEquals("config", File(backupDirectory(library, "g1", first.id), "config".sha256()).readText())
      // 還原流程讀取的欄位必須齊全。
      val manifest = JSONObject(File(backupDirectory(library, "g1", first.id), "manifest.json").readText())
      assertEquals(first.id, versionOf(manifest).id)
      assertEquals("t1", manifest.getJSONObject("targetIds").getString("save"))
      assertEquals(3, manifest.manifestFor("g1").values.sumOf { it.size })
      assertEquals(games, library.dao.games())
      assertTrue(library.dao.bindings().isEmpty())
      assertEquals(null, library.dao.upload("g1"))
      assertEquals(null, library.root)
    }
  }

  @Test
  fun importingAgainSkipsExistingBackups() {
    val bytes = export(mapOf("a.sav" to "one"))
    import(bytes) { _, offline, staged -> offline.import(staged) }
    val before = onLibrary(app, clean) { it.dao.allBackups() }
    import(bytes) { library, offline, staged ->
      assertEquals(ImportStatus.DUPLICATE, staged.items.single().status)
      assertEquals(0, offline.import(staged))
      assertEquals(before, library.dao.allBackups())
    }
  }

  @Test
  fun sameIdWithDifferentContentAndUnknownGamesAreNotImported() {
    val bytes = export(mapOf("a.sav" to "one"), mapOf("a.sav" to "two"))
    val id = JSONObject(entries(bytes).getValue("manifest.json").toString(Charsets.UTF_8)).backup().getString("id")
    val existing = onLibrary(app, clean) { seedBackup(it, mapOf("a.sav" to "mine"), id = id) }
    val mixed = edited(bytes) { it.backup(1).put("gameId", "other") }.let { zip ->
      pack(entries(zip).mapKeys { (name, _) ->
        val second = JSONObject(entries(zip).getValue("manifest.json").toString(Charsets.UTF_8)).backup(1).getString("id")
        name.replace("games/g1/$second/", "games/other/$second/")
      })
    }
    import(mixed) { _, offline, staged ->
      assertEquals(listOf(ImportStatus.BLOCKED, ImportStatus.UNKNOWN_GAME), staged.items.map { it.status })
      assertEquals(0, offline.import(staged))
    }
    assertNothingImported(listOf(existing))
  }

  @Test
  fun rejectsDamagedOrIncompleteArchives() {
    val bytes = export(mapOf("a.sav" to "first content"), mapOf("b.sav" to "second content"))
    assertRejected(bytes.copyOf(bytes.size - 30), "不完整")
    assertRejected("not a zip".toByteArray(), "不完整")
    val entries = entries(bytes)
    val data = entries.keys.last()
    // 第一份正確、第二份損毀時也必須整批不登記。
    assertRejected(pack(entries + (data to "SECOND CONTENT".toByteArray())), "SHA-256")
    assertRejected(pack(entries + (data to "second".toByteArray())), "大小")
    assertRejected(pack(entries - data), "項目")
    assertRejected(pack(entries + ("games/extra" to ByteArray(1))), "項目")
    assertRejected(pack(entries - "manifest.json"), "manifest.json")
    assertRejected(edited(bytes) { it.put("formatVersion", 2) }, "格式版本")
    assertRejected(edited(bytes) { it.backup().remove("pinned") }, "manifest.json")
  }

  @Test
  fun rejectsUnsafePathsLinksAndCollisions() {
    val bytes = export(mapOf("a.sav" to "one", "b.sav" to "two"))
    for (path in listOf("../evil", "/abs", "a//b", "a\\b", "CON", "x/.savehub/y", "bad\u0000")) {
      assertRejected(edited(bytes) { it.file().put("path", path) }, "路徑")
    }
    assertRejected(edited(bytes) { it.file().put("path", "B.sav") }, "大小寫")
    assertRejected(edited(bytes) { it.file().put("path", "b.sav/child") }, "大小寫")
    assertRejected(edited(bytes) { it.file().put("path", ".") }, "單檔")
    assertRejected(edited(bytes) { it.backup().put("id", "../../x") }, "識別碼")
    assertRejected(edited(bytes) { it.getJSONArray("backups").put(it.backup()) }, "重複")
    // 中央目錄：0x2014b50 簽章後第 4 位元組起為建立系統，第 38 位元組起為外部屬性。
    val start = bytes.indexOfDirectory()
    val link = bytes.copyOf().also {
      it[start + 5] = 3
      it[start + 41] = 0xA1.toByte()
    }
    assertRejected(link, "連結")
    assertRejected(bytes.copyOf().also { it[start + 8] = (it[start + 8].toInt() or 1).toByte() }, "加密")
    // 把第二個檔案項目改名成第一個，造成重複項目。
    val name = "dir-save/b.sav".toByteArray()
    val duplicated = bytes.copyOf()
    for (at in start until duplicated.size - name.size) {
      if (name.indices.all { duplicated[at + it] == name[it] }) duplicated[at + 9] = 'a'.code.toByte()
    }
    assertRejected(duplicated, "重複")
  }

  private fun ByteArray.indexOfDirectory(): Int = (0 until size - 4).first {
    this[it] == 0x50.toByte() && this[it + 1] == 0x4b.toByte() && this[it + 2] == 1.toByte() && this[it + 3] == 2.toByte()
  }

  @Test
  fun enforcesLimitsOnImportAndSuggestsBatchesOnExport() {
    val files = mapOf("a.sav" to "x".repeat(1000), "b.sav" to "y".repeat(1000))
    val bytes = export(files)
    for (limits in listOf(OfflineLimits(maxFiles = 1), OfflineLimits(maxFileBytes = 999), OfflineLimits(maxTotalBytes = 1999))) {
      assertRejected(bytes, "上限", limits)
      onLibrary(app, source) { library ->
        val error = assertThrows(Exception::class.java) {
          OfflineBackups(library, limits = limits).load(library.dao.allBackups())
        }
        assertTrue(error.message.orEmpty().contains("分批"))
      }
    }
    assertEquals(OfflineLimits(100_000, 32L shl 30, 8L shl 30, 200), OfflineLimits())
    val zeros = entries(export(mapOf("zero.sav" to "0".repeat(1_000_000))))
    assertRejected(pack(zeros, level = 9), "壓縮比")
  }

  @Test
  fun rejectsEvenOneByteOverTheCompressionRatioLimit() {
    // 這兩份測試內容在相同壓縮設定下都是 22 個位元組。
    fun packed(size: Int): ByteArray {
      val bytes = pack(entries(export(mapOf("zero.sav" to "0".repeat(size)))), level = 9)
      ZipInputStream(ByteArrayInputStream(bytes)).use { input ->
        while (true) {
          val entry = input.nextEntry ?: error("缺少測試存檔")
          input.readBytes()
          if (entry.name != "manifest.json") {
            assertEquals(22L, entry.compressedSize)
            return bytes
          }
        }
      }
    }
    assertRejected(packed(4401), "壓縮比")
    import(packed(4400)) { _, offline, staged -> assertEquals(1, offline.import(staged)) }
  }

  @Test
  fun highlyCompressibleSavesStayImportable() {
    val bytes = export(mapOf("zero.sav" to "0".repeat(1_000_000)))
    import(bytes) { _, offline, staged -> assertEquals(1, offline.import(staged)) }
  }

  @Test
  fun supportsMoreEntriesThanTheClassicZipDirectory() {
    val bytes = export((0 until 66_000).associate { "d${it / 1000}/$it.sav" to "same" })
    import(bytes) { library, offline, staged ->
      assertEquals(1, offline.import(staged))
      assertEquals(66_000, library.dao.allBackups().single().files)
    }
  }

  @Test
  fun insufficientSpaceStopsBeforeWriting() {
    val bytes = export(mapOf("a.sav" to "one"))
    onLibrary(app, clean) { library ->
      val staged = OfflineBackups(library).stage(ByteArrayInputStream(bytes), staging)
      val error = assertThrows(Exception::class.java) { OfflineBackups(library, space = { 10 }).import(staged) }
      assertTrue(error.message.orEmpty().contains("空間"))
    }
    assertNothingImported()
  }

  @Test
  fun cancellingKeepsExistingDataAndRegistersNothing() {
    val bytes = export(mapOf("a.sav" to "one"), mapOf("b.sav" to "two"))
    val existing = onLibrary(app, clean) { seedBackup(it, mapOf("mine.sav" to "mine")) }
    onLibrary(app, clean) { library ->
      val staged = OfflineBackups(library).stage(ByteArrayInputStream(bytes), staging)
      // 第一份解壓後才取消。
      var checks = 0
      val transfer = Transfer("匯入", stopped = { ++checks > 3 })
      assertThrows(TransferCancelled::class.java) { OfflineBackups(library, transfer).import(staged) }
    }
    assertNothingImported(listOf(existing))
    onLibrary(app, source) { library ->
      val transfer = Transfer("匯出").apply { cancel() }
      val offline = OfflineBackups(library, transfer)
      assertThrows(TransferCancelled::class.java) {
        offline.export(offline.load(library.dao.allBackups()), ByteArrayOutputStream())
      }
    }
  }

  @Test
  fun damagedLocalBackupIsNeverExportedAsValid() {
    onLibrary(app, source) { library ->
      val row = seedBackup(library, mapOf("a.sav" to "one"))
      File(backupDirectory(library, "g1", row.id), "one".sha256()).writeText("0ne")
      assertThrows(IllegalStateException::class.java) { zip(library, listOf(row)) }
      File(backupDirectory(library, "g1", row.id), "manifest.json").appendText(" ")
      assertThrows(IllegalStateException::class.java) { zip(library, listOf(row)) }
    }
  }

  @Test
  fun importIsBlockedWhileARestoreNeedsRecoveryOrTheAccountChanged() {
    val bytes = export(mapOf("a.sav" to "one"))
    import(bytes) { library, offline, staged ->
      library.dao.begin(RestoreJob(gameId = "g1", backupId = "b", root = "content://root", digest = "d"))
      assertThrows(IllegalStateException::class.java) { offline.import(staged) }
      library.dao.end("b")
      val other = StagedImport("other-scope", staged.file, staged.items)
      assertThrows(IllegalStateException::class.java) { offline.import(other) }
    }
    assertNothingImported()
  }
}
