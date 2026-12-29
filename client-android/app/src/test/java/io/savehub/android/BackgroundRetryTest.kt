package io.savehub.android

import org.junit.Assert.*
import org.junit.Test

class BackgroundRetryTest {
  @Test fun retriesOnlyFailedGamesAndKeepsUnrelatedAttention() {
    val batch = BackgroundBatch(setOf("b"), mapOf("a" to "A：衝突", "b" to "B：逾時"))
    assertFalse(batch.shouldRun("a"))
    assertTrue(batch.shouldRun("b"))
    assertFalse(batch.shouldRun("c"))
    batch.succeeded("b")
    assertEquals(mapOf("a" to "A：衝突"), batch.issues)
    assertTrue(batch.failed.isEmpty())
    val next = BackgroundBatch(null, batch.issues)
    assertTrue(next.shouldRun("a"))
    assertTrue(next.shouldRun("b"))
    next.transient("a")
    assertEquals(setOf("a"), next.failed)
    assertEquals("A：衝突", next.issues["a"])
  }
}
