package io.savehub.android

import android.content.Context
import android.net.Uri
import kotlinx.coroutines.CancellationException
import java.util.Locale

private const val MAX_SUGGEST_VISITED_DIRS = 160
private const val MAX_SUGGEST_CHILDREN_PER_DIR = 256
private const val MAX_TARGET_MEASURE_DIRS = 64
private const val MAX_TARGET_MEASURE_ENTRIES = 1500
private const val MAX_TARGET_MEASURE_FILES = 1000
private const val MAX_TARGET_MEASURE_DEPTH = 8
private const val MAX_WINE_USERS = 8

private val ENGINE_INTERNAL_DIRS = setOf(
  "www", "js", "data", "audio", "img", "graphics", "fonts", "movies", "icon",
  "save", "saves", "plugins", "locales", "swiftshader", "system", "cache",
  "logs", "temp", "tmp", ".savehub"
)

private val LIBRARY_WRAPPER_DIRS = setOf(
  "mtool", "games", "winlator", "roms", "pc", "rpg", "windows", "shared"
)

private val WINLATOR_SHARED_WRAPPER_DIRS = setOf(
  "winlator", "saves", "documents", "my documents", "appdata", "users", "profiles", "shared", "drive_c"
)

private val WINLATOR_SYSTEM_SKIP_DIRS = setOf(
  "windows", "system32", "syswow64", "programdata", "appdata", "temp", "tmp",
  "common files", "internet explorer", "windows media player", "windows nt"
)

private val WINLATOR_GAME_CONTAINER_DIRS = setOf(
  "games", "mtool", "program files", "program files (x86)", "desktop",
  "downloads", "documents", "my documents", "rpg", "shared"
)

private val DRIVE_C_CORE_DIRS = setOf(
  "windows", "program files", "program files (x86)", "programdata"
)

private val WINE_USER_PROFILE_MARKERS = setOf(
  "documents", "my documents", "appdata", "saved games", "desktop", "downloads", "ntuser.dat"
)

private val WINDOWS_BASE_NAMES = setOf("documents", "user_profile", "app_data", "local_app_data")

data class SafEntry(
  val name: String,
  val directory: Boolean,
  val size: Long? = null,
  val partial: Boolean = false,
  val virtual: Boolean = false
)

/**
 * 唯讀的已授權 SAF 目錄讀取介面。
 * 核心建議邏輯只依賴此介面，不存取絕對路徑、不寫入檔案，也方便以純 JVM 單元測試驗證。
 */
interface SafDirectoryReader {
  fun list(relativePath: String): List<SafEntry>
}

/** 將已授權的 [Documents] 包裝為唯讀且具快取的 [SafDirectoryReader]。建立前會先驗證 SAF 讀取授權。 */
class DocumentsSafDirectoryReader(private val documents: Documents) : SafDirectoryReader {
  private val dirIdByPath = HashMap<String, String>()

  init {
    documents.verifyAccess()
    val root = documents.resolve("")
    check(root.directory) { "已授權的遊戲庫不是資料夾" }
    dirIdByPath[""] = root.id
  }

  override fun list(relativePath: String): List<SafEntry> {
    val clean = relativePath.trim('/')
    val dirId = dirIdByPath[clean] ?: documents.resolve(clean).also { node ->
      check(node.directory) { "「$clean」不是資料夾" }
      dirIdByPath[clean] = node.id
    }.id
    val children = documents.children(dirId)
    val result = ArrayList<SafEntry>(children.size)
    for (child in children) {
      if (child.directory && !child.partial && !child.virtual) {
        dirIdByPath[joinCatalogPath(clean, child.name)] = child.id
      }
      result.add(
        SafEntry(
          name = child.name,
          directory = child.directory,
          size = child.size,
          partial = child.partial,
          virtual = child.virtual
        )
      )
    }
    return result
  }
}

enum class SuggestionConfidence {
  HIGH,
  MEDIUM,
  LOW
}

enum class SuggestionLayoutKind {
  GAME_ROOT,
  MTOOL_LIBRARY,
  WINLATOR_GAME_ROOT,
  WINLATOR_SHARED_WINDOWS_BASE
}

data class SuggestedTargetPath(
  val key: String,
  val kind: String,
  val templateRelativePath: String,
  val resolvedRelativePath: String,
  val fullSafPath: String,
  val includePatterns: List<String>,
  val excludePatterns: List<String>,
  val exists: Boolean,
  val kindMatches: Boolean,
  val matchedFiles: Int,
  val matchedBytes: Long,
  val scanTruncated: Boolean,
  val overlappingBindings: List<String>,
  val notes: List<String>
) {
  val directory: Boolean get() = kind == "directory"
  val bindableNow: Boolean
    get() = fullSafPath.isNotEmpty() && exists && kindMatches && overlappingBindings.isEmpty()
}

data class EnginePathSuggestion(
  val id: String,
  val game: CatalogGame,
  val profile: CatalogProfile,
  val suggestedGameName: String,
  val anchorSafPath: String,
  val layoutKind: SuggestionLayoutKind,
  val confidence: SuggestionConfidence,
  val matchedMarkers: List<String>,
  val missingMarkers: List<String>,
  val evidence: List<String>,
  val ambiguities: List<String>,
  val warnings: List<String>,
  val targets: List<SuggestedTargetPath>
) {
  val hasBindableTarget: Boolean get() = targets.any { it.bindableNow }
  val isAmbiguous: Boolean get() = ambiguities.isNotEmpty()
  val relativePathOverrides: Map<String, String>
    get() = targets.filter { it.resolvedRelativePath != it.templateRelativePath }
      .associate { it.key to it.resolvedRelativePath }
}

data class UnmatchedLibraryFolder(
  val relativePath: String,
  val name: String,
  val alreadyBound: Boolean
)

data class EngineSuggestionReport(
  val catalogOrigin: CatalogOrigin,
  val catalogRevision: Long,
  val catalogRuleCount: Int,
  val scannedDirectories: Int,
  val truncated: Boolean,
  val suggestions: List<EnginePathSuggestion>,
  val unmatchedFolders: List<UnmatchedLibraryFolder>,
  val warnings: List<String>,
  val catalogNotice: String? = null
)

data class TargetPathCandidate(
  val id: String,
  val suggestion: EnginePathSuggestion,
  val ruleName: String,
  val engineName: String?,
  val profileId: String,
  val suggestedGameName: String,
  val targetKey: String,
  val directory: Boolean,
  val fullSafPath: String,
  val confidence: SuggestionConfidence,
  val layoutKind: SuggestionLayoutKind,
  val exists: Boolean,
  val kindMatches: Boolean,
  val matchedFiles: Int,
  val matchedBytes: Long,
  val scanTruncated: Boolean,
  val currentBindingMatch: Boolean,
  val overlappingOtherBindings: List<String>,
  val evidence: List<String>,
  val ambiguities: List<String>,
  val warnings: List<String>,
  val patternNote: String?,
  val isGameRootTarget: Boolean = false,
  val suggestedIncludePatterns: List<String> = emptyList(),
  val suggestedExcludePatterns: List<String> = emptyList(),
  val filterBlockReason: String? = null
) {
  val requiresFilterAdjustmentBeforeBind: Boolean get() = filterBlockReason != null
  val bindableNow: Boolean
    get() = fullSafPath.isNotEmpty() && exists && kindMatches &&
      overlappingOtherBindings.isEmpty() && !requiresFilterAdjustmentBeforeBind
}

fun suggestionConfidenceLabel(confidence: SuggestionConfidence): String = when (confidence) {
  SuggestionConfidence.HIGH -> "高信心（已確認引擎標記與位置）"
  SuggestionConfidence.MEDIUM -> "中信心（請核對位置或存檔）"
  SuggestionConfidence.LOW -> "低信心（僅依檔名／結構推測，務必核對）"
}

fun suggestionLayoutLabel(layout: SuggestionLayoutKind): String = when (layout) {
  SuggestionLayoutKind.GAME_ROOT -> "遊戲資料夾（game_root）"
  SuggestionLayoutKind.MTOOL_LIBRARY -> "mtool／共享 Games 目錄結構"
  SuggestionLayoutKind.WINLATOR_GAME_ROOT -> "Winlator 共享遊戲目錄（drive_c / game_root）"
  SuggestionLayoutKind.WINLATOR_SHARED_WINDOWS_BASE -> "Winlator 共享資料夾（Windows 基底對應）"
}

internal fun compileSuggestionGlob(pattern: String): Regex? {
  val recursive = pattern.startsWith("**/")
  val rest = pattern.removePrefix("**/")
  val subtree = rest.endsWith("/**")
  val body = rest.removeSuffix("/**")
  if (body.isEmpty() || body.any { it in "?[]{}\\" } ||
    body.split('/').any { it.isEmpty() || it.count { c -> c == '*' } > 1 }) {
    return null
  }
  val prefix = if (recursive) "(?:.*/)?" else ""
  val suffix = if (subtree) "/.*" else ""
  val expression = body.split('*').joinToString("[^/]*") { Regex.escape(it) }
  return Regex(prefix + expression + suffix, RegexOption.IGNORE_CASE)
}

private fun isSpecificSavePattern(pattern: String): Boolean {
  if (pattern.startsWith("**/") || pattern.endsWith("/**") || pattern == "*" || pattern == "*.*") return false
  val literal = pattern.replace("*", "")
  return '.' in literal && literal.length >= 4
}

private fun maxDepthForPatterns(patterns: List<String>): Int {
  if (patterns.isEmpty()) return MAX_TARGET_MEASURE_DEPTH
  var maxDepth = 0
  for (p in patterns) {
    if (p.startsWith("**/") || p.endsWith("/**")) return MAX_TARGET_MEASURE_DEPTH
    maxDepth = maxOf(maxDepth, p.count { it == '/' })
  }
  return maxDepth.coerceAtMost(MAX_TARGET_MEASURE_DEPTH)
}

private sealed interface ResolvePathOutcome {
  data class Found(
    val resolvedRelative: String,
    val fullSafPath: String,
    val directory: Boolean,
    val size: Long?
  ) : ResolvePathOutcome

  data object Missing : ResolvePathOutcome

  data class CaseCollision(
    val parentPath: String,
    val segment: String,
    val conflictingNames: List<String>
  ) : ResolvePathOutcome
}

private class CachedSafScanner(
  private val reader: SafDirectoryReader,
  private val isCancelled: () -> Boolean = { false }
) {
  private val cache = HashMap<String, List<SafEntry>?>()
  val warnings = LinkedHashSet<String>()
  var visitedDirs = 0
    private set
  var truncated = false
    private set
  private var skippedSpecialReported = false

  fun checkCancelled() {
    if (isCancelled() || Thread.currentThread().isInterrupted) {
      throw CancellationException("已取消路徑建議掃描")
    }
  }

  fun listDir(relativePath: String, countAgainstBudget: Boolean = true): List<SafEntry>? {
    checkCancelled()
    val clean = relativePath.trim('/')
    if (cache.containsKey(clean)) return cache[clean]
    if (countAgainstBudget && visitedDirs >= MAX_SUGGEST_VISITED_DIRS) {
      truncated = true
      warnings.add("已授權遊戲庫的資料夾數量超過上限（$MAX_SUGGEST_VISITED_DIRS 個），僅檢視部分目錄；未列出的遊戲請手動瀏覽指定位置。")
      return null
    }
    if (countAgainstBudget) visitedDirs += 1
    val raw = try {
      reader.list(clean)
    } catch (ce: CancellationException) {
      throw ce
    } catch (e: SecurityException) {
      throw e
    } catch (e: Exception) {
      val display = if (clean.isEmpty()) "遊戲庫根目錄" else clean
      warnings.add("無法完整讀取「$display」，已略過該目錄（${e.message ?: "供應者讀取失敗"}）。")
      cache[clean] = null
      return null
    }
    val filtered = ArrayList<SafEntry>(minOf(raw.size, MAX_SUGGEST_CHILDREN_PER_DIR))
    for (entry in raw) {
      if (entry.name.equals(".savehub", ignoreCase = true)) continue
      if (entry.partial || entry.virtual) {
        if (!skippedSpecialReported) {
          skippedSpecialReported = true
          warnings.add("遊戲庫內含未完整下載或虛擬項目，建議掃描已略過這些項目。")
        }
        continue
      }
      if (filtered.size >= MAX_SUGGEST_CHILDREN_PER_DIR) {
        truncated = true
        val display = if (clean.isEmpty()) "遊戲庫根目錄" else clean
        warnings.add("目錄「$display」子項目超過 $MAX_SUGGEST_CHILDREN_PER_DIR 筆，僅檢視前段項目。")
        break
      }
      filtered.add(entry)
    }
    cache[clean] = filtered
    return filtered
  }

  fun resolve(basePath: String, relPath: String): ResolvePathOutcome {
    val cleanBase = basePath.trim('/')
    val cleanRel = relPath.trim('/')
    if (cleanRel.isEmpty()) {
      return ResolvePathOutcome.Found("", cleanBase, directory = true, size = null)
    }
    val segments = cleanRel.split('/').filter { it.isNotEmpty() }
    var current = cleanBase
    val resolvedParts = ArrayList<String>(segments.size)
    var lastEntry: SafEntry? = null
    for ((index, segment) in segments.withIndex()) {
      val entries = listDir(current) ?: return ResolvePathOutcome.Missing
      val folded = catalogFold(segment)
      val ciMatches = entries.filter { catalogFold(it.name) == folded }
      if (ciMatches.isEmpty()) return ResolvePathOutcome.Missing
      if (ciMatches.size > 1) {
        return ResolvePathOutcome.CaseCollision(
          parentPath = current,
          segment = segment,
          conflictingNames = ciMatches.map { it.name }.sorted()
        )
      }
      val matched = ciMatches.single()
      if (index < segments.lastIndex && !matched.directory) return ResolvePathOutcome.Missing
      current = joinCatalogPath(current, matched.name)
      resolvedParts.add(matched.name)
      lastEntry = matched
    }
    val entry = lastEntry ?: return ResolvePathOutcome.Missing
    return ResolvePathOutcome.Found(
      resolvedRelative = resolvedParts.joinToString("/"),
      fullSafPath = current,
      directory = entry.directory,
      size = entry.size
    )
  }

  fun measureDirectory(
    dirPath: String,
    includePatterns: List<String>,
    excludePatterns: List<String>
  ): Triple<Int, Long, Boolean> {
    val includes = includePatterns.mapNotNull(::compileSuggestionGlob)
    val excludes = withSavehubExclude(excludePatterns).mapNotNull(::compileSuggestionGlob)
    val maxDepth = maxDepthForPatterns(includePatterns)
    var files = 0
    var bytes = 0L
    var dirsVisited = 0
    var entriesVisited = 0
    var scanTruncated = false

    val queue = ArrayDeque<Pair<String, Int>>()
    queue.add("" to 0)
    scan@ while (queue.isNotEmpty()) {
      checkCancelled()
      val (relDir, depth) = queue.removeFirst()
      if (dirsVisited >= MAX_TARGET_MEASURE_DIRS) {
        scanTruncated = true
        break@scan
      }
      dirsVisited += 1
      val fullDir = joinCatalogPath(dirPath, relDir)
      val children = listDir(fullDir, countAgainstBudget = false)
      if (children == null) {
        scanTruncated = true
        continue
      }
      for (child in children) {
        entriesVisited += 1
        if (entriesVisited > MAX_TARGET_MEASURE_ENTRIES || files >= MAX_TARGET_MEASURE_FILES) {
          scanTruncated = true
          break@scan
        }
        val rel = if (relDir.isEmpty()) child.name else "$relDir/${child.name}"
        if (child.name.equals(".savehub", ignoreCase = true) || excludes.any { it.matches(rel) }) continue
        if (child.directory) {
          if (depth < maxDepth) {
            queue.add(rel to (depth + 1))
          } else if (maxDepth == MAX_TARGET_MEASURE_DEPTH) {
            scanTruncated = true
          }
        } else {
          if (includes.isEmpty() || includes.any { it.matches(rel) }) {
            files += 1
            bytes += child.size ?: 0L
          }
        }
      }
    }
    return Triple(files, bytes, scanTruncated)
  }
}

private data class CandidateDir(
  val path: String,
  val depth: Int,
  val fromMtoolOrGames: Boolean,
  val fromWinlatorDriveC: Boolean = false
)

private fun isMtoolOrGamesPath(path: String): Boolean {
  val parts = path.split('/').filter { it.isNotEmpty() }.dropLast(1).map(::catalogFold)
  return parts.any { it == "mtool" || it == "games" }
}

private fun isWinlatorDriveCPath(path: String): Boolean {
  val parts = path.split('/').filter { it.isNotEmpty() }.dropLast(1).map(::catalogFold)
  return parts.any { it == "drive_c" }
}

/**
 * 只依已授權 SAF 根目錄內實際存在的目錄結構判定該根目錄是否本身即為映射後的 Winlator／Wine `drive_c`。
 * 絕不假設所有 SAF 根目錄都是 `drive_c`，且只透過受上限與取消控制的 [CachedSafScanner] 唯讀檢查。
 */
private fun looksLikeAuthorizedDriveCRoot(
  scanner: CachedSafScanner,
  rootDirEntries: List<SafEntry>
): Boolean {
  val folds = rootDirEntries.map { catalogFold(it.name) }.toSet()
  val hasUsers = "users" in folds
  val hasCoreWinDir = folds.any { it in DRIVE_C_CORE_DIRS }
  if (hasUsers && hasCoreWinDir) return true
  if ("windows" in folds && folds.any { it in setOf("program files", "program files (x86)", "programdata") }) {
    return true
  }
  if (!hasUsers) return false
  val usersDir = rootDirEntries.singleOrNull { catalogFold(it.name) == "users" } ?: return false
  val userDirs = scanner.listDir(usersDir.name)?.filter { it.directory }
    ?.sortedBy { it.name.lowercase(Locale.ROOT) }
    ?.take(MAX_WINE_USERS).orEmpty()
  for (user in userDirs) {
    val userChildren = scanner.listDir(joinCatalogPath(usersDir.name, user.name)) ?: continue
    if (userChildren.any { catalogFold(it.name) in WINE_USER_PROFILE_MARKERS }) {
      return true
    }
  }
  return false
}

private fun folderNameOf(path: String, fallback: String): String {
  val last = path.trim('/').substringAfterLast('/', "")
  return last.ifEmpty { fallback }
}

/**
 * 依目前可用清單（NAS 已核准／快取／內建種子）與使用者已授權的 SAF 遊戲庫內容，
 * 唯讀分析 Winlator / mtool 可能的引擎與存檔路徑建議。
 * 不會自動綁定、不改動檔案、不建立資料夾，也不探查未授權路徑。
 */
fun suggestEnginePaths(
  reader: SafDirectoryReader,
  catalogGames: List<CatalogGame>,
  catalogOrigin: CatalogOrigin,
  catalogRevision: Long,
  existingBindings: List<CatalogExistingBinding> = emptyList(),
  catalogNotice: String? = null,
  isCancelled: () -> Boolean = { false }
): EngineSuggestionReport {
  val scanner = CachedSafScanner(reader, isCancelled)
  val rawSuggestions = mutableListOf<EnginePathSuggestion>()
  val seenSuggestionKeys = HashSet<String>()

  val gameRootRules = catalogGames.flatMap { game ->
    game.profiles.filter { it.base == "game_root" }.map { game to it }
  }
  val windowsBaseRules = catalogGames.flatMap { game ->
    game.profiles.filter {
      it.base in WINDOWS_BASE_NAMES && "windows" in it.platforms && it.anchorPath.isNotEmpty()
    }.map { game to it }
  }

  // 1. 收集遊戲目錄候選（深度 0 為根目錄本身，深度 1–2 為一般目錄，深度 3 涵蓋 MTool/Games，
  //    並對已授權樹內實際存在的 Winlator drive_c 與 drive_c/users/<user> 前綴以有界深度繼續探索 game_root）。
  val matchedGameRootDirs = HashSet<String>()
  val inspectedTopCandidates = LinkedHashMap<String, String>()
  val discoveredDriveCRoots = LinkedHashSet<String>()
  val queuedCandidatePaths = HashSet<String>()
  val queue = ArrayDeque<CandidateDir>()

  fun enqueueCandidate(candidate: CandidateDir) {
    if (queuedCandidatePaths.add(catalogFold(candidate.path))) {
      queue.add(candidate)
    }
  }

  fun registerDriveCRoot(driveCPath: String) {
    val clean = driveCPath.trim('/')
    discoveredDriveCRoots.add(clean)
    enqueueCandidate(CandidateDir(clean, depth = 0, fromMtoolOrGames = false, fromWinlatorDriveC = true))
    val usersOutcome = scanner.resolve(clean, "users")
    val usersFound = usersOutcome as? ResolvePathOutcome.Found ?: return
    if (!usersFound.directory) return
    val users = scanner.listDir(usersFound.fullSafPath)?.filter { it.directory }
      ?.sortedBy { it.name.lowercase(Locale.ROOT) }
      ?.take(MAX_WINE_USERS).orEmpty()
    for (user in users) {
      val userPath = joinCatalogPath(usersFound.fullSafPath, user.name)
      enqueueCandidate(CandidateDir(userPath, depth = 0, fromMtoolOrGames = false, fromWinlatorDriveC = true))
    }
  }

  val rootEntries = scanner.listDir("")
  val rootDirEntries = rootEntries?.filter { it.directory }?.sortedBy { it.name.lowercase(Locale.ROOT) }.orEmpty()
  if (rootEntries != null && looksLikeAuthorizedDriveCRoot(scanner, rootDirEntries)) {
    registerDriveCRoot("")
  } else {
    enqueueCandidate(CandidateDir("", 0, false))
  }

  while (queue.isNotEmpty()) {
    scanner.checkCancelled()
    val candidate = queue.removeFirst()
    val entries = scanner.listDir(candidate.path) ?: continue
    val dirEntries = entries.filter { it.directory }.sortedBy { it.name.lowercase(Locale.ROOT) }

    var matchedMarkerHere = false
    val candidateFolded = catalogFold(candidate.path)
    val baseNameFolded = catalogFold(candidate.path.substringAfterLast('/', ""))

    // 1a. 先以 game_root 規則的 markers 或 installDirNames 檢驗此候選目錄。
    for ((game, profile) in gameRootRules) {
      val anchorOutcome = if (profile.anchorPath.isEmpty()) {
        ResolvePathOutcome.Found("", candidate.path, directory = true, size = null)
      } else {
        scanner.resolve(candidate.path, profile.anchorPath)
      }
      val anchorFound = anchorOutcome as? ResolvePathOutcome.Found ?: continue
      if (!anchorFound.directory) continue

      val matchedMarkers = mutableListOf<String>()
      val missingMarkers = mutableListOf<String>()
      val localAmbiguities = mutableListOf<String>()

      for (marker in profile.markers) {
        when (val m = scanner.resolve(anchorFound.fullSafPath, marker)) {
          is ResolvePathOutcome.Found -> matchedMarkers.add(m.resolvedRelative)
          ResolvePathOutcome.Missing -> missingMarkers.add(marker)
          is ResolvePathOutcome.CaseCollision -> {
            missingMarkers.add(marker)
            localAmbiguities.add(
              "歧義：在「${displayRelativePath(m.parentPath)}」同時存在只差大小寫的「${m.conflictingNames.joinToString("、")}」，無法安全判定標記「$marker」。"
            )
          }
        }
      }

      val installDirMatched = candidate.path.isNotEmpty() &&
        profile.installDirNames.any { catalogFold(it) == baseNameFolded }

      val markerHit = profile.markers.isNotEmpty() && missingMarkers.isEmpty()
      val installNameHit = profile.markers.isEmpty() && installDirMatched

      if (markerHit || installNameHit) {
        if (markerHit) matchedMarkerHere = true
        val built = buildGameRootSuggestion(
          scanner = scanner,
          game = game,
          profile = profile,
          anchorSafPath = anchorFound.fullSafPath,
          candidateDir = candidate,
          matchedMarkers = matchedMarkers,
          missingMarkers = missingMarkers,
          installDirMatched = installDirMatched,
          patternOnlyFallback = false,
          extraAmbiguities = localAmbiguities,
          existingBindings = existingBindings
        )
        if (built != null) {
          val dedupeKey = "${game.id}|${profile.id}|${catalogFold(built.anchorSafPath)}"
          if (seenSuggestionKeys.add(dedupeKey)) {
            rawSuggestions.add(built)
            matchedGameRootDirs.add(candidateFolded)
          }
        }
      }
    }

    // 1b. 若無 marker 規則相符，檢查是否符合特定副檔名／檔名存檔規則（例如 *.rpgsave / *.rmmzsave / Save*.rvdata2）。
    if (!matchedMarkerHere) {
      for ((game, profile) in gameRootRules) {
        if (profile.markers.isEmpty()) continue
        val hasSpecificPattern = profile.targets.any { target ->
          target.directory && target.includePatterns.any(::isSpecificSavePattern)
        }
        if (!hasSpecificPattern) continue

        val anchorOutcome = if (profile.anchorPath.isEmpty()) {
          ResolvePathOutcome.Found("", candidate.path, directory = true, size = null)
        } else {
          scanner.resolve(candidate.path, profile.anchorPath)
        }
        val anchorFound = anchorOutcome as? ResolvePathOutcome.Found ?: continue
        if (!anchorFound.directory) continue

        val built = buildGameRootSuggestion(
          scanner = scanner,
          game = game,
          profile = profile,
          anchorSafPath = anchorFound.fullSafPath,
          candidateDir = candidate,
          matchedMarkers = emptyList(),
          missingMarkers = profile.markers,
          installDirMatched = false,
          patternOnlyFallback = true,
          extraAmbiguities = emptyList(),
          existingBindings = existingBindings
        )
        if (built != null && built.targets.any { it.exists && it.matchedFiles > 0 }) {
          val dedupeKey = "${game.id}|${profile.id}|${catalogFold(built.anchorSafPath)}"
          if (seenSuggestionKeys.add(dedupeKey)) {
            rawSuggestions.add(built)
            matchedGameRootDirs.add(candidateFolded)
          }
        }
      }
    }

    // 若此層已比對出遊戲引擎，不再往其內部素材子目錄展開；否則依安全深度往下探索。
    if (!matchedMarkerHere) {
      for (child in dirEntries) {
        val childPath = joinCatalogPath(candidate.path, child.name)
        val childFold = catalogFold(child.name)
        val isWrapper = childFold in LIBRARY_WRAPPER_DIRS
        val childIsMtoolOrGames = candidate.fromMtoolOrGames || childFold == "mtool" || childFold == "games"

        val parentFold = catalogFold(candidate.path.substringAfterLast('/', ""))
        // 在已授權樹的根層、第一層或常見共享外層找到 Winlator/Wine 的 drive_c 時，以獨立有界深度探索其下遊戲目錄與 users/<user>。
        if (!candidate.fromWinlatorDriveC && childFold == "drive_c" &&
          (candidate.depth <= 1 || (candidate.depth == 2 && parentFold in setOf("winlator", "shared", "mtool", "games")))) {
          registerDriveCRoot(childPath)
          continue
        }
        if (candidate.fromWinlatorDriveC) {
          if (childFold in ENGINE_INTERNAL_DIRS || childFold in WINLATOR_SYSTEM_SKIP_DIRS ||
            (candidate.depth == 0 && childFold == "users")) {
            continue
          }
          if ((candidate.depth == 0 && childFold !in WINLATOR_GAME_CONTAINER_DIRS) ||
            (candidate.depth == 1 && parentFold in WINLATOR_GAME_CONTAINER_DIRS && childFold !in WINLATOR_GAME_CONTAINER_DIRS) ||
            (candidate.depth == 2 && candidate.fromMtoolOrGames && parentFold == "games")) {
            inspectedTopCandidates.putIfAbsent(catalogFold(childPath), childPath)
          }
          val allowWinlatorDescend = when (candidate.depth) {
            0 -> true
            1 -> parentFold in WINLATOR_GAME_CONTAINER_DIRS
            2 -> candidate.fromMtoolOrGames && parentFold in setOf("mtool", "games")
            else -> false
          }
          if (allowWinlatorDescend) {
            enqueueCandidate(CandidateDir(childPath, candidate.depth + 1, childIsMtoolOrGames, fromWinlatorDriveC = true))
          }
          continue
        }

        if (candidate.depth == 0 ||
          (candidate.depth == 1 && candidate.fromMtoolOrGames) ||
          (candidate.depth == 2 && candidate.fromMtoolOrGames && parentFold == "games")) {
          if (childFold !in LIBRARY_WRAPPER_DIRS && childFold !in WINLATOR_SHARED_WRAPPER_DIRS && childFold !in ENGINE_INTERNAL_DIRS) {
            inspectedTopCandidates.putIfAbsent(catalogFold(childPath), childPath)
          }
        }

        val allowDescend = when (candidate.depth) {
          0 -> childFold !in ENGINE_INTERNAL_DIRS
          1 -> childFold !in ENGINE_INTERNAL_DIRS && (isWrapper || candidate.fromMtoolOrGames || childFold !in WINLATOR_SHARED_WRAPPER_DIRS)
          2 -> candidate.fromMtoolOrGames && childFold !in ENGINE_INTERNAL_DIRS &&
            parentFold in setOf("mtool", "games", "winlator")
          else -> false
        }
        if (allowDescend) {
          enqueueCandidate(CandidateDir(childPath, candidate.depth + 1, childIsMtoolOrGames))
        }
      }
    }
  }

  // 2. 檢查 Winlator 共享目錄內是否直接包含 Windows 基底規則（documents / user_profile / app_data / local_app_data）。
  // 只檢查已授權 SAF 內實際存在的目錄，絕不探查容器內部 C: 或未授權位置。
  if (windowsBaseRules.isNotEmpty()) {
    val windowsPrefixes = collectAuthorizedWindowsPrefixes(scanner, discoveredDriveCRoots)
    for ((game, profile) in windowsBaseRules) {
      val anchorCandidates = buildWindowsBaseCandidatePaths(profile.base, profile.anchorPath, windowsPrefixes)
      for ((candidatePath, prefixNote) in anchorCandidates) {
        val resolved = scanner.resolve("", candidatePath)
        if (resolved is ResolvePathOutcome.CaseCollision) {
          scanner.warnings.add(
            "目錄「${displayRelativePath(resolved.parentPath)}」同時存在只差大小寫的「${resolved.conflictingNames.joinToString("、")}」，略過 ${game.name} 的自動比對。"
          )
          continue
        }
        val found = resolved as? ResolvePathOutcome.Found ?: continue
        if (!found.directory || found.fullSafPath.isEmpty()) continue
        val dedupeKey = "${game.id}|${profile.id}|${catalogFold(found.fullSafPath)}"
        if (dedupeKey in seenSuggestionKeys) continue
        val built = buildWindowsBaseSuggestion(
          scanner = scanner,
          game = game,
          profile = profile,
          anchorSafPath = found.fullSafPath,
          prefixNote = prefixNote,
          existingBindings = existingBindings
        )
        if (built != null) {
          seenSuggestionKeys.add(dedupeKey)
          rawSuggestions.add(built)
        }
      }
    }
  }

  // 3. 歧義標記（同位置多規則、同單一遊戲多份副本、同引擎同名重複資料夾）。
  val annotated = annotateAmbiguities(rawSuggestions)
  val sortedSuggestions = annotated.sortedWith(
    compareBy<EnginePathSuggestion> { it.confidence.ordinal }
      .thenByDescending { it.hasBindableTarget }
      .thenBy { it.isAmbiguous }
      .thenBy { it.suggestedGameName.lowercase(Locale.ROOT) }
      .thenBy { it.game.id }
      .thenBy { it.anchorSafPath.lowercase(Locale.ROOT) }
  )

  // 4. 整理未比對到任何規則的資料夾，供使用者走手動退路。
  val unmatched = inspectedTopCandidates.values.filter { folderPath ->
    sortedSuggestions.none { s ->
      s.anchorSafPath.isNotEmpty() &&
        (pathsOverlapIgnoringCase(folderPath, s.anchorSafPath) ||
          s.targets.any { t -> t.fullSafPath.isNotEmpty() && pathsOverlapIgnoringCase(folderPath, t.fullSafPath) })
    }
  }.map { folderPath ->
    UnmatchedLibraryFolder(
      relativePath = folderPath,
      name = folderNameOf(folderPath, folderPath),
      alreadyBound = existingBindings.any { pathsOverlapIgnoringCase(folderPath, it.relativePath) }
    )
  }.sortedBy { it.relativePath.lowercase(Locale.ROOT) }

  return EngineSuggestionReport(
    catalogOrigin = catalogOrigin,
    catalogRevision = catalogRevision,
    catalogRuleCount = catalogGames.size,
    scannedDirectories = scanner.visitedDirs,
    truncated = scanner.truncated,
    suggestions = sortedSuggestions,
    unmatchedFolders = unmatched,
    warnings = scanner.warnings.toList(),
    catalogNotice = catalogNotice
  )
}

private fun buildGameRootSuggestion(
  scanner: CachedSafScanner,
  game: CatalogGame,
  profile: CatalogProfile,
  anchorSafPath: String,
  candidateDir: CandidateDir,
  matchedMarkers: List<String>,
  missingMarkers: List<String>,
  installDirMatched: Boolean,
  patternOnlyFallback: Boolean,
  extraAmbiguities: List<String>,
  existingBindings: List<CatalogExistingBinding>
): EnginePathSuggestion? {
  val ambiguities = extraAmbiguities.toMutableList()
  val warnings = mutableListOf<String>()
  val targets = mutableListOf<SuggestedTargetPath>()

  for (template in profile.targets) {
    val resolvedTarget = inspectTargetTemplate(scanner, anchorSafPath, template, existingBindings, ambiguities, warnings)
    targets.add(resolvedTarget)
  }

  if (patternOnlyFallback) {
    val hasMatchedSpecific = targets.any { t ->
      t.exists && t.kindMatches && t.matchedFiles > 0 && t.includePatterns.any(::isSpecificSavePattern)
    }
    if (!hasMatchedSpecific) return null
  }

  val hasFiles = targets.any { it.exists && it.kindMatches && it.matchedFiles > 0 }
  val hasExistingTarget = targets.any { it.exists && it.kindMatches }

  val confidence = when {
    patternOnlyFallback -> SuggestionConfidence.LOW
    matchedMarkers.isNotEmpty() && missingMarkers.isEmpty() && hasFiles -> SuggestionConfidence.HIGH
    matchedMarkers.isNotEmpty() && missingMarkers.isEmpty() -> SuggestionConfidence.MEDIUM
    installDirMatched && hasFiles -> SuggestionConfidence.MEDIUM
    else -> SuggestionConfidence.LOW
  }

  val layoutKind = when {
    candidateDir.fromWinlatorDriveC || isWinlatorDriveCPath(anchorSafPath) -> SuggestionLayoutKind.WINLATOR_GAME_ROOT
    candidateDir.fromMtoolOrGames || isMtoolOrGamesPath(anchorSafPath) -> SuggestionLayoutKind.MTOOL_LIBRARY
    else -> SuggestionLayoutKind.GAME_ROOT
  }

  val evidence = mutableListOf<String>()
  evidence.add("規則來源：${game.name}（${catalogKindLabel(game.kind)} · profile ${profile.id}）")
  if (matchedMarkers.isNotEmpty()) {
    evidence.add("已確認識別標記：${matchedMarkers.joinToString("、")}")
  }
  if (installDirMatched) {
    evidence.add("資料夾名稱符合規則 installDirNames（${folderNameOf(anchorSafPath, game.name)}）")
  }
  if (layoutKind == SuggestionLayoutKind.WINLATOR_GAME_ROOT) {
    evidence.add("位置位於已授權目錄內的 Winlator／drive_c 結構內")
  } else if (layoutKind == SuggestionLayoutKind.MTOOL_LIBRARY) {
    evidence.add("位置位於 Games／MTool 子目錄結構內（常見於 mtool 或共享遊戲庫）")
  }
  for (t in targets) {
    when {
      t.fullSafPath.isEmpty() ->
        warnings.add("目標「${t.key}」直接指向已授權遊戲庫根目錄本身，SaveHub 禁止直接綁定整個遊戲庫；請改授權上一層資料夾（例如 Games）。")
      !t.exists ->
        evidence.add("預期存檔位置「${t.fullSafPath}」尚未建立（可能尚未在遊戲內存檔一次，或由外掛／執行器改寫路徑）")
      !t.kindMatches ->
        warnings.add("「${t.fullSafPath}」的類型與規則不符（需要${if (t.directory) "資料夾" else "單一檔案"}）")
      t.matchedFiles > 0 -> {
        val approx = if (t.scanTruncated) "以上（部分掃描）" else ""
        evidence.add("目標「${t.key}」（${t.fullSafPath}）存在，找到 ${t.matchedFiles} 個$approx 符合篩選規則的存檔檔案")
      }
      else ->
        evidence.add("目標「${t.key}」（${t.fullSafPath}）資料夾存在，目前尚無符合篩選規則的檔案")
    }
  }

  if (patternOnlyFallback && missingMarkers.isNotEmpty()) {
    ambiguities.add(
      "歧義：缺少「${game.name}」引擎標記（${missingMarkers.joinToString("、")}），僅依存檔檔名規則推測，請先確認實際引擎與存檔位置。"
    )
  }
  if (!hasExistingTarget && matchedMarkers.isNotEmpty()) {
    warnings.add("已辨識到引擎但尚未找到預設存檔目錄。請先在遊戲中存檔一次再重新掃描，或點「預覽與調整路徑」手動指定實際位置。")
  }

  val suggestedName = if (game.kind == "engine" && anchorSafPath.isNotEmpty()) {
    folderNameOf(candidateDir.path.ifEmpty { anchorSafPath }, game.name)
  } else {
    game.name
  }

  return EnginePathSuggestion(
    id = "${game.id}:${profile.id}:${anchorSafPath.ifEmpty { "<root>" }}",
    game = game,
    profile = profile,
    suggestedGameName = suggestedName,
    anchorSafPath = anchorSafPath,
    layoutKind = layoutKind,
    confidence = confidence,
    matchedMarkers = matchedMarkers,
    missingMarkers = missingMarkers,
    evidence = evidence,
    ambiguities = ambiguities,
    warnings = warnings,
    targets = targets
  )
}

private data class WindowsPrefix(val path: String, val description: String, val isExplicitWineOrWinDir: Boolean)

private fun collectAuthorizedWindowsPrefixes(
  scanner: CachedSafScanner,
  discoveredDriveCRoots: Set<String> = emptySet()
): List<WindowsPrefix> {
  val prefixes = mutableListOf(WindowsPrefix("", "已授權遊戲庫根目錄", false))
  val rootEntries = scanner.listDir("") ?: return prefixes
  val seen = HashSet<String>().apply { add("") }

  fun inspectDriveCUsers(driveCPath: String) {
    val usersOutcome = scanner.resolve(driveCPath, "users")
    val usersFound = usersOutcome as? ResolvePathOutcome.Found ?: return
    if (!usersFound.directory) return
    val users = scanner.listDir(usersFound.fullSafPath)?.filter { it.directory }
      ?.sortedBy { it.name.lowercase(Locale.ROOT) }
      ?.take(MAX_WINE_USERS).orEmpty()
    for (user in users) {
      val userPath = joinCatalogPath(usersFound.fullSafPath, user.name)
      if (seen.add(catalogFold(userPath))) {
        prefixes.add(WindowsPrefix(userPath, "已授權目錄內的 Wine 使用者目錄（$userPath）", true))
      }
    }
  }

  fun inspectDriveC(base: String) {
    val driveC = if (base.isEmpty()) "drive_c" else joinCatalogPath(base, "drive_c")
    val found = scanner.resolve("", driveC) as? ResolvePathOutcome.Found ?: return
    if (found.directory) inspectDriveCUsers(found.fullSafPath)
  }

  val rootIsDriveC = "" in discoveredDriveCRoots
  for (driveC in discoveredDriveCRoots) {
    inspectDriveCUsers(driveC)
  }
  inspectDriveC("")
  for (entry in rootEntries.filter { it.directory }) {
    val folded = catalogFold(entry.name)
    if (folded in WINLATOR_SHARED_WRAPPER_DIRS && folded != "drive_c" && !(rootIsDriveC && folded == "users")) {
      if (seen.add(folded)) {
        prefixes.add(WindowsPrefix(entry.name, "已授權共享子目錄（${entry.name}）", true))
      }
      inspectDriveC(entry.name)
    }
  }
  return prefixes
}

private fun buildWindowsBaseCandidatePaths(
  base: String,
  anchorPath: String,
  prefixes: List<WindowsPrefix>
): List<Pair<String, String>> {
  val out = LinkedHashMap<String, String>()
  fun add(path: String, note: String) {
    val clean = path.trim('/')
    if (clean.isNotEmpty()) out.putIfAbsent(catalogFold(clean), clean + "\u0000" + note)
  }

  for (prefix in prefixes) {
    val p = prefix.path
    when (base) {
      "documents" -> {
        add(joinCatalogPath(joinCatalogPath(p, "Documents"), anchorPath), "${prefix.description}下的 Documents 結構")
        add(joinCatalogPath(joinCatalogPath(p, "My Documents"), anchorPath), "${prefix.description}下的 My Documents 結構")
        if (p.isEmpty()) add(anchorPath, "直接對應於已授權遊戲庫內（相當於已授權 Winlator Documents 共享目錄）")
      }
      "user_profile" -> {
        add(joinCatalogPath(p, anchorPath), "${prefix.description}下的使用者設定檔結構")
      }
      "app_data" -> {
        add(joinCatalogPath(joinCatalogPath(p, "AppData/Roaming"), anchorPath), "${prefix.description}下的 AppData/Roaming 結構")
        add(joinCatalogPath(joinCatalogPath(p, "Roaming"), anchorPath), "${prefix.description}下的 Roaming 結構")
        if (p.isEmpty()) add(anchorPath, "直接對應於已授權遊戲庫內（相當於已授權 AppData/Roaming 共享目錄）")
      }
      "local_app_data" -> {
        add(joinCatalogPath(joinCatalogPath(p, "AppData/Local"), anchorPath), "${prefix.description}下的 AppData/Local 結構")
        add(joinCatalogPath(joinCatalogPath(p, "Local"), anchorPath), "${prefix.description}下的 Local 結構")
        if (p.isEmpty()) add(anchorPath, "直接對應於已授權遊戲庫內（相當於已授權 AppData/Local 共享目錄）")
      }
    }
  }
  return out.values.map { encoded ->
    val split = encoded.indexOf('\u0000')
    encoded.substring(0, split) to encoded.substring(split + 1)
  }
}

private fun buildWindowsBaseSuggestion(
  scanner: CachedSafScanner,
  game: CatalogGame,
  profile: CatalogProfile,
  anchorSafPath: String,
  prefixNote: String,
  existingBindings: List<CatalogExistingBinding>
): EnginePathSuggestion? {
  val matchedMarkers = mutableListOf<String>()
  val missingMarkers = mutableListOf<String>()
  val ambiguities = mutableListOf<String>()
  val warnings = mutableListOf<String>()

  for (marker in profile.markers) {
    when (val m = scanner.resolve(anchorSafPath, marker)) {
      is ResolvePathOutcome.Found -> matchedMarkers.add(m.resolvedRelative)
      ResolvePathOutcome.Missing -> missingMarkers.add(marker)
      is ResolvePathOutcome.CaseCollision -> {
        missingMarkers.add(marker)
        ambiguities.add(
          "歧義：在「${displayRelativePath(m.parentPath)}」同時存在只差大小寫的「${m.conflictingNames.joinToString("、")}」。"
        )
      }
    }
  }
  if (profile.markers.isNotEmpty() && missingMarkers.isNotEmpty()) return null

  val targets = profile.targets.map { template ->
    inspectTargetTemplate(scanner, anchorSafPath, template, existingBindings, ambiguities, warnings)
  }
  if (targets.none { it.exists && it.kindMatches }) return null

  val hasFiles = targets.any { it.exists && it.kindMatches && it.matchedFiles > 0 }
  val confidence = if (hasFiles) SuggestionConfidence.MEDIUM else SuggestionConfidence.LOW

  val evidence = mutableListOf(
    "規則來源：${game.name}（${catalogBaseLabel(profile.base)} · profile ${profile.id}）",
    "在已授權目錄內找到與 Windows 規則相符的結構：$prefixNote（$anchorSafPath）"
  )
  if (matchedMarkers.isNotEmpty()) evidence.add("已確認識別標記：${matchedMarkers.joinToString("、")}")
  for (t in targets) {
    if (t.exists && t.kindMatches) {
      if (t.matchedFiles > 0) {
        evidence.add("目標「${t.key}」（${t.fullSafPath}）存在，找到 ${t.matchedFiles} 個符合篩選規則的檔案")
      } else {
        evidence.add("目標「${t.key}」（${t.fullSafPath}）存在，但目前尚無符合篩選規則的檔案")
      }
    } else if (!t.exists) {
      evidence.add("目標「${t.key}」（${t.fullSafPath}）尚未存在")
    }
  }
  warnings.add("此規則屬 Windows 系統基底（${catalogBaseLabel(profile.base)}），在 Android 沒有固定路徑；請確認你的 Winlator 容器磁碟對應與實際存檔位置一致後再套用。")

  return EnginePathSuggestion(
    id = "${game.id}:${profile.id}:$anchorSafPath",
    game = game,
    profile = profile,
    suggestedGameName = game.name,
    anchorSafPath = anchorSafPath,
    layoutKind = SuggestionLayoutKind.WINLATOR_SHARED_WINDOWS_BASE,
    confidence = confidence,
    matchedMarkers = matchedMarkers,
    missingMarkers = missingMarkers,
    evidence = evidence,
    ambiguities = ambiguities,
    warnings = warnings,
    targets = targets
  )
}

private fun inspectTargetTemplate(
  scanner: CachedSafScanner,
  anchorSafPath: String,
  template: CatalogTarget,
  existingBindings: List<CatalogExistingBinding>,
  ambiguities: MutableList<String>,
  warnings: MutableList<String>
): SuggestedTargetPath {
  val effectiveExcludes = withSavehubExclude(template.excludePatterns)
  val notes = mutableListOf<String>()
  val resolved = scanner.resolve(anchorSafPath, template.relativePath)

  var resolvedRel = template.relativePath
  var fullPath = joinCatalogPath(anchorSafPath, template.relativePath)
  var exists = false
  var kindMatches = false
  var matchedFiles = 0
  var matchedBytes = 0L
  var scanTruncated = false

  when (resolved) {
    is ResolvePathOutcome.Found -> {
      resolvedRel = resolved.resolvedRelative
      fullPath = resolved.fullSafPath
      exists = true
      kindMatches = resolved.directory == template.directory
      if (resolvedRel != template.relativePath && template.relativePath.isNotEmpty()) {
        notes.add("實際資料夾大小寫為「$resolvedRel」（與規則「${template.relativePath}」不同），預覽時將沿用實際名稱。")
      }
      if (kindMatches && fullPath.isNotEmpty()) {
        if (template.directory) {
          val (files, bytes, trunc) = scanner.measureDirectory(fullPath, template.includePatterns, effectiveExcludes)
          matchedFiles = files
          matchedBytes = bytes
          scanTruncated = trunc
        } else {
          matchedFiles = 1
          matchedBytes = resolved.size ?: 0L
        }
      }
    }
    ResolvePathOutcome.Missing -> {
      exists = false
      kindMatches = false
    }
    is ResolvePathOutcome.CaseCollision -> {
      exists = false
      kindMatches = false
      val msg = "歧義：在「${displayRelativePath(resolved.parentPath)}」同時存在只差大小寫的「${resolved.conflictingNames.joinToString("、")}」，Android 同步不允許大小寫衝突，請先整理或手動確認。"
      ambiguities.add(msg)
      notes.add(msg)
    }
  }

  val overlaps = if (fullPath.isEmpty()) emptyList() else {
    existingBindings.filter { pathsOverlapIgnoringCase(fullPath, it.relativePath) }
      .map { it.relativePath }.distinct()
  }
  if (overlaps.isNotEmpty()) {
    notes.add("與本機既有綁定位置重疊：${overlaps.joinToString("、")}。")
  }
  if (fullPath.isEmpty()) {
    notes.add("不可直接綁定已授權遊戲庫根目錄本身。")
  }
  if (checkCatalogRelativePath(fullPath, allowEmpty = false) != null && fullPath.isNotEmpty()) {
    warnings.add("位置「$fullPath」含有不相容字元或超過限制，請改由手動調整位置。")
  }

  return SuggestedTargetPath(
    key = template.key,
    kind = template.kind,
    templateRelativePath = template.relativePath,
    resolvedRelativePath = resolvedRel,
    fullSafPath = fullPath,
    includePatterns = template.includePatterns,
    excludePatterns = effectiveExcludes,
    exists = exists,
    kindMatches = kindMatches,
    matchedFiles = matchedFiles,
    matchedBytes = matchedBytes,
    scanTruncated = scanTruncated,
    overlappingBindings = overlaps,
    notes = notes
  )
}

private fun annotateAmbiguities(suggestions: List<EnginePathSuggestion>): List<EnginePathSuggestion> {
  if (suggestions.size <= 1) return suggestions

  // 1. 同一錨點位置同時符合多個規則。
  val byAnchor = suggestions.groupBy { catalogFold(it.anchorSafPath) }
  // 2. 同一目標完整路徑被不同規則指向。
  val byTargetPath = HashMap<String, MutableList<EnginePathSuggestion>>()
  for (s in suggestions) {
    for (t in s.targets) {
      if (t.fullSafPath.isNotEmpty()) {
        byTargetPath.getOrPut(catalogFold(t.fullSafPath)) { mutableListOf() }.add(s)
      }
    }
  }
  // 3. 同一款單一遊戲（kind == "game"）在遊戲庫找到多個相符位置。
  val bySingleGame = suggestions.filter { it.game.kind == "game" }.groupBy { it.game.id }
  // 4. 同一個引擎規則下，有兩個不同位置卻擁有相同資料夾名稱（例如 Games/MyGame 與 Backup/MyGame）。
  val byEngineAndName = suggestions.filter { it.game.kind == "engine" && it.anchorSafPath.isNotEmpty() }
    .groupBy { "${it.game.id}|${catalogFold(it.suggestedGameName)}" }

  return suggestions.map { item ->
    val extra = LinkedHashSet<String>(item.ambiguities)

    val sameAnchorPeers = byAnchor[catalogFold(item.anchorSafPath)].orEmpty()
      .filter { it.id != item.id }
    if (sameAnchorPeers.isNotEmpty()) {
      val names = sameAnchorPeers.map { "${it.game.name}（${it.profile.id}）" }.distinct().joinToString("、")
      extra.add(
        "歧義：位置「${displayRelativePath(item.anchorSafPath)}」同時符合其他規則（$names），請核對實際引擎後只選用正確的一筆。"
      )
    }

    val sameTargetPeers = item.targets.flatMap { t ->
      if (t.fullSafPath.isEmpty()) emptyList()
      else byTargetPath[catalogFold(t.fullSafPath)].orEmpty().filter { it.id != item.id }
    }.distinctBy { it.id }
    if (sameTargetPeers.isNotEmpty() && sameAnchorPeers.isEmpty()) {
      val names = sameTargetPeers.map { "${it.game.name}（${displayRelativePath(it.anchorSafPath)}）" }.joinToString("、")
      extra.add("歧義：建議的存檔位置與其他建議重疊（$names），請確認不要重複綁定同一組存檔。")
    }

    if (item.game.kind == "game") {
      val sameGamePeers = bySingleGame[item.game.id].orEmpty().filter { it.id != item.id }
      if (sameGamePeers.isNotEmpty()) {
        val others = sameGamePeers.map { displayRelativePath(it.anchorSafPath) }.distinct().joinToString("、")
        extra.add("歧義：遊戲「${item.game.name}」在遊戲庫內同時有其他相符位置（$others），請確認哪一份是正在遊玩的存檔。")
      }
    } else if (item.anchorSafPath.isNotEmpty()) {
      val sameNamePeers = byEngineAndName["${item.game.id}|${catalogFold(item.suggestedGameName)}"].orEmpty()
        .filter { it.id != item.id }
      if (sameNamePeers.isNotEmpty()) {
        val others = sameNamePeers.map { it.anchorSafPath }.distinct().joinToString("、")
        extra.add("歧義：遊戲庫內有其他同名資料夾也符合「${item.game.name}」（$others），請確認實際執行位置，避免綁到備份。")
      }
    }

    item.copy(ambiguities = extra.toList())
  }
}

/**
 * 檢查規則建議套用到既有 [target] 時，是否因「目標為遊戲根目錄且篩選規則不一致」而須禁止直接綁定。
 * 例如 RPG Maker VX Ace（base = game_root、relativePath = ""、includePatterns = ["Save*.rvdata2"]），
 * 若既有資料夾目標仍為預設 **/*（或空陣列代表全部包含、或其他不相符規則），直接綁定會納入整個遊戲目錄。
 */
fun gameRootFilterBlockReason(
  suggestion: EnginePathSuggestion,
  suggestedTarget: SuggestedTargetPath,
  target: Target
): String? {
  if (!target.directory || !suggestedTarget.directory) return null
  if (suggestion.profile.base != "game_root" || suggestedTarget.templateRelativePath.isNotEmpty()) return null

  val ruleIncludes = suggestedTarget.includePatterns.map(::catalogFold).filter { it.isNotEmpty() }.toSet()
  if (ruleIncludes.isEmpty() || "**/*" in ruleIncludes) return null

  val parsedTargetIncludes = runCatching {
    val arr = org.json.JSONArray(target.includes)
    List(arr.length()) { arr.getString(it) }
  }.getOrDefault(emptyList())
  val targetIncludes = parsedTargetIncludes.map(::catalogFold).filter { it.isNotEmpty() }.toSet()
  if (targetIncludes == ruleIncludes) return null

  val currentText = if (parsedTargetIncludes.isEmpty() || "**/*" in targetIncludes) {
    "全部檔案（**/*）"
  } else {
    parsedTargetIncludes.joinToString("、", prefix = "「", postfix = "」")
  }
  val ruleText = suggestedTarget.includePatterns.joinToString("、", prefix = "「", postfix = "」")
  return "安全阻擋：「${suggestion.game.name}」的存檔目標位於遊戲根目錄（${suggestedTarget.fullSafPath}），但目前目標「${target.key}」的包含規則為$currentText，與建議規則$ruleText 不一致。直接綁定會將整個遊戲目錄納入同步；請先手動編輯「${target.key}」的包含規則為$ruleText，或改由「自架遊戲清單」以規則套用。"
}

/**
 * 在「指定位置」資料夾瀏覽器中，檢查目前所在資料夾 [folderPath] 是否命中任何
 * 「遊戲根目錄且篩選規則不一致」的阻擋候選，防止經「前往檢視資料夾」後按「使用此資料夾」誤綁。
 */
fun blockedGameRootCandidateForPath(
  candidates: List<TargetPathCandidate>,
  folderPath: String
): TargetPathCandidate? {
  val clean = folderPath.trim('/')
  if (clean.isEmpty()) return null
  return candidates.firstOrNull { candidate ->
    candidate.requiresFilterAdjustmentBeforeBind &&
      candidate.fullSafPath.equals(clean, ignoreCase = true)
  }
}

/**
 * 在「指定位置（Browser）」畫面中，將引擎建議整理成適用於單一既有 [Target] 的候選位置清單。
 * 絕不自動綁定，也不改寫目標既有的篩選規則；若建議位置為遊戲根目錄且篩選規則不一致，則明確阻擋確認綁定。
 */
fun rankSuggestionsForTarget(
  report: EngineSuggestionReport,
  gameName: String,
  target: Target,
  currentBindings: List<Binding>,
  rootUri: String
): List<TargetPathCandidate> {
  val foldedGame = catalogFold(gameName.trim())
  val foldedKey = catalogFold(target.key.trim())
  val currentSameTarget = currentBindings.firstOrNull { it.targetId == target.id && it.root == rootUri }
  val otherBindings = currentBindings.filter { it.targetId != target.id && it.root == rootUri }

  val targetIncludes = runCatching {
    val arr = org.json.JSONArray(target.includes)
    List(arr.length()) { arr.getString(it) }
  }.getOrDefault(emptyList())

  data class Scored(val score: Int, val candidate: TargetPathCandidate)

  val scored = mutableListOf<Scored>()
  for (suggestion in report.suggestions) {
    for (t in suggestion.targets) {
      if (t.directory != target.directory || t.fullSafPath.isEmpty()) continue
      val overlapsOther = otherBindings.filter { pathsOverlapIgnoringCase(t.fullSafPath, it.relativePath) }
        .map { it.relativePath }.distinct()
      val isCurrent = currentSameTarget != null && currentSameTarget.relativePath.equals(t.fullSafPath, ignoreCase = true)
      val isGameRootTarget = suggestion.profile.base == "game_root" && t.templateRelativePath.isEmpty()
      val filterBlock = gameRootFilterBlockReason(suggestion, t, target)

      val nameFold = catalogFold(suggestion.suggestedGameName)
      val ruleFold = catalogFold(suggestion.game.name)
      val gameMatchRank = when {
        foldedGame.isEmpty() -> 0
        nameFold == foldedGame || ruleFold == foldedGame -> 30
        nameFold.startsWith(foldedGame) || foldedGame.startsWith(nameFold) -> 20
        foldedGame in nameFold || nameFold in foldedGame -> 10
        else -> 0
      }
      val keyMatchRank = if (catalogFold(t.key) == foldedKey) 15 else 0
      val confidenceRank = when (suggestion.confidence) {
        SuggestionConfidence.HIGH -> 9
        SuggestionConfidence.MEDIUM -> 5
        SuggestionConfidence.LOW -> 1
      }
      val bindableRank = if (t.exists && t.kindMatches && overlapsOther.isEmpty() && filterBlock == null) 4 else 0

      val patternNote = if (filterBlock == null && target.directory && t.includePatterns != listOf("**/*") &&
        t.includePatterns.map(::catalogFold).toSet() != targetIncludes.map(::catalogFold).toSet()) {
        "規則建議只包含 ${t.includePatterns.joinToString("、", prefix = "「", postfix = "」")}；確認綁定不會自動改寫此目標既有篩選規則，如需調整請到遊戲頁「編輯篩選規則」。"
      } else null

      val warnings = (suggestion.warnings + t.notes).distinct()
      val candidate = TargetPathCandidate(
        id = "${suggestion.id}:${t.key}:${t.fullSafPath}",
        suggestion = suggestion,
        ruleName = suggestion.game.name,
        engineName = suggestion.game.engine,
        profileId = suggestion.profile.id,
        suggestedGameName = suggestion.suggestedGameName,
        targetKey = t.key,
        directory = t.directory,
        fullSafPath = t.fullSafPath,
        confidence = suggestion.confidence,
        layoutKind = suggestion.layoutKind,
        exists = t.exists,
        kindMatches = t.kindMatches,
        matchedFiles = t.matchedFiles,
        matchedBytes = t.matchedBytes,
        scanTruncated = t.scanTruncated,
        currentBindingMatch = isCurrent,
        overlappingOtherBindings = overlapsOther,
        evidence = suggestion.evidence,
        ambiguities = suggestion.ambiguities,
        warnings = warnings,
        patternNote = patternNote,
        isGameRootTarget = isGameRootTarget,
        suggestedIncludePatterns = t.includePatterns,
        suggestedExcludePatterns = t.excludePatterns,
        filterBlockReason = filterBlock
      )
      scored.add(Scored(gameMatchRank + keyMatchRank + confidenceRank + bindableRank, candidate))
    }
  }

  val sorted = scored.sortedWith(
    compareByDescending<Scored> { it.score }
      .thenBy { it.candidate.suggestedGameName.lowercase(Locale.ROOT) }
      .thenBy { it.candidate.fullSafPath.lowercase(Locale.ROOT) }
  ).map { it.candidate }

  // 若有多個可對應候選，明確提示使用者存在多個候選，請確認後再選擇。
  val candidateCount = sorted.count { it.exists && it.kindMatches && it.overlappingOtherBindings.isEmpty() }
  return if (candidateCount > 1) {
    sorted.map { c ->
      val multiNote = "歧義：遊戲庫內共有 $candidateCount 個相符的候選存檔位置，請依資料夾名稱與依據確認這是「$gameName」的正確位置。"
      if (multiNote in c.ambiguities) c else c.copy(ambiguities = c.ambiguities + multiNote)
    }
  } else sorted
}

/**
 * 使用已授權的 SAF 遊戲庫與目前帳號可用的清單執行唯讀引擎路徑建議掃描。
 * - 若呼叫端未提供 [loadedCatalog] 但有 [api]，比照遊戲清單頁走 [loadCatalogFromSource] 讀取 NAS 已核准清單（離線或舊版伺服器自動回退帳號隔離快取／內建種子，不上傳任何本機資訊）。
 * - 呼叫端須於背景 IO 與共用序列鎖內執行。
 */
fun scanAuthorizedLibraryForSuggestions(
  context: Context,
  account: Account,
  rootUri: String,
  existingBindings: List<CatalogExistingBinding>,
  loadedCatalog: CatalogLoadedCatalog? = null,
  api: Api? = null,
  isCancelled: () -> Boolean = { false }
): EngineSuggestionReport {
  val resolvedCatalog = loadedCatalog ?: if (api != null) {
    loadCatalogFromSource(
      context = context,
      remote = CatalogRemote(api),
      cache = CatalogCache(context, account),
      forceDownload = false
    )
  } else {
    val cached = CatalogCache(context, account).load()
    if (cached != null) {
      CatalogLoadedCatalog(cached.games, cached.revision, CatalogOrigin.CACHE)
    } else {
      val builtin = loadBuiltinCatalog(context)
      CatalogLoadedCatalog(builtin.games, builtin.revision, CatalogOrigin.BUILTIN)
    }
  }
  if (isCancelled() || Thread.currentThread().isInterrupted) {
    throw CancellationException("已取消路徑建議掃描")
  }
  val documents = Documents(context.contentResolver, Uri.parse(rootUri))
  val reader = DocumentsSafDirectoryReader(documents)
  return suggestEnginePaths(
    reader = reader,
    catalogGames = resolvedCatalog.games,
    catalogOrigin = resolvedCatalog.origin,
    catalogRevision = resolvedCatalog.revision,
    existingBindings = existingBindings,
    catalogNotice = resolvedCatalog.notice,
    isCancelled = isCancelled
  )
}
