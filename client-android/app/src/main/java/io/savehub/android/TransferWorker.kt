package io.savehub.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.workDataOf
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull

// 超過此大小才需要前景服務；較小的傳輸在一般背景時限內即可完成。
const val LARGE_TRANSFER = 32L * 1024 * 1024

internal const val SHOW_ATTENTION = "io.savehub.android.SHOW_ATTENTION"

// PendingIntent 的身分比對不包含 extras。使用每次傳輸獨有的 action，舊通知不會指向新作業。
private val Transfer.cancelAction get() = "io.savehub.android.CANCEL_TRANSFER.$id"

class SyncNotices(private val context: Context) {
  private companion object {
    const val PROGRESS_CHANNEL = "transfer"
    const val ATTENTION_CHANNEL = "attention"
    const val PROGRESS_ID = 1
    const val ATTENTION_ID = 2
  }

  private val manager: NotificationManager? = context.getSystemService(NotificationManager::class.java)

  init {
    manager?.createNotificationChannels(listOf(
      NotificationChannel(PROGRESS_CHANNEL, "傳輸進度", NotificationManager.IMPORTANCE_LOW),
      NotificationChannel(ATTENTION_CHANNEL, "需要處理的同步", NotificationManager.IMPORTANCE_DEFAULT)
    ))
  }

  private fun builder(channel: String): Notification.Builder {
    val open = Intent(context, MainActivity::class.java)
      .setFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
    // PendingIntent 依 action 區分用途，不攜帶帳號、遊戲或路徑。
    if (channel == ATTENTION_CHANNEL) open.action = SHOW_ATTENTION
    return Notification.Builder(context, channel)
      .setSmallIcon(android.R.drawable.stat_notify_sync)
      .setContentIntent(PendingIntent.getActivity(context, 0, open, PendingIntent.FLAG_IMMUTABLE))
  }

  private fun progress(transfer: Transfer): Notification {
    val (done, total, applying) = transfer.progress.value
    val notice = builder(PROGRESS_CHANNEL).setContentTitle(transfer.label).setOngoing(true).setOnlyAlertOnce(true)
    if (applying) return notice.setContentText(APPLYING_MESSAGE).setProgress(0, 0, true).build()
    val cancel = PendingIntent.getBroadcast(
      context, 0, Intent(context, CancelTransferReceiver::class.java).setAction(transfer.cancelAction),
      PendingIntent.FLAG_IMMUTABLE
    )
    return notice
      .setProgress(100, if (total > 0) (done * 100 / total).toInt() else 0, total == 0L)
      .addAction(Notification.Action.Builder(null, "取消", cancel).build())
      .build()
  }

  fun foreground(transfer: Transfer) =
    ForegroundInfo(PROGRESS_ID, progress(transfer), ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)

  // 前景服務由 WorkManager 持有，這裡只更新同一則通知。呼叫者取消或傳輸結束時停止。
  suspend fun follow(api: Api, transfer: Transfer) {
    while (api.transfer.value === transfer) {
      val applying = transfer.progress.value.applying
      manager?.notify(PROGRESS_ID, progress(transfer))
      // 傳輸量每秒更新；開始換檔時立即收回取消按鈕。
      if (applying) delay(1_000) else withTimeoutOrNull(1_000) { transfer.progress.first { it.applying } }
    }
  }

  fun attention(lines: List<String>) {
    val text = lines.joinToString("\n")
    manager?.notify(ATTENTION_ID, builder(ATTENTION_CHANNEL).setContentTitle("背景同步需要你處理")
      .setContentText(lines.first()).setStyle(Notification.BigTextStyle().bigText(text)).setAutoCancel(true).build())
  }

  fun clearAttention() {
    manager?.cancel(ATTENTION_ID)
  }
}

// 不可改用 WorkManager 的取消 intent：那會連同週期排程一起取消。
class CancelTransferReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val current = SyncRuntime.api(context).transfer.value ?: return
    if (intent.action == current.cancelAction) current.cancel()
  }
}

/**
 * 使用者在畫面上開始的大量傳輸仍由畫面執行；這個 worker 只在傳輸期間提供 dataSync 前景服務、進度與取消，
 * 避免離開 app 後程序被回收。程序若仍被終止，重啟後沒有進行中的傳輸，worker 會直接結束，
 * 上傳與還原分別由待確認記錄及還原 journal 接手；匯出不會接續，私有暫存在下次開啟時清除，使用者須重新匯出。
 */
class TransferWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
  companion object {
    private const val TRANSFER_ID = "transferId"

    fun start(context: Context, transfer: Transfer) {
      val request = OneTimeWorkRequestBuilder<TransferWorker>()
        .setInputData(workDataOf(TRANSFER_ID to transfer.id)).build()
      WorkManager.getInstance(context).enqueueUniqueWork("transfer", ExistingWorkPolicy.REPLACE, request)
    }
  }

  override suspend fun doWork(): Result {
    val api = SyncRuntime.api(applicationContext)
    val transfer = api.transfer.value ?: return Result.success()
    if (inputData.getString(TRANSFER_ID) != transfer.id) return Result.success()
    val notices = SyncNotices(applicationContext)
    try {
      setForeground(notices.foreground(transfer))
      notices.follow(api, transfer)
    } catch (stopped: CancellationException) {
      // 包含 Android 15 起 dataSync 每日 6 小時的上限；系統要求停止時必須真的停止傳輸。
      transfer.cancel()
      throw stopped
    } catch (_: IllegalStateException) {
      // 剛好已離開前景而無法啟動服務，傳輸本身不受影響。
    }
    return Result.success()
  }
}
