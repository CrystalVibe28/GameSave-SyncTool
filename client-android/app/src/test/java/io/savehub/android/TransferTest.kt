package io.savehub.android

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.util.concurrent.CancellationException

class TransferTest {
  @Test
  fun repeatedOffsetsNeverExceedTheTotal() {
    val transfer = Transfer("測試")
    transfer.begin(10)
    transfer.advance(8)
    transfer.advance(8)
    assertEquals(Transfer.Progress(done = 10, total = 10), transfer.progress.value)
  }

  @Test
  fun emptyTransferDoesNotAskForForeground() {
    var asked = 0
    val transfer = Transfer("測試", onBegin = { asked++ })
    transfer.begin(0)
    transfer.begin(1)
    assertEquals(1, asked)
  }

  @Test
  fun cancelledTransferRejectsTheNextUploadStep() {
    val transfer = Transfer("測試")
    transfer.cancel()
    assertThrows(TransferCancelled::class.java) { transfer.check() }
  }

  @Test
  fun cancellingStopsBeforeTheNextStepAndKeepsCopiedBytes() {
    val transfer = Transfer("測試")
    val source = ByteArray(200_000) { it.toByte() }
    val copy = ByteArrayOutputStream()
    transfer.begin(source.size.toLong())
    assertThrows(TransferCancelled::class.java) {
      ByteArrayInputStream(source).copyExactly(copy, source.size.toLong()) {
        transfer.cancel()
        transfer.advance(it.toLong())
      }
    }
    assertArrayEquals(source.copyOf(64 * 1024), copy.toByteArray())
    assertThrows(TransferCancelled::class.java) { transfer.check() }
  }

  @Test
  fun stoppedScheduleCancelsTheTransfer() {
    var stopped = false
    val transfer = Transfer("測試", stopped = { stopped })
    transfer.check()
    stopped = true
    assertThrows(TransferCancelled::class.java) { transfer.check() }
  }

  // 若繼承 CancellationException，畫面的 coroutine 會無聲結束並停在忙碌狀態。
  @Test
  fun cancellationIsReportedAsAnOrdinaryFailure() {
    assertFalse(CancellationException::class.java.isAssignableFrom(TransferCancelled::class.java))
  }
}
