package io.savehub.android

import org.junit.Assert.*
import org.junit.Test

class BackupPreviewTest {
  @Test fun reducingRetentionReviewsEveryGameWithoutCountingPinnedBackups() {
    val rows = listOf(
      Backup("a1", "a", 3, 1, "first"),
      Backup("a2", "a", 2, 1, "pinned", pinned = true),
      Backup("a3", "a", 1, 1, "last"),
      Backup("b1", "b", 3, 1, "first"),
      Backup("b2", "b", 2, 1, "second")
    )
    val seen = retentionCandidates(rows, 1)
    assertEquals(listOf("a3", "b2"), seen.map { it.id })
    assertTrue(retentionCandidates(rows, 2).isEmpty())
    assertThrows(IllegalStateException::class.java) {
      checkRetentionPreview(rows.drop(1), 1, seen, setOf("b2"))
    }
    assertThrows(IllegalArgumentException::class.java) {
      checkRetentionPreview(rows, 1, seen, setOf("a1"))
    }
    checkRetentionPreview(rows, 1, seen, setOf("b2"))
  }
}
