package io.savehub.android

import android.content.Context
import android.net.Uri
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequest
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
  PROTECTED("本機進度受保護或版本尚未確認，請先開啟 app 比對"),
  RECOVERY("上次還原中斷，請先復原"),
  OLD_RECOVERY("請先從離線備份找回舊裝置的中斷紀錄並完成復原"),
  ACCESS("無法存取遊戲庫，請重新授權原本的資料夾"),
  PENDING("先前的上傳結果待確認"),
  ARCHIVED("遊戲已封存，同步已暫停"),
  CONFLICT("本機與遠端都有不同進度，請選擇要保留的版本"),
  FIRST_LINK("首次同步，請先選擇以哪一邊為準"),
  MISSING_BLOBS("伺服器最新版缺少檔案，請手動檢查"),
  EMPTIES("上傳會清空遠端目標，請確認"),
  REMOVES("上傳會從遠端移除檔案，請確認"),
  STAGED("遠端有新進度，已暫存。請關閉遊戲後開啟 app，確認下載最新版"),
  CONFIG("同步設定已變更，請開啟 app 確認要保留的內容"),
  QUOTA("已超過使用者儲存配額，自動上傳已暫停"),
  LARGE("傳輸量較大，請開啟 app 手動同步")
}

class NeedsUser(val attention: Attention) : Exception(attention.text)

enum class AutoStep { NOTHING, UPLOAD, STAGE }

// 即使只會新增檔案，也不能從背景把存檔寫進遊戲目錄。
internal fun autoStep(review: Review): AutoStep {
  val game = review.scan.game
  val attention = when {
    review.held || review.historyWarning != null -> Attention.PROTECTED
    game.conflicts > 0 -> Attention.CONFLICT
    review.previousBase == null || review.unlinked.isNotEmpty() || review.first.isNotEmpty() -> Attention.FIRST_LINK
    game.hasMissingBlobs -> Attention.MISSING_BLOBS
    // 設定未確認時，背景不可把差異、移除或清空當成已確認進度，也不可代為確認設定。
    review.configChanged && (
      review.changed > 0 || review.changedPaths.isNotEmpty() || review.removed.isNotEmpty() ||
        review.emptied.isNotEmpty() || review.remoteChanges.isNotEmpty()
      ) -> Attention.CONFIG
    review.remoteChanges.isNotEmpty() -> if (review.downloadOnly) return AutoStep.STAGE else Attention.CONFLICT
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
    "quota_exceeded" -> Attention.QUOTA.text
    else -> explainServerSettingsError(e) ?: e.message
  }
  is SecurityException, is FileNotFoundException -> Attention.ACCESS.text
  else -> e.message
} ?: "無法完成同步，請開啟 app 查看"

// Room 也保存 archivedAt，但上傳前與寫入本機前仍須以這個即時查詢為準，不可只依賴快取。
internal fun JSONObject.archived() = !isNull("archivedAt")

data class BackgroundState(
  val enabled: Boolean = false, val unmetered: Boolean = false, val charging: Boolean = false,
  val lastRun: Instant? = null, val retrying: Boolean = false, val attention: String = "", val enabledAt: Long = 0,
  val backgroundKiB: Int = 0
)

// 同一輪退避只重試暫時失敗的遊戲。未重新比對的遊戲保留既有提醒。
internal class BackgroundBatch(private val retryIds: Set<String>?, previous: Map<String, String>) {
  val issues = previous.toMutableMap()
  val failed = retryIds.orEmpty().toMutableSet()
  fun shouldRun(id: String) = retryIds == null || id in retryIds
  fun succeeded(id: String) {
    failed.remove(id)
    issues.remove(id)
  }
  fun transient(id: String) { failed.add(id) }
}

/** 使用者明確開啟的背景同步設定與排程。沒有保存帳號範圍就代表關閉。 */
class BackgroundSync internal constructor(
  private val context: Context,
  private val enqueueWork: (String, PeriodicWorkRequest) -> Unit,
  private val cancelWork: () -> Unit,
  private val onAttention: (List<String>) -> Unit,
  private val onClearAttention: () -> Unit
) {
  constructor(context: Context) : this(
    context = context,
    enqueueWork = { name, request ->
      WorkManager.getInstance(context).enqueueUniquePeriodicWork(name, ExistingPeriodicWorkPolicy.UPDATE, request)
    },
    cancelWork = { WorkManager.getInstance(context).cancelAllWorkByTag(TAG) },
    onAttention = { SyncNotices(context).attention(it) },
    onClearAttention = { SyncNotices(context).clearAttention() }
  )

  private companion object {
    const val TAG = "background-sync"
    const val SCOPE = "scope"
    const val UNMETERED = "unmetered"
    const val CHARGING = "charging"
    const val RATE = "backgroundKiB"
    const val ENABLED_AT = "enabledAt"
    const val LAST_RUN = "lastRun"
    const val FAILED = "failedGames"
    const val ISSUES = "gameIssues"
    const val RETRYING = "retrying"
    const val ATTENTION = "attention"
    const val PERIOD_HOURS = 6L
    // 畫面與 BackgroundSyncWorker 會各自建立 BackgroundSync 實例，共用同一把鎖避免登出／換帳號與寫回狀態競態。
    val lock = Any()
  }

  private val prefs = context.getSharedPreferences("background-sync", Context.MODE_PRIVATE)
  val scope: String? get() = synchronized(lock) { prefs.getString(SCOPE, null) }

  fun state() = synchronized(lock) {
    val enabled = prefs.getString(SCOPE, null) != null
    // 升級前已開啟排程但沒有起算時間，從首次讀取起計算，避免誤報或永遠不提醒。
    if (enabled && !prefs.contains(ENABLED_AT)) {
      prefs.edit().putLong(ENABLED_AT, System.currentTimeMillis()).apply()
    }
    BackgroundState(
      enabled, prefs.getBoolean(UNMETERED, false), prefs.getBoolean(CHARGING, false),
      prefs.getLong(LAST_RUN, 0).takeIf { it > 0 }?.let(Instant::ofEpochMilli),
      prefs.getBoolean(RETRYING, false), prefs.getString(ATTENTION, null).orEmpty(),
      prefs.getLong(ENABLED_AT, 0), prefs.getInt(RATE, 0)
    )
  }

  fun enable(account: Account, unmetered: Boolean, charging: Boolean, backgroundKiB: Int = 0) = synchronized(lock) {
    require(backgroundKiB >= 0)
    val switched = prefs.getString(SCOPE, null) != account.scope
    val editor = prefs.edit()
    if (switched) {
      editor.putLong(ENABLED_AT, System.currentTimeMillis())
      editor.remove(LAST_RUN).remove(RETRYING).remove(ATTENTION).remove(FAILED).remove(ISSUES)
      onClearAttention()
    }
    editor.putInt(RATE, backgroundKiB).putString(SCOPE, account.scope).putBoolean(UNMETERED, unmetered).putBoolean(CHARGING, charging).apply()
    val constraints = Constraints.Builder()
      .setRequiredNetworkType(if (unmetered) NetworkType.UNMETERED else NetworkType.CONNECTED)
      .setRequiresBatteryNotLow(true)
      .setRequiresCharging(charging)
      .build()
    val request = PeriodicWorkRequestBuilder<BackgroundSyncWorker>(PERIOD_HOURS, TimeUnit.HOURS)
      .setConstraints(constraints).setInputData(workDataOf(SCOPE to account.scope)).addTag(TAG).build()
    enqueueWork("$TAG-${account.scope}", request)
  }

  // 先清除設定，執行中的作業在下一個檢查點就會停下，不必等 WorkManager 送達取消。
  fun disable() = synchronized(lock) {
    prefs.edit().clear().apply()
    cancelWork()
    onClearAttention()
  }

  // 只在排程仍屬於預期帳號時停用並發通知，避免過期背景作業誤關新帳號排程或發出跨帳號通知。
  internal fun disableFor(expectedScope: String, notice: String? = null): Boolean = synchronized(lock) {
    if (prefs.getString(SCOPE, null) != expectedScope) return false
    prefs.edit().clear().apply()
    cancelWork()
    if (notice != null) onAttention(listOf(notice)) else onClearAttention()
    true
  }

  fun keepOnly(account: Account) = synchronized(lock) {
    val current = prefs.getString(SCOPE, null)
    if (current != null && current != account.scope) {
      prefs.edit().clear().apply()
      cancelWork()
      onClearAttention()
    } else if (current == null && (prefs.contains(LAST_RUN) || prefs.contains(RETRYING) || prefs.contains(ATTENTION))) {
      prefs.edit().clear().apply()
      onClearAttention()
    }
  }

  internal fun batch(expectedScope: String, retry: Boolean): BackgroundBatch = synchronized(lock) {
    if (prefs.getString(SCOPE, null) != expectedScope) return BackgroundBatch(null, emptyMap())
    // 新一輪若在 finish 前被系統中止，復跑也不可帶入上一輪的失敗遊戲。
    if (!retry) prefs.edit().remove(FAILED).apply()
    val issues = JSONObject(prefs.getString(ISSUES, null) ?: "{}")
    val failed = if (retry) prefs.getStringSet(FAILED, null)?.toSet() else null
    BackgroundBatch(failed, issues.keys().asSequence().associateWith { issues.getString(it) })
  }

  // 前景查看差異不代表問題已解決。只在雙方一致或完成同步後撤下該遊戲的其他提醒。
  internal fun compared(expectedScope: String, game: Game, synced: Boolean) = synchronized(lock) {
    if (prefs.getString(SCOPE, null) != expectedScope) return@synchronized
    val issues = JSONObject(prefs.getString(ISSUES, null) ?: "{}")
    val resolved = if (synced) issues.remove(game.id) as? String else null
    val previous = prefs.getString(ATTENTION, null).orEmpty()
    val remaining = previous.lines().filterNot {
      it == resolved || it == "${game.name}：超過 24 小時未成功比對"
    }.joinToString("\n")
    prefs.edit().putString(ISSUES, issues.toString()).putString(ATTENTION, remaining).apply()
    if (previous.isNotEmpty() && remaining.isEmpty()) onClearAttention()
  }

  // 相同的待處理事項只提醒一次，畫面上仍會持續顯示。若已登出或換帳號則不寫回狀態與通知。
  internal fun finish(
    expectedScope: String, attention: List<String>, retrying: Boolean, batch: BackgroundBatch? = null
  ): Boolean = synchronized(lock) {
    if (prefs.getString(SCOPE, null) != expectedScope) return false
    val previous = prefs.getString(ATTENTION, null).orEmpty().lines().toSet()
    val items = attention.distinct()
    val fresh = items.filterNot { it in previous }
    val text = items.joinToString("\n")
    prefs.edit().putLong(LAST_RUN, System.currentTimeMillis()).putBoolean(RETRYING, retrying)
      .putStringSet(FAILED, batch?.failed?.takeIf { retrying && it.isNotEmpty() })
      .putString(ISSUES, batch?.let { JSONObject(it.issues).toString() })
      .putString(ATTENTION, text).apply()
    if (attention.isEmpty()) onClearAttention() else if (fresh.isNotEmpty()) onAttention(fresh)
    true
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
    val transfer = Transfer("背景同步", { isStopped || scope == null || settings.scope != scope },
      backgroundKiB = settings.state().backgroundKiB) {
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
    val activeScope = checkNotNull(scope)
    val batch = settings.batch(activeScope, runAttemptCount > 0)
    var retry = false
    try {
      val account = api.restore()
      if (account?.scope != activeScope) {
        settings.disableFor(activeScope)
        return Result.success()
      }
      syncAll(checkNotNull(account), transfer, batch, attention)
      retry = batch.failed.isNotEmpty()
    } catch (e: TransferCancelled) {
      throw e
    } catch (e: Exception) {
      if (e is ApiError && e.status == 401) {
        scope?.let { settings.disableFor(it, "登入已失效，背景同步已關閉。請重新登入後再開啟。") }
        return Result.failure()
      }
      if (isTransient(e)) retry = true else attention += attentionText(e)
    }
    transfer.check()
    val reschedule = retry && runAttemptCount < MAX_ATTEMPTS
    settings.finish(activeScope, attention + batch.issues.values, reschedule, batch)
    return if (reschedule) Result.retry() else Result.success()
  }

  private fun syncAll(
    account: Account, transfer: Transfer, batch: BackgroundBatch, attention: MutableList<String>
  ) {
    val library = Library(applicationContext, account, api)
    try {
      val root = Uri.parse(library.root ?: throw NeedsUser(Attention.ACCESS))
      val documents = Documents(applicationContext.contentResolver, root)
      if (library.dao.pending() != null) throw NeedsUser(Attention.RECOVERY)
      if (documents.accessState() == RootAccess.REVOKED) throw NeedsUser(Attention.ACCESS)
      library.refreshGames()
      val games = library.dao.games()
      val ids = games.map { it.id }.toSet()
      batch.issues.keys.retainAll(ids)
      batch.failed.retainAll(ids)
      for (game in games) {
        transfer.check()
        val id = game.id
        if (!batch.shouldRun(id)) continue
        if (library.dao.pending() != null) throw NeedsUser(Attention.RECOVERY)
        try {
          if (library.dao.targets(id).any { it.hint != null }) syncGame(library, documents, id)
          batch.succeeded(id)
        } catch (e: TransferCancelled) {
          throw e
        } catch (e: Exception) {
          if (e is ApiError && e.status == 401) throw e
          if (isTransient(e)) {
            batch.transient(id)
            if (runAttemptCount >= MAX_ATTEMPTS) batch.issues[id] = "${game.name}：多次同步失敗，請檢查連線"
          } else {
            batch.failed.remove(id)
            batch.issues[id] = "${game.name}：${attentionText(e)}"
          }
        }
      }
    } finally {
      try {
        // 即使伺服器離線，仍依本機上次成功比對的紀錄提醒。
        val state = settings.state()
        val now = System.currentTimeMillis()
        val bound = library.dao.bindings().filter { it.root == library.root }.map { it.targetId }.toSet()
        for (game in library.dao.games()) {
          if (game.isArchived || library.dao.targets(game.id).none { it.id in bound }) continue
          val last = library.settings.getLong("last-compared:${game.id}", 0)
          if (GameActivity(bound = 1, compared = last).overdue(state, now)) {
            attention += "${game.name}：超過 24 小時未成功比對"
          }
        }
      } finally {
        library.close()
      }
    }
  }

  private fun requireActive(library: Library, gameId: String) {
    val fresh = api.json("GET", "/games/$gameId")
    val safe = library.checkRescue(gameId, fresh)
    val trusted = library.checkHistory(gameId, fresh, api)
    if (fresh.archived()) throw NeedsUser(Attention.ARCHIVED)
    if (!safe || !trusted) throw NeedsUser(Attention.PROTECTED)
  }

  private fun syncGame(library: Library, documents: Documents, gameId: String) {
    if (library.earlierDevices.hasRecovery(gameId)) throw NeedsUser(Attention.OLD_RECOVERY)
    if (library.playing(gameId) != null || library.fixed(gameId) || library.deferred(gameId)) throw NeedsUser(Attention.PROTECTED)
    // 必須先於任何會寫入伺服器的步驟；比對會重送待確認的上傳，因此待確認時也要在這裡停下。
    val game = library.refreshGame(gameId)
    if (game.isArchived) throw NeedsUser(Attention.ARCHIVED)
    if (library.historyWarning(gameId) != null) throw NeedsUser(Attention.PROTECTED)
    if (library.dao.targets(gameId).none { it.hint != null }) return
    if (game.conflicts > 0) throw NeedsUser(Attention.CONFLICT)

    val upload = Upload(library, api, documents)
    val scan = upload.scan(game)
    val pause = QuotaPause(applicationContext)
    val fingerprint = quotaFingerprint(scan, library.dao.upload(gameId)?.base)
    val paused = pause.stored(library.account.scope, gameId)
    // 指紋未變就不再重送 POST 或 blob PUT，避免每 6 小時再撞一次配額。
    if (paused != null && paused == fingerprint) throw NeedsUser(Attention.QUOTA)
    val quotaLifted = paused != null && paused != fingerprint
    if (quotaLifted) pause.clear(library.account.scope, gameId)

    val pending = library.dao.upload(gameId)
    if (pending?.pendingSnapshot != null) throw NeedsUser(Attention.PENDING)
    if (pending?.pendingCreateDigest != null && !quotaLifted) throw NeedsUser(Attention.PENDING)

    val review = upload.review(scan, settleConfig = false)
    when (autoStep(review)) {
      AutoStep.NOTHING -> {
        pause.clear(library.account.scope, gameId)
        return
      }
      AutoStep.UPLOAD -> {
        requireActive(library, gameId)
        try {
          upload.submit(review, settleConfig = false)
          pause.clear(library.account.scope, gameId)
        } catch (e: Exception) {
          if (isQuotaExceeded(e)) pause.pause(library.account.scope, gameId, fingerprint)
          throw e
        }
      }
      AutoStep.STAGE -> {
        val restore = Restore(library, api, documents)
        val plan = restore.preview(review.scan.game, Source.LATEST, review = review, stageOnly = true)
        requireActive(library, gameId)
        restore.prefetch(plan)
        throw NeedsUser(Attention.STAGED)
      }
    }
  }
}
