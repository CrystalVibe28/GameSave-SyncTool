package io.savehub.android

import android.content.Context
import android.net.Uri
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.net.URLEncoder
import kotlinx.coroutines.CancellationException

class CatalogUnsupportedException(cause: Throwable? = null) :
  Exception("伺服器尚未支援遊戲清單 API（可能為舊版 NAS 伺服器）", cause)

data class CatalogSubmissionPage(
  val submissions: List<CatalogSubmission>,
  val totalPages: Int,
  val total: Int
)

private fun encodeQuery(value: String): String =
  URLEncoder.encode(value, Charsets.UTF_8.name()).replace("+", "%20")

/** 只包裝一般使用者可用的清單端點；絕不包含任何 HTTP 審核、匯入或核准端點。 */
class CatalogRemote(private val api: Api) {

  private fun callJson(method: String, path: String, body: JSONObject? = null): JSONObject {
    try {
      return api.json(method, path, body)
    } catch (e: CancellationException) {
      throw e
    } catch (e: ApiError) {
      if (e.status == 404 || e.status == 405) throw CatalogUnsupportedException(e)
      throw e
    }
  }

  fun fetchRevision(): Long {
    val response = callJson("GET", "/game-catalog/entries?page=1&perPage=1")
    return response.optLong("revision", 0L).also {
      require(it >= 1L) { "伺服器回傳的遊戲清單 revision 格式不正確" }
    }
  }

  fun fetchBundle(): CatalogBundle {
    val response = callJson("GET", "/game-catalog/bundle")
    val bundle = try {
      CatalogBundle.fromJson(response.toString())
    } catch (e: Exception) {
      throw IllegalArgumentException("NAS 回傳的遊戲清單未通過格式或安全驗證，已保留原有快取。\n${e.message}", e)
    }
    return bundle
  }

  fun submit(game: CatalogGame): CatalogSubmission {
    val normalized = game.normalized()
    val errors = validateCatalogGame(normalized)
    require(errors.isEmpty()) { errors.joinToString("\n") }
    val body = normalized.toJson()
    val size = body.toString().toByteArray(Charsets.UTF_8).size
    require(size <= MAX_CATALOG_SUBMISSION_BYTES) {
      "投稿內容超過 256 KiB 上限（目前 $size bytes），請縮短說明或減少規則數量"
    }
    return CatalogSubmission.fromJson(callJson("POST", "/game-catalog/submissions", body))
  }

  fun listMySubmissions(status: String?, page: Int = 1, perPage: Int = 50): CatalogSubmissionPage {
    require(status == null || status in CATALOG_SUBMISSION_STATUSES) { "不支援的投稿狀態篩選" }
    val safePage = page.coerceAtLeast(1)
    val safePerPage = perPage.coerceIn(1, 100)
    val filter = if (status != null) "&status=${encodeQuery(status)}" else ""
    val response = callJson("GET", "/game-catalog/submissions?page=$safePage&perPage=$safePerPage$filter")
    val meta = response.optJSONObject("meta")
    return CatalogSubmissionPage(
      submissions = CatalogSubmission.listFromJson(response),
      totalPages = (meta?.optInt("totalPages", 1) ?: 1).coerceAtLeast(1),
      total = meta?.optInt("total", 0) ?: 0
    )
  }
}

fun fetchCatalogExistingTargets(api: Api, gameId: String): List<CatalogExistingTarget> {
  val data = api.json("GET", "/games/$gameId/sync-targets")
  val array = data.optJSONArray("syncTargets") ?: return emptyList()
  val list = mutableListOf<CatalogExistingTarget>()
  for (i in 0 until array.length()) {
    val item = array.optJSONObject(i) ?: continue
    val id = item.optString("id", "")
    val key = item.optString("key", "")
    val kind = item.optString("kind", "")
    if (id.isNotEmpty() && key.isNotEmpty()) {
      list.add(CatalogExistingTarget(id, key, kind == "directory"))
    }
  }
  return list
}

/** 以檔案保存 NAS 已核准清單，與 Room schema 無關；依伺服器網址與帳號隔離。 */
class CatalogCache(context: Context, account: Account) {
  private val dir: File = context.noBackupFilesDir
  private val key = "${account.server}/${account.userId}".sha256()
  private val file = File(dir, "catalog-$key.json")
  private val tmp = File(dir, "catalog-$key.tmp")

  fun load(): CatalogBundle? {
    if (!file.isFile || file.length() > MAX_CATALOG_BUNDLE_BYTES) return null
    return runCatching { CatalogBundle.fromJson(file.readText(Charsets.UTF_8)) }.getOrNull()
  }

  fun save(bundle: CatalogBundle) {
    runCatching {
      val text = bundle.toJson().toString()
      require(text.toByteArray(Charsets.UTF_8).size <= MAX_CATALOG_BUNDLE_BYTES)
      if (tmp.exists()) tmp.delete()
      tmp.writeText(text, Charsets.UTF_8)
      if (!tmp.renameTo(file)) {
        // 部分檔案系統 rename 不覆寫既有檔；先移除舊檔再改名，失敗時舊快取仍可重建。
        file.delete()
        check(tmp.renameTo(file)) { "無法保存遊戲清單快取" }
      }
    }.onFailure {
      tmp.delete()
    }
  }
}

fun loadBuiltinCatalog(context: Context): CatalogBundle {
  builtinCache?.let { return it }
  val text = context.assets.open("game-catalog.json").bufferedReader(Charsets.UTF_8).use { it.readText() }
  val bundle = CatalogBundle.fromJson(text)
  builtinCache = bundle
  return bundle
}

private var builtinCache: CatalogBundle? = null

enum class CatalogOrigin { NAS_APPROVED, CACHE, BUILTIN }

data class CatalogLoadedCatalog(
  val games: List<CatalogGame>,
  val revision: Long,
  val origin: CatalogOrigin,
  val serverSupported: Boolean = true,
  val serverRevision: Long? = null,
  val notice: String? = null
)

/**
 * 更新並載入清單：只從 server 取得已核准內容；revision 與同一台 NAS 先前快取不同（不代表較小）即整份取代。
 * 舊伺服器回 404 或斷網時，回退本機已驗證快取或內建種子，不影響手動同步。
 */
fun loadCatalogFromSource(
  context: Context,
  remote: CatalogRemote,
  cache: CatalogCache,
  forceDownload: Boolean = false
): CatalogLoadedCatalog {
  val cached = cache.load()
  try {
    val serverRevision = remote.fetchRevision()
    if (cached != null && cached.revision == serverRevision && !forceDownload) {
      return CatalogLoadedCatalog(
        games = cached.games, revision = cached.revision, origin = CatalogOrigin.NAS_APPROVED,
        serverSupported = true, serverRevision = serverRevision,
        notice = "已是最新清單（revision $serverRevision），與本機快取相同。"
      )
    }
    val bundle = remote.fetchBundle()
    cache.save(bundle)
    return CatalogLoadedCatalog(
      games = bundle.games, revision = bundle.revision, origin = CatalogOrigin.NAS_APPROVED,
      serverSupported = true, serverRevision = bundle.revision,
      notice = if (cached == null) "已下載 NAS 已核准清單（revision ${bundle.revision}）。"
        else "清單已更新為 NAS 最新版本（revision $serverRevision → ${bundle.revision}）。"
    )
  } catch (e: CancellationException) {
    throw e
  } catch (unsupported: CatalogUnsupportedException) {
    return fallbackCatalog(cached, context, serverSupported = false, serverRevision = null,
      unsupportedMessage = "此 NAS 伺服器尚未啟用遊戲清單 API（404）。已切換相容模式：可搜尋並手動確認套用本機規則，但無法線上更新或投稿；手動同步不受影響。")
  } catch (e: Exception) {
    return fallbackCatalog(cached, context, serverSupported = cached != null, serverRevision = cached?.revision,
      unsupportedMessage = "暫時無法連線 NAS 清單（${explainCatalogError(e)}）。${if (cached != null) "顯示最後一次驗證通過的本機快取。" else "暫以內建種子清單顯示。"}")
  }
}

private fun fallbackCatalog(
  cached: CatalogBundle?,
  context: Context,
  serverSupported: Boolean,
  serverRevision: Long?,
  unsupportedMessage: String
): CatalogLoadedCatalog {
  if (cached != null) {
    return CatalogLoadedCatalog(
      games = cached.games, revision = cached.revision, origin = CatalogOrigin.CACHE,
      serverSupported = serverSupported, serverRevision = serverRevision, notice = unsupportedMessage
    )
  }
  val builtin = loadBuiltinCatalog(context)
  return CatalogLoadedCatalog(
    games = builtin.games, revision = builtin.revision, origin = CatalogOrigin.BUILTIN,
    serverSupported = serverSupported, serverRevision = serverRevision, notice = unsupportedMessage
  )
}

fun explainCatalogError(e: Throwable): String = when (e) {
  is ApiError -> when {
    e.status == 401 || e.code == "token_invalid" || e.code == "token_expired" -> "登入已失效，請回主畫面重新登入後再試"
    e.code == "game_catalog_duplicate_submission" -> "你已有相同清單 ID（slug）的待審核投稿，未重複建立。請到「我的投稿」查看進度。"
    e.status == 429 || e.code == "rate_limited" -> "操作過於頻繁（投稿每小時上限 60 筆），請稍後再試"
    e.status == 400 || e.code == "validation_error" -> "伺服器驗證未通過：${e.message ?: "請檢查輸入內容"}"
    else -> e.message?.takeIf { it.isNotBlank() } ?: "伺服器無法處理請求（HTTP ${e.status}）"
  }
  is SecurityException -> "SAF 存取權限不足或已被撤銷，請重新授權遊戲庫資料夾"
  is IOException -> "網路或檔案讀寫失敗：${e.message ?: "請檢查網路連線與遊戲庫位置"}"
  is IllegalArgumentException, is IllegalStateException -> e.message ?: "輸入內容或操作條件不符"
  else -> e.message ?: "操作失敗，請稍後再試"
}

// ── SAF 唯讀預覽（不寫入、不 hash、不改檔案） ──

private data class PreviewRule(val regex: Regex)

private fun previewRules(patterns: List<String>): List<PreviewRule> = patterns.mapNotNull { pattern ->
  val recursive = pattern.startsWith("**/")
  val rest = pattern.removePrefix("**/")
  val subtree = rest.endsWith("/**")
  val body = rest.removeSuffix("/**")
  if (body.isEmpty() || body.any { it in "?[]{}\\" } ||
    body.split('/').any { it.isEmpty() || it.count { c -> c == '*' } > 1 }) {
    null
  } else {
    val prefix = if (recursive) "(?:.*/)?" else ""
    val suffix = if (subtree) "/.*" else ""
    val expression = body.split('*').joinToString("[^/]*") { Regex.escape(it) }
    PreviewRule(Regex(prefix + expression + suffix, RegexOption.IGNORE_CASE))
  }
}

fun inspectCatalogTargets(
  context: Context,
  rootUri: String,
  anchorSafPath: String,
  profile: CatalogProfile,
  targets: List<CatalogTarget>
): Map<String, CatalogSafInspection> {
  val cleanAnchor = anchorSafPath.trim('/')
  val result = LinkedHashMap<String, CatalogSafInspection>()
  val documents = Documents(context.contentResolver, Uri.parse(rootUri))
  try {
    documents.verifyAccess()
  } catch (e: Exception) {
    for (t in targets) {
      result[t.key] = CatalogSafInspection(
        fullSafPath = joinCatalogPath(cleanAnchor, t.relativePath), exists = false, kindMatches = false,
        matchedFiles = 0, matchedBytes = 0L, missingMarkers = emptyList(), scanTruncated = false,
        error = "無法存取已授權的遊戲庫，請確認 SAF 授權仍有效（${e.message ?: "請重新授權"}）"
      )
    }
    return result
  }

  val anchorNode = runCatching { documents.resolve(cleanAnchor) }.getOrNull()
  if (anchorNode == null || !anchorNode.directory) {
    for (t in targets) {
      result[t.key] = CatalogSafInspection(
        fullSafPath = joinCatalogPath(cleanAnchor, t.relativePath), exists = false, kindMatches = false,
        matchedFiles = 0, matchedBytes = 0L, missingMarkers = emptyList(), scanTruncated = false,
        error = if (cleanAnchor.isEmpty()) null else "錨點目錄「$cleanAnchor」在遊戲庫內不存在或不是資料夾，請重新選擇"
      )
    }
    return result
  }

  val missingMarkers = profile.markers.filter { marker ->
    runCatching { documents.resolve(joinCatalogPath(cleanAnchor, marker)) }.isFailure
  }

  for (t in targets) {
    val fullPath = joinCatalogPath(cleanAnchor, t.relativePath)
    if (fullPath.isEmpty()) {
      result[t.key] = CatalogSafInspection(
        fullSafPath = fullPath, exists = false, kindMatches = false,
        matchedFiles = 0, matchedBytes = 0L, missingMarkers = missingMarkers, scanTruncated = false,
        error = "不可直接綁定整個遊戲庫根目錄，請指定其中的遊戲或存檔子目錄"
      )
      continue
    }
    val node = runCatching { documents.resolve(fullPath) }.getOrNull()
    val kindMatches = node != null && node.directory == t.directory
    if (node == null || !kindMatches) {
      result[t.key] = CatalogSafInspection(
        fullSafPath = fullPath, exists = node != null, kindMatches = kindMatches,
        matchedFiles = 0, matchedBytes = 0L, missingMarkers = missingMarkers, scanTruncated = false
      )
      continue
    }
    if (!t.directory) {
      result[t.key] = CatalogSafInspection(
        fullSafPath = fullPath, exists = true, kindMatches = true,
        matchedFiles = 1, matchedBytes = node.size ?: 0L, missingMarkers = missingMarkers, scanTruncated = false
      )
      continue
    }

    val includes = previewRules(t.includePatterns)
    val excludes = previewRules(withSavehubExclude(t.excludePatterns))
    var matchedFiles = 0
    var matchedBytes = 0L
    var visited = 0
    var truncated = false
    val pending = ArrayDeque<Triple<String, String, Int>>()
    pending.add(Triple(node.id, "", 0))
    scan@ while (pending.isNotEmpty()) {
      val (dirId, relDir, depth) = pending.removeFirst()
      val children = runCatching { documents.children(dirId) }.getOrNull()
      if (children == null) {
        truncated = true
        break
      }
      for (child in children) {
        visited++
        if (visited > 5000 || matchedFiles >= 2000) {
          truncated = true
          break@scan
        }
        if (child.partial || child.virtual) {
          truncated = true
          continue
        }
        val rel = if (relDir.isEmpty()) child.name else "$relDir/${child.name}"
        val excluded = child.name.equals(".savehub", true) || excludes.any { it.regex.matches(rel) }
        if (excluded) continue
        if (child.directory) {
          if (depth < 16) pending.add(Triple(child.id, rel, depth + 1)) else truncated = true
        } else {
          val included = includes.isEmpty() || includes.any { it.regex.matches(rel) }
          if (included) {
            matchedFiles++
            matchedBytes += child.size ?: 0L
          }
        }
      }
    }
    result[t.key] = CatalogSafInspection(
      fullSafPath = fullPath, exists = true, kindMatches = true,
      matchedFiles = matchedFiles, matchedBytes = matchedBytes,
      missingMarkers = missingMarkers, scanTruncated = truncated
    )
  }
  return result
}

// ── 明確確認後的套用執行（絕不覆寫既有 key、絕不自動連結 linked=true、絕不自動刪除回滾） ──

private val applyTargetKeyRegex = Regex("[a-z0-9][a-z0-9_-]{0,63}")

private fun checkPatternListForApply(label: String, patterns: List<String>, allowEmpty: Boolean): String? {
  if (!allowEmpty && patterns.isEmpty()) return "$label 不可為空"
  if (patterns.size > 100) return "$label 最多 100 筆"
  for (p in patterns) {
    val runes = p.codePointCount(0, p.length)
    if (runes !in 1..256 || p.trim().isEmpty() || !isPortableCatalogGlob(p) ||
      p.startsWith("./") || p.split('/').any { it == ".." }) {
      return "$label 含有不支援的 glob「$p」"
    }
  }
  return null
}

fun executeCatalogApply(
  api: Api,
  library: Library,
  context: Context,
  rootUri: String,
  gameChoice: CatalogGameChoice,
  items: List<CatalogPlannedTarget>
): CatalogApplyResult {
  val outcomeByKey = LinkedHashMap<String, CatalogApplyOutcome>()
  val selected = items.filter { it.selected && !it.duplicate }
  for (d in items.filter { it.duplicate }) {
    outcomeByKey[d.key] = CatalogApplyOutcome.DuplicateSkipped(
      d.key, d.duplicateReason ?: "目標代號「${d.key}」已存在，未覆寫或修改"
    )
  }

  val (gameId, gameName, createdGame) = when (gameChoice) {
    is CatalogGameChoice.NewGame -> {
      val cleanName = gameChoice.name.trim()
      checkCatalogGameName(cleanName)?.let { error ->
        for (t in selected) outcomeByKey[t.key] = CatalogApplyOutcome.Failed(t.key, "validate", error)
        return finishApplyResult(library, null, cleanName, false, items, outcomeByKey, "遊戲名稱不符合規定")
      }
      val created = try {
        library.createGame(cleanName)
      } catch (ce: CancellationException) {
        throw ce
      } catch (e: Exception) {
        val msg = explainCatalogError(e)
        for (t in selected) outcomeByKey[t.key] = CatalogApplyOutcome.NotRun(t.key, "因建立遊戲失敗而未執行")
        return CatalogApplyResult(
          gameId = null, gameName = cleanName, createdGame = false,
          outcomes = items.mapNotNull { outcomeByKey[it.key] }, gameError = "建立新遊戲失敗：$msg"
        )
      }
      Triple(created.id, created.name, true)
    }
    is CatalogGameChoice.ExistingGame -> Triple(gameChoice.gameId, gameChoice.name, false)
  }

  val remoteTargets = try {
    // 選取後可能被其他裝置封存，以剛讀到的狀態為準。
    if (!createdGame) library.refreshGame(gameId).requireActive()
    fetchCatalogExistingTargets(api, gameId)
  } catch (ce: CancellationException) {
    throw ce
  } catch (e: Exception) {
    val msg = explainCatalogError(e)
    for (t in selected) outcomeByKey[t.key] = CatalogApplyOutcome.NotRun(t.key, "因套用前檢查未通過而未執行")
    return CatalogApplyResult(
      gameId = gameId, gameName = gameName, createdGame = createdGame,
      outcomes = items.mapNotNull { outcomeByKey[it.key] },
      gameError = "無法套用到遊戲「$gameName」：$msg（尚未建立任何目標）"
    )
  }

  // 與 Library.bind 相同：改綁前須先協調可能仍在重送的舊上傳請求，避免舊請求把新目標標成已連結。
  try {
    library.reconcilePendingUpload(gameId)
  } catch (ce: CancellationException) {
    throw ce
  } catch (e: Exception) {
    for (t in selected) {
      if (t.key !in outcomeByKey) outcomeByKey[t.key] = CatalogApplyOutcome.NotRun(t.key, "因未完成的上傳協調而暫停套用")
    }
    return finishApplyResult(
      library, gameId, gameName, createdGame, items, outcomeByKey,
      "此遊戲先前有未完成的上傳請求，協調未完成。尚未新增或修改任何同步目標：${explainCatalogError(e)}"
    )
  }

  val remoteByKey = remoteTargets.associateByTo(mutableMapOf()) { it.key }
  val root = Uri.parse(rootUri)
  val documents = Documents(context.contentResolver, root)
  val knownBindings = library.dao.bindings().filter { it.root == rootUri }.toMutableList()

  for (item in selected) {
    if (!applyTargetKeyRegex.matches(item.key)) {
      outcomeByKey[item.key] = CatalogApplyOutcome.Failed(item.key, "validate", "目標代號「${item.key}」格式錯誤")
      continue
    }
    val pathError = checkCatalogTargetPath(item.kind, item.relativePath)
      ?: checkCatalogRelativePath(item.fullSafPath, allowEmpty = false)
    if (pathError != null || item.fullSafPath.isEmpty()) {
      outcomeByKey[item.key] = CatalogApplyOutcome.Failed(
        item.key, "validate", pathError ?: "目標位置不可直接是遊戲庫根目錄"
      )
      continue
    }
    // 雙重保險：即使呼叫端傳入未補齊的清單，寫入前仍比照 Rust 補上預設排除 .savehub/**。
    val effectiveExcludes = withSavehubExclude(item.excludePatterns)
    val patternError = checkPatternListForApply("includePatterns", item.includePatterns, false)
      ?: checkPatternListForApply("excludePatterns", effectiveExcludes, true)
    if (patternError != null) {
      outcomeByKey[item.key] = CatalogApplyOutcome.Failed(item.key, "validate", patternError)
      continue
    }

    val existingRemote = remoteByKey[item.key]
    if (existingRemote != null) {
      outcomeByKey[item.key] = CatalogApplyOutcome.DuplicateSkipped(
        item.key, "目標代號「${item.key}」在遊戲上已存在，未覆寫其規則或位置"
      )
      continue
    }

    // 1. 建立伺服器同步目標
    val targetId: String = try {
      val body = JSONObject()
        .put("key", item.key)
        .put("kind", item.kind)
        .put("includePatterns", stringArray(item.includePatterns))
        .put("excludePatterns", stringArray(effectiveExcludes))
      val createdJson = api.json("POST", "/games/$gameId/sync-targets", body)
      val id = createdJson.optString("id", "")
      if (id.isEmpty()) throw IllegalStateException("伺服器未回傳新目標 ID")
      id
    } catch (ce: CancellationException) {
      throw ce
    } catch (e: Exception) {
      if (e is ApiError && e.status == 409 && e.code != "game_archived") {
        outcomeByKey[item.key] = CatalogApplyOutcome.DuplicateSkipped(
          item.key, "目標代號「${item.key}」已被建立，未覆寫既有目標（${e.message}）"
        )
      } else {
        outcomeByKey[item.key] = CatalogApplyOutcome.Failed(
          item.key, "create_target", explainCatalogError(e)
        )
      }
      continue
    }
    remoteByKey[item.key] = CatalogExistingTarget(targetId, item.key, item.directory)

    // 2. 再次明確寫入 include / exclude（與 Rust ConfirmedPlan::apply 一致）
    try {
      api.json(
        "PUT", "/sync-targets/$targetId",
        JSONObject()
          .put("includePatterns", stringArray(item.includePatterns))
          .put("excludePatterns", stringArray(effectiveExcludes))
      )
    } catch (ce: CancellationException) {
      throw ce
    } catch (e: Exception) {
      outcomeByKey[item.key] = CatalogApplyOutcome.Failed(
        item.key, "update_rules",
        explainCatalogError(e) + "。此目標已在伺服器建立，但未寫入規則也未綁定；為安全起見不會繼續綁定，請至遊戲頁檢查。",
        targetId = targetId
      )
      continue
    }

    // 3. 綁定 SAF 位置，永遠明確指定 linked=false，不觸發同步、不自動首次連結
    try {
      val hintPlaceholder = Target(
        id = targetId, gameId = gameId, key = item.key, directory = item.directory,
        includes = stringArray(item.includePatterns).toString(),
        excludes = stringArray(effectiveExcludes).toString(),
        hint = null
      )
      val binding = documents.binding(hintPlaceholder, item.fullSafPath)
      val overlap = knownBindings.any { other ->
        other.targetId != targetId && other.root == rootUri &&
          (binding.documentId == other.documentId || pathsOverlapIgnoringCase(item.fullSafPath, other.relativePath))
      }
      if (overlap) {
        throw IllegalStateException("此位置與本機其他已綁定的存檔目標重疊，為避免重複同步而未綁定")
      }
      api.json(
        "PUT", "/sync-targets/$targetId/binding",
        JSONObject().put("localPathHint", binding.hint).put("linked", false)
      )
      runCatching {
        library.dao.bind(binding)
        library.dao.saveTargets(listOf(hintPlaceholder.copy(hint = binding.hint)))
      }
      knownBindings.removeAll { it.targetId == targetId }
      knownBindings.add(binding)
      outcomeByKey[item.key] = CatalogApplyOutcome.Applied(item.key, targetId, item.fullSafPath)
    } catch (ce: CancellationException) {
      throw ce
    } catch (e: Exception) {
      outcomeByKey[item.key] = CatalogApplyOutcome.Failed(
        item.key, "bind_target",
        explainCatalogError(e) + "。伺服器上的目標與篩選規則已保留且未連結，本機未產生部分綁定（如需清理請至遊戲頁手動處理）。",
        targetId = targetId
      )
    }
  }

  return finishApplyResult(library, gameId, gameName, createdGame, items, outcomeByKey, null)
}

private fun finishApplyResult(
  library: Library,
  gameId: String?,
  gameName: String,
  createdGame: Boolean,
  items: List<CatalogPlannedTarget>,
  outcomeByKey: Map<String, CatalogApplyOutcome>,
  gameError: String?
): CatalogApplyResult {
  var refreshFailed = false
  try {
    library.refreshGames()
    if (gameId != null) library.refreshGame(gameId)
  } catch (ce: CancellationException) {
    throw ce
  } catch (_: Exception) {
    refreshFailed = true
  }
  return CatalogApplyResult(
    gameId = gameId, gameName = gameName, createdGame = createdGame,
    outcomes = items.mapNotNull { outcomeByKey[it.key] },
    gameError = gameError, cacheRefreshFailed = refreshFailed
  )
}
