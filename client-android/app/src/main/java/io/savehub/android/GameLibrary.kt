package io.savehub.android

data class GameActivity(
  val bound: Int = 0, val total: Int = 0, val backups: Int = 0, val base: String? = null,
  val played: Long = 0, val compared: Long = 0, val recovery: Boolean = false,
  val paused: Boolean = false, val needsChoice: Boolean = false
) {
  fun overdue(background: BackgroundState, now: Long): Boolean {
    val since = compared.takeIf { it > 0 } ?: background.enabledAt
    return background.enabled && bound > 0 && since > 0 && now - since > 86_400_000L
  }
}

internal const val REMOTE_MISSING = "遠端已找不到遊戲"

// 遠端已找不到的遊戲只在遊玩保護期間留在畫面上。
internal fun Library.shownGames() = dao.allGames().filter { !it.remoteMissing || playing(it.id) != null }

internal fun Library.gameActivity(games: List<Game>, bindings: List<Binding>): Map<String, GameActivity> {
  val location = root
  val byId = bindings.filter { it.root == location }.associateBy { it.targetId }
  val counts = dao.allBackups().groupingBy { it.gameId }.eachCount()
  val recovering = earlierDevices.recoveryGames()
  return games.associate { game ->
    val id = game.id
    val targets = dao.targets(id)
    id to GameActivity(
      bound = targets.count { it.hint != null && byId[it.id]?.hint == it.hint },
      total = targets.size, backups = counts[id] ?: 0, base = dao.upload(id)?.base,
      played = settings.getLong("last-played:$id", 0), compared = settings.getLong("last-compared:$id", 0),
      recovery = id in recovering || needsRecoveryChoice(id),
      paused = deferred(id), needsChoice = historyWarning(id) != null || settings.contains("held:$id")
    )
  }
}

internal fun Screen.bindingFor(target: Target) =
  bindings.find { it.targetId == target.id && it.root == root && it.hint == target.hint }

internal fun Screen.setupTargets() = targets.sortedBy { bindingFor(it) != null }

internal fun Screen.issue(game: Game, background: BackgroundState, now: Long): String? {
  val local = activity[game.id] ?: GameActivity()
  return when {
    local.recovery || pending?.gameId == game.id -> "請先處理中斷復原"
    game.remoteMissing -> REMOTE_MISSING
    game.isArchived -> null
    sessionExpired -> "請重新登入"
    rootAccess != RootAccess.READ_WRITE -> "請設定或重新授權遊戲庫"
    local.paused -> "已保留兩份，等待選版或恢復同步"
    game.conflicts > 0 || local.needsChoice -> "請重新比對並選擇版本"
    game.hasMissingBlobs -> Attention.MISSING_BLOBS.text
    game.id in pendingConfirmGameIds -> Attention.PENDING.text
    local.bound == 0 || local.bound < local.total -> "請設定這台裝置的存檔位置"
    local.overdue(background, now) -> "超過 24 小時未成功比對"
    else -> background.attention.lineSequence().firstOrNull {
      it.startsWith("${game.name}：") && it != "${game.name}：超過 24 小時未成功比對"
    }
      ?.removePrefix("${game.name}：")
  }
}

internal fun Screen.filteredGames(filter: String, background: BackgroundState, now: Long): List<Game> =
  when (filter) {
    "已封存" -> games.filter { it.isArchived }
    "最近遊玩" -> games.filter { !it.isArchived && (activity[it.id]?.played ?: 0) > 0 }
      .sortedByDescending { activity[it.id]?.played }
    "需要處理" -> games.filter { issue(it, background, now) != null }
    else -> games.sortedBy { it.isArchived }
  }

internal data class ChoiceSummary(val count: Int, val bytes: Long, val savedAt: String?)

internal fun Scan.choiceSummary(keys: Set<String>): ChoiceSummary {
  val entries = targets.filter { it.target.key in keys }.flatMap { it.entries }
  return ChoiceSummary(entries.size, entries.sumOf { it.size },
    entries.maxByOrNull { java.time.Instant.parse(it.modifiedAt) }?.modifiedAt)
}
