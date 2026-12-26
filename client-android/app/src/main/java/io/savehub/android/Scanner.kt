package io.savehub.android

import org.json.JSONArray
import java.security.MessageDigest
import java.time.Instant

data class Entry(val path: String, val hash: String, val size: Long, val modifiedAt: String, val documentId: String)
data class ScannedTarget(val target: Target, val binding: Binding, val entries: List<Entry>)

private val reserved = Regex("(?i)^(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])\\s*(\\.|$)")

private fun portable(name: String, path: String) {
  require(name.toByteArray().size <= 255 && !name.endsWith(' ') && !name.endsWith('.') &&
    name.none { it.isISOControl() || it in "\\<>:\"|?*" } && !reserved.containsMatchIn(name) &&
    path.codePointCount(0, path.length) <= 1024) { "無法跨平台使用的存檔路徑「$path」" }
}

// 只接受能與桌面端一致解讀的常用規則，遇到進階 glob 時整次中止。
private fun patterns(json: String): List<Regex> {
  val items = JSONArray(json)
  return List(items.length()) { i ->
    val pattern = items.getString(i)
    val recursive = pattern.startsWith("**/")
    val rest = pattern.removePrefix("**/")
    val subtree = rest.endsWith("/**")
    val body = rest.removeSuffix("/**")
    require(body.isNotEmpty() && body.none { it in "?[]{}\\" } &&
      body.split('/').all { part -> part.isNotEmpty() && part.count { it == '*' } <= 1 }) {
      "Android 尚不支援篩選規則「$pattern」，已停止掃描"
    }
    val prefix = if (recursive) "(?:.*/)?" else ""
    val suffix = if (subtree) "/.*" else ""
    val expression = body.split('*').joinToString("[^/]*") { Regex.escape(it) }
    Regex(prefix + expression + suffix, RegexOption.IGNORE_CASE)
  }
}

private const val CHANGED = "掃描期間存檔已變動，請關閉遊戲後重新掃描"

// 與 Go strings.ToLower 一樣逐碼點處理，不套用字串層級的語境規則。
private fun fold(name: String) = buildString {
  var i = 0
  while (i < name.length) {
    val code = name.codePointAt(i)
    appendCodePoint(Character.toLowerCase(code))
    i += Character.charCount(code)
  }
}

class Scanner(private val documents: Documents) {
  fun scan(targets: List<Target>, bindings: List<Binding>): List<ScannedTarget> {
    documents.verifyAccess()
    val bound = targets.filter { it.hint != null }
    require(bound.isNotEmpty()) { "請先指定至少一個同步目標" }
    var count = 0
    val seen = mutableSetOf<String>()
    return bound.map { target ->
      val binding = bindings.singleOrNull { it.targetId == target.id }
      check(binding != null && binding.root == documents.root.toString() && binding.hint == target.hint) {
        "請重新指定「${target.key}」在這台裝置的位置"
      }
      val root = documents.resolve(binding.relativePath)
      check(root.id == binding.documentId && root.directory == target.directory) {
        "「${target.key}」的位置或類型已改變，請重新指定"
      }
      val includes = if (root.directory) patterns(target.includes) else emptyList()
      val excludes = if (root.directory) patterns(target.excludes) else emptyList()
      val entries = mutableListOf<Entry>()
      val pending = ArrayDeque<Pair<Node, String>>()
      pending.add(root to if (root.directory) "" else ".")
      while (pending.isNotEmpty()) {
        val (node, path) = pending.removeLast()
        check(seen.add(node.id) && !node.partial) { "「${node.name}」重複出現或尚未完整下載" }
        if (!node.directory) {
          require(++count <= 20_000) { "一次上傳最多 20,000 個檔案" }
          entries += read(node, path)
          continue
        }
        val siblings = mutableSetOf<String>()
        for (child in documents.children(node.id)) {
          val relative = childPath(path, child.name)
          if (excludes.any { it.matches(relative) }) continue
          if (!child.directory && includes.isNotEmpty() && includes.none { it.matches(relative) }) continue
          portable(child.name, relative)
          require(siblings.add(fold(child.name))) { "同一目錄有只差大小寫的名稱「$relative」" }
          pending.add(child to relative)
        }
      }
      ScannedTarget(target, binding, entries.sortedBy { it.path })
    }
  }

  private fun read(node: Node, path: String): Entry {
    val digest = MessageDigest.getInstance("SHA-256")
    var size = 0L
    documents.open(node.id).use { stream ->
      val buffer = ByteArray(64 * 1024)
      while (true) {
        val read = stream.read(buffer)
        if (read == -1) break
        check(read > 0) { "讀取「$path」失敗" }
        size += read
        digest.update(buffer, 0, read)
      }
    }
    check((node.size == null || node.size == size) && node == documents.stat(node.id)) { CHANGED }
    val time = Instant.ofEpochMilli(maxOf(315_532_800_000L, node.modified ?: 0L))
    return Entry(path, digest.digest().hex(), size, time.toString(), node.id)
  }
}
