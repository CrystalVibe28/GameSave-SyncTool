package io.savehub.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class PathAndFilterTest {
  @Test
  fun portableAcceptsSimpleSaveName() {
    portable("slot1.sav", "slot1.sav")
    portable("Save Data", "RPG/Save Data")
  }

  @Test
  fun portableRejectsTraversalReservedAndWindowsNames() {
    assertRejected("..", "dir/..")
    assertRejected("a/b", "a/b")
    assertRejected("con", "con")
    assertRejected("NUL.txt", "NUL.txt")
    assertRejected("save.", "save.")
    assertRejected("save ", "save ")
    assertRejected("a:b", "a:b")
    assertRejected("", "")
  }

  @Test
  fun foldLowercasesWithoutLocaleRules() {
    assertEquals("save", fold("SAVE"))
    assertEquals("slot1.sav", fold("Slot1.sav"))
  }

  @Test
  fun directoryIncludesAndExcludesFollowSupportedGlobs() {
    val rules = TargetRules(
      directoryTarget(includes = """["**/*.sav"]""", excludes = """["cache/**","*.tmp"]""")
    )
    assertTrue(rules.allows("slot1.sav", directory = false))
    assertTrue(rules.allows("nested/slot2.sav", directory = false))
    assertTrue(rules.allows("nested", directory = true))
    assertFalse(rules.allows("notes.txt", directory = false))
    assertFalse(rules.allows("cache/skip.sav", directory = false))
    // cache/** 只排除子路徑；目錄本身仍允許進入，才能繼續掃描並過濾內容。
    assertTrue(rules.allows("cache", directory = true))
    assertFalse(rules.allows("scratch.tmp", directory = false))
    assertFalse(rules.allows(".savehub", directory = true))
    assertFalse(rules.allows(".SAVEHUB", directory = false))
  }

  @Test
  fun emptyIncludesKeepRegularFiles() {
    val rules = TargetRules(directoryTarget())
    assertTrue(rules.allows("slot1.sav", directory = false))
    assertTrue(rules.allows("notes.txt", directory = false))
  }

  @Test
  fun fileTargetIgnoresDirectoryGlobs() {
    val rules = TargetRules(
      Target("t-file", "game-1", "slot", false, """["**/*.sav"]""", """["*.tmp"]""", "SAF/slot1.sav")
    )
    assertTrue(rules.allows(".", directory = false))
  }

  @Test
  fun unsupportedGlobStopsScan() {
    try {
      TargetRules(directoryTarget(includes = """["slot?.sav"]"""))
      fail("進階 glob 應停止掃描")
    } catch (e: IllegalArgumentException) {
      assertTrue(e.message!!.contains("尚不支援篩選規則"))
    }
  }

  private fun assertRejected(name: String, path: String) {
    try {
      portable(name, path)
      fail("應拒絕路徑 $path")
    } catch (_: IllegalArgumentException) {
    }
  }

  private fun directoryTarget(
    includes: String = "[]",
    excludes: String = "[]"
  ) = Target("t-dir", "game-1", "saves", true, includes, excludes, "SAF/saves")
}
