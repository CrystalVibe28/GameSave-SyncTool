package io.savehub.android

import java.io.IOException

internal class SaveChangedDuringScan : IllegalStateException("掃描期間存檔已變動，請關閉遊戲後重新掃描")

private val busyBackoff = longArrayOf(15_000, 30_000, 60_000, 120_000)

// SAF 沒有可靠的遊戲程序或寫入事件。以整款遊戲的掃描結果重新計時，呼叫端仍須核對原預覽。
internal fun <T : Any> awaitStableSave(
  initial: T,
  transfer: Transfer?,
  sleep: (Long) -> Unit = Thread::sleep,
  scan: () -> T
): T {
  fun pause(millis: Long) {
    var left = millis
    while (left > 0) {
      transfer?.check()
      val step = minOf(left, 250L)
      try {
        sleep(step)
      } catch (_: InterruptedException) {
        Thread.currentThread().interrupt()
        throw TransferCancelled()
      }
      left -= step
    }
    transfer?.check()
  }

  var previous: T? = initial
  var wait = 10_000L
  var failures = 0
  while (true) {
    pause(wait)
    wait = 10_000L
    try {
      val first = scan()
      if (previous != null && previous != first) {
        previous = first
        continue
      }
      pause(2_000L)
      val second = scan()
      transfer?.check()
      if (first == second) return second
      previous = second
    } catch (_: SaveChangedDuringScan) {
      previous = null
    } catch (e: IOException) {
      if (failures == busyBackoff.size) {
        throw IllegalStateException("持續無法讀取存檔，請關閉遊戲並檢查遊戲庫權限後重試", e)
      }
      wait = busyBackoff[failures++]
    }
  }
}
