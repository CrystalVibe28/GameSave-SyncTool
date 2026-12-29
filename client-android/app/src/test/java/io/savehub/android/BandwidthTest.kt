package io.savehub.android

import org.junit.Assert.*
import org.junit.Test

class BandwidthTest {
  @Test fun sharedBudgetCountsOnlyTransferredBytesAndChecksCancellationWhileWaiting() {
    var elapsed = 0L
    val rate = BackgroundRate(2, { elapsed }) { elapsed += it }
    assertEquals(512, rate.blockSize(65536))
    repeat(4) { rate.consume(128) {} } // upload
    repeat(3) { rate.consume(512) {} } // download
    assertEquals(1000L, elapsed)
    elapsed += 60_000
    rate.consume(512) {}
    assertEquals(61_250L, elapsed)
    val free = BackgroundRate(0, { elapsed }) { fail("手動或不限速時不得等待") }
    assertEquals(65536, free.blockSize(65536))
    free.consume(65536) {}
    var checks = 0
    assertThrows(IllegalStateException::class.java) {
      rate.consume(512) { if (++checks == 2) error("取消") }
    }
    assertTrue(elapsed < 61_500L)
  }
}
