package io.savehub.android

import org.json.JSONObject
import java.io.File
import java.util.UUID

internal fun Library.historyWarning(id: String) = settings.getString("review-history:$id", null)

private fun JSONObject.completeMarker(): Boolean {
  val revision = opt("revision")
  if (revision !is Int && revision !is Long) return false
  val generation = optString("generation")
  return runCatching { UUID.fromString(generation).toString().equals(generation, ignoreCase = true) }.getOrDefault(false) &&
    if (isNull("latest")) optLong("revision", -1) == 0L else optLong("revision", -1) > 0L
}

// 封存期間也必須記住世代異常，解封後不得重送還原前的操作。
internal fun Library.requireActiveHistory(id: String, api: Api) {
  val fresh = api.json("GET", "/games/$id")
  val trusted = checkHistory(id, fresh, api)
  if (fresh.archived()) throw ApiError(409, "game_archived", "遊戲已封存，同步已暫停。請先解封再操作。")
  check(trusted) { "請先重新比對 NAS 版本並選版" }
}

// 清單輪詢與同步共用 SyncRuntime.operations。記住已核對世代的最高版號，
// 不從清單推進基準，也不為尚未核對舊基準的遊戲額外連線。
internal fun Library.observeHistory(id: String, data: JSONObject, api: Api) {
  if (settings.contains("history:$id") && historyWarning(id) == null) {
    checkHistory(id, data, api)
  }
}

internal fun Library.checkHistory(id: String, data: JSONObject, api: Api): Boolean {
  check(data.getString("id") == id)
  val latest = data.optJSONObject("latest")?.getString("id")
  val marker = JSONObject().put("generation", data.opt("serverGeneration") ?: JSONObject.NULL)
    .put("revision", data.opt("latestRevision") ?: JSONObject.NULL).put("latest", latest ?: JSONObject.NULL)
  val old = settings.getString("history:$id", null)?.let(::JSONObject)
  val state = dao.upload(id)
  val base = state?.base
  val verified = when {
    historyWarning(id) != null -> false
    !marker.completeMarker() || (base != null && latest == null) -> false
    old != null -> old.completeMarker() && old.getString("generation") == marker.getString("generation") &&
      (old.getLong("revision") < marker.getLong("revision") ||
        (old.getLong("revision") == marker.getLong("revision") && old.optString("latest") == marker.optString("latest")))
    base == null -> state?.pendingCreateDigest == null && state?.pendingSnapshot == null && state?.pendingPublishSource == null
    base == latest -> true
    else -> try {
      val origin = api.json("GET", "/snapshots/$base")
      origin.getString("id") == base && origin.getString("gameId") == id && origin.getString("status") == "completed"
    } catch (e: ApiError) {
      if (e.code != "snapshot_not_found") throw e
      false
    }
  }
  if (verified && old?.getLong("revision") == marker.getLong("revision")) return true
  val edit = settings.edit()
  if (verified) {
    edit.putString("history:$id", marker.toString()).remove("review-history:$id")
  } else {
    edit.putString("review-history:$id", marker.toString())
  }
  check(edit.commit()) { "無法保存伺服器歷史紀錄，已暫停同步" }
  // 即使儲存空間不足或原始請求已損毀，重新連線時仍須阻擋重送。
  if (!verified) archivePendingRequest(id, state)
  return verified
}

private fun Library.archivePendingRequest(id: String, state: UploadState?) {
  if (state == null || (!state.awaitingConfirm() && state.pendingPublishSource == null)) return
  val old = settings.getString("history:$id", null)?.let(::JSONObject)
  val dir = File(gameDirectory(id), "archived-requests")
  check(dir.isDirectory || dir.mkdirs()) { "無法保留原始請求，已暫停同步" }
  val request = state.pendingCreateDigest?.let { digest ->
    File(gameDirectory(id), "pending-create.json").readText().also { check(it.sha256() == digest) }
  }
  val record = JSONObject().put("history", old).put("base", state.base).put("operation", state.operation)
    .put("digest", state.digest).put("create", request).put("complete", state.pendingSnapshot)
    .put("publishSource", state.pendingPublishSource).put("publishExpected", state.pendingPublishExpected).toString()
  val to = File(dir, record.sha256() + ".json")
  if (!to.isFile || to.readText() != record) {
    val temp = File.createTempFile("request-", ".tmp", dir)
    try {
      temp.outputStream().use { it.write(record.toByteArray()); it.fd.sync() }
      check(temp.renameTo(to)) { "無法保存待確認請求" }
    } finally { temp.delete() }
  }
}

// 只有明確選版才解除原請求的待辦身分。原請求已另存，不繼承舊操作 ID。
internal fun Library.acceptHistory(id: String, seen: String) {
  check(historyWarning(id) == seen) { "遠端版本歷史已變更，請重新比對" }
  val marker = JSONObject(seen)
  val state = dao.upload(id)
  archivePendingRequest(id, state)
  if (state != null) dao.saveUpload(UploadState(id, base = state.base))
  if (marker.completeMarker()) {
    check(settings.edit().putString("history:$id", seen).remove("review-history:$id").commit())
  }
}

private fun ScannedTarget.bindingKey() =
  listOf(target.id, binding.root, binding.documentId).joinToString("\u0000").sha256()

private fun ScannedTarget.progress() = entries.associate { entry ->
  fold(entry.path).sha256() to "${entry.size}:${entry.hash}"
}

internal fun Library.hold(scan: Scan) {
  val targets = JSONObject()
  for (part in scan.targets) targets.put(part.bindingKey(), JSONObject(part.progress()))
  val record = JSONObject().put("config", scan.game.configVersion).put("targets", targets)
  check(settings.edit().putString("held:${scan.game.id}", record.toString()).commit()) { "無法記錄本機還原狀態" }
}

internal fun Library.needsRecoveryChoice(id: String) = settings.getBoolean("mixed:$id", false)

internal fun Library.releaseHold(id: String) {
  check(settings.edit().remove("held:$id").remove("mixed:$id").commit()) { "無法更新本機保護狀態" }
}

internal fun Library.held(scan: Scan): Boolean {
  if (needsRecoveryChoice(scan.game.id)) return true
  val record = settings.getString("held:${scan.game.id}", null)?.let(::JSONObject) ?: return false
  val targets = record.optJSONObject("targets") ?: return true
  val sameRules = record.getInt("config") == scan.game.configVersion
  // 只比較原本有記錄且仍綁定的位置。比對是唯讀的，短暫寫入不能永久解除保護。
  return scan.targets.all { part ->
    val before = targets.optJSONObject(part.bindingKey()) ?: return@all true
    val now = part.progress()
    if (sameRules) before.length() == now.size && now.all { (k, v) -> before.optString(k) == v }
    else now.none { (k, v) -> before.has(k) && before.getString(k) != v }
  }
}
