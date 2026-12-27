package io.savehub.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class SingleFileRestoreTest {
  private val hashA = "a".repeat(64)
  private val hashB = "b".repeat(64)
  private val hashC = "c".repeat(64)
  private val game = Game("g1", "Game", 1, 0, "latest", "dev", "2026-01-01T00:00:00Z", 2)
  private val version = Version("snap1", "phone", "2026-01-02T00:00:00Z", null, 2)

  private fun fileTarget(id: String, key: String) =
    Target(id, game.id, key, false, "[]", "[]", "SAF/$key")

  private fun dirTarget(id: String, key: String) =
    Target(id, game.id, key, true, "[]", "[]", "SAF/$key")

  private fun binding(target: Target, path: String, doc: String) =
    Binding(target.id, "content://root", path, doc, "SAF/$path")

  private fun entry(path: String, hash: String, doc: String) =
    Entry(path, hash, 4, "2026-01-01T00:00:00Z", doc)

  private fun scan(vararg parts: ScannedTarget) = Scan(game, parts.toList())

  @Test
  fun conflictDetectsFileAndDirectoryCollision() {
    assertEquals("Save/a", localPathConflict(listOf("Save/a"), "Save"))
    assertEquals("Save", localPathConflict(listOf("Save"), "Save/a"))
    assertNull(localPathConflict(listOf("Save/a", "other"), "Save/b"))
    assertNull(localPathConflict(listOf("slot1"), "slot1"))
  }

  @Test
  fun restoresOnlyTheSelectedFileTarget() {
    val save = fileTarget("t-save", "save")
    val config = fileTarget("t-config", "config")
    val local = scan(
      ScannedTarget(save, binding(save, "save.dat", "d-save"), listOf(entry(".", hashA, "d-save"))),
      ScannedTarget(config, binding(config, "config.dat", "d-config"), listOf(entry(".", hashC, "d-config")))
    )
    val files = listOf(
      SnapshotFile("save", ".", Blob(hashB, 8)),
      SnapshotFile("config", ".", Blob(hashC, 4))
    )
    val plan = planSingleFileRestore(local, version, game.id, FilePick(version.id, "save", "."), files)
    assertEquals(1, plan.selected.size)
    assertEquals("save", plan.selected.single().target.key)
    assertEquals(1, plan.changes.size)
    assertEquals(".", plan.changes.single().location.path)
    assertEquals(Blob(hashA, 4), plan.changes.single().old)
    assertEquals(Blob(hashB, 8), plan.changes.single().new)
    assertFalse(plan.advanceBase)
    assertEquals(FilePick(version.id, "save", "."), plan.filePick)
    assertEquals(Source.HISTORY, plan.source)
  }

  @Test
  fun identicalContentDoesNothingAndKeepsBase() {
    val save = fileTarget("t-save", "save")
    val local = scan(
      ScannedTarget(save, binding(save, "save.dat", "d-save"), listOf(entry(".", hashA, "d-save")))
    )
    val files = listOf(SnapshotFile("save", ".", Blob(hashA, 4)))
    val plan = planSingleFileRestore(local, version, game.id, FilePick(version.id, "save", "."), files)
    assertTrue(plan.changes.isEmpty())
    assertFalse(plan.advanceBase)
  }

  @Test
  fun adoptsLocalSpellingAndLeavesOtherFilesAlone() {
    val saves = dirTarget("t-dir", "saves")
    val local = scan(
      ScannedTarget(
        saves,
        binding(saves, "saves", "d-dir"),
        listOf(entry("Slot1.sav", hashA, "d1"), entry("keep.sav", hashC, "d2"))
      )
    )
    val files = listOf(
      SnapshotFile("saves", "slot1.sav", Blob(hashB, 8)),
      SnapshotFile("saves", "keep.sav", Blob(hashC, 4)),
      SnapshotFile("saves", "new.sav", Blob(hashA, 4))
    )
    val plan = planSingleFileRestore(local, version, game.id, FilePick(version.id, "saves", "slot1.sav"), files)
    assertEquals(1, plan.changes.size)
    assertEquals("Slot1.sav", plan.changes.single().location.path)
    assertEquals("d1", plan.changes.single().oldId)
    assertTrue(plan.changes.none { it.location.path == "keep.sav" || it.new == null })
    assertFalse(plan.advanceBase)
  }

  @Test
  fun addingAMissingFileDoesNotRemoveOthers() {
    val saves = dirTarget("t-dir", "saves")
    val local = scan(
      ScannedTarget(saves, binding(saves, "saves", "d-dir"), listOf(entry("keep.sav", hashC, "d2")))
    )
    val files = listOf(SnapshotFile("saves", "new.sav", Blob(hashA, 4)))
    val plan = planSingleFileRestore(local, version, game.id, FilePick(version.id, "saves", "new.sav"), files)
    assertEquals(1, plan.changes.size)
    assertNull(plan.changes.single().old)
    assertEquals("new.sav", plan.changes.single().location.path)
    assertTrue(plan.changes.none { it.new == null })
  }

  @Test
  fun refusesUnboundExcludedMissingOrForeignFiles() {
    val save = fileTarget("t-save", "save")
    val local = scan(
      ScannedTarget(save, binding(save, "save.dat", "d-save"), listOf(entry(".", hashA, "d-save")))
    )
    val files = listOf(SnapshotFile("save", ".", Blob(hashB, 8)), SnapshotFile("other", ".", Blob(hashC, 4)))
    assertRefused("沒有設定") {
      planSingleFileRestore(local, version, game.id, FilePick(version.id, "other", "."), files)
    }
    assertRefused("沒有這個檔案") {
      planSingleFileRestore(local, version, game.id, FilePick(version.id, "save", "missing"), files)
    }
    assertRefused("不屬於這款遊戲") {
      planSingleFileRestore(local, version, "other-game", FilePick(version.id, "save", "."), files)
    }
    assertRefused("根檔案") {
      planSingleFileRestore(
        local, version, game.id, FilePick(version.id, "save", "nope"),
        listOf(SnapshotFile("save", "nope", Blob(hashB, 8)))
      )
    }
  }

  @Test
  fun refusesExcludedDirectoryFile() {
    val saves = Target("t-dir", game.id, "saves", true, "[]", "[\"*.tmp\"]", "SAF/saves")
    val local = scan(
      ScannedTarget(saves, binding(saves, "saves", "d-dir"), listOf(entry("keep.sav", hashC, "d2")))
    )
    val files = listOf(SnapshotFile("saves", "skip.tmp", Blob(hashA, 4)))
    assertRefused("排除") {
      planSingleFileRestore(local, version, game.id, FilePick(version.id, "saves", "skip.tmp"), files)
    }
  }

  @Test
  fun refusesWhenAnotherPathMustBeRemoved() {
    val saves = dirTarget("t-dir", "saves")
    val local = scan(
      ScannedTarget(saves, binding(saves, "saves", "d-dir"), listOf(entry("slot", hashA, "d-file")))
    )
    val files = listOf(SnapshotFile("saves", "slot/a.sav", Blob(hashB, 8)))
    assertRefused("才放得下") {
      planSingleFileRestore(local, version, game.id, FilePick(version.id, "saves", "slot/a.sav"), files)
    }
  }

  private fun assertRefused(fragment: String, block: () -> Unit) {
    try {
      block()
      fail("應該拒絕：$fragment")
    } catch (e: IllegalArgumentException) {
      assertTrue(e.message.orEmpty().contains(fragment))
    }
  }
}
