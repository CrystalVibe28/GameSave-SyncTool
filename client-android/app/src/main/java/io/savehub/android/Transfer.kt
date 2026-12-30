package io.savehub.android

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.sync.Mutex
import java.util.UUID

// WorkManager 與畫面在同一個程序執行。所有同步都要持有同一把鎖並共用 Api，才不會同時換發同一枚 refresh token。
object SyncRuntime {
  val operations = Mutex()
  private var instance: Api? = null

  @Synchronized
  fun api(context: Context): Api =
    instance ?: Api(SessionStore(context.applicationContext)).also { instance = it }
}

// 不可繼承 CancellationException，否則畫面的作業會無聲結束。
class TransferCancelled : IllegalStateException("已取消。已傳輸的部分會保留，下次同步相同內容時可接續。")

internal const val APPLYING_MESSAGE = "正在換檔，請稍候"

/**
 * 持有同步鎖的作業目前的傳輸進度。只在傳輸途中與開始寫入本機前檢查取消；
 * 開始寫入本機後不再中斷，避免留下需要復原的存檔。
 */
class Transfer(
  val label: String,
  private val stopped: () -> Boolean = { false },
  // 匯出不支援續傳，取消後會清除已傳輸的內容。
  val resumable: Boolean = true,
  backgroundKiB: Int = 0,
  private val onBegin: (Transfer) -> Unit = {}
) {
  data class Progress(val done: Long = 0, val total: Long = 0, val applying: Boolean = false)

  internal val id = UUID.randomUUID().toString()
  private val rate = BackgroundRate(backgroundKiB)
  internal fun blockSize(size: Int) = rate.blockSize(size)
  internal fun consume(bytes: Int) = rate.consume(bytes, ::check)

  val progress = MutableStateFlow(Progress())
  @Volatile private var cancelled = false

  @Synchronized fun cancel() {
    if (!progress.value.applying) cancelled = true
  }

  // 最後一次取消檢查與開始換檔必須互斥。舊按鈕的點擊可能在換檔或回復中才送到。
  @Synchronized internal fun beginApply() {
    check()
    progress.value = progress.value.copy(applying = true)
  }

  fun check() {
    if (cancelled || stopped()) throw TransferCancelled()
  }

  fun begin(total: Long) {
    check()
    progress.value = Progress(total = total)
    if (total > 0) onBegin(this)
  }

  // 續傳位置重新查詢時可能重複計入，因此以總量為上限。
  fun advance(bytes: Long) {
    val now = progress.value
    progress.value = now.copy(done = (now.done + bytes).coerceAtMost(now.total))
    check()
  }
}

// 呼叫者必須持有 SyncRuntime.operations。畫面只能取消自己在取得鎖後開始的作業。
inline fun <T> Api.track(transfer: Transfer, owner: MutableStateFlow<Transfer?>? = null, work: () -> T): T {
  this.transfer.value = transfer
  owner?.value = transfer
  try {
    return work()
  } finally {
    owner?.value = null
    this.transfer.value = null
  }
}
