package io.savehub.android

import org.json.JSONObject
import java.time.Instant
import java.time.OffsetDateTime

enum class Source { LATEST, HISTORY, BACKUP }

data class Version(
  val id: String,
  val device: String,
  val time: String,
  val savedAt: String?,
  val count: Int,
  val status: String = "completed",
  val pinned: Boolean = false,
  val purgeAt: String? = null,
  val note: String = "",
  val totalBytes: Long = 0
)

// 較舊 Android 的 Instant.parse 只接受 Z；伺服器時戳可能帶有其他時區。
fun instantOf(value: String): Instant = OffsetDateTime.parse(value).toInstant()

fun versionOf(data: JSONObject) = Version(
  id = data.getString("id"),
  device = data.getString("deviceName"),
  time = if (data.isNull("completedAt")) data.getString("createdAt") else data.getString("completedAt"),
  savedAt = if (data.isNull("latestFileModifiedAt")) null else data.getString("latestFileModifiedAt"),
  count = data.getInt("fileCount"),
  status = data.optString("status", "completed"),
  pinned = data.optBoolean("pinned", false),
  purgeAt = if (data.isNull("purgeAt")) null else data.getString("purgeAt"),
  note = parseSnapshotNote(data),
  totalBytes = data.optLong("totalBytes")
)

data class Location(val rootPath: String, val rootId: String, val path: String, val originalMime: String? = null) {
  val display: String get() = if (path == ".") rootPath else childPath(rootPath, path)
}

data class Change(val location: Location, val old: Blob?, val new: Blob?, val oldId: String?)

data class RestorePlan(
  val scan: Scan,
  val source: Source,
  val version: Version,
  val selected: List<ScannedTarget>,
  val changes: List<Change>,
  val advanceBase: Boolean,
  val filePick: FilePick? = null,
  val historyWarning: String? = null,
  val rescueId: String? = null
)

internal fun remoteFiles(target: Target, items: List<JSONObject>) =
  manifestFiles(target.key, target.directory, items, TargetRules(target))

// 還原時套用目前的規則。核對備份時須保留完整清單，包括後來才排除的檔案。
internal fun manifestFiles(
  key: String, isDirectory: Boolean, items: List<JSONObject>, rules: TargetRules? = null
): Map<String, Blob> {
  val files = mutableMapOf<String, Blob>()
  val names = mutableMapOf<String, Pair<String, Boolean>>()
  for (item in items) {
    val path = item.getString("path")
    if (!isDirectory) {
      require(path == "." && items.size == 1) { "單檔目標「$key」的清單無效" }
    } else {
      require(path.codePointCount(0, path.length) in 1..1024) { "無效的存檔路徑" }
      val parts = path.split('/')
      var prefix = ""
      var allowed = true
      for ((index, name) in parts.withIndex()) {
        prefix = childPath(prefix, name)
        portable(name, prefix)
        val directory = index != parts.lastIndex
        val previous = names.put(fold(prefix), prefix to directory)
        require(previous == null || (directory && previous.first == prefix && previous.second)) {
          "版本內有重複、僅大小寫不同或類型衝突的路徑「$prefix」"
        }
        if (rules?.allows(prefix, directory) == false) allowed = false
      }
      if (!allowed) continue
    }
    files[path] = Blob(item.getString("hash"), item.getLong("size"))
  }
  return files
}

// 大小寫不同仍是同一個存檔。已有檔案和目錄沿用本機寫法，避免在 SAF 產生刪除再新增。
internal fun Map<String, Blob>.forLocalPaths(local: Collection<String>): Map<String, Blob> {
  val names = local.associateBy(::fold)
  val paths = alignDirectories(local + keys).drop(local.size)
  return entries.zip(paths).associate { (entry, path) -> (names[fold(path)] ?: path) to entry.value }
}

internal fun JSONObject.manifestFor(gameId: String, allowConflicted: Boolean = false): Map<String, List<JSONObject>> {
  val status = getString("status")
  require(getString("gameId") == gameId &&
    (status == "completed" || (allowConflicted && status == "conflicted"))) {
    "只能套用這款遊戲已完成或已保存的衝突版本"
  }
  val keys = getJSONArray("targetKeys")
  val covered = List(keys.length()) { keys.getString(it) }.toSet()
  val entries = getJSONObject("manifest").getJSONArray("entries").objects()
  require(entries.size == getInt("fileCount") && entries.all { it.getString("targetKey") in covered }) {
    "檔案清單不完整，已停止還原"
  }
  val byKey = entries.groupBy { it.getString("targetKey") }
  return covered.associateWith { byKey[it].orEmpty() }
}

fun planRestore(scan: Scan, source: Source, data: JSONObject, review: Review? = null): RestorePlan {
  val version = versionOf(data)
  val byKey = data.manifestFor(scan.game.id, allowConflicted = source == Source.HISTORY)
  val covered = byKey.keys
  val requested = review?.downloadKeys ?: covered
  require(covered.containsAll(requested)) { "最新版未包含所有選定目標，請重新比對" }
  val selected = scan.targets.filter { it.target.key in requested }
  require(selected.isNotEmpty()) { "此版本未包含這台裝置的任何同步目標" }
  val changes = mutableListOf<Change>()
  for (part in selected) {
    val local = part.entries.associateBy { it.path }
    val remote = remoteFiles(part.target, byKey[part.target.key].orEmpty()).forLocalPaths(local.keys)
    require(part.target.directory || remote.isNotEmpty()) {
      "版本要求刪除單檔目標「${part.target.key}」，為保留綁定已停止還原"
    }
    // 僅比較這台裝置已綁定、版本有收錄且符合現行規則的檔案。
    for (path in local.keys + remote.keys) {
      val entry = local[path]
      val old = entry?.let { Blob(it.hash, it.size) }
      val new = remote[path]
      if (old == new) continue
      val location = Location(part.binding.relativePath, part.binding.documentId, path)
      changes += Change(location, old, new, entry?.documentId)
    }
  }
  // 補綁時只採用選定目標，不能順帶認定其他目標的遠端變更也已套用。
  val advance = source == Source.LATEST &&
    (review == null || requested.containsAll(review.first + review.remoteChanges))
  return RestorePlan(scan, source, version, selected, changes.sortedBy { it.new == null }, advance)
}
