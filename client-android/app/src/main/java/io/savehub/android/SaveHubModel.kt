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
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.job
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.File
import java.io.IOException
import java.time.Instant
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean

data class VersionList(
  val source: Source,
  val versions: List<Version>,
  val filter: HistoryFilter = HistoryFilter.COMPLETED,
  // 有值代表無法連線而顯示快取，內容是該時間讀到的，只供瀏覽。
  val cachedAt: Long? = null,
  val backupRows: List<Backup> = emptyList(),
  val backupComparison: Map<String, Boolean?>? = null
)

data class NoteEdit(val version: Version, val draft: String = version.note)

data class Screen(
  val account: Account? = null,
  val root: String? = null,
  val rootAccess: RootAccess = RootAccess.NONE,
  val games: List<Game> = emptyList(),
  val activity: Map<String, GameActivity> = emptyMap(),
  val game: Game? = null,
  val targets: List<Target> = emptyList(),
  val bindings: List<Binding> = emptyList(),
  val folder: Folder? = null,
  val scan: Scan? = null,
  val review: Review? = null,
  val resumePreview: ResumePreview? = null,
  val versions: VersionList? = null,
  val noteEdit: NoteEdit? = null,
  val stagedExport: StagedExport? = null,
  val historyFiles: HistoryFileList? = null,
  val conflicts: List<Conflict>? = null,
  val restore: RestorePlan? = null,
  val pending: RestoreJob? = null,
  val busy: String? = null,
  val message: String? = null,
  val storage: StorageInfo? = null,
  val serverSettings: ServerSettingsState? = null,
  val gameSettings: GameSettingsState? = null,
  val pendingUploadGameIds: Set<String> = emptySet(),
  val pendingConfirmGameIds: Set<String> = emptySet(),
  val resumableUploadGameIds: Set<String> = emptySet(),
  val sessionExpired: Boolean = false,
  val playing: Boolean = false,
  val localProtectionOnly: Boolean = false,
  val fixed: Boolean = false,
  val deferred: Boolean = false,
  val playPreview: PlayPreview? = null,
  val backupLimit: Int = DEFAULT_BACKUP_LIMIT
)

class SaveHubModel(application: Application) : AndroidViewModel(application) {
  // Activity 被關閉時，既有的檔案 IO 仍可能在執行；背景同步也使用同一把鎖。
  private val operations = SyncRuntime.operations
  private val api = SyncRuntime.api(application)
  private val schedule = BackgroundSync(application)
  private val snapshotNotes = SnapshotNotes(api)
  private val snapshotExporter = SnapshotExporter(application, api)
  private val resolver = application.contentResolver
  private var library: Library? = null
  private var lastStorage: StorageInfo? = null
  // 供診斷匯出使用，只留在記憶體且不含錯誤訊息原文。
  private val failures = ConcurrentHashMap<String, String>()
  private val current get() = checkNotNull(library)

  private val screenTransfer = MutableStateFlow<Transfer?>(null)
  val transfer = screenTransfer.asStateFlow()
  val ongoingTransfer = api.transfer.asStateFlow()
  val offlineBackups = OfflineBackupController(this)
  var screen by mutableStateOf(Screen())
    private set

  var background by mutableStateOf(schedule.state())
    private set
  var attentionRequested by mutableStateOf(false)
  private val updateStore = AppUpdateStore(application)
  private val updateInstaller = AppUpdateInstaller(application)
  private val updateClient = AppUpdateClient(
    "SaveHub-Android/${runCatching { updateInstaller.installed().versionName }.getOrDefault("0")}",
    updateStore
  )
  private val updateCancel = AtomicBoolean(false)
  private var autoUpdateChecked = false
  internal var update by mutableStateOf(
    AppUpdateUiState(
      settings = updateStore.settings(),
      installedVersion = runCatching { updateInstaller.installed().versionName }.getOrDefault(""),
      canInstallPackages = updateInstaller.canRequestInstalls()
    )
  )
    private set

  fun showAttention() {
    background = schedule.state()
    attentionRequested = true
  }

  private var foreground = false
  private var followed: Account? = null
  private var live: Job? = null

  init {
    viewModelScope.coroutineContext.job.invokeOnCompletion {
      snapshotExporter.cleanupAll()
      library?.close()
      AppUpdateEvents.listener = null
    }
    AppUpdateEvents.listener = { success, message ->
      viewModelScope.launch {
        val ready = !success && updateApkFile().isFile && update.release != null
        update = update.copy(
          phase = when {
            success -> AppUpdatePhase.IDLE
            ready -> AppUpdatePhase.READY
            else -> AppUpdatePhase.FAILED
          },
          message = message,
          canInstallPackages = updateInstaller.canRequestInstalls()
        )
      }
    }
    viewModelScope.launch(Dispatchers.IO) { updateInstaller.abandonUncommittedSessions() }
    viewModelScope.launch(Dispatchers.IO) {
      while (true) {
        delay(300_000L)
        operations.withLock {
          val lib = library ?: return@withLock
          if (lib.dao.pending() != null) return@withLock
          for (game in lib.shownGames()) {
            if (lib.playing(game.id) == null && !lib.fixed(game.id) && !lib.deferred(game.id)) continue
            try {
              PlayProtection(lib, api, documents()).renew(game)
            } catch (e: CancellationException) {
              throw e
            } catch (_: Exception) {
              failures[game.id] = "play_backup"
            }
          }
        }
      }
    }
    action("開啟遊戲庫") {
      snapshotExporter.cleanupAll()
      api.restore()?.let { connect(it) } ?: Screen()
    }
    maybeAutoCheckUpdate()
  }

  internal fun setUpdateSettings(settings: AppUpdateSettings) {
    updateStore.save(settings)
    update = update.copy(settings = settings)
  }

  internal fun refreshUpdatePermission() {
    val allowed = updateInstaller.canRequestInstalls()
    val downloaded = update.phase == AppUpdatePhase.READY || (update.release != null && updateApkFile().isFile)
    update = update.copy(
      canInstallPackages = allowed,
      phase = if (downloaded && update.phase == AppUpdatePhase.FAILED) AppUpdatePhase.READY else update.phase,
      message = if (allowed && update.message?.contains("安裝未知應用程式") == true) null else update.message
    )
  }

  internal fun openUnknownSources() {
    if (update.phase != AppUpdatePhase.READY && !(update.release != null && updateApkFile().isFile)) return
    try {
      getApplication<Application>().startActivity(updateInstaller.unknownSourcesIntent())
    } catch (_: android.content.ActivityNotFoundException) {
      update = update.copy(message = "請在系統設定中允許 SaveHub 安裝未知應用程式。")
    }
  }

  internal fun updateInstallBlocked() =
    screen.busy != null || screen.pending != null || operations.isLocked

  internal fun checkUpdate() = runUpdateCheck(manual = true)

  private fun maybeAutoCheckUpdate() {
    if (autoUpdateChecked || !update.settings.autoCheck) return
    autoUpdateChecked = true
    runUpdateCheck(manual = false)
  }

  private fun runUpdateCheck(manual: Boolean) {
    if (update.phase == AppUpdatePhase.CHECKING || update.phase == AppUpdatePhase.DOWNLOADING ||
      update.phase == AppUpdatePhase.INSTALLING) return
    update = update.copy(phase = AppUpdatePhase.CHECKING, message = if (manual) null else update.message)
    viewModelScope.launch(Dispatchers.IO) {
      try {
        val installed = updateInstaller.installed()
        val release = updateClient.fetchLatest()
        val newer = newerRelease(installed.versionName, release)
        if (newer == null) {
          updateApkFile().delete()
          withContext(Dispatchers.Main) {
            update = update.copy(
              installedVersion = installed.versionName,
              phase = AppUpdatePhase.UP_TO_DATE,
              release = null,
              message = null,
              canInstallPackages = updateInstaller.canRequestInstalls()
            )
          }
          return@launch
        }
        val ready = updateApkFile().takeIf { file ->
          runCatching {
            verifyDownloadedApk(file, newer)
            verifyApkIdentity(installed, updateInstaller.inspect(file), newer)
          }.isSuccess
        }
        withContext(Dispatchers.Main) {
          update = update.copy(
            installedVersion = installed.versionName,
            phase = if (ready != null) AppUpdatePhase.READY else AppUpdatePhase.AVAILABLE,
            release = newer,
            message = null,
            canInstallPackages = updateInstaller.canRequestInstalls()
          )
        }
        if (ready == null && update.settings.autoDownload) {
          withContext(Dispatchers.Main) { downloadUpdate() }
        }
      } catch (e: CancellationException) {
        throw e
      } catch (e: Exception) {
        withContext(Dispatchers.Main) {
          update = update.copy(phase = AppUpdatePhase.FAILED, message = explainUpdateFailure(e))
        }
      }
    }
  }

  internal fun downloadUpdate() {
    val release = update.release ?: return
    if (update.phase == AppUpdatePhase.DOWNLOADING || update.phase == AppUpdatePhase.INSTALLING) return
    updateCancel.set(false)
    update = update.copy(phase = AppUpdatePhase.DOWNLOADING, downloaded = 0, total = release.apkSize, message = null)
    viewModelScope.launch(Dispatchers.IO) {
      try {
        val destination = updateApkFile()
        updateClient.download(release, destination, updateCancel) { downloaded, total ->
          viewModelScope.launch(Dispatchers.Main) {
            if (update.phase == AppUpdatePhase.DOWNLOADING) {
              update = update.copy(downloaded = downloaded, total = total)
            }
          }
        }
        val installed = updateInstaller.installed()
        verifyApkIdentity(installed, updateInstaller.inspect(destination), release)
        withContext(Dispatchers.Main) {
          update = update.copy(
            phase = AppUpdatePhase.READY,
            downloaded = release.apkSize,
            total = release.apkSize,
            message = null,
            canInstallPackages = updateInstaller.canRequestInstalls()
          )
        }
      } catch (e: CancellationException) {
        throw e
      } catch (e: Exception) {
        updateApkFile().delete()
        withContext(Dispatchers.Main) {
          update = update.copy(
            phase = if (e.message == "已取消下載") AppUpdatePhase.AVAILABLE else AppUpdatePhase.FAILED,
            message = explainUpdateFailure(e),
            release = release
          )
        }
      }
    }
  }

  internal fun cancelUpdateDownload() {
    updateCancel.set(true)
  }

  internal fun installUpdate() {
    val release = update.release ?: return
    if (update.phase != AppUpdatePhase.READY) return
    if (updateInstallBlocked()) {
      update = update.copy(message = "同步、還原、復原或背景作業進行中時不能安裝更新。")
      return
    }
    refreshUpdatePermission()
    if (!update.canInstallPackages) {
      update = update.copy(phase = AppUpdatePhase.READY, message = "請先允許 SaveHub 安裝未知應用程式。")
      return
    }
    update = update.copy(phase = AppUpdatePhase.INSTALLING, message = null)
    viewModelScope.launch(Dispatchers.IO) {
      if (!operations.tryLock()) {
        withContext(Dispatchers.Main) {
          update = update.copy(phase = AppUpdatePhase.READY, message = "背景作業進行中，請稍後重試。")
        }
        return@launch
      }
      try {
        updateInstaller.install(updateApkFile(), release)
      } catch (e: Exception) {
        withContext(Dispatchers.Main) {
          update = update.copy(
            phase = if (updateApkFile().isFile) AppUpdatePhase.READY else AppUpdatePhase.FAILED,
            message = explainUpdateFailure(e),
            canInstallPackages = updateInstaller.canRequestInstalls()
          )
        }
      } finally {
        operations.unlock()
      }
    }
  }

  private fun updateApkFile() = File(getApplication<Application>().filesDir, "updates/$UPDATE_APK_NAME")

  private fun recoveryScreen(job: RestoreJob) =
    Screen(account = current.account, root = job.root, pending = job)

  // transfer 表示這項操作會收發存檔，需要進度、取消，以及大量傳輸時的前景服務。
  private fun action(
    label: String, recovery: Boolean = false, transfer: Boolean = false, resumable: Boolean = true,
    work: (Screen) -> Screen
  ) {
    if (screen.busy != null) return
    val before = screen.copy(message = null, review = null, resumePreview = null, restore = null, sessionExpired = false)
    screen = before.copy(busy = label)
    viewModelScope.launch {
      screen = withContext(Dispatchers.IO) {
        operations.withLock {
          try {
            val job = library?.dao?.pending()
            val result = when {
              job != null && !recovery -> recoveryScreen(job)
              transfer -> api.track(Transfer(label, resumable = resumable) {
                if (it.progress.value.total > LARGE_TRANSFER) TransferWorker.start(getApplication(), it)
              }, screenTransfer) { work(before) }
              else -> work(before)
            }
            val game = result.game
            if (game != null && result.account != null &&
              (result.activity[game.id]?.compared ?: 0) > (before.activity[game.id]?.compared ?: 0)) {
              val same = result.review?.let {
                it.changed == 0 && it.removed.isEmpty() && it.remoteChanges.isEmpty() &&
                  it.first.isEmpty() && it.unlinked.isEmpty() && it.historyWarning == null && !it.held &&
                  !game.hasMissingBlobs && game.conflicts == 0
              } == true
              schedule.compared(result.account.scope, game, synced = same)
            }
            if (result.account == null) lastStorage = null
            else if (result.storage != null) lastStorage = result.storage
            val pendingUploads = if (result.account != null) currentPendingUploadIds() else emptySet()
            result.copy(
              storage = if (result.account != null) result.storage ?: lastStorage else null,
              pendingUploadGameIds = pendingUploads,
              pendingConfirmGameIds = if (result.account != null) currentPendingConfirmIds() else emptySet(),
              resumableUploadGameIds = if (result.account != null) currentResumableUploadIds() else emptySet()
            )
          } catch (cancelled: CancellationException) {
            throw cancelled
          } catch (e: Exception) {
            val job = runCatching { library?.dao?.pending() }.getOrNull()
            val fallback = job?.let(::recoveryScreen)
              ?: before.copy(
                scan = null, rootAccess = rootAccess(library?.root),
                // 操作途中可能剛記下暫停，畫面要立即提供比對與恢復同步。
                deferred = before.game?.let { library?.deferred(it.id) } ?: before.deferred
              )
            val pendingUploads = if (fallback.account != null) {
              runCatching { currentPendingUploadIds() }.getOrDefault(fallback.pendingUploadGameIds)
            } else emptySet()
            fallback.copy(
              message = explain(e),
              storage = if (fallback.account != null) fallback.storage ?: lastStorage else null,
              pendingUploadGameIds = pendingUploads,
              pendingConfirmGameIds = if (fallback.account != null) {
                runCatching { currentPendingConfirmIds() }.getOrDefault(fallback.pendingConfirmGameIds)
              } else emptySet(),
              resumableUploadGameIds = if (fallback.account != null) {
                runCatching { currentResumableUploadIds() }.getOrDefault(fallback.resumableUploadGameIds)
              } else emptySet(),
              sessionExpired = isSessionExpiredError(e)
            )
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
    if (active) refreshUpdatePermission()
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
          // 忙碌中的 401 可能只是換發競態；等目前操作結束後再確認，避免前景重讀永久停擺。
          if (e.status == 401 && screen.busy != null) {
            while (screen.busy != null) delay(500)
            try {
              reread()
              if (followed == account && foreground) {
                followEvents({ withContext(Dispatchers.IO) { operations.withLock { api.events() } } }, ::reread)
              }
              return@launch
            } catch (retry: ApiError) {
              if (screen.busy == null) {
                screen = screen.copy(message = explain(retry), sessionExpired = isSessionExpiredError(retry))
              }
              return@launch
            }
          }
          if (screen.busy == null) screen = screen.copy(message = explain(e), sessionExpired = isSessionExpiredError(e))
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
      val updated = try {
        withContext(Dispatchers.IO) { operations.withLock { fetch(before) } } ?: return
      } catch (e: ApiError) {
        if (e.status == 401 && screen.busy != null) continue
        throw e
      }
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
    val id = before.game?.id ?: return before.withGame(cached())
    val game = library.shownGames().find { it.id == id }
      ?: return cached().copy(message = "這款遊戲已從伺服器移除", storage = before.storage)
    if (game.remoteMissing) return before.withGame(cached(id))
    library.refreshGame(id)
    val updated = before.withGame(cached(id), library.historyWarning(id))
    return updated.copy(
      versions = updated.versions?.let {
        if (it.source == Source.HISTORY) it.copy(versions = library.history(id, it.filter), cachedAt = null) else it
      },
      conflicts = before.conflicts?.let { Conflicts(library, api).open(id) }
    )
  }

  // 無法重新讀取時沿用原畫面。
  private fun latestOr(state: Screen): Screen = runCatching {
    val id = checkNotNull(state.game).id
    current.refreshGame(id)
    state.withGame(cached(id), current.historyWarning(id))
  }.getOrDefault(state)

  fun setBackground(enabled: Boolean, unmetered: Boolean, charging: Boolean, backgroundKiB: Int) {
    val account = screen.account ?: return
    if (enabled) schedule.enable(account, unmetered, charging, backgroundKiB) else schedule.disable()
    background = schedule.state()
  }

  private fun explain(e: Exception): String {
    failures[screen.game?.id.orEmpty()] = failureCode(e)
    explainServerSettingsError(e)?.let { return it }
    return when (e) {
    is ApiError -> when (e.code) {
      "token_invalid", "token_expired" -> "登入已失效，請回到遊戲庫登出並重新登入"
      "target_link_required" -> "此位置與遠端存檔不同，已停止上傳"
      "empty_target_unconfirmed" -> "為避免清空遠端目標，已停止上傳"
      "latest_changed" -> "伺服器最新版已變更，請重新比對後再選擇"
      "conflict_already_resolved", "conflict_not_found" -> "此衝突已處理或不存在，已重新讀取清單"
      "game_archived" -> "遊戲已封存，同步已暫停。仍可瀏覽、還原或匯出版本，其他操作請先解封。"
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
  }

  private fun rootAccess(root: String?): RootAccess {
    if (root == null) return RootAccess.NONE
    return runCatching { Documents(resolver, Uri.parse(root)).accessState() }.getOrDefault(RootAccess.REVOKED)
  }

  private fun cached(id: String? = null): Screen {
    val games = current.shownGames()
    val selected = games.find { it.id == id }
    val bindings = current.dao.bindings()
    val session = id?.let { current.playing(it) }
    return Screen(
      account = current.account, root = current.root, rootAccess = rootAccess(current.root),
      games = games, game = selected, playing = session != null, fixed = id?.let(current::fixed) == true,
      deferred = id?.let(current::deferred) == true,
      localProtectionOnly = session != null && (session.isNull("revision") || session.optBoolean("unconfirmed")),
      targets = selected?.let { current.dao.targets(it.id) }.orEmpty(),
      bindings = bindings, activity = current.gameActivity(games, bindings), backupLimit = current.backupLimit
    )
  }

  private fun connect(account: Account): Screen {
    schedule.keepOnly(account)
    failures.clear()
    library?.close()
    lastStorage = null
    library = Library(getApplication(), account, api)
    current.dao.pending()?.let { return recoveryScreen(it) }
    val loaded = reload(null)
    val storage = if (loaded.sessionExpired) null else fetchStorageQuietly()
    if (storage != null) lastStorage = storage
    return loaded.copy(storage = storage)
  }

  // 供自架遊戲清單沿用同一個 Api 與 refresh token 狀態，並與掃描、上傳、還原共用同一序列鎖。
  internal suspend fun <T> catalogSession(
    allowDuringRecovery: Boolean = false,
    work: (Api, Library, android.content.Context) -> T
  ): T = withContext(Dispatchers.IO) {
    operations.withLock {
      val lib = checkNotNull(library) { "遊戲庫尚未初始化，請稍後再試" }
      if (!allowDuringRecovery) {
        check(lib.dao.pending() == null) { "上次還原尚未復原完成，請先完成主畫面的復原操作後再使用遊戲清單" }
      }
      work(api, lib, getApplication<Application>())
    }
  }

  // 不經 action：未登入或等待復原時也要能匯出，且不改變目前畫面。
  internal suspend fun diagnostics(): String = withContext(Dispatchers.IO) {
    operations.withLock {
      diagnosticsReport(getApplication(), library, rootAccess(library?.root), schedule.state(), failures)
    }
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
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      cached(id).copy(
        message = "顯示本機快取。進度未更新。\n${explain(e)}",
        sessionExpired = isSessionExpiredError(e)
      )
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
      val leftover = leaveLibrary()
      val failure = runCatching { api.logout() }.exceptionOrNull()
      val note = if (failure != null) "已離開帳號，無法確認伺服器登出狀態" else null
      Screen(message = listOfNotNull(note, leftover).joinToString("\n").ifEmpty { null })
    }
  }

  // 登出後不留下匯出暫存與離線歷史。必須在清除登入資訊前呼叫，程序若中途被終止才不會留下已登出帳號的資料。綁定、同步基準與本機備份仍保留，同一帳號在這台裝置重新登入後可繼續使用。
  private fun leaveLibrary(): String? {
    attentionRequested = false
    failures.clear()
    snapshotExporter.cleanupAll()
    val failure = runCatching { current.clearHistoryCache() }.exceptionOrNull()
    current.close()
    library = null
    return if (failure != null) "無法清除這台裝置的離線歷史版本。重新登入後再登出可再試一次" else null
  }

  fun refresh() = action("更新中") { state ->
    val loaded = reload(state.game?.id)
    if (state.game == null && !loaded.sessionExpired) {
      val storage = fetchStorageQuietly()
      if (storage != null) lastStorage = storage
      loaded.copy(storage = storage ?: lastStorage)
    } else loaded
  }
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
      screen.stagedExport != null -> cancelExport()
      screen.restore != null -> screen = screen.copy(restore = null)
      screen.historyFiles != null -> screen = screen.copy(historyFiles = null, message = null)
      screen.conflicts != null -> screen = screen.copy(conflicts = null, message = null)
      screen.versions != null -> screen = screen.copy(versions = null, message = null)
      screen.resumePreview != null -> screen = screen.copy(resumePreview = null)
      screen.review != null -> screen = screen.copy(review = null)
      screen.gameSettings != null -> screen = screen.copy(gameSettings = null, message = null)
      screen.serverSettings != null -> screen = screen.copy(serverSettings = null, message = null)
      folder != null && folder.path.isNotEmpty() -> browse(folder.target, folder.path.substringBeforeLast('/', ""))
      folder != null -> screen = screen.copy(folder = null, message = null)
      else -> screen = screen.copy(game = null, targets = emptyList(), scan = null, message = null)
    }
  }

  fun cancelBrowser() {
    if (screen.busy == null) screen = screen.copy(folder = null, message = null)
  }

  fun previewPlay() = action("確認本機與其他裝置的遊玩狀態") { state ->
    val plan = PlayProtection(current, api, documents()).preview(checkNotNull(state.game))
    cached(plan.scan.game.id).copy(playPreview = plan)
  }

  fun cancelPlay() { screen = screen.copy(playPreview = null) }

  fun startPlay(plan: PlayPreview) = action("開始遊玩") {
    val leased = PlayProtection(current, api, documents()).start(plan, plan.occupantId != null)
    cached(plan.scan.game.id).copy(message = if (leased) "遊玩保護已啟用" else "已保護本機，但目前無法確認伺服器占用")
  }

  fun endPlay() = action("備份本機進度並重新比對") { state ->
    val game = checkNotNull(state.game)
    PlayProtection(current, api, documents()).end(game)
    if (current.remoteMissing(game.id)) return@action endedWithoutRemote(game)
    if (current.fixed(game.id)) return@action cached(game.id).copy(message = "已結束遊玩，仍固定使用本機版本")
    try {
      val review = uploader().review(uploader().scan(game))
      cached(game.id).copy(scan = review.scan, review = review)
    } catch (_: IOException) {
      cached(game.id).copy(message = "已保存本機進度。目前離線，請在連線後比對。")
    } catch (e: Exception) {
      if (e is ApiError && e.code == "game_not_found") {
        current.markRemoteMissing(game.id)
        return@action endedWithoutRemote(game)
      }
      cached(game.id).copy(message = "已結束遊玩。" + explain(e))
    }
  }

  private fun endedWithoutRemote(game: Game) = cached().copy(
    message = "已備份本機進度並結束遊玩。遠端已找不到「${game.name}」，不會自動重建或上傳。" +
      "若遊戲被救回，仍會暫停同步，直到你重新比對選版或恢復同步。"
  )

  fun fixLocal(fixed: Boolean) = action("更新本機版本保護") {
    val game = checkNotNull(it.game)
    current.requireStopped(game.id)
    if (!fixed) current.hold(uploader().scan(game))
    check(current.settings.edit().putBoolean("fixed:${game.id}", fixed).commit())
    cached(game.id).copy(message = if (fixed) "已固定本機進度並暫停同步" else "請重新掃描並比對後，再選擇同步方向")
  }

  // 只有這個選項會暫停。取消對話框走 back()，不改變任何狀態。
  fun defer() = action("保留兩份並暫停同步") {
    val id = checkNotNull(it.game).id
    current.setDeferred(id, true)
    cached(id).copy(message = "已保留兩份並暫停這款遊戲的同步。本機與伺服器都未變更。")
  }

  fun previewResume() = action("備份並比對兩端進度") {
    val game = checkNotNull(it.game)
    PlayProtection(current, api, documents()).backup(game)
    val plan = current.previewResume(game, uploader())
    cached(game.id).copy(resumePreview = plan)
  }

  fun confirmResume(plan: ResumePreview) = action("重新核對兩端進度") {
    val game = checkNotNull(it.game)
    check(game.id == plan.review.scan.game.id)
    current.confirmResume(plan, uploader())
    cached(game.id).copy(message = "已恢復原同步設定。遊戲檔案與同步基準都未變更。")
  }

  fun backupNow() = action("備份本機進度") {
    val game = checkNotNull(it.game)
    val saved = PlayProtection(current, api, documents()).backup(game)
    cached(game.id).copy(message = if (saved) "已備份目前的本機進度" else "目前沒有可備份的存檔")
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
    val pause = QuotaPause(getApplication())
    val fingerprint = quotaFingerprint(review.scan, review.previousBase)
    try {
      uploader().submit(review)
      schedule.compared(current.account.scope, review.scan.game, synced = true)
      pause.clear(current.account.scope, review.scan.game.id)
    } catch (e: ApiError) {
      if (isQuotaExceeded(e)) pause.pause(current.account.scope, review.scan.game.id, fingerprint)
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

  fun setArchived(archived: Boolean) = action(if (archived) "封存遊戲" else "解封遊戲") { state ->
    val id = current.setArchived(checkNotNull(state.game).id, archived).id
    cached(id).copy(message = if (archived) {
      "已封存。所有裝置都會停止同步，伺服器也不再清理歷史版本。本機存檔未變更。"
    } else {
      "已解封。請重新掃描存檔並比對進度後再上傳。"
    })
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

  private fun localBackups(gameId: String) = current.dao.backups(gameId).map {
    Version(it.id, "本機備份", Instant.ofEpochMilli(it.created).toString(), null, it.files, pinned = it.pinned)
  }

  fun compareBackups() {
    val list = screen.versions ?: return
    if (screen.busy != null || list.source != Source.BACKUP) return
    // 先清除前一次結果，失聯或清單不完整時不沿用舊的「相符」標記。
    screen = screen.copy(versions = list.copy(backupComparison = emptyMap()))
    action("核對伺服器最新版") { state ->
      val id = checkNotNull(state.game).id
      val results = OfflineBackups(current).compareLatest(id, api)
      state.copy(versions = list.copy(backupComparison = results))
    }
  }

  fun pinBackup(backup: Version, pinned: Boolean) = action(if (pinned) "釘選備份" else "取消釘選") { state ->
    val id = checkNotNull(state.game).id
    check(state.versions?.source == Source.BACKUP && backup in state.versions.versions)
    check(current.dao.pinBackup(backup.id, pinned) == 1) { "找不到本機備份" }
    cached(id).copy(
      versions = VersionList(Source.BACKUP, localBackups(id), backupRows = current.dao.allBackups()),
      message = if (pinned) "已釘選，此備份不會自動清理。" else "已取消釘選，此備份會重新計入保留份數。"
    )
  }

  fun setBackupLimit(limit: Int, shown: List<Backup>, pins: Set<String>) = action("更新備份保留份數") {
    val id = checkNotNull(it.game).id
    check(it.versions?.source == Source.BACKUP)
    current.confirmBackupLimit(limit, shown, pins)
    cached(id).copy(
      versions = VersionList(Source.BACKUP, localBackups(id), backupRows = current.dao.allBackups()),
      message = "每款遊戲會保留最近 $limit 份未釘選的備份。無法證明另有完整副本的備份也會保留。"
    )
  }

  fun versions(source: Source, filter: HistoryFilter = HistoryFilter.COMPLETED) = action("讀取版本清單") {
    val id = checkNotNull(it.game).id
    val items = when (source) {
      Source.BACKUP -> localBackups(id)
      Source.HISTORY -> try {
        current.refreshGame(id)
        current.history(id, filter)
      } catch (e: Exception) {
        // 伺服器明確回應的錯誤（例如遊戲已刪除）不可用舊資料掩蓋。
        if (!isTransient(e) && !isSessionExpiredError(e)) throw e
        val offline = current.cachedHistory(id, filter) ?: throw e
        return@action cached(id).copy(
          versions = VersionList(source, offline.versions, filter, offline.syncedAt),
          message = explain(e), sessionExpired = isSessionExpiredError(e)
        )
      }
      Source.LATEST -> error("請直接選擇下載最新版")
    }
    val activeFilter = if (source == Source.HISTORY) filter else HistoryFilter.COMPLETED
    cached(id).copy(versions = VersionList(source, items, activeFilter,
      backupRows = if (source == Source.BACKUP) current.dao.allBackups() else emptyList()))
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

  fun listHistoryFiles(version: Version) = action("讀取版本檔案清單") { state ->
    val game = checkNotNull(state.game)
    val list = checkNotNull(state.versions)
    check(list.source == Source.HISTORY && version in list.versions)
    val files = Restore(current, api, documents()).listHistoryFiles(game, version.id)
    cached(game.id).copy(versions = list, historyFiles = files)
  }

  fun previewFile(file: SnapshotFile) = action("掃描並比對選定檔案") { state ->
    val game = checkNotNull(state.game)
    val files = checkNotNull(state.historyFiles)
    val pick = FilePick(files.version.id, file.targetKey, file.path)
    val plan = Restore(current, api, documents()).previewFile(game, pick)
    cached(game.id).copy(versions = state.versions, historyFiles = files, restore = plan)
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

  fun editNote(version: Version?) {
    if (screen.busy == null) screen = screen.copy(noteEdit = version?.let { NoteEdit(it) }, message = null)
  }

  fun updateNote(version: Version, rawNote: String) {
    if (screen.busy != null) return
    // 先記下草稿：送出失敗時畫面沿用操作前的狀態，會帶著草稿重新開啟編輯視窗。
    screen = screen.copy(noteEdit = NoteEdit(version, rawNote))
    sendNote(version, rawNote)
  }

  private fun sendNote(version: Version, rawNote: String) = action("更新版本備註") { state ->
    val game = checkNotNull(state.game)
    val list = checkNotNull(state.versions)
    check(list.source == Source.HISTORY) // 編輯期間清單可能已被動重讀，版本是否仍存在由伺服器判定
    game.requireActive()
    val updated = try {
      snapshotNotes.update(game.id, version.id, rawNote)
    } catch (e: VersionActionException) {
      if ((e.cause as? ApiError)?.code != "game_archived") throw e
      // 剛被其他裝置封存：帶回最新狀態以停用儲存，草稿仍留在編輯視窗。
      return@action latestOr(state).copy(message = explain(e))
    }
    val success = if (updated.note.isEmpty()) "已清空版本備註。" else "已更新版本備註。"
    try {
      current.refreshGame(game.id)
      val items = current.history(game.id, list.filter)
      cached(game.id).copy(versions = list.copy(versions = items), message = success)
    } catch (e: Exception) {
      val fallbackItems = list.versions.map { if (it.id == updated.id) updated else it }
      state.copy(
        versions = list.copy(versions = fallbackItems), noteEdit = null,
        message = "$success 但重新整理歷史清單失敗，目前顯示剛儲存的內容。\n${explain(e)}",
        sessionExpired = isSessionExpiredError(e)
      )
    }
  }

  fun prepareExport(version: Version) = action("下載並驗證版本匯出檔", transfer = true, resumable = false) { state ->
    val list = checkNotNull(state.versions)
    check(list.source == Source.HISTORY && version in list.versions)
    val latest = latestOr(state)
    val staged = snapshotExporter.downloadAndVerify(checkNotNull(latest.game), version, latest.targets)
    latest.copy(stagedExport = staged)
  }

  fun saveExport(uri: Uri) {
    if (screen.stagedExport != null) return writeExport(uri)
    // 選擇位置期間程序可能被終止，私有暫存已清除；此時無法證實目的檔由匯出建立，只提示、不刪除。
    viewModelScope.launch {
      while (screen.busy != null) delay(500)
      screen = screen.copy(
        message = "選擇位置期間 app 可能被系統終止，匯出暫存檔已清除，請重新匯出。" +
          "所選位置可能留有空檔；app 無法確認它是否由匯出建立，因此未刪除，請確認後自行處理。"
      )
    }
  }

  // recovery：匯出不碰遊戲存檔，背景還原中斷時仍應寫完，否則會留下空檔。
  private fun writeExport(uri: Uri) = action(
    "寫入並驗證匯出 ZIP", recovery = true, transfer = true, resumable = false
  ) { state ->
    val staged = checkNotNull(state.stagedExport) { "沒有待儲存的匯出檔，請重新匯出" }
    try {
      val result = snapshotExporter.writeToSaf(resolver, uri, staged, current.dao.bindings())
      snapshotExporter.cleanup(staged)
      state.copy(stagedExport = null, message = formatExportSuccessMessage(result))
    } catch (e: RejectedDestinationException) {
      state.copy(message = e.message)
    } catch (e: Exception) {
      snapshotExporter.cleanup(staged)
      state.copy(stagedExport = null, message = explain(e))
    }
  }

  fun cancelExport() {
    if (screen.busy != null) return
    val staged = screen.stagedExport ?: return
    screen = screen.copy(stagedExport = null, message = null)
    viewModelScope.launch(Dispatchers.IO) { snapshotExporter.cleanup(staged) }
  }

  fun restore(plan: RestorePlan) = action("驗證檔案、備份並套用版本", transfer = true) {
    val result = Restore(current, api, documents()).apply(plan)
    if (plan.source == Source.LATEST && plan.advanceBase && plan.selected.size == plan.scan.targets.size) {
      current.settings.edit().putLong("last-compared:${plan.scan.game.id}", System.currentTimeMillis()).apply()
      schedule.compared(current.account.scope, plan.scan.game, synced = true)
    }
    cached(plan.scan.game.id).copy(message = result)
  }

  fun recover() = action("回復中斷前的存檔", recovery = true) {
    val job = checkNotNull(current.dao.pending())
    val original = Documents(resolver, Uri.parse(job.root))
    val preserved = Backups(current, original, job.gameId).recover(job, keepUnknown = true)
    val message = when {
      preserved > 0 -> "已保留 $preserved 個無法辨識的變更。請先檢查存檔，再比對並選版。"
      current.needsRecoveryChoice(job.gameId) -> "無法確認所有檔案都已回到中斷前的進度。已保留本機備份，請檢查存檔並重新選版。"
      else -> "已復原中斷前的存檔"
    }
    cached(job.gameId).copy(message = message)
  }

  private fun serverClient() = ServerSettingsClient(api, current.account)

  private fun hasPendingUpload(gameId: String): Boolean {
    val state = current.dao.upload(gameId) ?: return false
    return state.operation != null || state.pendingSnapshot != null || state.pendingCreateDigest != null
  }

  private fun currentPendingUploadIds(): Set<String> {
    val lib = library ?: return emptySet()
    return lib.dao.games().mapNotNull { game ->
      val state = lib.dao.upload(game.id)
      game.id.takeIf {
        state != null && (state.operation != null || state.pendingSnapshot != null || state.pendingCreateDigest != null)
      }
    }.toSet()
  }

  private fun currentPendingConfirmIds(): Set<String> {
    val lib = library ?: return emptySet()
    return lib.dao.games().mapNotNull { game -> game.id.takeIf { lib.dao.upload(game.id)?.awaitingConfirm() == true } }.toSet()
  }

  private fun currentResumableUploadIds(): Set<String> {
    val lib = library ?: return emptySet()
    return lib.dao.games().mapNotNull { game -> game.id.takeIf { lib.dao.upload(game.id)?.resumableUpload() == true } }.toSet()
  }

  private fun pendingUploadGames(): List<String> =
    current.dao.games().filter { hasPendingUpload(it.id) }.map { it.name }

  private fun fetchStorageQuietly(): StorageInfo? = try {
    serverClient().fetchStorage()
  } catch (e: CancellationException) {
    throw e
  } catch (_: Exception) {
    null
  }

  fun openServerSettings() = loadServerSettings("讀取伺服器與帳號設定")

  fun refreshServerSettings() = loadServerSettings("重新整理伺服器設定")

  private fun loadServerSettings(label: String) = action(label) { state ->
    val overview = serverClient().loadOverview(
      pendingUploadGames = pendingUploadGames(),
      previous = state.serverSettings,
      explainError = ::explain
    )
    overview.storage?.let { lastStorage = it }
    cached().copy(
      storage = overview.storage ?: lastStorage,
      serverSettings = overview,
      sessionExpired = overview.sessionExpired
    )
  }

  fun changePassword(currentPassword: String, newPassword: String, confirmPassword: String) =
    action("修改密碼") { state ->
      val validationError = validatePasswordChange(currentPassword, newPassword, confirmPassword)
      require(validationError == null) { validationError ?: "密碼格式錯誤" }
      val client = serverClient()
      client.changePassword(currentPassword, newPassword)
      val overview = client.loadOverview(
        pendingUploadGames = pendingUploadGames(),
        previous = state.serverSettings,
        explainError = ::explain
      )
      overview.storage?.let { lastStorage = it }
      cached().copy(
        storage = overview.storage ?: lastStorage,
        serverSettings = overview,
        sessionExpired = overview.sessionExpired,
        message = "密碼已修改。其他裝置的登入工作階段已失效，目前裝置維持登入。"
      )
    }

  fun revokeDevice(device: DeviceInfo) = action("撤銷裝置") { state ->
    val client = serverClient()
    client.revokeDevice(device.id)
    if (device.isCurrent) {
      schedule.disable()
      val leftover = leaveLibrary()
      runCatching { api.logout() }
      lastStorage = null
      val note = "已撤銷目前裝置「${device.name}」並登出。本機存檔與備份未受影響。"
      return@action Screen(message = listOfNotNull(note, leftover).joinToString("\n"))
    }
    val overview = client.loadOverview(
      pendingUploadGames = pendingUploadGames(),
      previous = state.serverSettings,
      explainError = ::explain
    )
    overview.storage?.let { lastStorage = it }
    cached().copy(
      storage = overview.storage ?: lastStorage,
      serverSettings = overview,
      sessionExpired = overview.sessionExpired,
      message = "已撤銷裝置「${device.name}」。該裝置已登出並移除遠端綁定，既有歷史版本與本機存檔不受影響。"
    )
  }

  fun restoreDeletedGame(deleted: DeletedGame) = action("救回已刪除的遊戲") { state ->
    check(!deleted.deletedAt.isNullOrBlank()) { "這款遊戲目前仍在使用中，不能當成已刪除項目救回" }
    val client = serverClient()
    val restoredName = client.restoreGame(deleted.id)
    var refreshError: String? = null
    var refreshExpired = false
    try {
      current.refreshGames()
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      refreshError = explain(e)
      refreshExpired = isSessionExpiredError(e)
    }
    val overview = client.loadOverview(
      pendingUploadGames = pendingUploadGames(),
      previous = state.serverSettings,
      explainError = ::explain
    )
    overview.storage?.let { lastStorage = it }
    val note = if (refreshError != null) {
      "已救回遊戲「$restoredName」，但遊戲清單更新失敗：$refreshError"
    } else {
      "已救回遊戲「$restoredName」，已重新加入我的遊戲清單。"
    }
    cached().copy(
      storage = overview.storage ?: lastStorage,
      serverSettings = overview,
      sessionExpired = overview.sessionExpired || refreshExpired,
      message = note
    )
  }

  fun openGameSettings() = loadGameSettings("讀取遊戲設定與保留策略")

  fun refreshGameSettings() = loadGameSettings("重新整理遊戲設定")

  private fun loadGameSettings(label: String) = action(label) { state ->
    val id = checkNotNull(state.game).id
    var gameError: String? = null
    var expired = false
    try {
      current.refreshGame(id)
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      gameError = explain(e)
      expired = isSessionExpiredError(e)
    }
    val settings = if (expired) {
      GameSettingsState(
        gameId = id,
        retention = state.gameSettings?.takeIf { it.gameId == id }?.retention,
        retentionError = gameError,
        hasPendingUpload = hasPendingUpload(id),
        sessionExpired = true
      )
    } else {
      serverClient().loadGameSettings(
        gameId = id,
        hasPendingUpload = hasPendingUpload(id),
        previous = state.gameSettings,
        explainError = ::explain
      )
    }
    val updated = cached(id)
    val keepScan = state.scan?.takeIf {
      it.game.id == id && it.game.configVersion == updated.game?.configVersion
    }
    updated.copy(
      scan = keepScan,
      gameSettings = settings,
      sessionExpired = expired || settings.sessionExpired,
      message = gameError
    )
  }

  fun renameGame(name: String) = action("更新遊戲名稱") { state ->
    val game = checkNotNull(state.game)
    val client = serverClient()
    client.renameGame(game.id, name)
    var refreshError: String? = null
    var refreshExpired = false
    try {
      current.refreshGame(game.id)
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      refreshError = explain(e)
      refreshExpired = isSessionExpiredError(e)
    }
    val settings = state.gameSettings?.let {
      if (refreshExpired) it.copy(sessionExpired = true)
      else client.loadGameSettings(game.id, hasPendingUpload(game.id), it, ::explain)
    }
    val summary = "已更新遊戲名稱為「${name.trim()}」"
    cached(game.id).copy(
      gameSettings = settings,
      sessionExpired = refreshExpired || settings?.sessionExpired == true,
      message = listOfNotNull(summary, refreshError?.let { "重新讀取失敗：$it" }).joinToString("\n")
    )
  }

  fun updateRetention(maxSnapshots: Int, keepDailyDays: Int) = action("更新伺服器保留策略") { state ->
    val game = checkNotNull(state.game)
    val client = serverClient()
    val updated = client.updateRetention(game.id, maxSnapshots, keepDailyDays)
    var refreshError: String? = null
    var refreshExpired = false
    try {
      current.refreshGame(game.id)
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      refreshError = explain(e)
      refreshExpired = isSessionExpiredError(e)
    }
    val settings = GameSettingsState(
      gameId = game.id,
      retention = updated,
      hasPendingUpload = hasPendingUpload(game.id),
      sessionExpired = refreshExpired
    )
    val summary = "已更新保留策略：最多保留 ${updated.maxSnapshots} 版，每日最後一版保留 ${updated.keepDailyDays} 天。"
    cached(game.id).copy(
      gameSettings = settings,
      sessionExpired = refreshExpired,
      message = listOfNotNull(summary, refreshError?.let { "重新讀取遊戲狀態失敗：$it" }).joinToString("\n")
    )
  }

  fun updateTargetPatterns(
    target: Target,
    includePatterns: List<String>,
    excludePatterns: List<String>
  ) = action("更新同步目標規則") { state ->
    val game = checkNotNull(state.game)
    check(target.gameId == game.id) { "同步目標與目前遊戲不符" }
    val client = serverClient()
    client.updateTargetPatterns(target, includePatterns, excludePatterns)
    var refreshError: String? = null
    var refreshExpired = false
    try {
      current.refreshGame(game.id)
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      refreshError = explain(e)
      refreshExpired = isSessionExpiredError(e)
    }
    val settings = state.gameSettings?.let {
      if (refreshExpired) it.copy(sessionExpired = true)
      else client.loadGameSettings(game.id, hasPendingUpload(game.id), it, ::explain)
    }
    val summary = "已更新「${target.key}」的篩選規則。同步設定已更新，下次上傳前請重新掃描。本機存檔不受影響。"
    val updated = cached(game.id)
    val refreshedFolder = state.folder?.let { f ->
      updated.targets.find { it.id == f.target.id }?.let { f.copy(target = it) }
    }
    updated.copy(
      folder = refreshedFolder,
      scan = null,
      gameSettings = settings,
      sessionExpired = refreshExpired || settings?.sessionExpired == true,
      message = listOfNotNull(summary, refreshError?.let { "重新讀取目標失敗：$it" }).joinToString("\n")
    )
  }

  fun deleteRemoteTarget(target: Target) = action("移除遠端同步目標") { state ->
    val game = checkNotNull(state.game)
    check(target.gameId == game.id) { "同步目標與目前遊戲不符" }
    val client = serverClient()
    client.deleteTarget(target.id)
    var refreshError: String? = null
    var refreshExpired = false
    try {
      current.refreshGame(game.id)
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      refreshError = explain(e)
      refreshExpired = isSessionExpiredError(e)
    }
    val settings = state.gameSettings?.let {
      if (refreshExpired) it.copy(sessionExpired = true)
      else client.loadGameSettings(game.id, hasPendingUpload(game.id), it, ::explain)
    }
    val summary = "已從遠端移除目標「${target.key}」。本機存檔與既有歷史版本均未刪除。"
    cached(game.id).copy(
      scan = null,
      gameSettings = settings,
      sessionExpired = refreshExpired || settings?.sessionExpired == true,
      message = listOfNotNull(summary, refreshError?.let { "重新讀取目標失敗：$it" }).joinToString("\n")
    )
  }

  fun deleteRemoteGame(game: Game) = action("刪除遠端遊戲") {
    val client = serverClient()
    client.deleteGame(game.id)
    val loaded = reload(null)
    val storage = if (loaded.sessionExpired) null else fetchStorageQuietly()
    if (storage != null) lastStorage = storage
    val note = "已將遠端遊戲「${game.name}」移入寬限期（預設 7 天內可在伺服器管理救回）。本機存檔與備份均未刪除。"
    loaded.copy(
      storage = storage ?: lastStorage,
      message = listOfNotNull(note, loaded.message).joinToString("\n")
    )
  }
}

// 保留目前畫面，只換上剛讀到的遊戲與目標。
internal fun Screen.withGame(fresh: Screen, historyWarning: String? = null): Screen {
  // 封存或解封後，先前的掃描與比對一律作廢，必須重新掃描。
  val same = game?.isArchived == fresh.game?.isArchived
  val updated = copy(
    versions = versions?.let {
      if (it.source == Source.BACKUP && (!same || historyWarning != null || game?.latestId != fresh.game?.latestId)) {
        it.copy(backupComparison = null)
      } else it
    },
    scan = scan.takeIf { same }, review = review.takeIf { same },
    resumePreview = resumePreview?.takeIf {
      same && fresh.deferred && fresh.game == it.review.scan.game && historyWarning == null
    },
    games = fresh.games, activity = fresh.activity, rootAccess = fresh.rootAccess, game = fresh.game, targets = fresh.targets, bindings = fresh.bindings,
    deferred = fresh.deferred
  )
  if (fresh.game?.remoteMissing != true) return updated
  // 其餘畫面都需要伺服器上的遊戲，只留下本機備份清單。
  return updated.copy(
    versions = updated.versions?.takeIf { it.source == Source.BACKUP }, folder = null, scan = null, review = null,
    noteEdit = null, historyFiles = null, conflicts = null, restore = null, gameSettings = null, playPreview = null
  )
}
