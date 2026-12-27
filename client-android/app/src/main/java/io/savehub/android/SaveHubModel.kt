package io.savehub.android

import android.app.Application
import android.net.Uri
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.job
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.IOException
import java.time.Instant

data class VersionList(
  val source: Source,
  val versions: List<Version>,
  val filter: HistoryFilter = HistoryFilter.COMPLETED
)

data class Screen(
  val account: Account? = null,
  val root: String? = null,
  val rootAccess: RootAccess = RootAccess.NONE,
  val games: List<Game> = emptyList(),
  val game: Game? = null,
  val targets: List<Target> = emptyList(),
  val bindings: List<Binding> = emptyList(),
  val folder: Folder? = null,
  val scan: Scan? = null,
  val review: Review? = null,
  val versions: VersionList? = null,
  val conflicts: List<Conflict>? = null,
  val restore: RestorePlan? = null,
  val pending: RestoreJob? = null,
  val busy: String? = null,
  val message: String? = null
)

class SaveHubModel(application: Application) : AndroidViewModel(application) {
  // Activity 被關閉時，既有的檔案 IO 仍可能在執行；背景同步也使用同一把鎖。
  private val operations = SyncRuntime.operations
  private val api = SyncRuntime.api(application)
  private val schedule = BackgroundSync(application)
  private val resolver = application.contentResolver
  private var library: Library? = null
  private val current get() = checkNotNull(library)

  val transfer = api.transfer.asStateFlow()
  var screen by mutableStateOf(Screen())
    private set

  var background by mutableStateOf(schedule.state())
    private set
  private var foreground = false
  private var followed: Account? = null
  private var live: Job? = null

  init {
    viewModelScope.coroutineContext.job.invokeOnCompletion { library?.close() }
    action("開啟遊戲庫") {
      api.restore()?.let { connect(it) } ?: Screen()
    }
  }

  private fun recoveryScreen(job: RestoreJob) =
    Screen(account = current.account, root = job.root, pending = job)

  // transfer 表示這項操作會收發存檔，需要進度、取消，以及大量傳輸時的前景服務。
  private fun action(label: String, recovery: Boolean = false, transfer: Boolean = false, work: (Screen) -> Screen) {
    if (screen.busy != null) return
    val before = screen.copy(message = null, review = null, restore = null)
    screen = before.copy(busy = label)
    viewModelScope.launch {
      screen = withContext(Dispatchers.IO) {
        operations.withLock {
          try {
            val job = library?.dao?.pending()
            when {
              job != null && !recovery -> recoveryScreen(job)
              transfer -> api.track(Transfer(label) {
                if (it.progress.value.total > LARGE_TRANSFER) TransferWorker.start(getApplication())
              }) { work(before) }
              else -> work(before)
            }
          } catch (cancelled: CancellationException) {
            throw cancelled
          } catch (e: Exception) {
            val job = runCatching { library?.dao?.pending() }.getOrNull()
            val fallback = job?.let(::recoveryScreen)
              ?: before.copy(scan = null, rootAccess = rootAccess(library?.root))
            fallback.copy(message = explain(e))
          }
        }
      }
      background = schedule.state()
      followAccount()
    }
  }

  fun onForeground(active: Boolean) {
    foreground = active
    background = schedule.state()
    followAccount()
  }

  // 只在登入且 app 位於前景時連線與輪詢。
  private fun followAccount() {
    val account = screen.account.takeIf { foreground }
    if (account == followed) return
    followed = account
    live?.cancel()
    live = account?.let {
      viewModelScope.launch {
        try {
          followEvents({ withContext(Dispatchers.IO) { operations.withLock { api.events() } } }, ::reread)
        } catch (e: ApiError) {
          if (screen.busy == null) screen = screen.copy(message = explain(e))
        }
      }
    }
  }

  // 提示與輪詢共用的被動重讀：只更新畫面上的伺服器資料，不掃描、不傳輸，也不重送待確認的請求。
  private suspend fun reread() {
    while (true) {
      while (screen.busy != null) delay(500)
      background = schedule.state()
      val before = screen
      val updated = withContext(Dispatchers.IO) { operations.withLock { fetch(before) } } ?: return
      // 期間若有操作或切換畫面就捨棄結果重來，避免舊資料蓋過新畫面。
      if (screen === before) {
        screen = updated
        return
      }
    }
  }

  private fun fetch(before: Screen): Screen? {
    val library = library ?: return null
    if (library.account != before.account || library.dao.pending() != null) return null
    library.refreshGames()
    val id = before.game?.id ?: return before.copy(games = library.dao.games())
    if (library.dao.games().none { it.id == id }) return cached().copy(message = "這款遊戲已從伺服器移除")
    library.refreshGame(id)
    val fresh = cached(id)
    return before.copy(
      games = fresh.games, game = fresh.game, targets = fresh.targets, bindings = fresh.bindings,
      versions = before.versions?.let {
        if (it.source == Source.HISTORY) it.copy(versions = library.history(id, it.filter)) else it
      },
      conflicts = before.conflicts?.let { Conflicts(library, api).open(id) }
    )
  }

  fun setBackground(enabled: Boolean, unmetered: Boolean, charging: Boolean) {
    val account = screen.account ?: return
    if (enabled) schedule.enable(account, unmetered, charging) else schedule.disable()
    background = schedule.state()
  }

  private fun explain(e: Exception): String = when (e) {
    is ApiError -> when (e.code) {
      "token_invalid", "token_expired" -> "登入已失效，請回到遊戲庫登出並重新登入"
      "target_link_required" -> "此位置與遠端存檔不同，已停止上傳"
      "empty_target_unconfirmed" -> "為避免清空遠端目標，已停止上傳"
      "latest_changed" -> "伺服器最新版已變更，請重新比對後再選擇"
      "conflict_already_resolved", "conflict_not_found" -> "此衝突已處理或不存在，已重新讀取清單"
      "snapshot_not_completed" -> "此版本尚未完成或已失效，無法執行操作"
      "snapshot_blobs_missing" -> "伺服器缺少部分存檔檔案，無法執行操作"
      "snapshot_not_found" -> "找不到指定版本，可能已被清理"
      "upload_offset_mismatch" -> "上傳續傳位置與伺服器不一致，請重新上傳"
      "upload_in_progress" -> "相同檔案正由其他連線上傳中，請稍後重試"
      "blob_hash_mismatch" -> "上傳檔案校驗失敗，請確認遊戲已關閉後重試"
      "storage_full" -> "伺服器儲存空間不足，請先清理空間後再上傳"
      "storage_unavailable" -> "伺服器儲存區無法使用，請檢查 NAS 狀態"
      "server_busy" -> "伺服器忙碌中，請稍後重試"
      "config_outdated" -> "同步目標設定已更新，請重新掃描後再試"
      else -> e.message ?: "伺服器無法處理請求"
    }
    is SecurityException -> "無法存取遊戲庫，請重新授權原本的資料夾"
    is UnsupportedOperationException -> "檔案供應者不支援這項操作，請改用內部儲存空間的資料夾"
    is IOException -> "讀寫失敗，請檢查網路和存檔位置後重試"
    is IllegalArgumentException, is IllegalStateException -> e.message ?: "操作失敗"
    else -> "無法完成操作，請重新登入或稍後重試"
  }

  private fun rootAccess(root: String?): RootAccess {
    if (root == null) return RootAccess.NONE
    return runCatching { Documents(resolver, Uri.parse(root)).accessState() }.getOrDefault(RootAccess.REVOKED)
  }

  private fun cached(id: String? = null): Screen {
    val games = current.dao.games()
    val selected = games.find { it.id == id }
    return Screen(
      account = current.account, root = current.root, rootAccess = rootAccess(current.root),
      games = games, game = selected,
      targets = selected?.let { current.dao.targets(it.id) }.orEmpty(),
      bindings = current.dao.bindings()
    )
  }

  private fun connect(account: Account): Screen {
    schedule.keepOnly(account)
    library?.close()
    library = Library(getApplication(), account, api)
    current.dao.pending()?.let { return recoveryScreen(it) }
    return reload(null)
  }

  private fun reload(id: String?): Screen {
    return try {
      if (id == null) {
        current.refreshGames()
      } else {
        current.reconcilePendingUpload(id)
        current.refreshGame(id)
      }
      cached(id)
    } catch (e: Exception) {
      cached(id).copy(message = "顯示本機快取。進度未更新。\n${explain(e)}")
    }
  }

  fun login(server: String, user: String, password: String, device: String) = action("登入中") {
    connect(api.login(server, user, password, device))
  }

  fun logout() {
    if (screen.busy != null) return
    // 登出要等同步鎖，因此先撤銷排程，讓執行中的背景同步停下。
    schedule.disable()
    action("登出中") {
      val failure = runCatching { api.logout() }.exceptionOrNull()
      current.close()
      library = null
      Screen(message = if (failure != null) "已離開帳號，無法確認伺服器登出狀態" else null)
    }
  }

  fun refresh() = action("更新中") { reload(it.game?.id) }
  fun select(game: Game) = action("讀取同步目標") { reload(game.id) }
  fun createGame(name: String) = action("新增遊戲") { cached(current.createGame(name).id) }

  fun createTarget(key: String, directory: Boolean) = action("新增同步目標") {
    val id = checkNotNull(it.game).id
    current.createTarget(id, key.trim(), directory)
    cached(id)
  }

  private fun documents(): Documents {
    val uri = checkNotNull(current.root) { "請先選取遊戲庫資料夾" }
    return Documents(resolver, Uri.parse(uri))
  }

  fun authorize(uri: Uri) = action("保存遊戲庫權限", recovery = true) { state ->
    val pending = current.dao.pending()
    check(pending == null || uri.toString() == pending.root) { "請選擇中斷操作所使用的原遊戲庫" }
    val previous = current.root
    val writable = Documents(resolver, uri).authorize(requireWrite = pending != null)
    current.setRoot(uri.toString())
    val changed = previous != null && previous != uri.toString()
    if (changed) releaseTreePermission(resolver, Uri.parse(previous))
    if (pending != null) {
      recoveryScreen(pending).copy(message = "已重新授權原遊戲庫，請繼續復原")
    } else {
      val note = when {
        changed && writable -> "已更換遊戲庫。請重新指定各遊戲的存檔位置。"
        changed -> "已更換遊戲庫，但僅取得讀取權限（下載或還原前請重新授權寫入）。請重新指定各遊戲的存檔位置。"
        previous != null && writable -> "已重新授權遊戲庫。"
        previous != null -> "已重新授權遊戲庫，但僅取得讀取權限；下載或還原需要寫入權限。"
        writable -> "已保存遊戲庫。"
        else -> "已保存遊戲庫，但僅取得讀取權限；下載或還原需要寫入權限。"
      }
      cached(if (changed) null else state.game?.id).copy(message = note)
    }
  }

  fun browse(target: Target, path: String = "") = action("讀取資料夾") {
    it.copy(folder = documents().browse(target, path), scan = null)
  }

  fun bind(target: Target, path: String) = action("指定存檔位置") {
    current.bind(target, documents().binding(target, path))
    cached(target.gameId)
  }

  fun unbind(target: Target) = action("解除綁定") {
    current.unbind(target)
    cached(target.gameId)
  }

  fun back() {
    if (screen.busy != null) return
    val folder = screen.folder
    when {
      screen.restore != null -> screen = screen.copy(restore = null)
      screen.conflicts != null -> screen = screen.copy(conflicts = null, message = null)
      screen.versions != null -> screen = screen.copy(versions = null, message = null)
      screen.review != null -> screen = screen.copy(review = null)
      folder != null && folder.path.isNotEmpty() -> browse(folder.target, folder.path.substringBeforeLast('/', ""))
      folder != null -> screen = screen.copy(folder = null, message = null)
      else -> screen = screen.copy(game = null, targets = emptyList(), scan = null, message = null)
    }
  }

  fun cancelBrowser() {
    if (screen.busy == null) screen = screen.copy(folder = null, message = null)
  }

  private fun uploader() = Upload(current, api, documents())

  fun scan() = action("掃描存檔並計算 SHA-256") {
    val scan = uploader().scan(checkNotNull(it.game))
    it.copy(scan = scan)
  }

  fun compare() = action("比對遠端版本") {
    val scan = checkNotNull(it.scan)
    val review = try {
      uploader().review(scan)
    } catch (e: ApiError) {
      if (e.code != "conflict_open") throw e
      return@action conflictList(scan.game.id, e.message)
    }
    cached(review.scan.game.id).copy(scan = review.scan, review = review)
  }

  fun upload(review: Review) = action("複查並上傳存檔", transfer = true) {
    try {
      uploader().submit(review)
    } catch (e: ApiError) {
      if (e.code != "snapshot_conflict" && e.code != "conflict_open") throw e
      return@action conflictList(review.scan.game.id, e.message)
    }
    val updated = reload(review.scan.game.id)
    updated.copy(message = updated.message ?: "已同步至伺服器")
  }

  fun repairMissing() = action("檢查並補傳遺失存檔", transfer = true) { state ->
    val game = checkNotNull(state.game)
    val message = try {
      MissingRepair(current, api, documents()).repair(game)
    } catch (e: ApiError) {
      if (e.code != "snapshot_conflict" && e.code != "conflict_open") throw e
      return@action conflictList(game.id, e.message)
    }
    val updated = reload(game.id)
    updated.copy(message = listOfNotNull(message, updated.message).joinToString("\n"))
  }

  fun chooseRemote(review: Review) = action("比對選定目標的遠端版本") {
    val game = review.scan.game
    val plan = Restore(current, api, documents()).preview(game, Source.LATEST, review = review)
    cached(game.id).copy(restore = plan)
  }

  private fun conflictList(gameId: String, message: String? = null): Screen {
    current.reconcilePendingUpload(gameId)
    current.refreshGame(gameId)
    val conflicts = Conflicts(current, api).open(gameId)
    return cached(gameId).copy(conflicts = conflicts, message = message)
  }

  fun conflicts() = action("讀取衝突版本") {
    conflictList(checkNotNull(it.game).id)
  }

  fun resolve(conflict: Conflict, choice: Resolution) = action("處理同步衝突") { state ->
    val game = checkNotNull(state.game)
    check(game.id == conflict.gameId && conflict in state.conflicts.orEmpty())
    val resultId = try {
      Conflicts(current, api).resolve(conflict, choice)
    } catch (e: ApiError) {
      if (e.code !in setOf("latest_changed", "conflict_already_resolved", "conflict_not_found")) throw e
      return@action conflictList(game.id, explain(e))
    }
    val updated = reload(game.id)
    val message = if (choice == Resolution.SUBMITTED) "已將衝突版本發布為最新版" else "已保留伺服器最新版"
    if (!conflict.fromHere || choice == Resolution.SUBMITTED) {
      return@action updated.copy(message = listOfNotNull("$message。本機檔案未變更。", updated.message).joinToString("\n"))
    }
    // 已解決的請求重送可能取得較早的結果。絕不將未經確認的新版套用到本機。
    if (resultId != conflict.latest.id || updated.game?.latestId != resultId) {
      return@action updated.copy(message = "衝突已解決，最新版本可能已變更。請重新比對後下載。")
    }
    try {
      val plan = Restore(current, api, documents()).preview(game, Source.LATEST)
      check(plan.version.id == resultId) { "伺服器最新版已變更，請重新下載" }
      cached(game.id).copy(restore = plan, message = "已解決衝突。請確認是否將此版本套用到本機。")
    } catch (e: Exception) {
      updated.copy(message = "衝突已解決，本機尚未套用。請稍後選擇「下載最新版」。\n${explain(e)}")
    }
  }

  fun versions(source: Source, filter: HistoryFilter = HistoryFilter.COMPLETED) = action("讀取版本清單") {
    val id = checkNotNull(it.game).id
    val items = when (source) {
      Source.BACKUP -> current.dao.backups(id).map { backup ->
        Version(backup.id, "本機備份", Instant.ofEpochMilli(backup.created).toString(), null, backup.files)
      }
      Source.HISTORY -> {
        current.refreshGame(id)
        current.history(id, filter)
      }
      Source.LATEST -> error("請直接選擇下載最新版")
    }
    val activeFilter = if (source == Source.HISTORY) filter else HistoryFilter.COMPLETED
    cached(id).copy(versions = VersionList(source, items, activeFilter))
  }

  fun pin(version: Version, pinned: Boolean) = action(if (pinned) "釘選版本" else "取消釘選") { state ->
    val game = checkNotNull(state.game)
    val list = checkNotNull(state.versions)
    check(list.source == Source.HISTORY && version in list.versions)
    val rescued = pinned && list.filter == HistoryFilter.TRASHED
    val updated = current.pin(version.id, pinned)
    val nextFilter = if (rescued) HistoryFilter.COMPLETED else list.filter
    current.refreshGame(game.id)
    val items = current.history(game.id, nextFilter)
    val note = when {
      rescued -> "已釘選救回，已移至「已完成」分頁，可還原本機或發布為最新版。"
      pinned -> "已釘選，此版本不會被自動清理。"
      updated.purgeAt != null -> "已取消釘選，此版本已移入「待清理」寬限期。"
      else -> "已取消釘選。"
    }
    cached(game.id).copy(versions = VersionList(Source.HISTORY, items, nextFilter), message = note)
  }

  fun preview(source: Source, id: String? = null) = action("掃描並比對本機存檔") {
    val plan = Restore(current, api, documents()).preview(checkNotNull(it.game), source, id)
    cached(plan.scan.game.id).copy(versions = it.versions, restore = plan)
  }

  fun publish(version: Version) = action("發布歷史版本") { state ->
    val game = checkNotNull(state.game)
    val list = checkNotNull(state.versions)
    check(list.source == Source.HISTORY && version in list.versions)
    val published = try {
      current.publish(game, version)
    } catch (e: ApiError) {
      if (e.code != "latest_changed") throw e
      val updated = reload(game.id)
      return@action updated.copy(message = listOfNotNull(explain(e), updated.message).joinToString("\n"))
    }
    val updated = reload(game.id)
    // 重送取得的是原本的發布結果，之後可能又有更新。
    val message = if (updated.message == null && updated.game?.latestId != published) {
      "先前的發布已完成，但之後最新版又有更新。若仍要發布此版本，請核對目前的最新版後重新操作。"
    } else "已發布為最新版。本機存檔未變更，如需套用請選擇「下載最新版」。"
    updated.copy(message = listOfNotNull(message, updated.message).joinToString("\n"))
  }

  fun restore(plan: RestorePlan) = action("驗證檔案、備份並套用版本", transfer = true) {
    val result = Restore(current, api, documents()).apply(plan)
    cached(plan.scan.game.id).copy(message = result)
  }

  fun recover() = action("回復中斷前的存檔", recovery = true) {
    val job = checkNotNull(current.dao.pending())
    val original = Documents(resolver, Uri.parse(job.root))
    val preserved = Backups(current, original, job.gameId).recover(job, keepUnknown = true)
    val message = if (preserved == 0) "已復原中斷前的存檔" else
      "已保留 $preserved 個無法辨識的變更。請在上傳前檢查存檔，必要時還原本機備份。"
    cached(job.gameId).copy(message = message)
  }
}
