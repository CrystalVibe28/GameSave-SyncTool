package io.savehub.android

import java.io.File

class Restore(private val library: Library, private val api: Api, private val documents: Documents) {
  private val dao = library.dao

  private fun scan(game: Game): Scan {
    check(dao.pending() == null) { "請先復原上次中斷的操作" }
    val targets = Scanner(documents).scan(dao.targets(game.id), dao.bindings())
    return Scan(game, targets)
  }

  fun preview(game: Game, source: Source, id: String? = null, review: Review? = null): RestorePlan {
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
        current.configVersion == review.scan.game.configVersion && local.targets == review.scan.targets) {
        "本機存檔、目標或遠端版本已變更，請重新比對"
      }
    }
    val plan = planRestore(local, source, data, review)
    val expected = if (source == Source.LATEST) current.latestId else id
    check(plan.version.id == expected) { "版本已變更，請重新比對" }
    if (source == Source.BACKUP) {
      val ids = data.getJSONObject("targetIds")
      check(plan.selected.all { ids.getString(it.target.key) == it.target.id }) { "同步目標已重建，無法套用舊備份" }
    }
    if (plan.changes.isNotEmpty()) {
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
      if (plan.source == Source.LATEST) {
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

  // guard 在下載與備份之後、第一次寫入本機之前執行，供背景同步確認仍可繼續。
  fun apply(plan: RestorePlan, guard: () -> Unit = {}): String {
    val gameId = plan.scan.game.id
    val backups = Backups(library, documents, gameId)
    val needed = plan.changes.mapNotNull { it.new }.toSet()
    backups.prepareStage(needed)
    val backup = if (plan.source == Source.BACKUP) {
      checkNotNull(dao.backups(gameId).find { it.id == plan.version.id }) { "找不到本機備份" }
    } else null
    if (backup == null) api.transfer.value?.begin(needed.sumOf { it.size })
    for (blob in needed) {
      if (backup != null) backups.stageBackup(backup, blob)
      else api.download(blob, File(backups.stage, blob.hash))
    }
    val latest = plan.version.id.takeIf { plan.advanceBase }
    try {
      backups.apply(plan, latest) {
        verify(plan)
        guard()
        api.transfer.value?.check()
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
