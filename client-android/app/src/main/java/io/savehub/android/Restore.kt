package io.savehub.android

import java.io.File

// 暫存與備份分開存放，各自按 hash 去重。逐筆扣除避免惡意清單加總溢位。
// shortcut: SAF 無法查詢目的地容量，換檔增加的大小一併從 app 空間扣除；遊戲庫在另一磁碟且空間緊時可能多擋，供應者能回報容量再分開算。
internal fun checkRestoreSpace(plan: RestorePlan, available: Long, applying: Boolean, staged: (Blob) -> Long) {
  var remaining = available
  fun reserve(bytes: Long) {
    check(bytes >= 0 && remaining > bytes) { "本機空間不足，無法暫存下載或備份現有存檔" }
    remaining -= bytes
  }
  for (blob in plan.changes.mapNotNull { it.new }.toSet()) {
    reserve(blob.size - staged(blob).coerceIn(0, blob.size))
  }
  if (applying && plan.changes.isNotEmpty()) {
    val saved = mutableSetOf<String>()
    for (part in plan.selected) for (entry in part.entries) {
      if (saved.add(entry.hash)) reserve(entry.size)
    }
    for (change in plan.changes) reserve(((change.new?.size ?: 0) - (change.old?.size ?: 0)).coerceAtLeast(0))
  }
}

// sleep 只供測試替換等待時鐘。
class Restore(
  private val library: Library, private val api: Api, private val documents: Documents,
  private val sleep: (Long) -> Unit = Thread::sleep
) {
  private val dao = library.dao

  private fun scan(game: Game): Scan {
    check(dao.pending() == null) { "請先復原上次中斷的操作" }
    val targets = Scanner(documents, api.transfer.value).scan(dao.targets(game.id), dao.bindings())
    return Scan(game, targets)
  }

  fun preview(
    game: Game, source: Source, id: String? = null, review: Review? = null, stageOnly: Boolean = false
  ): RestorePlan {
    if (source == Source.LATEST && review == null) library.reconcilePendingUpload(game.id)
    val current = if (source == Source.BACKUP) game else library.refreshGame(game.id)
    val local = scan(current)
    val data = when (source) {
      Source.LATEST -> api.json("GET", "/games/${game.id}/latest")
      Source.HISTORY -> api.json("GET", "/snapshots/${checkNotNull(id)}")
      Source.BACKUP -> {
        val backup = checkNotNull(dao.backups(game.id).find { it.id == id }) { "找不到本機備份" }
        Backups(library, documents, game.id).manifest(backup)
      }
    }
    if (review != null) {
      check(source == Source.LATEST && current.latestId == review.latest?.id &&
        current.configVersion == review.scan.game.configVersion && local.targets == review.scan.targets &&
        library.knownRescue(game.id) == review.rescueId) {
        "本機存檔、目標或遠端版本已變更，請重新比對"
      }
    }
    val warning = library.historyWarning(game.id)
    if (review != null) check(review.historyWarning == warning) { "NAS 版本歷史已變更，請重新比對" }
    val plan = planRestore(local, source, data, review).copy(
      historyWarning = warning,
      rescueId = if (source == Source.BACKUP) null else library.knownRescue(game.id)
    )
    if (source == Source.LATEST && warning != null) {
      check(!stageOnly && plan.advanceBase && plan.selected.size == local.targets.size) {
        "無法確認所有目標的版本，請保留兩邊並重新比對"
      }
    }
    val expected = if (source == Source.LATEST) current.latestId else id
    check(plan.version.id == expected) { "版本已變更，請重新比對" }
    if (source == Source.BACKUP) {
      val ids = data.getJSONObject("targetIds")
      check(plan.selected.all { ids.getString(it.target.key) == it.target.id }) { "同步目標已重建，無法套用舊備份" }
    }
    if (!stageOnly && plan.changes.isNotEmpty()) {
      documents.verifyWrite()
      plan.changes.forEach(documents::preflight)
    }
    return plan
  }

  fun listHistoryFiles(game: Game, id: String): HistoryFileList {
    val current = library.refreshGame(game.id)
    val local = scan(current)
    val data = api.json("GET", "/snapshots/$id")
    val (version, files) = parseSnapshotFiles(data, current.id)
    check(version.id == id) { "版本已變更，請重新比對" }
    return HistoryFileList(version, files, local)
  }

  fun previewFile(game: Game, pick: FilePick): RestorePlan {
    val current = library.refreshGame(game.id)
    val local = scan(current)
    val data = api.json("GET", "/snapshots/${pick.snapshotId}")
    val (version, files) = parseSnapshotFiles(data, current.id)
    check(version.id == pick.snapshotId) { "版本已變更，請重新比對" }
    val plan = planSingleFileRestore(local, version, data.getString("gameId"), pick, files)
      .copy(rescueId = library.knownRescue(game.id))
    if (plan.changes.isNotEmpty()) {
      try {
        documents.verifyWrite()
        plan.changes.forEach(documents::preflight)
      } catch (e: Exception) {
        if (plan.changes.any { it.location.path == "." }) {
          throw IllegalStateException(
            "無法寫入單檔目標「${pick.targetKey}」，已保留原檔。${e.message ?: "請重新授權並允許寫入。"}",
            e
          )
        }
        throw e
      }
    }
    return plan
  }

  private fun verify(plan: RestorePlan) {
    val game = plan.scan.game
    if (plan.source != Source.BACKUP) {
      val current = library.refreshGame(game.id)
      check(current.configVersion == game.configVersion) { "同步設定已變更，請重新比對" }
      check(plan.rescueId == null || library.knownRescue(game.id) == plan.rescueId) {
        "遠端遊戲已變更或曾被救回，請重新比對"
      }
      if (plan.source == Source.LATEST) {
        check(plan.historyWarning == library.historyWarning(game.id)) { "NAS 版本歷史已變更，請重新比對" }
        check(current.latestId == plan.version.id) { "已有新的遠端版本，請重新比對" }
      }
    }
    val local = scan(game)
    check(local.targets == plan.scan.targets) { "本機內容或綁定已變更，請重新比對" }
    val pick = plan.filePick
    if (pick != null) {
      val data = api.json("GET", "/snapshots/${pick.snapshotId}")
      val (version, files) = parseSnapshotFiles(data, game.id)
      val again = planSingleFileRestore(local, version, data.getString("gameId"), pick, files)
      check(again.changes == plan.changes && again.version.id == plan.version.id) {
        "本機內容、綁定或所選檔案已變更，請重新比對"
      }
    }
    if (plan.changes.isNotEmpty()) documents.verifyWrite()
  }

  // 背景只預取至 app 私有目錄。手動套用時仍須重做預覽、檢查與確認。
  internal fun prefetch(plan: RestorePlan) {
    require(plan.source == Source.LATEST)
    stage(plan, applying = false)
  }

  private fun stage(plan: RestorePlan, applying: Boolean): Backups {
    val game = plan.scan.game
    val gameId = game.id
    val transfer = api.transfer.value
    // 計劃只對預覽時的內容有效，發現不同就停止，不必等遊戲寫完。
    awaitStableSave(plan.scan.targets, transfer, sleep) {
      scan(game).targets.also { check(it == plan.scan.targets) { "本機內容或綁定已變更，請重新比對" } }
    }
    val backups = Backups(library, documents, gameId)
    val needed = plan.changes.mapNotNull { it.new }.toSet()
    backups.prepareStage(needed)
    checkRestoreSpace(plan, backups.stage.usableSpace, applying) { File(backups.stage, it.hash).length() }
    val backup = if (plan.source == Source.BACKUP) {
      checkNotNull(dao.backups(gameId).find { it.id == plan.version.id }) { "找不到本機備份" }
    } else null
    if (backup != null) {
      for (blob in needed) backups.stageBackup(backup, blob) { transfer?.check() }
    } else {
      // 已暫存完成的檔案不計入傳輸量，背景排程才不會為此反覆啟動前景服務。
      val missing = needed.filterNot { it.matches(File(backups.stage, it.hash)) { transfer?.check() } }
      transfer?.begin(missing.sumOf { it.size })
      for (blob in missing) api.download(blob, File(backups.stage, blob.hash))
    }
    transfer?.check()
    return backups
  }

  fun apply(plan: RestorePlan): String {
    library.requireWritable(plan.scan.game.id, choosing = plan.source == Source.LATEST)
    val backups = stage(plan, applying = true)
    checkRestoreSpace(plan, backups.stage.usableSpace, applying = true) { it.size }
    val latest = plan.version.id.takeIf { plan.advanceBase }
    try {
      backups.apply(plan, latest, { api.transfer.value?.check() }) {
        api.transfer.value?.check()
        verify(plan)
        if (plan.changes.isEmpty()) api.transfer.value?.check() else api.transfer.value?.beginApply()
      }
    } catch (e: Exception) {
      val root = plan.filePick != null && plan.changes.any { it.location.path == "." }
      if (root && e !is TransferCancelled) {
        val kept = if (dao.pending() == null) "已保留原檔。" else "套用中斷，請先復原。"
        throw IllegalStateException(
          "無法寫入單檔目標「${plan.filePick!!.targetKey}」，$kept${e.message ?: "請檢查寫入權限或改用內部儲存空間。"}",
          e
        )
      }
      throw e
    }
    if (latest != null) {
      plan.historyWarning?.let { library.acceptHistory(plan.scan.game.id, it) }
      if (plan.selected.size == plan.scan.targets.size) {
        library.releaseHold(plan.scan.game.id)
      }
    }
    if (plan.filePick != null) {
      return if (plan.changes.isEmpty()) "本機內容已相同，無需還原"
      else "已還原「${plan.filePick.path.takeIf { it != "." } ?: plan.filePick.targetKey}」。其他檔案、遠端版本和同步基準維持不變"
    }
    if (plan.source != Source.LATEST) return "本機已還原，遠端版本和同步基準維持不變"
    try {
      library.link(plan.selected)
    } catch (_: Exception) {
      return "已套用最新版，但未完成裝置連結。請重新選擇下載最新版以重試連結。"
    }
    return if (plan.advanceBase) "已套用選定目標的遠端最新版"
    else "已套用選定目標。其他目標仍有差異，請重新掃描並比對。"
  }
}
