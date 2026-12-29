package io.savehub.android

import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.InputStream
import java.time.Instant
import java.util.UUID

private fun Blob.toJson() = JSONObject().put("hash", hash).put("size", size)
private fun JSONObject.blob(key: String) = optJSONObject(key)?.let { Blob(it.getString("hash"), it.getLong("size")) }

private fun Change.toJson(documents: Documents) = JSONObject()
  .put("rootPath", location.rootPath).put("rootId", location.rootId).put("path", location.path)
  .put("originalMime", oldId?.takeIf { new == null }?.let { documents.stat(it).mime })
  .put("old", old?.toJson()).put("new", new?.toJson())

private fun parseChange(item: JSONObject): Change {
  val mime = if (item.has("originalMime")) item.getString("originalMime") else null
  val location = Location(item.getString("rootPath"), item.getString("rootId"), item.getString("path"), mime)
  return Change(location, item.blob("old"), item.blob("new"), null)
}

// 復原階段（writing 為負值）可能尚未截斷前次中斷的新檔，或已寫入部分舊檔，兩者前綴皆須辨識；
// 若檔案遭外部修改或非預期刪除，則不得自動覆蓋。
internal fun canRecoverChange(
  actual: Blob?,
  old: Blob?,
  new: Blob?,
  writing: Int,
  slot: Int,
  matchesNewPrefix: () -> Boolean,
  matchesOldPrefix: () -> Boolean
): Boolean {
  if (actual == old) return false
  if (actual == new) return true
  if (actual == null) return false
  return when (writing) {
    slot -> matchesNewPrefix()
    -slot -> matchesOldPrefix() || matchesNewPrefix()
    else -> false
  }
}

class Backups(private val library: Library, private val documents: Documents, private val gameId: String) {
  private val dao = library.dao
  private val gameDir = library.gameDirectory(gameId)
  private val copies = File(gameDir, "backups")
  val stage = File(gameDir, "stage")

  private fun read(id: String, digest: String): JSONObject {
    val text = File(File(copies, id), "manifest.json").readText()
    check(text.sha256() == digest) { "本機備份清單已損毀" }
    return JSONObject(text).also {
      check(it.getString("id") == id && it.getString("gameId") == gameId)
    }
  }

  fun manifest(backup: Backup) = read(backup.id, backup.digest)

  fun prepareStage(needed: Set<Blob>) {
    check(dao.pending() == null) { "請先復原中斷的操作" }
    check(stage.isDirectory || stage.mkdirs()) { "無法建立下載暫存目錄" }
    val hashes = needed.map { it.hash }.toSet()
    stage.listFiles()?.filterNot { it.name in hashes }?.forEach { it.delete() }
    // 索引遺失時，未登記的備份也可能是唯一副本。暫存清理不能碰 backups。
  }

  private fun copy(source: InputStream, file: File, size: Long, checkCancel: () -> Unit) = source.use { input ->
    file.outputStream().use { output ->
      input.copyExactly(output, size) { checkCancel() }
      output.fd.sync()
    }
  }

  fun stageBackup(backup: Backup, blob: Blob, checkCancel: () -> Unit = {}) {
    val source = File(File(copies, backup.id), blob.hash)
    check(blob.matches(source) { checkCancel() }) { "本機備份驗證失敗" }
    val staged = File(stage, blob.hash)
    copy(source.inputStream(), staged, blob.size, checkCancel)
    check(blob.matches(staged) { checkCancel() }) { "暫存檔驗證失敗" }
  }

  private fun save(plan: RestorePlan, dir: File, checkCancel: () -> Unit): Backup {
    check(dir.mkdirs()) { "無法建立備份目錄" }
    val keys = JSONArray()
    val entries = JSONArray()
    val targetIds = JSONObject()
    var lastModified: Instant? = null
    for (part in plan.selected) {
      keys.put(part.target.key)
      targetIds.put(part.target.key, part.target.id)
      for (entry in part.entries) {
        val blob = Blob(entry.hash, entry.size)
        val file = File(dir, blob.hash)
        if (!file.exists()) {
          copy(documents.open(entry.documentId), file, blob.size, checkCancel)
          check(blob.matches(file) { checkCancel() }) { "「${entry.path}」備份驗證失敗，已停止還原" }
        }
        val time = Instant.parse(entry.modifiedAt)
        if (lastModified == null || time > lastModified) lastModified = time
        entries.put(blob.toJson().put("path", entry.path).put("targetKey", part.target.key)
          .put("modifiedAt", entry.modifiedAt))
      }
    }
    val created = System.currentTimeMillis()
    val text = JSONObject().put("id", dir.name).put("gameId", gameId)
      .put("deviceName", "本機備份").put("completedAt", Instant.ofEpochMilli(created).toString())
      .put("latestFileModifiedAt", lastModified?.toString()).put("status", "completed")
      .put("fileCount", entries.length()).put("targetKeys", keys).put("targetIds", targetIds)
      .put("manifest", JSONObject().put("entries", entries))
      .put("changes", JSONArray(plan.changes.map { it.toJson(documents) })).toString()
    File(dir, "manifest.json").outputStream().use {
      it.write(text.toByteArray())
      it.fd.sync()
    }
    val backup = Backup(dir.name, gameId, created, entries.length(), text.sha256())
    manifest(backup)
    return backup
  }

  fun saveProgress(scan: Scan, verify: () -> Unit) {
    val fingerprint = scan.targets.flatMap { part ->
      // 空目標也表示當時沒有存檔，不可和未收錄該目標的備份視為同一份。
      val target = part.target.id + "\u0000" + part.target.key
      listOf(target) + part.entries.map { listOf(target, it.path, it.hash, it.size.toString()).joinToString("\u0000") }
    }.sorted().joinToString("\n").sha256()
    val key = "progress:$gameId"
    val previous = library.settings.getString(key, null)
    if (previous != null && previous.startsWith("$fingerprint:")) {
      val last = dao.backups(gameId).find { it.id == previous.substringAfter(':') }
      if (last != null && runCatching {
          manifest(last)
          scan.targets.all { part -> part.entries.all { e ->
            Blob(e.hash, e.size).matches(File(File(copies, last.id), e.hash))
          } }
        }.getOrDefault(false)) return
    }
    val dir = File(copies, UUID.randomUUID().toString())
    val bytes = scan.targets.flatMap { it.entries }.distinctBy { it.hash }.sumOf { it.size }
    check((copies.isDirectory || copies.mkdirs()) && bytes >= 0 && copies.usableSpace > bytes) {
      "本機空間不足，請先匯出或整理備份"
    }
    val version = Version(dir.name, "遊玩備份", Instant.now().toString(), null, 0)
    val plan = RestorePlan(scan, Source.BACKUP, version, scan.targets, emptyList(), false)
    val backup = try {
      save(plan, dir) {}.also { verify() }
    } catch (e: Exception) {
      dir.deleteRecursively()
      throw e
    }
    dao.saveBackup(backup)
    library.settings.edit().putString(key, "$fingerprint:${backup.id}").apply()
    // 遊玩期間只輪替已有副本的備份，保留預先下載的版本。
    if (dao.pending() == null) pruneBackups()
  }

  // checkCancel 只在備份期間呼叫。verify 通過後開始換檔，不再中斷。
  fun apply(plan: RestorePlan, latest: String?, checkCancel: () -> Unit = {}, verify: () -> Unit) {
    library.requireWritable(gameId, choosing = plan.source == Source.LATEST)
    if (plan.changes.isEmpty()) {
      verify()
      library.finishRestore(gameId, latest, null)
      return
    }
    val dir = File(copies, UUID.randomUUID().toString())
    val backup = try {
      val copy = save(plan, dir, checkCancel)
      verify()
      copy
    } catch (e: Exception) {
      dir.deleteRecursively()
      throw e
    }
    dao.begin(RestoreJob(gameId = gameId, backupId = backup.id, root = documents.root.toString(), digest = backup.digest))
    try {
      for ((index, change) in plan.changes.withIndex()) {
        // writing 的正值代表套用中，負值代表回復中，0 代表已驗證。
        documents.replace(change, stage) {
          check(dao.progress(backup.id, index + 1, index + 1) == 1)
        }
        check(dao.progress(backup.id, index + 1, 0) == 1)
      }
      val restored = verifyResult(plan)
      val partial = plan.selected.size < plan.scan.targets.size
      if (plan.source != Source.LATEST || (partial && library.settings.contains("held:$gameId"))) {
        library.hold(Scan(plan.scan.game, restored))
      }
      library.finishRestore(gameId, latest, backup)
    } catch (failure: Exception) {
      val pending = dao.pending()
      if (pending != null) {
        try {
          recover(pending, keepUnknown = false)
        } catch (recovery: Exception) {
          throw IllegalStateException("套用中斷，尚有檔案待復原。請關閉遊戲並確認原資料夾的權限。", recovery)
        }
      }
      throw failure
    }
    cleanup()
  }

  private fun verifyResult(plan: RestorePlan): List<ScannedTarget> {
    val expected = plan.scan.targets.associate { part ->
      part.binding.documentId to part.entries.associate { it.path to Blob(it.hash, it.size) }.toMutableMap()
    }
    for (change in plan.changes) {
      val files = expected.getValue(change.location.rootId)
      if (change.new == null) files.remove(change.location.path) else files[change.location.path] = change.new
    }
    val actual = Scanner(documents).scan(plan.scan.targets.map { it.target }, plan.scan.targets.map { it.binding })
    for (part in actual) {
      check(expected.getValue(part.binding.documentId) == part.entries.associate { it.path to Blob(it.hash, it.size) }) {
        "套用後的存檔清單與預期不符"
      }
    }
    return actual
  }

  // 僅回復已開始寫入的檔案。當機後其他程式產生的新內容不得被自動覆蓋。
  fun recover(job: RestoreJob, keepUnknown: Boolean): Int {
    check(job.gameId == gameId && job.root == documents.root.toString()) { "請重新授權原遊戲庫" }
    documents.verifyWrite()
    val data = read(job.backupId, job.digest)
    val dir = File(copies, job.backupId)
    val changes = data.getJSONArray("changes").objects().map(::parseChange)
    check(job.started in 0..changes.size)
    var preserved = 0
    for (index in job.started - 1 downTo 0) {
      val change = changes[index]
      val current = documents.locate(change.location)
      val actual = documents.content(current)
      if (actual != change.old) {
        val recoverable = canRecoverChange(
          actual = actual,
          old = change.old,
          new = change.new,
          writing = job.writing,
          slot = index + 1,
          matchesNewPrefix = { actual != null && partial(actual, change.new, stage) },
          matchesOldPrefix = { actual != null && partial(actual, change.old, dir) }
        )
        if (recoverable) {
          val rollback = Change(change.location, actual, change.old, current?.id)
          documents.replace(rollback, dir) {
            check(dao.progress(job.backupId, index + 1, -(index + 1)) == 1)
          }
        } else if (keepUnknown) {
          // 先記錄須選版，再推進復原進度。中途重啟或後續寫入不能解鎖混合內容。
          check(library.settings.edit().putBoolean("mixed:$gameId", true).commit())
          preserved++
        } else {
          error("「${change.location.display}」已被其他程式修改")
        }
      }
      check(dao.progress(job.backupId, index, 0) == 1)
    }
    val backup = Backup(job.backupId, gameId, Instant.parse(data.getString("completedAt")).toEpochMilli(),
      data.getInt("fileCount"), job.digest)
    // 遊戲可能在換檔中斷後改寫另一個檔案，甚至新增不在 changes 內的檔案。
    // 必須在結束 journal 前比對完整目標。撤銷後沒有原綁定時也不能假設內容完整。
    if (!matchesOriginal(backup)) {
      check(library.settings.edit().putBoolean("mixed:$gameId", true).commit()) { "無法保存復原狀態" }
    }
    if (keepUnknown || library.needsRecoveryChoice(gameId)) {
      library.finishRestore(gameId, null, backup)
      cleanup()
    } else {
      check(dao.end(job.backupId) == 1)
      dir.deleteRecursively()
      stage.deleteRecursively()
    }
    return preserved
  }

  private fun matchesOriginal(backup: Backup): Boolean = try {
    val original = OfflineBackups(library).read(backup)
    val targets = dao.targets(gameId).filter { original.targets[it.key] == it.id }
    val actual = Scanner(documents).scan(targets, dao.bindings())
    val entries = actual.flatMap { part ->
      part.entries.map { Triple(part.target.key, it.path, Blob(it.hash, it.size)) }
    }
    actual.size == original.targets.size && entries.size == original.files.size &&
      entries.toSet() == original.files.map { Triple(it.targetKey, it.path, it.blob) }.toSet()
  } catch (_: Exception) {
    false
  }

  // SAF 截斷後若中斷，檔案可能只是新內容或復原資料的前綴。
  private fun partial(actual: Blob, expected: Blob?, dir: File): Boolean {
    if (expected == null || actual.size >= expected.size) return false
    val file = File(dir, expected.hash)
    if (!expected.matches(file)) return false
    val digest = java.security.MessageDigest.getInstance("SHA-256")
    file.inputStream().use { input ->
      val buffer = ByteArray(64 * 1024)
      var left = actual.size
      while (left > 0) {
        val count = input.read(buffer, 0, minOf(left, buffer.size.toLong()).toInt())
        check(count > 0)
        digest.update(buffer, 0, count)
        left -= count
      }
    }
    return digest.digest().hex() == actual.hash
  }

  // 目標重建、改名或只剩部分檔案時，不能拿來證明另一份備份可復原。
  private fun OfflineBackup.contentKey() = targets to files.map { Triple(it.targetKey, it.path, it.blob) }.toSet()

  private fun cleanup() {
    if (dao.pending() != null) return
    stage.deleteRecursively()
    pruneBackups()
  }

  private fun pruneBackups() {
    val rows = dao.backups(gameId)
    val expired = backupsToPrune(rows, library.backupLimit).toSet()
    if (expired.isEmpty()) return
    val offline = OfflineBackups(library)
    fun readCopy(row: Backup) = try {
      offline.read(row).takeIf { it.files.size == row.files }
    } catch (_: Exception) { null }

    // 只用這一輪確定會保留的副本作證，避免兩份互相作證後一起消失。
    val kept = rows.filterNot { it in expired }.mapNotNull(::readCopy).groupBy { it.contentKey() }
    fun intact(copy: OfflineBackup): Boolean = try {
      val dir = File(copies, copy.id)
      copy.files.map { it.blob }.toSet().all { it.matches(File(dir, it.hash)) }
    } catch (_: Exception) { false }

    for (row in expired) {
      val old = readCopy(row) ?: continue
      val matches = kept[old.contentKey()] ?: continue
      // 只靠索引不能證明待清理的檔案仍與副本相同。
      if (!matches.any(::intact) || !intact(old)) continue
      val dir = File(copies, row.id)
      val names = old.files.map { it.blob.hash }.toSet() + "manifest.json"
      if (dir.listFiles()?.all { it.isFile && it.name in names } != true) continue
      if (dir.deleteRecursively()) dao.forgetBackup(row.id)
    }
  }
}
