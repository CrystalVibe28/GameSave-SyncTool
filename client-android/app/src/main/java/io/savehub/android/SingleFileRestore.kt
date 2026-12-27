package io.savehub.android

import org.json.JSONObject

data class FilePick(val snapshotId: String, val targetKey: String, val path: String)

data class SnapshotFile(
  val targetKey: String,
  val path: String,
  val blob: Blob,
  val modifiedAt: String? = null
) {
  val display: String get() = if (path == ".") targetKey else "$targetKey/$path"
}

data class HistoryFileList(
  val version: Version,
  val files: List<SnapshotFile>,
  val scan: Scan
)

internal fun parseSnapshotFiles(data: JSONObject, gameId: String): Pair<Version, List<SnapshotFile>> {
  val version = versionOf(data)
  val files = data.manifestFor(gameId, allowConflicted = true).flatMap { (key, items) ->
    items.map { item ->
      SnapshotFile(
        targetKey = key,
        path = item.getString("path"),
        blob = Blob(item.getString("hash"), item.getLong("size")),
        modifiedAt = if (item.isNull("modifiedAt")) null else item.optString("modifiedAt").takeIf { it.isNotEmpty() }
      )
    }
  }
  return version to files.sortedWith(compareBy({ it.targetKey }, { it.path }))
}

internal fun localPathConflict(localPaths: Collection<String>, restorePath: String): String? {
  val foldedRestore = fold(restorePath)
  for (path in localPaths) {
    val folded = fold(path)
    if (folded == foldedRestore) continue
    if (folded.startsWith("$foldedRestore/") || foldedRestore.startsWith("$folded/")) return path
  }
  return null
}

internal fun snapshotFileBlockReason(scan: Scan, file: SnapshotFile): String? {
  val part = scan.targets.singleOrNull { it.target.key == file.targetKey }
    ?: return "這台裝置沒有設定它的位置"
  if (!part.target.directory) {
    return if (file.path == ".") null else "單檔目標的路徑必須是根檔案"
  }
  return try {
    val rules = TargetRules(part.target)
    val parts = file.path.split('/')
    var prefix = ""
    for ((index, name) in parts.withIndex()) {
      prefix = childPath(prefix, name)
      portable(name, prefix)
      if (!rules.allows(prefix, index != parts.lastIndex)) return "它已被過濾規則排除"
    }
    localPathConflict(part.entries.map { it.path }, file.path)?.let { "需要移除「$it」才放得下這個檔案" }
  } catch (e: IllegalArgumentException) {
    e.message ?: "路徑無效"
  }
}

internal fun planSingleFileRestore(
  scan: Scan,
  version: Version,
  snapshotGameId: String,
  pick: FilePick,
  files: List<SnapshotFile>
): RestorePlan {
  fun refuse(why: String): Nothing = throw IllegalArgumentException("無法還原「${pick.path}」：$why")
  if (snapshotGameId != scan.game.id) refuse("這個版本不屬於這款遊戲")
  if (pick.snapshotId != version.id) refuse("預覽與所選版本不符")
  val remote = files.singleOrNull { it.targetKey == pick.targetKey && it.path == pick.path }
    ?: refuse("這個版本沒有這個檔案")
  snapshotFileBlockReason(scan, remote)?.let(::refuse)
  val part = scan.targets.single { it.target.key == pick.targetKey }
  val local = part.entries.find { fold(it.path) == fold(pick.path) }
  val writePath = local?.path ?: pick.path
  val old = local?.let { Blob(it.hash, it.size) }
  val changes = if (old == remote.blob) emptyList() else listOf(
    Change(
      Location(part.binding.relativePath, part.binding.documentId, writePath),
      old,
      remote.blob,
      local?.documentId
    )
  )
  return RestorePlan(
    scan = scan,
    source = Source.HISTORY,
    version = version,
    selected = listOf(part),
    changes = changes,
    advanceBase = false,
    filePick = pick
  )
}
