package io.savehub.android

/** 以下型別與規劃函式皆為純 Kotlin，不存取網路或檔案系統，方便回歸測試與預覽共用。 */

data class CatalogExistingGame(val id: String, val name: String, val archived: Boolean = false)
data class CatalogExistingTarget(val id: String, val key: String, val directory: Boolean)
data class CatalogExistingBinding(val targetId: String, val relativePath: String, val documentId: String)

sealed interface CatalogGameChoice {
  data class NewGame(val name: String) : CatalogGameChoice
  data class ExistingGame(val gameId: String, val name: String) : CatalogGameChoice
}

data class CatalogPlannedTarget(
  val key: String,
  val kind: String,
  val relativePath: String,
  val includePatterns: List<String>,
  val excludePatterns: List<String>,
  val fullSafPath: String,
  val selected: Boolean,
  val duplicate: Boolean,
  val duplicateReason: String?,
  val blockingIssues: List<String>,
  val warnings: List<String>
) {
  val directory: Boolean get() = kind == "directory"
  val applicable: Boolean get() = selected && !duplicate && blockingIssues.isEmpty()
}

data class CatalogPlan(
  val anchorSafPath: String,
  val items: List<CatalogPlannedTarget>,
  val gameNameError: String?,
  val gameWarnings: List<String>
) {
  val applicableItems: List<CatalogPlannedTarget> get() = items.filter { it.applicable }
  val duplicateItems: List<CatalogPlannedTarget> get() = items.filter { it.duplicate }
  val selectedCount: Int get() = items.count { it.selected && !it.duplicate }
  val canConfirm: Boolean
    get() = gameNameError == null && applicableItems.isNotEmpty() &&
      items.none { it.selected && !it.duplicate && it.blockingIssues.isNotEmpty() }
}

fun checkCatalogGameName(name: String): String? {
  val trimmed = name.trim()
  val runes = trimmed.codePointCount(0, trimmed.length)
  val rawRunes = name.codePointCount(0, name.length)
  if (runes !in 1..128 || rawRunes > 128 || name.any { it.code in 0x00..0x1F || it.code in 0x7F..0x9F }) {
    return "遊戲名稱需為 1–128 字元（去頭尾空白後不可為空），且不可包含控制字元"
  }
  return null
}

fun pathsOverlapIgnoringCase(a: String, b: String): Boolean {
  if (a.isEmpty() || b.isEmpty()) return false
  return a.equals(b, ignoreCase = true) ||
    a.startsWith("$b/", ignoreCase = true) ||
    b.startsWith("$a/", ignoreCase = true)
}

/**
 * 產生套用計畫：
 * - 遠端已存在的 key 標記為重複項，強制不勾選、不可修改，絕不覆寫 patterns 或綁定。
 * - 與本機其他已綁定位置重疊、目標相對路徑不合法或空路徑，皆列為阻擋原因。
 * - 未勾選的項目即使有問題也不影響其他項目的確認（與 Rust ConfirmationDraft::confirm 一致）。
 */
fun planCatalogTargets(
  anchorSafPath: String,
  targets: List<CatalogTarget>,
  selectedKeys: Set<String>,
  overrides: Map<String, String> = emptyMap(),
  existingRemoteTargets: List<CatalogExistingTarget> = emptyList(),
  existingBindings: List<CatalogExistingBinding> = emptyList()
): CatalogPlan {
  val remoteByKey = existingRemoteTargets.associateBy { it.key }
  val rawItems = targets.map { template ->
    val rel = overrides[template.key] ?: template.relativePath
    val full = joinCatalogPath(anchorSafPath.trim('/'), rel.trim('/'))
    val duplicate = remoteByKey[template.key]
    val issues = mutableListOf<String>()
    val warnings = mutableListOf<String>()

    checkCatalogTargetPath(template.kind, rel)?.let { issues.add("相對路徑不合法：$it") }
    if (full.isEmpty()) {
      issues.add("目標位置會直接指向已授權遊戲庫根目錄，請改選其中的遊戲或存檔子目錄")
    } else {
      checkCatalogRelativePath(full, allowEmpty = false)?.let { issues.add("遊戲庫相對位置不合法：$it") }
      val hint = "SAF/$full"
      if (hint.codePointCount(0, hint.length) > 1024) issues.add("localPathHint 超過 1024 字元上限")
    }

    for (other in existingBindings) {
      if (pathsOverlapIgnoringCase(full, other.relativePath)) {
        issues.add("與本機已綁定的位置「${other.relativePath}」重疊，請改選其他位置或先解除原綁定")
      }
    }

    val duplicateReason = if (duplicate != null) {
      "此遊戲已有代號「${template.key}」的同步目標（${if (duplicate.directory) "資料夾" else "檔案"}）。重複項不會被覆寫規則、位置或自動連結。"
    } else null

    CatalogPlannedTarget(
      key = template.key,
      kind = template.kind,
      relativePath = rel,
      includePatterns = template.includePatterns,
      excludePatterns = withSavehubExclude(template.excludePatterns),
      fullSafPath = full,
      selected = template.key in selectedKeys && duplicate == null,
      duplicate = duplicate != null,
      duplicateReason = duplicateReason,
      blockingIssues = issues,
      warnings = warnings
    )
  }

  // 勾選目標彼此之間也不得重疊（使用者覆寫相對路徑後可能產生重疊）。
  val finalItems = rawItems.map { item ->
    val conflicts = rawItems.filter { other ->
      other.key != item.key && other.selected && pathsOverlapIgnoringCase(item.fullSafPath, other.fullSafPath)
    }
    if (item.selected && conflicts.isNotEmpty()) {
      item.copy(
        blockingIssues = item.blockingIssues + conflicts.map { "與本次另外勾選的目標「${it.key}」位置重疊" }
      )
    } else item
  }
  return CatalogPlan(anchorSafPath.trim('/'), finalItems, gameNameError = null, gameWarnings = emptyList())
}

/** 結合 SAF 實際檢查結果（位置是否存在、類型是否相符、標記是否缺少）產生最終可確認計畫。 */
fun CatalogPlan.withInspection(
  inspection: Map<String, CatalogSafInspection>,
  gameChoice: CatalogGameChoice,
  existingGames: List<CatalogExistingGame>
): CatalogPlan {
  val updated = items.map { item ->
    val info = inspection[item.key]
    val extra = mutableListOf<String>()
    val warnings = item.warnings.toMutableList()
    if (info != null && !item.duplicate) {
      if (info.error != null) {
        extra.add(info.error)
      } else {
        if (!info.exists) extra.add("遊戲庫內找不到位置「${info.fullSafPath}」")
        else if (!info.kindMatches) extra.add("「${info.fullSafPath}」的類型與目標不符（目標需要${if (item.directory) "資料夾" else "單一檔案"}）")
        if (info.missingMarkers.isNotEmpty()) {
          warnings.add("缺少識別標記（${info.missingMarkers.joinToString("、")}）：此規則可能與實際遊戲引擎版本不同，請確認後再決定是否套用")
        }
      }
    }
    item.copy(blockingIssues = item.blockingIssues + extra, warnings = warnings)
  }
  val nameError = when (gameChoice) {
    is CatalogGameChoice.NewGame -> checkCatalogGameName(gameChoice.name)
    is CatalogGameChoice.ExistingGame -> null
  }
  val targetName = when (gameChoice) {
    is CatalogGameChoice.NewGame -> gameChoice.name.trim()
    is CatalogGameChoice.ExistingGame -> gameChoice.name
  }
  val sameName = existingGames.filter { it.name.equals(targetName, ignoreCase = true) }
  val gameWarnings = mutableListOf<String>()
  if (gameChoice is CatalogGameChoice.NewGame && sameName.isNotEmpty()) {
    gameWarnings.add("遊戲清單中已有同名遊戲（${sameName.joinToString("、") { it.name }}）。系統不會自動合併；若你按下確認，將另建一款新遊戲。若要套用到既有遊戲，請改選下方的既有遊戲選項。")
    // 選單不列出封存的遊戲，但仍要提醒同名，避免誤建第二款。
    if (sameName.any { it.archived }) gameWarnings.add("同名遊戲已封存，須先在遊戲頁解封才能套用到該遊戲。")
  }
  if (gameChoice is CatalogGameChoice.ExistingGame) {
    gameWarnings.add("將只新增尚未存在的目標代號到既有遊戲「$targetName」，不會修改任何既有目標，也不會改變其他裝置的設定。")
  }
  return copy(items = updated, gameNameError = nameError, gameWarnings = gameWarnings)
}

data class CatalogSafInspection(
  val fullSafPath: String,
  val exists: Boolean,
  val kindMatches: Boolean,
  val matchedFiles: Int,
  val matchedBytes: Long,
  val missingMarkers: List<String>,
  val scanTruncated: Boolean,
  val error: String? = null
)

sealed interface CatalogApplyOutcome {
  val key: String

  data class Applied(
    override val key: String,
    val targetId: String,
    val relativePath: String
  ) : CatalogApplyOutcome

  data class DuplicateSkipped(
    override val key: String,
    val reason: String
  ) : CatalogApplyOutcome

  data class Failed(
    override val key: String,
    val stage: String,
    val reason: String,
    val targetId: String? = null
  ) : CatalogApplyOutcome

  data class NotRun(
    override val key: String,
    val reason: String
  ) : CatalogApplyOutcome
}

data class CatalogApplyResult(
  val gameId: String?,
  val gameName: String,
  val createdGame: Boolean,
  val outcomes: List<CatalogApplyOutcome>,
  val gameError: String? = null,
  val cacheRefreshFailed: Boolean = false,
  val requiresFirstLinkConfirmation: Boolean = true
) {
  val applied get() = outcomes.filterIsInstance<CatalogApplyOutcome.Applied>()
  val duplicates get() = outcomes.filterIsInstance<CatalogApplyOutcome.DuplicateSkipped>()
  val failed get() = outcomes.filterIsInstance<CatalogApplyOutcome.Failed>()
  val notRun get() = outcomes.filterIsInstance<CatalogApplyOutcome.NotRun>()
  val hasPartialFailure: Boolean get() = failed.isNotEmpty() || notRun.isNotEmpty()
}

fun catalogStageLabel(stage: String): String = when (stage) {
  "validate" -> "套用前檢查"
  "create_game" -> "建立遊戲"
  "list_targets" -> "讀取遊戲既有目標"
  "create_target" -> "建立同步目標"
  "update_rules" -> "寫入篩選規則"
  "bind_target" -> "指定本機 SAF 位置"
  else -> stage
}
