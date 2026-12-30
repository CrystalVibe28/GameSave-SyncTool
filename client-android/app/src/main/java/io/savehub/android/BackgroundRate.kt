package io.savehub.android

// 每個 Worker 逐款執行，所有 blob 上下載共用同一個計時器。只計實際傳輸的內容，不含續傳偏移。
internal class BackgroundRate(
  kib: Int,
  private val now: () -> Long = { System.nanoTime() / 1_000_000 },
  private val sleep: (Long) -> Unit = Thread::sleep
) {
  private val bytesPerSecond = kib.coerceAtLeast(0) * 1024L
  private var remainder = 0L

  fun blockSize(size: Int): Int =
    if (bytesPerSecond == 0L) size else minOf(size.toLong(), bytesPerSecond / 4, 65536L).toInt()

  fun consume(bytes: Int, check: () -> Unit) {
    if (bytesPerSecond == 0L) return
    val cost = bytes * 1000L + remainder
    val end = now() + cost / bytesPerSecond
    remainder = cost % bytesPerSecond
    while (true) {
      check()
      val left = end - now()
      if (left <= 0L) break
      sleep(minOf(100L, left))
    }
  }
}
