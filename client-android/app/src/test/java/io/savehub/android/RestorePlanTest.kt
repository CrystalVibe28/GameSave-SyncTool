package io.savehub.android

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class RestorePlanTest {
  private val game = Game("game-1", "Fake RPG", 1, 0, "snap-2", "phone", "2026-01-02T00:00:00Z", 1)
  private val oldBlob = blob("old-save")
  private val newBlob = blob("new-save")
  private val extraBlob = blob("extra-save")

  @Test
  fun remoteFilesKeepDirectorySavesAndSkipExcludedPaths() {
    val target = directoryTarget(excludes = """["cache/**"]""")
    val files = remoteFiles(
      target,
      listOf(
        entry("slot1.sav", newBlob),
        entry("cache/skip.sav", extraBlob)
      )
    )
    assertEquals(mapOf("slot1.sav" to newBlob), files)
  }

  @Test
  fun remoteFilesRejectCaseCollisionAndInvalidFileTarget() {
    try {
      remoteFiles(
        directoryTarget(),
        listOf(entry("Slot1.sav", oldBlob), entry("slot1.sav", newBlob))
      )
      fail("只差大小寫的路徑應被拒絕")
    } catch (e: IllegalArgumentException) {
      assertTrue(e.message!!.contains("大小寫"))
    }

    try {
      remoteFiles(fileTarget(), listOf(entry("slot1.sav", newBlob)))
      fail("單檔目標路徑必須是 .")
    } catch (e: IllegalArgumentException) {
      assertTrue(e.message!!.contains("清單無效"))
    }
  }

  @Test
  fun manifestForRejectsIncompleteOrForeignSnapshots() {
    val incomplete = snapshot(fileCount = 2, entries = listOf(manifestEntry("saves", "slot1.sav", newBlob)))
    try {
      incomplete.manifestFor(game.id)
      fail("不完整清單應停止還原")
    } catch (e: IllegalArgumentException) {
      assertTrue(e.message!!.contains("不完整"))
    }

    try {
      snapshot().manifestFor("other-game")
      fail("其他遊戲的版本不可套用")
    } catch (e: IllegalArgumentException) {
      assertTrue(e.message!!.contains("這款遊戲"))
    }
  }

  @Test
  fun planRestoreComparesBoundLocalAndRemoteLists() {
    val scan = directoryScan(local = listOf(localEntry("slot1.sav", oldBlob), localEntry("keep.sav", extraBlob)))
    val data = snapshot(
      entries = listOf(
        manifestEntry("saves", "slot1.sav", newBlob),
        manifestEntry("saves", "keep.sav", extraBlob)
      )
    )
    val plan = planRestore(scan, Source.LATEST, data)
    assertEquals(1, plan.changes.size)
    assertEquals("slot1.sav", plan.changes.single().location.path)
    assertEquals(oldBlob, plan.changes.single().old)
    assertEquals(newBlob, plan.changes.single().new)
    assertTrue(plan.advanceBase)
  }

  @Test
  fun stagingOnlyNeedsMissingBytesButApplyAlsoNeedsAnEntireVerifiedBackup() {
    val scan = directoryScan(local = listOf(localEntry("slot1.sav", oldBlob), localEntry("keep.sav", extraBlob)))
    val data = snapshot(entries = listOf(
      manifestEntry("saves", "slot1.sav", newBlob),
      manifestEntry("saves", "slot2.sav", newBlob),
      manifestEntry("saves", "keep.sav", extraBlob)
    ))
    val plan = planRestore(scan, Source.LATEST, data)
    checkRestoreSpace(plan, 3L, applying = false) { newBlob.size - 2 }
    assertThrows(IllegalStateException::class.java) {
      checkRestoreSpace(plan, 1L, applying = false) { newBlob.size - 2 }
    }
    assertThrows(IllegalStateException::class.java) {
      checkRestoreSpace(plan, oldBlob.size, applying = true) { newBlob.size }
    }
    // slot2 是新增檔案，換檔時遊戲目錄還會再變大。
    val full = oldBlob.size + extraBlob.size + newBlob.size
    assertThrows(IllegalStateException::class.java) {
      checkRestoreSpace(plan, full, applying = true) { newBlob.size }
    }
    checkRestoreSpace(plan, full + 1, applying = true) { newBlob.size }
    val huge = plan.changes.first().copy(new = Blob("0".repeat(64), Long.MAX_VALUE))
    assertThrows(IllegalStateException::class.java) {
      checkRestoreSpace(plan.copy(changes = plan.changes + huge), Long.MAX_VALUE, applying = true) { 0L }
    }
  }

  @Test
  fun planRestoreDoesNotDeleteExcludedOrUncoveredFiles() {
    val scan = directoryScan(
      target = directoryTarget(excludes = """["cache/**"]"""),
      local = listOf(localEntry("slot1.sav", oldBlob))
    )
    val data = snapshot(
      entries = listOf(
        manifestEntry("saves", "slot1.sav", oldBlob),
        manifestEntry("saves", "cache/skip.sav", extraBlob)
      )
    )
    val plan = planRestore(scan, Source.HISTORY, data)
    assertTrue(plan.changes.isEmpty())
    assertFalse(plan.advanceBase)
  }

  @Test
  fun planRestoreRefusesDeletingBoundSingleFileTarget() {
    val scan = Scan(
      game,
      listOf(
        ScannedTarget(
          fileTarget(),
          Binding("t-file", "content://fake/tree/root", "slot1.sav", "doc-file", "SAF/slot1.sav"),
          listOf(localEntry(".", oldBlob, "doc-file"))
        )
      )
    )
    val data = snapshot(
      keys = listOf("slot"),
      entries = emptyList()
    )
    try {
      planRestore(scan, Source.LATEST, data)
      fail("刪除單檔目標應停止還原")
    } catch (e: IllegalArgumentException) {
      assertTrue(e.message!!.contains("單檔目標"))
    }
  }

  @Test
  fun historyAndBackupDoNotAdvanceBaseAndWritesPrecedeDeletes() {
    val scan = directoryScan(local = listOf(localEntry("old.sav", oldBlob)))
    val data = snapshot(entries = listOf(manifestEntry("saves", "new.sav", newBlob)))
    val history = planRestore(scan, Source.HISTORY, data)
    assertFalse(history.advanceBase)
    assertEquals(listOf(newBlob, null), history.changes.map { it.new })
    assertEquals(listOf("new.sav", "old.sav"), history.changes.map { it.location.path })

    val backup = planRestore(scan, Source.BACKUP, data)
    assertFalse(backup.advanceBase)
    assertNull(backup.changes.last().new)
  }

  @Test
  fun latestReviewAdvancesOnlyWhenAllRemoteChangesAreSelected() {
    val scan = directoryScan(local = listOf(localEntry("slot1.sav", oldBlob)))
    val data = snapshot(entries = listOf(manifestEntry("saves", "slot1.sav", newBlob)))
    val partial = Review(
      scan, emptyList(), 1, emptySet(), versionOf(data), "snap-1",
      emptySet(), setOf("saves"), setOf("saves", "extra"), false
    )
    val plan = planRestore(scan, Source.LATEST, data, partial)
    assertFalse(plan.advanceBase)
  }

  private fun directoryTarget(
    includes: String = "[]",
    excludes: String = "[]"
  ) = Target("t-dir", game.id, "saves", true, includes, excludes, "SAF/saves")

  private fun fileTarget() = Target("t-file", game.id, "slot", false, "[]", "[]", "SAF/slot1.sav")

  private fun directoryScan(
    target: Target = directoryTarget(),
    local: List<Entry>
  ) = Scan(
    game,
    listOf(
      ScannedTarget(
        target,
        Binding(target.id, "content://fake/tree/root", "saves", "doc-saves", "SAF/saves"),
        local
      )
    )
  )

  private fun snapshot(
    keys: List<String> = listOf("saves"),
    entries: List<JSONObject> = listOf(manifestEntry("saves", "slot1.sav", newBlob)),
    fileCount: Int = entries.size,
    status: String = "completed"
  ): JSONObject {
    val keyArray = JSONArray()
    keys.forEach { keyArray.put(it) }
    val entryArray = JSONArray()
    entries.forEach { entryArray.put(it) }
    return JSONObject()
      .put("id", "snap-2")
      .put("gameId", game.id)
      .put("deviceName", "desktop")
      .put("completedAt", "2026-01-02T00:00:00Z")
      .put("latestFileModifiedAt", JSONObject.NULL)
      .put("status", status)
      .put("fileCount", fileCount)
      .put("targetKeys", keyArray)
      .put("manifest", JSONObject().put("entries", entryArray))
  }

  private fun manifestEntry(targetKey: String, path: String, blob: Blob) = JSONObject()
    .put("targetKey", targetKey)
    .put("path", path)
    .put("hash", blob.hash)
    .put("size", blob.size)
    .put("modifiedAt", "2026-01-02T00:00:00Z")

  private fun entry(path: String, blob: Blob) = JSONObject()
    .put("path", path)
    .put("hash", blob.hash)
    .put("size", blob.size)

  private fun localEntry(path: String, blob: Blob, documentId: String = "doc-$path") =
    Entry(path, blob.hash, blob.size, "2026-01-01T00:00:00Z", documentId)

  private fun blob(text: String): Blob {
    val hash = text.sha256()
    return Blob(hash, text.toByteArray().size.toLong())
  }

  @Test
  fun instantOfAcceptsOffsetTimestampsUsedByCatalogAndSettings() {
    assertEquals(instantOf("2026-01-02T00:00:00Z"), instantOf("2026-01-02T08:00:00+08:00"))
  }
}
