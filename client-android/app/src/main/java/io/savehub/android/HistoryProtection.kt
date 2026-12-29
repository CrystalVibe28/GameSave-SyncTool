package io.savehub.android

import org.json.JSONObject
import java.io.File
import java.util.UUID

internal fun Library.historyWarning(id: String) = settings.getString("review-history:$id", null)

private fun JSONObject.completeMarker(): Boolean {
  val generation = optString("generation")
  return runCatching { UUID.fromString(generation).toString().equals(generation, ignoreCase = true) }.getOrDefault(false) &&
    if (isNull("latest")) optLong("revision", -1) == 0L else optLong("revision", -1) > 0L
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
  val edit = settings.edit()
  if (verified) {
    edit.putString("history:$id", marker.toString()).remove("review-history:$id")
  } else {
    edit.putString("review-history:$id", marker.toString())
    if (state != null && (state.pendingSnapshot != null || state.pendingCreateDigest != null || state.pendingPublishSource != null)) {
      val dir = File(gameDirectory(id), "archived-requests")
      check(dir.isDirectory || dir.mkdirs()) { "無法保留原始請求，已暫停同步" }
      val request = state.pendingCreateDigest?.let { digest ->
        File(gameDirectory(id), "pending-create.json").readText().also { check(it.sha256() == digest) }
      }
      val record = JSONObject().put("history", old).put("base", base).put("operation", state.operation)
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
  }
  check(edit.commit()) { "無法保存伺服器歷史紀錄，已暫停同步" }
  return verified
}

// 只有明確選版才解除原請求的待辦身分。原請求已另存，不繼承舊操作 ID。
internal fun Library.acceptHistory(id: String, seen: String) {
  check(historyWarning(id) == seen) { "遠端版本歷史已變更，請重新比對" }
  val marker = JSONObject(seen)
  val state = dao.upload(id)
  if (state != null) dao.saveUpload(UploadState(id, base = state.base))
  if (marker.completeMarker()) {
    check(settings.edit().putString("history:$id", seen).remove("review-history:$id").commit())
  }
}

private fun List<ScannedTarget>.progress() = flatMap { part ->
  part.entries.map { entry ->
    (part.target.id + "\u0000" + fold(entry.path)).sha256() to "${entry.size}:${entry.hash}"
  }
}.toMap()

internal fun Library.hold(scan: Scan) {
  val record = JSONObject().put("config", scan.game.configVersion).put("files", JSONObject(scan.targets.progress()))
  check(settings.edit().putString("held:${scan.game.id}", record.toString()).commit()) { "無法記錄本機還原狀態" }
}

internal fun Library.held(scan: Scan): Boolean {
  val key = "held:${scan.game.id}"
  val record = settings.getString(key, null)?.let(::JSONObject) ?: return false
  val before = record.getJSONObject("files")
  val now = scan.targets.progress()
  val sameRules = record.getInt("config") == scan.game.configVersion
  // 放寬規則新增的檔案、縮小範圍造成的缺檔，都不能單獨解除還原保護。
  val changed = if (sameRules) before.length() != now.size || now.any { (k, v) -> before.optString(k) != v }
    else now.any { (k, v) -> before.has(k) && before.getString(k) != v }
  if (changed) check(settings.edit().remove(key).commit())
  return !changed
}
