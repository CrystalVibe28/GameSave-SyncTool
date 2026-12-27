package io.savehub.android

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.ByteArrayOutputStream
import java.io.File
import java.security.MessageDigest
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

class VersionExportNotesTest {
  @get:Rule
  val tempFolder = TemporaryFolder()

  private val gameId = "11111111-1111-1111-1111-111111111111"
  private val snapshotId = "22222222-2222-2222-2222-222222222222"
  private val deviceId = "33333333-3333-3333-3333-333333333333"

  private fun sha256Hex(bytes: ByteArray): String =
    MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { (it.toInt() and 0xFF).toString(16).padStart(2, '0') }

  private fun assertThrowsMessage(
    expectedType: Class<out Throwable>,
    expectedSnippet: String? = null,
    block: () -> Unit
  ) {
    try {
      block()
    } catch (t: Throwable) {
      assertTrue(
        "Expected ${expectedType.simpleName} but got ${t.javaClass.simpleName}: ${t.message}",
        expectedType.isInstance(t)
      )
      if (expectedSnippet != null) {
        assertTrue(
          "Expected message containing '$expectedSnippet', got '${t.message}'",
          t.message?.contains(expectedSnippet) == true
        )
      }
      return
    }
    throw AssertionError("Expected ${expectedType.simpleName} to be thrown")
  }

  private fun snapshotJson(
    status: String = "completed",
    fileCount: Int = 0,
    totalBytes: Long = 0L,
    note: Any? = "",
    includeNote: Boolean = true
  ): JSONObject = JSONObject().apply {
    put("id", snapshotId)
    put("gameId", gameId)
    put("deviceId", deviceId)
    put("deviceName", "Pixel 9")
    put("status", status)
    put("pinned", false)
    put("fileCount", fileCount)
    put("totalBytes", totalBytes)
    put("latestFileModifiedAt", "2026-12-27T10:00:00Z")
    put("createdAt", "2026-12-27T10:00:00Z")
    put("completedAt", "2026-12-27T10:01:00Z")
    put("purgeAt", JSONObject.NULL)
    if (includeNote) put("note", note ?: JSONObject.NULL)
  }

  private data class TestFileSpec(
    val archivePath: String,
    val targetKey: String,
    val path: String,
    val content: ByteArray,
    val manifestHash: String? = null,
    val manifestSize: Long? = null
  )

  private fun buildManifestJson(
    formatVersion: Any? = 1,
    status: String = "completed",
    targetKeys: List<String>,
    files: List<TestFileSpec>,
    note: String = "通關前存檔",
    overrideFileCount: Int? = null,
    overrideTotalBytes: Long? = null,
    extraUnknownField: Boolean = false
  ): ByteArray {
    val fileArray = JSONArray()
    var total = 0L
    for (f in files) {
      val size = f.manifestSize ?: f.content.size.toLong()
      val hash = f.manifestHash ?: sha256Hex(f.content)
      total += size
      fileArray.put(
        JSONObject()
          .put("archivePath", f.archivePath)
          .put("targetKey", f.targetKey)
          .put("path", f.path)
          .put("hash", hash)
          .put("size", size)
          .put("modifiedAt", "2026-12-27T10:00:00Z")
      )
    }
    val root = JSONObject()
      .put("exportedAt", "2026-12-27T12:00:00Z")
      .put("game", JSONObject().put("id", gameId).put("name", "RPG Demo"))
      .put(
        "snapshot",
        snapshotJson(
          status = status,
          fileCount = overrideFileCount ?: files.size,
          totalBytes = overrideTotalBytes ?: total,
          note = note
        )
      )
      .put("targetKeys", JSONArray(targetKeys))
      .put("files", fileArray)
    if (formatVersion != null) root.put("formatVersion", formatVersion)
    if (extraUnknownField) root.put("futureMetadata", JSONObject().put("hint", "ignore-me"))
    return root.toString().toByteArray(Charsets.UTF_8)
  }

  private fun writeZipFile(name: String, entries: List<Pair<String, ByteArray>>): File {
    val file = tempFolder.newFile(name)
    ZipOutputStream(file.outputStream()).use { zos ->
      for ((entryName, data) in entries) {
        zos.putNextEntry(ZipEntry(entryName))
        zos.write(data)
        zos.closeEntry()
      }
    }
    return file
  }

  // ── 備註解析、碼點限制與錯誤相容 ──

  @Test
  fun parseNoteFallbackForOldServerMissingOrNull() {
    val missingNote = snapshotJson(includeNote = false)
    val nullNote = snapshotJson(note = null, includeNote = true)
    assertEquals("", versionOf(missingNote).note)
    assertEquals("", versionOf(nullNote).note)
    assertEquals("", parseSnapshotNote(missingNote))
    assertEquals("", parseSnapshotNote(nullNote))
  }

  @Test
  fun normalizeNoteTrimsUnicodeSpaceAndCountsCodePoints() {
    val exact500Emoji = "🎮".repeat(MAX_SNAPSHOT_NOTE_CODE_POINTS)
    assertEquals(1000, exact500Emoji.length)
    assertEquals(500, noteCodePointCount(" \u3000\u00A0\n$exact500Emoji\t\r\n "))
    assertEquals(exact500Emoji, normalizeSnapshotNote(" \u3000$exact500Emoji\n "))

    assertEquals("", normalizeSnapshotNote(" \t\r\n\u3000\u00A0 "))
    assertEquals("第一行\n第二行", normalizeSnapshotNote("  第一行\n第二行  "))

    val overLimit = "🎮".repeat(MAX_SNAPSHOT_NOTE_CODE_POINTS + 1)
    assertNotNull(validateNoteInput(overLimit))
    assertThrowsMessage(IllegalArgumentException::class.java, "500") {
      normalizeSnapshotNote(overLimit)
    }

    assertThrowsMessage(IllegalArgumentException::class.java, "無效字元") {
      normalizeSnapshotNote("hello\u0000world")
    }
    assertThrowsMessage(IllegalArgumentException::class.java, "無效字元") {
      normalizeSnapshotNote("bad\uD800surrogate")
    }
  }

  @Test
  fun explainNoteErrorsCoverOldServerArchivedAndState() {
    assertTrue(explainNoteApiError(ApiError(404, "not_found", "not found")).contains("升級伺服器"))
    assertTrue(explainNoteApiError(ApiError(404, "", "404")).contains("升級伺服器"))
    assertTrue(explainNoteApiError(ApiError(405, "", "Method Not Allowed")).contains("升級伺服器"))
    assertTrue(explainNoteApiError(ApiError(404, "snapshot_not_found", "missing")).contains("不存在"))
    assertTrue(explainNoteApiError(ApiError(409, "game_archived", "archived")).contains("封存"))
    assertTrue(explainNoteApiError(ApiError(409, "snapshot_not_completed", "pending")).contains("已完成"))
  }

  @Test
  fun parseUpdatedNoteSnapshotRejectsMismatchedServerResponse() {
    val ok = snapshotJson(note = "備註 A")
    assertEquals("備註 A", parseUpdatedNoteSnapshot(ok, gameId, snapshotId, "備註 A").note)

    assertThrowsMessage(IllegalStateException::class.java) {
      parseUpdatedNoteSnapshot(snapshotJson(note = "不同內容"), gameId, snapshotId, "備註 A")
    }
    assertThrowsMessage(IllegalStateException::class.java) {
      parseUpdatedNoteSnapshot(snapshotJson(includeNote = false), gameId, snapshotId, "")
    }
  }

  // ── ZIP 驗證、資源限制與救回衝突版範圍提示 ──

  @Test
  fun verifyValidExportWithDirSingleFileEmptyFileEmptyTargetAndUnknownFields() {
    val files = listOf(
      TestFileSpec("dir-save/slot1/a.sav", "save", "slot1/a.sav", "save-data".toByteArray()),
      TestFileSpec("dir-save/zero.sav", "save", "zero.sav", ByteArray(0)),
      TestFileSpec("file-con", "con", ".", "cfg=1".toByteArray())
    )
    val manifestBytes = buildManifestJson(
      targetKeys = listOf("con", "empty", "save"),
      files = files,
      extraUnknownField = true
    )
    val zip = writeZipFile(
      "valid.zip",
      listOf("manifest.json" to manifestBytes) + files.map { it.archivePath to it.content }
    )

    val verified = verifyExportZip(zip, gameId, snapshotId)
    assertEquals(1, verified.formatVersion)
    assertEquals(listOf("con", "empty", "save"), verified.targetKeys)
    assertEquals(3, verified.files.size)
    assertEquals("通關前存檔", verified.snapshot.note)
    assertEquals("save-data".length.toLong() + "cfg=1".length.toLong(), verified.totalUncompressedBytes)

    val scope = buildExportScopeSummary(verified, listOf("con", "empty", "save"))
    assertEquals(listOf("empty"), scope.emptyTargetKeys)
    assertTrue(scope.omittedTargetKeys.isEmpty())
    assertNull(scope.partialWarning)
  }

  @Test
  fun cancellingStopsVerificationInsteadOfReportingADamagedArchive() {
    val file = TestFileSpec("dir-save/a.sav", "save", "a.sav", "payload".toByteArray())
    val zip = writeZipFile(
      "cancel.zip",
      listOf(
        "manifest.json" to buildManifestJson(targetKeys = listOf("save"), files = listOf(file)),
        file.archivePath to file.content
      )
    )
    val transfer = Transfer("匯出", resumable = false)
    transfer.begin(100)
    assertThrowsMessage(TransferCancelled::class.java) {
      verifyExportZip(zip, gameId, snapshotId) {
        transfer.cancel()
        transfer.advance(it.toLong())
      }
    }
    assertEquals(file.content.size.toLong(), transfer.progress.value.done)
  }

  @Test
  fun rejectTruncatedZipWithoutCentralDirectory() {
    val files = listOf(TestFileSpec("dir-save/a.sav", "save", "a.sav", "payload".toByteArray()))
    val manifestBytes = buildManifestJson(targetKeys = listOf("save"), files = files)
    val fullZip = writeZipFile("full.zip", listOf("manifest.json" to manifestBytes, "dir-save/a.sav" to files[0].content))
    val truncated = tempFolder.newFile("truncated.zip")
    val raw = fullZip.readBytes()
    truncated.writeBytes(raw.copyOf(raw.size - 32))

    assertThrowsMessage(VersionActionException::class.java, "中央目錄") {
      verifyExportZip(truncated, gameId, snapshotId)
    }
  }

  @Test
  fun rejectUnsupportedOrInvalidFormatVersion() {
    val manifestV2 = buildManifestJson(formatVersion = 2, targetKeys = emptyList(), files = emptyList())
    val zipV2 = writeZipFile("v2.zip", listOf("manifest.json" to manifestV2))
    assertThrowsMessage(VersionActionException::class.java, "formatVersion=2") {
      verifyExportZip(zipV2, gameId, snapshotId)
    }

    val manifestStringVersion = buildManifestJson(formatVersion = "1", targetKeys = emptyList(), files = emptyList())
    val zipStr = writeZipFile("str-v.zip", listOf("manifest.json" to manifestStringVersion))
    assertThrowsMessage(VersionActionException::class.java, "formatVersion") {
      verifyExportZip(zipStr, gameId, snapshotId)
    }
  }

  @Test
  fun rejectDuplicateZipEntriesInCentralDirectory() {
    val fileA = TestFileSpec("dir-save/a.sav", "save", "a.sav", "same".toByteArray())
    val manifestBytes = buildManifestJson(targetKeys = listOf("save"), files = listOf(fileA))
    val rawBytes = ByteArrayOutputStream().apply {
      ZipOutputStream(this).use { zos ->
        zos.putNextEntry(ZipEntry("manifest.json"))
        zos.write(manifestBytes)
        zos.closeEntry()
        zos.putNextEntry(ZipEntry("dir-save/a.sav"))
        zos.write("same".toByteArray())
        zos.closeEntry()
        zos.putNextEntry(ZipEntry("dir-save/b.sav"))
        zos.write("same".toByteArray())
        zos.closeEntry()
      }
    }.toByteArray()

    // 將第二筆等長檔名改寫為重複名稱，保留合法中央目錄結構與 CRC。
    val target = "dir-save/b.sav".toByteArray(Charsets.US_ASCII)
    val replacement = "dir-save/a.sav".toByteArray(Charsets.US_ASCII)
    var patchedCount = 0
    for (i in 0..rawBytes.size - target.size) {
      var match = true
      for (j in target.indices) {
        if (rawBytes[i + j] != target[j]) {
          match = false
          break
        }
      }
      if (match) {
        System.arraycopy(replacement, 0, rawBytes, i, replacement.size)
        patchedCount++
      }
    }
    assertEquals(2, patchedCount)

    val dupZip = tempFolder.newFile("dup.zip").apply { writeBytes(rawBytes) }
    assertThrowsMessage(VersionActionException::class.java, "重複項目") {
      verifyExportZip(dupZip, gameId, snapshotId)
    }
  }

  @Test
  fun rejectMissingExtraAndNonFirstManifestEntries() {
    val fileA = TestFileSpec("dir-save/a.sav", "save", "a.sav", "abc".toByteArray())
    val manifestBytes = buildManifestJson(targetKeys = listOf("save"), files = listOf(fileA))

    val missingZip = writeZipFile("missing.zip", listOf("manifest.json" to manifestBytes))
    assertThrowsMessage(VersionActionException::class.java, "缺少") {
      verifyExportZip(missingZip, gameId, snapshotId)
    }

    val extraZip = writeZipFile(
      "extra.zip",
      listOf(
        "manifest.json" to manifestBytes,
        "dir-save/a.sav" to fileA.content,
        "dir-save/extra.sav" to "x".toByteArray()
      )
    )
    assertThrowsMessage(VersionActionException::class.java, "多餘檔案") {
      verifyExportZip(extraZip, gameId, snapshotId)
    }

    val wrongOrderZip = writeZipFile(
      "order.zip",
      listOf("dir-save/a.sav" to fileA.content, "manifest.json" to manifestBytes)
    )
    assertThrowsMessage(VersionActionException::class.java, "首位 manifest.json") {
      verifyExportZip(wrongOrderZip, gameId, snapshotId)
    }
  }

  @Test
  fun rejectCorruptedHashAndMismatchedSize() {
    val good = "good".toByteArray()
    val evil = "evil".toByteArray()
    val badHashSpec = TestFileSpec("dir-save/a.sav", "save", "a.sav", good, manifestHash = sha256Hex(evil))
    val badHashZip = writeZipFile(
      "bad-hash.zip",
      listOf(
        "manifest.json" to buildManifestJson(targetKeys = listOf("save"), files = listOf(badHashSpec)),
        "dir-save/a.sav" to good
      )
    )
    assertThrowsMessage(VersionActionException::class.java, "SHA-256") {
      verifyExportZip(badHashZip, gameId, snapshotId)
    }

    val badSizeSpec = TestFileSpec("dir-save/a.sav", "save", "a.sav", good, manifestSize = 5L)
    val badSizeZip = writeZipFile(
      "bad-size.zip",
      listOf(
        "manifest.json" to buildManifestJson(targetKeys = listOf("save"), files = listOf(badSizeSpec)),
        "dir-save/a.sav" to good
      )
    )
    assertThrowsMessage(VersionActionException::class.java, "大小") {
      verifyExportZip(badSizeZip, gameId, snapshotId)
    }
  }

  @Test
  fun rejectUnsafePathsAndMixedTargetKinds() {
    val traversal = TestFileSpec("dir-save/../escape.sav", "save", "../escape.sav", "x".toByteArray())
    val traversalZip = writeZipFile(
      "traversal.zip",
      listOf(
        "manifest.json" to buildManifestJson(targetKeys = listOf("save"), files = listOf(traversal)),
        traversal.archivePath to traversal.content
      )
    )
    assertThrowsMessage(VersionActionException::class.java, "不安全") {
      verifyExportZip(traversalZip, gameId, snapshotId)
    }

    val mixed = listOf(
      TestFileSpec("file-save", "save", ".", "a".toByteArray()),
      TestFileSpec("dir-save/b.sav", "save", "b.sav", "b".toByteArray())
    )
    val mixedZip = writeZipFile(
      "mixed.zip",
      listOf("manifest.json" to buildManifestJson(targetKeys = listOf("save"), files = mixed)) +
        mixed.map { it.archivePath to it.content }
    )
    assertThrowsMessage(VersionActionException::class.java, "單檔") {
      verifyExportZip(mixedZip, gameId, snapshotId)
    }
  }

  @Test
  fun enforceResourceLimits() {
    val f1 = TestFileSpec("dir-save/a.sav", "save", "a.sav", "12345".toByteArray())
    val f2 = TestFileSpec("dir-save/b.sav", "save", "b.sav", "67890".toByteArray())
    val manifestBytes = buildManifestJson(targetKeys = listOf("save"), files = listOf(f1, f2))
    val zip = writeZipFile(
      "limits.zip",
      listOf("manifest.json" to manifestBytes, f1.archivePath to f1.content, f2.archivePath to f2.content)
    )

    assertThrowsMessage(VersionActionException::class.java, "大小上限") {
      verifyExportZip(zip, gameId, snapshotId, ExportLimits(maxArchiveBytes = 32L))
    }
    assertThrowsMessage(VersionActionException::class.java, "項目數超過上限") {
      verifyExportZip(zip, gameId, snapshotId, ExportLimits(maxEntries = 1))
    }
    assertThrowsMessage(VersionActionException::class.java, "manifest.json 超過大小上限") {
      verifyExportZip(zip, gameId, snapshotId, ExportLimits(maxManifestBytes = 64L))
    }
    assertThrowsMessage(VersionActionException::class.java, "單檔大小上限") {
      verifyExportZip(zip, gameId, snapshotId, ExportLimits(maxEntryBytes = 4L))
    }
    assertThrowsMessage(VersionActionException::class.java, "解壓總大小超過上限") {
      verifyExportZip(zip, gameId, snapshotId, ExportLimits(maxTotalUncompressedBytes = 8L))
    }
  }

  @Test
  fun rescuedConflictMarkedCompletedWithPartialTargetsWarnsUser() {
    val fileSave = TestFileSpec("dir-save/slot1.sav", "save", "slot1.sav", "rescued".toByteArray())
    val manifestBytes = buildManifestJson(
      status = "completed",
      targetKeys = listOf("save"),
      files = listOf(fileSave)
    )
    val zip = writeZipFile(
      "rescued-conflict.zip",
      listOf("manifest.json" to manifestBytes, fileSave.archivePath to fileSave.content)
    )

    val verified = verifyExportZip(zip, gameId, snapshotId)
    val scope = buildExportScopeSummary(verified, listOf("save", "config"))
    assertEquals(listOf("save"), scope.coveredTargetKeys)
    assertEquals(listOf("config"), scope.omittedTargetKeys)
    assertNotNull(scope.partialWarning)
    assertTrue(scope.partialWarning!!.contains("救回的衝突版本"))
    assertTrue(scope.partialWarning!!.contains("config"))
    assertTrue(scope.partialWarning!!.contains("targetKeys"))
  }

  @Test
  fun suggestedFileNameAndExportApiErrorsAreSafeAndClear() {
    assertEquals("savehub-My-Game-12345678.zip", suggestedExportFileName("My:Game/.. ", "12345678-aaaa"))
    assertEquals("savehub-12345678-aaaa.zip", suggestedExportFileName("CON", "12345678-aaaa"))
    assertFalse(suggestedExportFileName("Game\n\t*?", "abcdef01").contains("/"))

    assertTrue(explainExportApiError(ApiError(404, "not_found", "not found")).contains("升級伺服器"))
    assertTrue(explainExportApiError(ApiError(400, "snapshot_blobs_missing", "missing")).contains("遺失或損毀"))
    assertTrue(explainExportApiError(ApiError(409, "snapshot_not_completed", "pending")).contains("已完成"))
    assertTrue(explainExportApiError(ApiError(503, "storage_unavailable", "offline")).contains("NAS"))
  }
}
