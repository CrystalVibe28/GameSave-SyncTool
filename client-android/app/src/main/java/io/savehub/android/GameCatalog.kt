package io.savehub.android

import org.json.JSONArray
import org.json.JSONObject
import java.net.URI
import java.util.Locale

// 與 Rust savehub-core catalog 模組及 server/internal/server/catalog.go 對齊的常數。
const val CATALOG_SCHEMA_VERSION = 1
const val MAX_CATALOG_BUNDLE_BYTES = 4 * 1024 * 1024
const val MAX_CATALOG_SUBMISSION_BYTES = 256 * 1024
const val MAX_CATALOG_QUERY_CHARS = 128

val CATALOG_PLATFORMS = listOf("windows", "linux")
val CATALOG_RUNTIMES = listOf("native", "proton")
val CATALOG_LOCATION_BASES = listOf(
  "user_profile", "documents", "app_data", "local_app_data",
  "home", "xdg_data_home", "game_root", "proton_user"
)
val CATALOG_SOURCE_KINDS = listOf(
  "official_support", "official_wiki", "official_forum", "official_store",
  "runtime_source", "community_reference"
)
val CATALOG_SUBMISSION_STATUSES = listOf("pending", "approved", "rejected")

private val catalogSlugRegex = Regex("[a-z0-9][a-z0-9-]{0,63}")
private val catalogTargetKeyRegex = Regex("[a-z0-9][a-z0-9_-]{0,63}")
private val catalogDriveRegex = Regex("^[A-Za-z]:/")
private val catalogExecutableSuffixes = listOf(
  ".exe", ".bat", ".cmd", ".ps1", ".sh", ".bash", ".msi", ".dll", ".com", ".scr"
)
private val catalogSecretMarkers = listOf(
  "-----begin ", "password=", "passwd=", "pwd=", "token=", "secret=",
  "api_key=", "apikey=", "authorization:"
)

/** 與 Go strings.ToLower / Scanner.kt 的 fold 相同，逐碼點轉小寫，不受語境影響。 */
internal fun catalogFold(value: String): String = buildString {
  var i = 0
  while (i < value.length) {
    val code = value.codePointAt(i)
    appendCodePoint(Character.toLowerCase(code))
    i += Character.charCount(code)
  }
}

private fun Char.isUnicodeControl(): Boolean = code in 0x00..0x1F || code in 0x7F..0x9F

private fun String.runeCount(): Int = codePointCount(0, length)
private fun String.utf8Bytes(): Int = toByteArray(Charsets.UTF_8).size

private fun checkUnknownKeys(json: JSONObject, allowed: Set<String>, label: String, errors: MutableList<String>) {
  for (key in json.keys()) {
    if (key !in allowed) errors.add("$label 含有不支援的欄位「$key」")
  }
}

private fun readRequiredString(json: JSONObject, key: String, label: String, errors: MutableList<String>): String {
  if (!json.has(key) || json.isNull(key)) {
    errors.add("$label 缺少必填欄位 $key")
    return ""
  }
  val value = json.opt(key)
  if (value !is String) {
    errors.add("$label 的 $key 必須是字串")
    return ""
  }
  return value
}

private fun readOptionalString(json: JSONObject, key: String, label: String, errors: MutableList<String>): String? {
  if (!json.has(key) || json.isNull(key)) return null
  val value = json.opt(key)
  if (value !is String) {
    errors.add("$label 的 $key 必須是字串")
    return null
  }
  return value
}

private fun readStringList(
  json: JSONObject,
  key: String,
  label: String,
  errors: MutableList<String>,
  default: List<String>,
  required: Boolean = false
): List<String> {
  if (!json.has(key) || json.isNull(key)) {
    if (required) errors.add("$label 缺少必填欄位 $key")
    return default
  }
  val array = json.optJSONArray(key)
  if (array == null) {
    errors.add("$label 的 $key 必須是字串陣列")
    return default
  }
  val result = ArrayList<String>(array.length())
  for (i in 0 until array.length()) {
    val item = array.opt(i)
    if (item is String) result.add(item) else {
      errors.add("$label 的 $key 第 ${i + 1} 項必須是字串")
      result.add("")
    }
  }
  return result
}

private fun readWholeNumber(json: JSONObject, key: String, label: String, errors: MutableList<String>): Long? {
  if (!json.has(key) || json.isNull(key)) return null
  val value = json.opt(key)
  if (value !is Number) {
    errors.add("$label 的 $key 必須是整數")
    return null
  }
  val longValue = value.toLong()
  if (value.toDouble() != longValue.toDouble()) {
    errors.add("$label 的 $key 必須是整數")
    return null
  }
  return longValue
}

fun stringArray(values: List<String>) = JSONArray().also { array -> values.forEach { array.put(it) } }

data class CatalogSource(val url: String, val title: String, val kind: String, val verifiedAt: String) {
  fun toJson() = JSONObject()
    .put("url", url)
    .put("title", title)
    .put("kind", kind)
    .put("verifiedAt", verifiedAt)

  companion object {
    fun fromJson(json: JSONObject, label: String, errors: MutableList<String>): CatalogSource {
      checkUnknownKeys(json, setOf("url", "title", "kind", "verifiedAt"), label, errors)
      return CatalogSource(
        readRequiredString(json, "url", label, errors),
        readRequiredString(json, "title", label, errors),
        readRequiredString(json, "kind", label, errors),
        readRequiredString(json, "verifiedAt", label, errors)
      )
    }
  }
}

data class CatalogTarget(
  val key: String,
  val kind: String,
  val relativePath: String,
  val includePatterns: List<String>,
  val excludePatterns: List<String>
) {
  val directory: Boolean get() = kind == "directory"

  fun toJson() = JSONObject()
    .put("key", key)
    .put("kind", kind)
    .put("relativePath", relativePath)
    .put("includePatterns", stringArray(includePatterns))
    .put("excludePatterns", stringArray(excludePatterns))

  companion object {
    fun fromJson(json: JSONObject, label: String, errors: MutableList<String>): CatalogTarget {
      checkUnknownKeys(
        json, setOf("key", "kind", "relativePath", "includePatterns", "excludePatterns"), label, errors
      )
      return CatalogTarget(
        readRequiredString(json, "key", label, errors),
        readRequiredString(json, "kind", label, errors),
        readRequiredString(json, "relativePath", label, errors),
        readStringList(json, "includePatterns", label, errors, listOf("**/*")),
        readStringList(json, "excludePatterns", label, errors, emptyList())
      )
    }
  }
}

data class CatalogProfile(
  val id: String,
  val platforms: List<String>,
  val runtime: String,
  val base: String,
  val anchorPath: String,
  val markers: List<String>,
  val installDirNames: List<String>,
  val targets: List<CatalogTarget>,
  val note: String?
) {
  fun toJson(): JSONObject {
    val json = JSONObject()
      .put("id", id)
      .put("platforms", stringArray(platforms))
      .put("runtime", runtime)
      .put("base", base)
      .put("anchorPath", anchorPath)
      .put("markers", stringArray(markers))
      .put("installDirNames", stringArray(installDirNames))
      .put("targets", JSONArray().also { arr -> targets.forEach { arr.put(it.toJson()) } })
    if (note != null) json.put("note", note)
    return json
  }

  companion object {
    fun fromJson(json: JSONObject, label: String, errors: MutableList<String>): CatalogProfile {
      checkUnknownKeys(
        json,
        setOf("id", "platforms", "runtime", "base", "anchorPath", "markers", "installDirNames", "targets", "note"),
        label,
        errors
      )
      val runtimeRaw = if (!json.has("runtime") || json.isNull("runtime")) "native" else json.opt("runtime")
      val runtime = if (runtimeRaw is String) runtimeRaw.ifEmpty { "native" } else {
        errors.add("$label 的 runtime 必須是字串")
        "native"
      }
      val targetsArray = json.optJSONArray("targets")
      val targets = mutableListOf<CatalogTarget>()
      if (targetsArray == null) {
        errors.add("$label 缺少必填欄位 targets 或格式錯誤")
      } else {
        for (i in 0 until targetsArray.length()) {
          val item = targetsArray.opt(i)
          if (item is JSONObject) {
            targets.add(CatalogTarget.fromJson(item, "$label.targets[$i]", errors))
          } else {
            errors.add("$label.targets[$i] 必須是物件")
          }
        }
      }
      return CatalogProfile(
        id = readRequiredString(json, "id", label, errors),
        platforms = readStringList(json, "platforms", label, errors, emptyList(), required = true),
        runtime = runtime,
        base = readRequiredString(json, "base", label, errors),
        anchorPath = readOptionalString(json, "anchorPath", label, errors) ?: "",
        markers = readStringList(json, "markers", label, errors, emptyList()),
        installDirNames = readStringList(json, "installDirNames", label, errors, emptyList()),
        targets = targets,
        note = readOptionalString(json, "note", label, errors)
      )
    }
  }
}

data class CatalogGame(
  val id: String,
  val name: String,
  val aliases: List<String>,
  val engine: String?,
  val kind: String,
  val steamAppId: Long?,
  val sources: List<CatalogSource>,
  val profiles: List<CatalogProfile>
) {
  fun toJson(): JSONObject {
    val json = JSONObject()
      .put("id", id)
      .put("name", name)
      .put("aliases", stringArray(aliases))
      .put("kind", kind)
      .put("sources", JSONArray().also { arr -> sources.forEach { arr.put(it.toJson()) } })
      .put("profiles", JSONArray().also { arr -> profiles.forEach { arr.put(it.toJson()) } })
    if (engine != null) json.put("engine", engine)
    if (steamAppId != null) json.put("steamAppId", steamAppId)
    return json
  }

  /** 與 server validateCatalogGame 一樣先 trim 文字欄位，讓預覽 JSON 與實際送出的 JSON 完全一致。 */
  fun normalized() = copy(
    name = name.trim(),
    aliases = aliases.map { it.trim() },
    engine = engine?.trim(),
    profiles = profiles.map { it.copy(note = it.note?.trim()) }
  )

  fun toPrettyJson(): String = runCatching { normalized().toJson().toString(2) }.getOrDefault(toJson().toString())

  companion object {
    fun fromJson(json: JSONObject, label: String = "game", errors: MutableList<String>): CatalogGame {
      checkUnknownKeys(
        json,
        setOf("id", "name", "aliases", "engine", "kind", "steamAppId", "sources", "profiles"),
        label,
        errors
      )
      val sourcesArray = json.optJSONArray("sources")
      val sources = mutableListOf<CatalogSource>()
      if (sourcesArray == null) {
        errors.add("$label 缺少必填欄位 sources 或格式錯誤")
      } else {
        for (i in 0 until sourcesArray.length()) {
          val item = sourcesArray.opt(i)
          if (item is JSONObject) {
            sources.add(CatalogSource.fromJson(item, "$label.sources[$i]", errors))
          } else {
            errors.add("$label.sources[$i] 必須是物件")
          }
        }
      }
      val profilesArray = json.optJSONArray("profiles")
      val profiles = mutableListOf<CatalogProfile>()
      if (profilesArray == null) {
        errors.add("$label 缺少必填欄位 profiles 或格式錯誤")
      } else {
        for (i in 0 until profilesArray.length()) {
          val item = profilesArray.opt(i)
          if (item is JSONObject) {
            profiles.add(CatalogProfile.fromJson(item, "$label.profiles[$i]", errors))
          } else {
            errors.add("$label.profiles[$i] 必須是物件")
          }
        }
      }
      return CatalogGame(
        id = readRequiredString(json, "id", label, errors),
        name = readRequiredString(json, "name", label, errors),
        aliases = readStringList(json, "aliases", label, errors, emptyList()),
        engine = readOptionalString(json, "engine", label, errors),
        kind = readRequiredString(json, "kind", label, errors),
        steamAppId = readWholeNumber(json, "steamAppId", label, errors),
        sources = sources,
        profiles = profiles
      )
    }

    fun parseListResponse(json: JSONObject): List<CatalogGame> {
      val errors = mutableListOf<String>()
      val array = json.optJSONArray("entries")
      val games = mutableListOf<CatalogGame>()
      if (array != null) {
        for (i in 0 until array.length()) {
          val entry = array.optJSONObject(i) ?: continue
          val gameJson = entry.optJSONObject("game") ?: continue
          games.add(fromJson(gameJson, "entries[$i].game", errors))
        }
      }
      return games
    }
  }
}

data class CatalogBundle(val schemaVersion: Int, val revision: Long, val games: List<CatalogGame>) {
  fun toJson() = JSONObject()
    .put("schemaVersion", schemaVersion)
    .put("revision", revision)
    .put("games", JSONArray().also { arr -> games.forEach { arr.put(it.toJson()) } })

  companion object {
    fun fromJson(text: String): CatalogBundle {
      if (text.toByteArray(Charsets.UTF_8).size > MAX_CATALOG_BUNDLE_BYTES) {
        throw IllegalArgumentException("遊戲清單超過 4 MiB 大小上限")
      }
      val json = try {
        JSONObject(text)
      } catch (e: Exception) {
        throw IllegalArgumentException("遊戲清單不是有效的 JSON", e)
      }
      val errors = mutableListOf<String>()
      checkUnknownKeys(json, setOf("schemaVersion", "revision", "games"), "清單", errors)
      val schemaVersion = readWholeNumber(json, "schemaVersion", "清單", errors) ?: -1L
      val revision = readWholeNumber(json, "revision", "清單", errors) ?: 0L
      val gamesArray = json.optJSONArray("games")
      val games = mutableListOf<CatalogGame>()
      if (gamesArray == null) {
        errors.add("清單缺少必填欄位 games 或格式錯誤")
      } else {
        for (i in 0 until gamesArray.length()) {
          val item = gamesArray.opt(i)
          if (item is JSONObject) {
            games.add(CatalogGame.fromJson(item, "games[$i]", errors))
          } else {
            errors.add("games[$i] 必須是物件")
          }
        }
      }
      val bundle = CatalogBundle(schemaVersion.toInt(), revision, games)
      errors.addAll(validateCatalogBundle(bundle))
      if (errors.isNotEmpty()) {
        throw IllegalArgumentException(errors.take(10).joinToString("\n") + if (errors.size > 10) "\n（另有 ${errors.size - 10} 項錯誤）" else "")
      }
      return bundle
    }
  }
}

data class CatalogSubmission(
  val id: String,
  val game: CatalogGame,
  val status: String,
  val reviewNote: String,
  val catalogEntryId: String?,
  val createdAt: String,
  val reviewedAt: String?
) {
  companion object {
    fun fromJson(json: JSONObject): CatalogSubmission {
      val errors = mutableListOf<String>()
      val gameJson = json.optJSONObject("game")
      if (gameJson == null) throw IllegalArgumentException("投稿回應缺少 game 欄位")
      val game = CatalogGame.fromJson(gameJson, "submission.game", errors)
      val status = json.optString("status", "")
      val id = json.optString("id", "")
      if (errors.isNotEmpty() || id.isEmpty() || status !in CATALOG_SUBMISSION_STATUSES) {
        throw IllegalArgumentException("投稿回應格式不完整或狀態未知")
      }
      return CatalogSubmission(
        id = id,
        game = game,
        status = status,
        reviewNote = json.optString("reviewNote", ""),
        catalogEntryId = if (json.isNull("catalogEntryId") || !json.has("catalogEntryId")) null else json.optString("catalogEntryId", null),
        createdAt = json.optString("createdAt", ""),
        reviewedAt = if (json.isNull("reviewedAt") || !json.has("reviewedAt")) null else json.optString("reviewedAt", null)
      )
    }

    fun listFromJson(json: JSONObject): List<CatalogSubmission> {
      val array = json.optJSONArray("submissions") ?: return emptyList()
      val list = mutableListOf<CatalogSubmission>()
      for (i in 0 until array.length()) {
        array.optJSONObject(i)?.let { runCatching { fromJson(it) }.getOrNull()?.let(list::add) }
      }
      return list
    }
  }
}

// ── 驗證（對齊 Rust validate_* 與 server validateCatalogGame，只嚴不寬） ──

private fun validateSlug(value: String, label: String, errors: MutableList<String>) {
  if (value.utf8Bytes().size !in 1..64 || !catalogSlugRegex.matches(value)) {
    errors.add("$label「$value」格式錯誤：需為 1–64 字元的小寫英數字 slug，以英數字開頭，其餘僅含小寫英數字或 -")
  }
}

private fun validatePlainText(value: String, minRunes: Int, maxRunes: Int, label: String, errors: MutableList<String>) {
  val trimmedRunes = value.trim().runeCount()
  if (trimmedRunes < minRunes || value.runeCount() > maxRunes || value.any { it.isUnicodeControl() }) {
    errors.add("$label 長度或字元不符合要求（${minRunes}–${maxRunes} 字，去頭尾空白後不可為空，且不可含控制字元）")
  }
}

private fun validateMetadataText(value: String, maxRunes: Int, label: String, errors: MutableList<String>) {
  validatePlainText(value, 1, maxRunes, label, errors)
  val lower = value.lowercase(Locale.ROOT)
  when {
    '\\' in value || value.startsWith("/") || value.startsWith("~") ->
      errors.add("$label 不可為絕對路徑或含反斜線")
    catalogDriveRegex.containsMatchIn(value) ->
      errors.add("$label 不可為磁碟機路徑（如 C:/）")
    '`' in value || "\$(" in value ->
      errors.add("$label 不可包含反引號或 \$( 指令替換語法")
    else -> Unit
  }
  if (catalogSecretMarkers.any { it in lower }) {
    errors.add("$label 疑似包含密碼、token 或私鑰等憑證標記")
  }
}

private fun validateCatalogUrl(raw: String, label: String, errors: MutableList<String>) {
  if (!raw.startsWith("https://") || raw.utf8Bytes().size > 2048 || raw.runeCount() !in 9..2048 ||
    raw.any { it.isUnicodeControl() } || raw.any { it.isWhitespace() }) {
    errors.add("$label 必須是以 https:// 開頭、9–2048 字元且不含空白或控制字元的網址")
    return
  }
  val uri = runCatching { URI(raw) }.getOrNull()
  if (uri == null || uri.scheme != "https" || uri.host.isNullOrEmpty() || uri.rawUserInfo != null) {
    errors.add("$label 必須是有效的 https 網址，且不可包含帳號密碼（userinfo）")
  }
}

private fun validCatalogDate(value: String): Boolean {
  if (value.length != 10 || value[4] != '-' || value[7] != '-') return false
  for (i in 0 until 10) {
    if (i != 4 && i != 7 && value[i] !in '0'..'9') return false
  }
  val month = (value[5].digitToInt() * 10) + value[6].digitToInt()
  val day = (value[8].digitToInt() * 10) + value[9].digitToInt()
  return month in 1..12 && day in 1..31
}

/** 與 server checkCatalogRelPath 對齊；空字串代表基底本身，不可填 "."，並拒絕 ~、$、%。 */
fun checkCatalogRelativePath(path: String, allowEmpty: Boolean): String? {
  if (path.isEmpty()) return if (allowEmpty) null else "路徑不可為空"
  if (path.startsWith('/') || path.endsWith('/') || path.contains('\\') || path.utf8Bytes().size > 1024) {
    return "路徑「$path」必須是正規化相對路徑（不可為絕對路徑、不可含反斜線、開頭或結尾 /，且不可超過 1024 bytes）"
  }
  for (segment in path.split('/')) {
    when {
      segment.isEmpty() || segment == "." || segment == ".." ->
        return "路徑「$path」不可包含空片段、. 或 .."
      segment.utf8Bytes().size > 255 || segment.endsWith(' ') || segment.endsWith('.') || segment.any { it.isUnicodeControl() } ->
        return "路徑「$path」的片段過長（上限 255 bytes）、以空白或 . 結尾，或含控制字元"
      segment.any { it in "\\<>:\"|?*" } ->
        return "路徑「$path」含有無法跨平台使用的字元（\\ < > : \" | ? *）"
      catalogFold(segment) == ".savehub" ->
        return "路徑「$path」不可包含 .savehub 片段"
    }
  }
  if (path.startsWith('~') || '$' in path || '%' in path) {
    return "路徑「$path」不可使用家目錄 ~ 或環境變數字元 $、%"
  }
  return null
}

fun checkCatalogTargetPath(kind: String, relativePath: String): String? {
  checkCatalogRelativePath(relativePath, allowEmpty = kind == "directory")?.let { return it }
  if (kind == "file" && catalogExecutableSuffixes.any { relativePath.lowercase(Locale.ROOT).endsWith(it) }) {
    return "relativePath 指向腳本或可執行檔副檔名（$relativePath），不是存檔檔案目標"
  }
  return null
}

const val SAVEHUB_EXCLUDE_PATTERN = ".savehub/**"

private fun isSavehubExcludeAsciiCase(pattern: String): Boolean {
  if (pattern.length != SAVEHUB_EXCLUDE_PATTERN.length) return false
  for (i in SAVEHUB_EXCLUDE_PATTERN.indices) {
    val c = pattern[i]
    val lower = if (c in 'A'..'Z') (c.code + 32).toChar() else c
    if (lower != SAVEHUB_EXCLUDE_PATTERN[i]) return false
  }
  return true
}

/**
 * 與 Rust confirmation.rs 的 with_savehub_exclude 一致：
 * 保留原有排除規則順序；若沒有不分 ASCII 大小寫同值的 .savehub/** 則在結尾補上。
 * 只在套用為同步目標時補齊，不改變 Catalog JSON 本身的 excludePatterns 格式。
 */
fun withSavehubExclude(excludePatterns: List<String>): List<String> {
  if (excludePatterns.any(::isSavehubExcludeAsciiCase)) return excludePatterns
  return excludePatterns + SAVEHUB_EXCLUDE_PATTERN
}

/** 與 server portableGlob 相同的跨平台 glob 子集。 */
fun isPortableCatalogGlob(pattern: String): Boolean {
  val body = pattern.removePrefix("**/").removeSuffix("/**")
  if (body.any { it in "?[]{}\\" }) return false
  return body.split('/').all { seg -> seg.isNotEmpty() && seg.count { it == '*' } <= 1 }
}

private fun checkCatalogPatterns(field: String, list: List<String>, allowEmpty: Boolean, label: String, errors: MutableList<String>) {
  if (!allowEmpty && list.isEmpty()) {
    errors.add("$label $field 不可為空陣列；若要涵蓋全部請明確填 [\"**/*\"]")
    return
  }
  if (list.size > 100) {
    errors.add("$label $field 最多 100 筆")
  }
  for (p in list) {
    validatePlainText(p, 1, 256, "$label $field 的 pattern「$p」", errors)
    if (!isPortableCatalogGlob(p) || p.startsWith("./") || p.split('/').any { it == ".." }) {
      errors.add("$label $field 的規則「$p」不符合跨平台 glob 子集（每段最多一個 *、**/ 只能開頭、/** 只能結尾，不支援 ? [] {} \\ 與 ..）")
    }
  }
}

fun relativeCatalogPathsOverlap(a: String, b: String): Boolean {
  val left = a.split('/').filter { it.isNotEmpty() }.map(::catalogFold)
  val right = b.split('/').filter { it.isNotEmpty() }.map(::catalogFold)
  val common = minOf(left.size, right.size)
  return left.subList(0, common) == right.subList(0, common)
}

fun validateCatalogGame(rawGame: CatalogGame): List<String> {
  val game = rawGame.normalized()
  val errors = mutableListOf<String>()
  validateSlug(game.id, "清單 ID（slug）", errors)
  validateMetadataText(game.name, 128, "遊戲名稱 name", errors)
  if (game.kind !in setOf("game", "engine")) errors.add("kind 必須是 game（單一遊戲）或 engine（遊戲引擎）")
  if (game.aliases.size > 32) errors.add("別名 aliases 最多 32 筆")
  val seenNames = mutableSetOf(catalogFold(game.name))
  for (alias in game.aliases) {
    validateMetadataText(alias, 128, "別名 alias「$alias」", errors)
    val folded = catalogFold(alias)
    if (folded !in seenNames) {
      seenNames.add(folded)
    } else {
      errors.add("別名「$alias」與名稱或其他別名重複（不分大小寫）")
    }
  }
  game.engine?.let { validateMetadataText(it, 64, "引擎名稱 engine", errors) }
  if (game.steamAppId != null && game.steamAppId !in 1L..4294967295L) {
    errors.add("steamAppId 必須介於 1 到 4294967295（u32 正整數）")
  }

  if (game.sources.size !in 1..16) errors.add("公開來源 sources 必須有 1–16 筆")
  game.sources.forEachIndexed { i, s ->
    val label = "第 ${i + 1} 筆來源"
    validateCatalogUrl(s.url, "$label 網址", errors)
    validateMetadataText(s.title, 200, "$label 標題", errors)
    if (s.kind !in CATALOG_SOURCE_KINDS) errors.add("$label kind「${s.kind}」不支援")
    if (!validCatalogDate(s.verifiedAt)) errors.add("$label verifiedAt「${s.verifiedAt}」必須是有效的 YYYY-MM-DD（月 1–12、日 1–31）")
  }

  if (game.profiles.size !in 1..16) errors.add("profiles 必須有 1–16 個")
  val seenProfileIds = mutableSetOf<String>()
  game.profiles.forEach { p ->
    val label = "profile「${p.id}」"
    validateSlug(p.id, "$label 的 id", errors)
    if (!seenProfileIds.add(p.id)) errors.add("profiles.id「${p.id}」在同一遊戲內重複")
    if (p.platforms.isEmpty() || p.platforms.size > 2) errors.add("$label 的 platforms 須為 1–2 個平台")
    if (p.platforms.toSet().size != p.platforms.size) errors.add("$label 的 platforms 不可重複")
    for (pf in p.platforms) {
      if (pf !in CATALOG_PLATFORMS) {
        errors.add(if (pf == "android") "$label 的 platforms 不可填 android：清單平台只支援 windows 或 linux；Android 套用時改用 SAF 相對路徑"
          else "$label 的 platforms 包含不支援的值「$pf」（僅支援 windows、linux）")
      }
    }
    if (p.runtime !in CATALOG_RUNTIMES) errors.add("$label 的 runtime「${p.runtime}」不支援（僅 native、proton）")
    if (p.base !in CATALOG_LOCATION_BASES) errors.add("$label 的 base「${p.base}」不支援")
    if (p.runtime == "proton") {
      if (p.base != "proton_user" || p.platforms != listOf("linux") || game.steamAppId == null) {
        errors.add("$label 的 Proton profile 必須為 base=proton_user、platforms=[\"linux\"] 且遊戲填有 steamAppId")
      }
    } else if (p.runtime == "native" && p.base == "proton_user") {
      errors.add("$label 的 native runtime 不可使用 proton_user 基底")
    }
    if (p.base in listOf("user_profile", "documents", "app_data", "local_app_data") && "linux" in p.platforms) {
      errors.add("$label 的 Windows 基底 ${p.base} 不可搭配 linux 平台")
    }
    if (p.base in listOf("home", "xdg_data_home") && "windows" in p.platforms) {
      errors.add("$label 的 Linux 基底 ${p.base} 不可搭配 windows 平台")
    }
    checkCatalogRelativePath(p.anchorPath, allowEmpty = true)?.let { errors.add("$label 的 anchorPath：$it") }
    if (p.markers.size > 16) errors.add("$label 的 markers 最多 16 筆")
    for (m in p.markers) checkCatalogRelativePath(m, allowEmpty = false)?.let { errors.add("$label 的 marker「$m」：$it") }
    if (p.installDirNames.size > 8) errors.add("$label 的 installDirNames 最多 8 筆")
    for (name in p.installDirNames) {
      if (checkCatalogRelativePath(name, allowEmpty = false) != null || '/' in name || p.base != "game_root") {
        errors.add("$label 的 installDirNames 只能是單一安全資料夾名稱且 base 必須為 game_root（${name}）")
      }
    }
    p.note?.let { validateMetadataText(it, 512, "$label 的說明 note", errors) }

    if (p.targets.size !in 1..32) errors.add("$label 的 targets 必須有 1–32 筆")
    val seenKeys = mutableSetOf<String>()
    p.targets.forEach { t ->
      val tLabel = "$label 的目標「${t.key}」"
      if (t.key.utf8Bytes().size !in 1..64 || !catalogTargetKeyRegex.matches(t.key)) {
        errors.add("$tLabel key 格式錯誤（小寫英數字開頭，最多 64 字元，僅含小寫英數字、- 或 _）")
      }
      if (!seenKeys.add(t.key)) errors.add("$label 有重複的目標 key「${t.key}」")
      if (t.kind != "file" && t.kind != "directory") errors.add("$tLabel kind 必須是 file 或 directory")
      checkCatalogTargetPath(t.kind, t.relativePath)?.let { errors.add("$tLabel relativePath：$it") }
      checkCatalogPatterns("includePatterns", t.includePatterns, allowEmpty = false, label = tLabel, errors = errors)
      checkCatalogPatterns("excludePatterns", t.excludePatterns, allowEmpty = true, label = tLabel, errors = errors)
    }
    for (i in p.targets.indices) {
      for (j in i + 1 until p.targets.size) {
        if (relativeCatalogPathsOverlap(p.targets[i].relativePath, p.targets[j].relativePath)) {
          errors.add("$label 的目標 ${p.targets[i].key} 與 ${p.targets[j].key} 的 relativePath 互相重疊（含大小寫前綴關係）")
        }
      }
    }
  }
  return errors
}

fun validateCatalogBundle(bundle: CatalogBundle): List<String> {
  val errors = mutableListOf<String>()
  if (bundle.schemaVersion != CATALOG_SCHEMA_VERSION) {
    errors.add("不支援的清單 schemaVersion：${bundle.schemaVersion}（僅支援 $CATALOG_SCHEMA_VERSION）")
  }
  if (bundle.revision < 1) errors.add("清單 revision 必須大於或等於 1")
  if (bundle.games.isEmpty() || bundle.games.size > 10_000) errors.add("清單 games 數量必須介於 1 到 10000")
  val ids = mutableSetOf<String>()
  for (game in bundle.games) {
    if (!ids.add(game.id)) errors.add("清單包含重複的遊戲 id：${game.id}")
    errors.addAll(validateCatalogGame(game).map { "【${game.id}】$it" })
  }
  return errors
}

// ── 搜尋（對齊 Rust Catalog::search / search_rank） ──

fun searchCatalogGames(games: List<CatalogGame>, query: String): List<CatalogGame> {
  val q = catalogFold(query.trim())
  if (q.isEmpty()) return games
  val ranked = mutableListOf<Pair<Int, CatalogGame>>()
  for (game in games) {
    val name = catalogFold(game.name)
    val id = catalogFold(game.id)
    val aliases = game.aliases.map(::catalogFold)
    val rank = when {
      name == q || id == q || q in aliases -> 4
      name.startsWith(q) || id.startsWith(q) || aliases.any { it.startsWith(q) } -> 3
      q in name || q in id || aliases.any { it.contains(q) } -> 2
      game.engine != null && catalogFold(game.engine).contains(q) -> 1
      else -> 0
    }
    if (rank > 0) ranked.add(rank to game)
  }
  return ranked.sortedWith(compareByDescending<Pair<Int, CatalogGame>> { it.first }
    .thenBy { it.second.name }.thenBy { it.second.id }).map { it.second }
}

fun filterGamesByPlatform(games: List<CatalogGame>, platform: String?): List<CatalogGame> {
  if (platform == null || platform !in CATALOG_PLATFORMS) return games
  return games.filter { g -> g.profiles.any { platform in it.platforms } }
}

// ── 路徑組合與中文說明 ──

fun joinCatalogPath(parent: String, child: String): String {
  val left = parent.trim('/')
  val right = child.trim('/')
  return when {
    left.isEmpty() -> right
    right.isEmpty() -> left
    else -> "$left/$right"
  }
}

/** 將路徑片段解析成可安全呈現的字串；不觸碰檔案系統，也不產生絕對路徑。 */
fun displayRelativePath(path: String): String = if (path.isEmpty()) "（基底目錄本身）" else path

fun catalogBaseLabel(base: String): String = when (base) {
  "game_root" -> "遊戲根目錄（game_root）"
  "user_profile" -> "使用者設定檔目錄（user_profile）"
  "documents" -> "文件目錄（documents）"
  "app_data" -> "應用程式資料目錄（app_data / %APPDATA%）"
  "local_app_data" -> "本機應用程式資料目錄（local_app_data / %LOCALAPPDATA%）"
  "home" -> "Linux 家目錄（home）"
  "xdg_data_home" -> "Linux XDG 資料目錄（xdg_data_home）"
  "proton_user" -> "Proton prefix 使用者目錄（proton_user）"
  else -> base
}

fun catalogBaseMappingHint(base: String): String = when (base) {
  "game_root" -> "此基底代表遊戲安裝資料夾，可合理對應到已授權 SAF 遊戲庫內的遊戲目錄；請選擇實際的遊戲資料夾（Winlator 共享磁碟或 mtool 遊戲目錄）。"
  else -> "此基底在 Android 沒有固定對應位置，不會自動套用到遊戲庫根目錄或個人目錄。若你的 Winlator／mtool 環境把存檔放在已授權的共享資料夾，請手動在下方指定相對位置；否則建議不要套用此 profile。"
}

fun catalogPlatformsLabel(platforms: List<String>): String = platforms.joinToString("、") {
  when (it) {
    "windows" -> "Windows"
    "linux" -> "Linux"
    else -> it
  }
}

fun catalogRuntimeLabel(runtime: String): String = when (runtime) {
  "native" -> "原生執行環境（native）"
  "proton" -> "Steam Proton 相容層（proton）"
  else -> runtime
}

fun catalogSourceKindLabel(kind: String): String = when (kind) {
  "official_support" -> "官方技術支援"
  "official_wiki" -> "官方 Wiki"
  "official_forum" -> "官方論壇"
  "official_store" -> "官方商店頁"
  "runtime_source" -> "執行環境／原始碼"
  "community_reference" -> "社群參考資料"
  else -> kind
}

fun catalogKindLabel(kind: String): String = when (kind) {
  "engine" -> "遊戲引擎"
  "game" -> "單一遊戲"
  else -> kind
}

fun catalogStatusLabel(status: String): String = when (status) {
  "pending" -> "待審核（pending）"
  "approved" -> "已核准（approved）"
  "rejected" -> "已駁回（rejected）"
  else -> status
}

fun catalogPatternSummary(target: CatalogTarget): String {
  if (!target.directory) return "單一檔案目標：只同步指定的這個存檔檔案（不使用目錄 glob）。"
  val include = if (target.includePatterns == listOf("**/*")) {
    "所有檔案（**/*）"
  } else {
    target.includePatterns.joinToString("、", prefix = "「", postfix = "」")
  }
  val exclude = if (target.excludePatterns.isEmpty()) "" else
    "，並排除 ${target.excludePatterns.joinToString("、", prefix = "「", postfix = "」")}"
  return "包含 $include$exclude（不分大小寫比對；* 不跨子目錄，**/ 可跨多層）。系統一律略過 .savehub。"
}
