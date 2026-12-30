package io.savehub.android

import org.junit.Assert.assertEquals
import org.junit.Test

class ChoiceSummaryTest {
  @Test fun onlySelectedTargetsContributeLocalBytesAndLatestTime() {
    val game = Game("a", "A", 1, 0, null, null, null, 0)
    fun part(key: String, bytes: Long, date: String) = ScannedTarget(
      Target(key, game.id, key, true, "", "", key), Binding(key, "root", key, "doc", key),
      listOf(Entry("a", "hash", bytes, date, "doc")))
    val scan = Scan(game, listOf(
      part("a", 3_000_000_000, "2025-01-02T00:00:00Z"),
      part("b", 2, "2025-01-01T00:00:00Z"),
      part("other", 100, "2025-01-03T00:00:00Z")
    ))
    val summary = scan.choiceSummary(setOf("a", "b"))
    assertEquals(2, summary.count)
    assertEquals(3_000_000_002, summary.bytes)
    assertEquals("2025-01-02T00:00:00Z", summary.savedAt)
    assertEquals(null, scan.choiceSummary(emptySet()).savedAt)
  }
}
