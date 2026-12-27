package io.savehub.android

import android.content.Context
import android.net.Uri
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.workDataOf
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.FileNotFoundException
import java.io.IOException
import java.time.Instant
import java.util.concurrent.TimeUnit

// 背景同步一律不代替使用者決定的情況。
enum class Attention(val text: String) {
  RECOVERY("上次還原中斷，請先復原"),
  ACCESS("無法存取遊戲庫，請重新授權原本的資料夾"),
  PENDING("先前的上傳結果待確認"),
  ARCHIVED("遊戲已封存，同步已暫停"),
  CONFLICT("本機與遠端都有不同進度，請選擇要保留的版本"),
  FIRST_LINK("首次同步，請先選擇以哪一邊為準"),
  MISSING_BLOBS("伺服器最新版缺少檔案，請手動檢查"),
  EMPTIES("上傳會清空遠端目標，請確認"),
  REMOVES("上傳會從遠端移除檔案，請確認"),
  OVERWRITES("遠端有新進度，下載會取代或移除本機存檔，請確認"),
  CONFIG("同步設定已變更，請開啟 app 確認要保留的內容"),
  LARGE("傳輸量較大，請開啟 app 手動同步")
}

class NeedsUser(val attention: Attention) : Exception(attention.text)

enum class AutoStep { NOTHING, UPLOAD, DOWNLOAD }

// 只放行手動畫面中不需選邊、也不需勾選確認的操作。下載是否會覆寫本機，要等還原計劃產生後才能判斷。
internal fun autoStep(review: Review): AutoStep {
  val game = review.scan.game
  val attention = when {
    game.conflicts > 0 -> Attention.CONFLICT
    review.previousBase == null || review.unlinked.isNotEmpty() || review.first.isNotEmpty() -> Attention.FIRST_LINK
    game.hasMissingBlobs -> Attention.MISSING_BLOBS
    // 設定未確認時，背景不可把差異、移除或清空當成已確認進度，也不可代為確認設定。
    review.configChanged && (
      review.changed > 0 || review.changedPaths.isNotEmpty() || review.removed.isNotEmpty() ||
        review.emptied.isNotEmpty() || review.remoteChanges.isNotEmpty()
      ) -> Attention.CONFIG
    review.remoteChanges.isNotEmpty() -> if (review.downloadOnly) return AutoStep.DOWNLOAD else Attention.CONFLICT
    review.emptied.isNotEmpty() -> Attention.EMPTIES
    review.removed.isNotEmpty() -> Attention.REMOVES
    // 內容相同但最新版已前進時仍要送出，讓伺服器確認後更新同步基準。
    review.changed == 0 && review.previousBase == game.latestId -> return AutoStep.NOTHING
    else -> return AutoStep.UPLOAD
  }
  throw NeedsUser(attention)
}

// 暫時性錯誤由 WorkManager 退避重試；找不到本機檔案與伺服器空間不足（507）重試沒有幫助。
internal fun isTransient(e: Exception) = when (e) {
  is ApiError -> e.status == 408 || e.status == 429 || (e.status >= 500 && e.status != 507)
  else -> e is IOException && e !is FileNotFoundException
}

internal fun attentionText(e: Exception): String = when (e) {
  is ApiError -> when (e.code) {
    "game_archived" -> Attention.ARCHIVED.text
    "conflict_open", "snapshot_conflict" -> Attention.CONFLICT.text
    "target_link_required" -> Attention.FIRST_LINK.text
    "empty_target_unconfirmed" -> Attention.EMPTIES.text
    else -> explainServerSettingsError(e) ?: e.message
  }
  is SecurityException, is FileNotFoundException -> Attention.ACCESS.text
  else -> e.message
} ?: "無法完成同步，請開啟 app 查看"

// 整合點：Room 的 Game 加入 archivedAt 後，讀取清單的呼叫者可改用該欄位；
// 上傳前與寫入本機前仍須以這個即時查詢為準，不可只依賴快取。
internal fun JSONObject.archived() = !isNull("archivedAt")

data class BackgroundState(
  val enabled: Boolean = false, val unmetered: Boolean = false, val charging: Boolean = false,
  val lastRun: Instant? = null, val retrying: Boolean = false, val attention: String = ""
)

/** 使用者明確開啟的背景同步設定與排程。沒有保存帳號範圍就代表關閉。 */
class BackgroundSync(private val context: Context) {
  private companion object {
    const val TAG = "background-sync"
    const val SCOPE = "scope"
    const val UNMETERED = "unmetered"
    const val CHARGING = "charging"
    const val LAST_RUN = "lastRun"
    const val RETRYING = "retrying"
    const val ATTENTION = "attention"
    const val PERIOD_HOURS = 6L
  }

  private val prefs = context.getSharedPreferences("background-sync", Context.MODE_PRIVATE)
  private val work get() = WorkManager.getInstance(context)
  val scope: String? get() = prefs.getString(SCOPE, null)

  fun state() = BackgroundState(
    scope != null, prefs.getBoolean(UNMETERED, false), prefs.getBoolean(CHARGING, false),
    prefs.getLong(LAST_RUN, 0).takeIf { it > 0 }?.let(Instant::ofEpochMilli),
    prefs.getBoolean(RETRYING, false), prefs.getString(ATTENTION, null).orEmpty()
  )

  fun enable(account: Account, unmetered: Boolean, charging: Boolean) {
    prefs.edit().putString(SCOPE, account.scope).putBoolean(UNMETERED, unmetered).putBoolean(CHARGING, charging).apply()
    val constraints = Constraints.Builder()
      .setRequiredNetworkType(if (unmetered) NetworkType.UNMETERED else NetworkType.CONNECTED)
      .setRequiresBatteryNotLow(true)
      .setRequiresCharging(charging)
      .build()
    val request = PeriodicWorkRequestBuilder<BackgroundSyncWorker>(PERIOD_HOURS, TimeUnit.HOURS)
      .setConstraints(constraints).setInputData(workDataOf(SCOPE to account.scope)).addTag(TAG).build()
    work.enqueueUniquePeriodicWork("$TAG-${account.scope}", ExistingPeriodicWorkPolicy.UPDATE, request)
  }

  // 先清除設定，執行中的作業在下一個檢查點就會停下，不必等 WorkManager 送達取消。
  fun disable() {
    prefs.edit().clear().apply()
    work.cancelAllWorkByTag(TAG)
    SyncNotices(context).clearAttention()
  }

  fun keepOnly(account: Account) {
    if (scope != null && scope != account.scope) disable()
  }

  // 相同的待處理事項只提醒一次，畫面上仍會持續顯示。
  fun finish(attention: List<String>, retrying: Boolean) {
    val text = attention.joinToString("\n")
    val changed = text != prefs.getString(ATTENTION, null).orEmpty()
    prefs.edit().putLong(LAST_RUN, System.currentTimeMillis()).putBoolean(RETRYING, retrying)
      .putString(ATTENTION, text).apply()
    val notices = SyncNotices(context)
    if (attention.isEmpty()) notices.clearAttention() else if (changed) notices.attention(attention)
  }
}

class BackgroundSyncWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
  private companion object {
    const val MAX_ATTEMPTS = 3
  }

  private val settings = BackgroundSync(context)
  private val notices = SyncNotices(context)
  private val api = SyncRuntime.api(context)
  private val scope = inputData.getString("scope")

  override suspend fun doWork(): Result = coroutineScope {
    var follower: Job? = null
    // 登出、換帳號或關閉設定後，已排入或執行中的作業都視為過期。
    val transfer = Transfer("背景同步", { isStopped || scope == null || settings.scope != scope }) {
      if (it.progress.value.total > LARGE_TRANSFER && follower == null) {
        enterForeground(it)
        follower = launch { notices.follow(api, it) }
      }
    }
    try {
      withContext(Dispatchers.IO) {
        SyncRuntime.operations.withLock { api.track(transfer) { syncOnce(transfer) } }
      }
    } catch (_: TransferCancelled) {
      // 使用者取消就等下一次排程；系統停止時 WorkManager 會自行重新排入。
      Result.success()
    } finally {
      follower?.cancel()
    }
  }

  // Android 12 起，在背景通常不能啟動前景服務。遭拒時交給使用者開啟 app 處理，不硬撐到背景時限。
  private fun enterForeground(transfer: Transfer) {
    try {
      runBlocking { setForeground(notices.foreground(transfer)) }
    } catch (e: CancellationException) {
      throw e
    } catch (_: IllegalStateException) {
      throw NeedsUser(Attention.LARGE)
    }
  }

  private fun syncOnce(transfer: Transfer): Result {
    transfer.check()
    val attention = mutableListOf<String>()
    var retry = false
    try {
      val account = api.restore()
      if (account?.scope != scope) {
        settings.disable()
        return Result.success()
      }
      retry = syncAll(checkNotNull(account), transfer, attention)
    } catch (e: TransferCancelled) {
      throw e
    } catch (e: Exception) {
      if (e is ApiError && e.status == 401) {
        settings.disable()
        notices.attention(listOf("登入已失效，背景同步已關閉。請重新登入後再開啟。"))
        return Result.failure()
      }
      if (isTransient(e)) retry = true else attention += attentionText(e)
    }
    transfer.check()
    settings.finish(attention, retry)
    return if (retry && runAttemptCount < MAX_ATTEMPTS) Result.retry() else Result.success()
  }

  // 回傳是否有暫時失敗、值得重試的遊戲。
  private fun syncAll(account: Account, transfer: Transfer, attention: MutableList<String>): Boolean {
    val library = Library(applicationContext, account, api)
    var retry = false
    try {
      val root = Uri.parse(library.root ?: throw NeedsUser(Attention.ACCESS))
      val documents = Documents(applicationContext.contentResolver, root)
      if (library.dao.pending() != null) throw NeedsUser(Attention.RECOVERY)
      if (documents.accessState() == RootAccess.REVOKED) throw NeedsUser(Attention.ACCESS)
      library.refreshGames()
      for (game in library.dao.games()) {
        transfer.check()
        if (library.dao.pending() != null) throw NeedsUser(Attention.RECOVERY)
        if (library.dao.targets(game.id).none { it.hint != null }) continue
        try {
          syncGame(library, documents, game.id)
        } catch (e: TransferCancelled) {
          throw e
        } catch (e: Exception) {
          if (e is ApiError && e.status == 401) throw e
          if (isTransient(e)) retry = true else attention += "${game.name}：${attentionText(e)}"
        }
      }
    } finally {
      library.close()
    }
    return retry
  }

  private fun requireActive(gameId: String) {
    if (api.json("GET", "/games/$gameId").archived()) throw NeedsUser(Attention.ARCHIVED)
  }

  private fun syncGame(library: Library, documents: Documents, gameId: String) {
    // 必須先於任何會寫入伺服器的步驟；比對會重送待確認的上傳，因此待確認時也要在這裡停下。
    requireActive(gameId)
    val pending = library.dao.upload(gameId)
    if (pending?.pendingCreateDigest != null || pending?.pendingSnapshot != null) throw NeedsUser(Attention.PENDING)
    val game = library.refreshGame(gameId)
    if (library.dao.targets(gameId).none { it.hint != null }) return
    if (game.conflicts > 0) throw NeedsUser(Attention.CONFLICT)

    val upload = Upload(library, api, documents)
    val review = upload.review(upload.scan(game), settleConfig = false)
    when (autoStep(review)) {
      AutoStep.NOTHING -> return
      AutoStep.UPLOAD -> {
        requireActive(gameId)
        upload.submit(review, settleConfig = false)
      }
      AutoStep.DOWNLOAD -> {
        val restore = Restore(library, api, documents)
        val plan = restore.preview(review.scan.game, Source.LATEST, review = review)
        if (plan.changes.any { it.old != null }) throw NeedsUser(Attention.OVERWRITES)
        // 封存期間伺服器仍允許下載，因此只能由這裡在寫入本機前再次確認。
        restore.apply(plan) { requireActive(gameId) }
      }
    }
  }
}
