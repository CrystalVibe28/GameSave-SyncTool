package io.savehub.android

/** 投稿表單的純 Kotlin 草稿模型，不持有任何 Android View 或檔案物件。 */

data class CatalogSourceDraft(
  val url: String = "https://",
  val title: String = "",
  val kind: String = "community_reference",
  val verifiedAt: String = ""
)

data class CatalogTargetDraft(
  val key: String = "save",
  val kind: String = "directory",
  val relativePath: String = "",
  val includeText: String = "**/*",
  val excludeText: String = ""
)

data class CatalogProfileDraft(
  val id: String = "local-game-dir",
  val platforms: List<String> = listOf("windows"),
  val runtime: String = "native",
  val base: String = "game_root",
  val anchorPath: String = "",
  val markersText: String = "",
  val installDirNamesText: String = "",
  val note: String = "",
  val targets: List<CatalogTargetDraft> = listOf(CatalogTargetDraft())
)

data class CatalogDraftBuild(
  val game: CatalogGame,
  val errors: List<String>,
  val sizeBytes: Int
) {
  val valid: Boolean get() = errors.isEmpty()
}

data class CatalogGameDraft(
  val id: String = "",
  val name: String = "",
  val aliasesText: String = "",
  val engine: String = "",
  val kind: String = "game",
  val steamAppIdText: String = "",
  val sources: List<CatalogSourceDraft> = listOf(CatalogSourceDraft()),
  val profiles: List<CatalogProfileDraft> = listOf(CatalogProfileDraft())
) {
  fun build(): CatalogDraftBuild {
    val extraErrors = mutableListOf<String>()
    val steamAppId = steamAppIdText.trim().let { raw ->
      if (raw.isEmpty()) null else {
        val parsed = raw.toLongOrNull()
        if (parsed == null || parsed < 1 || parsed > 4294967295L) {
          extraErrors.add("steamAppId 必須是 1 到 4294967295 的正整數，或留空")
        }
        parsed?.takeIf { it in 1L..4294967295L }
      }
    }

    val game = CatalogGame(
      id = id.trim(),
      name = name,
      aliases = splitCommaList(aliasesText),
      engine = engine.trim().ifEmpty { null },
      kind = kind,
      steamAppId = steamAppId,
      sources = sources.map { s ->
        CatalogSource(s.url.trim(), s.title, s.kind, s.verifiedAt.trim())
      },
      profiles = profiles.map { p ->
        CatalogProfile(
          id = p.id.trim(),
          platforms = p.platforms,
          runtime = p.runtime.ifEmpty { "native" },
          base = p.base,
          anchorPath = p.anchorPath.trim(),
          markers = splitLineList(p.markersText),
          installDirNames = splitLineList(p.installDirNamesText),
          targets = p.targets.map { t ->
            CatalogTarget(
              key = t.key.trim(),
              kind = t.kind,
              relativePath = t.relativePath.trim(),
              includePatterns = splitLineList(t.includeText).ifEmpty { listOf("**/*") },
              excludePatterns = splitLineList(t.excludeText)
            )
          },
          note = p.note.trim().ifEmpty { null }
        )
      }
    ).normalized()

    val errors = (extraErrors + validateCatalogGame(game)).toMutableList()
    val json = game.toJson().toString()
    val size = json.toByteArray(Charsets.UTF_8).size
    if (size > MAX_CATALOG_SUBMISSION_BYTES) {
      errors.add("投稿 JSON 大小為 $size bytes，超過單筆投稿 256 KiB（${MAX_CATALOG_SUBMISSION_BYTES} bytes）上限")
    }
    return CatalogDraftBuild(game, errors.distinct(), size)
  }

  companion object {
    fun fromCatalogGame(game: CatalogGame): CatalogGameDraft = CatalogGameDraft(
      id = game.id,
      name = game.name,
      aliasesText = game.aliases.joinToString(", "),
      engine = game.engine.orEmpty(),
      kind = game.kind,
      steamAppIdText = game.steamAppId?.toString().orEmpty(),
      sources = game.sources.map { CatalogSourceDraft(it.url, it.title, it.kind, it.verifiedAt) },
      profiles = game.profiles.map { p ->
        CatalogProfileDraft(
          id = p.id,
          platforms = p.platforms,
          runtime = p.runtime,
          base = p.base,
          anchorPath = p.anchorPath,
          markersText = p.markers.joinToString("\n"),
          installDirNamesText = p.installDirNames.joinToString("\n"),
          note = p.note.orEmpty(),
          targets = p.targets.map { t ->
            CatalogTargetDraft(t.key, t.kind, t.relativePath, t.includePatterns.joinToString("\n"), t.excludePatterns.joinToString("\n"))
          }
        )
      }
    )
  }
}

fun splitCommaList(text: String): List<String> =
  text.split(',', '，', '\n', '\r').map { it.trim() }.filter { it.isNotEmpty() }

/** patterns 與 marker 可能含逗號，一律以「每行一筆」解析，不拆逗號。 */
fun splitLineList(text: String): List<String> =
  text.split('\n', '\r').map { it.trim() }.filter { it.isNotEmpty() }

fun suggestCatalogSlug(name: String): String {
  val sb = StringBuilder()
  var lastDash = true
  for (ch in name.lowercase()) {
    val ok = ch in 'a'..'z' || ch in '0'..'9'
    if (ok) {
      sb.append(ch)
      lastDash = false
    } else if (!lastDash) {
      sb.append('-')
      lastDash = true
    }
  }
  return sb.toString().trim('-').take(64).trimEnd('-')
}
