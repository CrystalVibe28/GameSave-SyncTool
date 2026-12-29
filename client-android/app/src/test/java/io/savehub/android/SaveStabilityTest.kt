package io.savehub.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.IOException

class SaveStabilityTest {
  private var elapsed = 0L
  private val scans = mutableListOf<Long>()
  private val sleep: (Long) -> Unit = { elapsed += it }

  @Test
  fun everyChangeRestartsQuietTimeForTheWholeGame() {
    val original = listOf("1111", "aaaa")
    val first = listOf("2222", "aaaa")
    val last = listOf("2222", "bbbb")
    val results = listOf(first, first, last, last, last).iterator()
    val stable = awaitStableSave(original, null, sleep) {
      scans += elapsed
      results.next()
    }
    assertEquals(last, stable)
    assertEquals(listOf(10_000L, 20_000L, 22_000L, 32_000L, 34_000L), scans)
  }

  @Test
  fun changeDuringScanRestartsBeforeBothChecks() {
    awaitStableSave("old", null, sleep) {
      scans += elapsed
      if (scans.size == 1) throw SaveChangedDuringScan()
      "new"
    }
    assertEquals(listOf(10_000L, 20_000L, 22_000L), scans)
  }

  @Test
  fun occupiedFilesBackOffAndStopAfterFourRetries() {
    assertThrows(IllegalStateException::class.java) {
      awaitStableSave("old", null, sleep) {
        scans += elapsed
        throw IOException("busy")
      }
    }
    assertEquals(listOf(10_000L, 25_000L, 55_000L, 115_000L, 235_000L), scans)
  }

  @Test
  fun permissionLossDoesNotRetryAndCancellationInterruptsTheWait() {
    assertThrows(SecurityException::class.java) {
      awaitStableSave("old", null, sleep) { throw SecurityException() }
    }
    assertEquals(10_000L, elapsed)
    val transfer = Transfer("測試")
    assertThrows(TransferCancelled::class.java) {
      awaitStableSave("old", transfer, { sleep(it); transfer.cancel() }) { error("已取消") }
    }
    assertTrue(elapsed < 11_000L)
  }
}
