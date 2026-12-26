package io.savehub.android

import org.json.JSONArray
import org.json.JSONObject
import java.io.DataInputStream
import java.util.UUID

data class Scan(val game: Game, val targets: List<ScannedTarget>)
data class Review(val scan: Scan, val removed: List<String>, val changed: Int, val emptied: Set<String>)

class Upload(private val library: Library, private val api: Api, private val documents: Documents) {
  private val dao = library.dao

  fun scan(game: Game) = Scan(game, Scanner(documents).scan(dao.targets(game.id), dao.bindings()))

  private fun verify(scan: Scan): Game {
    val game = library.refreshGame(scan.game.id)
    val bound = dao.targets(game.id).filter { it.hint != null }
    check(game.configVersion == scan.game.configVersion && bound == scan.targets.map { it.target }) {
      "同步目標已變更，請重新掃描"
    }
    return game
  }

  fun review(scan: Scan): Review {
    val game = verify(scan)
    val remote = mutableMapOf<String, String>()
    val keys = scan.targets.map { it.target.key }.toSet()
    if (game.latestId != null) {
      val latest = api.json("GET", "/games/${game.id}/latest")
      check(latest.getString("id") == game.latestId) { "遠端版本已變更，請重新比較" }
      for (entry in latest.getJSONObject("manifest").getJSONArray("entries").objects()) {
        val key = entry.getString("targetKey")
        if (key in keys) remote["$key/${entry.getString("path")}"] = entry.getString("hash")
      }
    }
    var changed = 0
    for (part in scan.targets) {
      for (entry in part.entries) {
        if (remote.remove("${part.target.key}/${entry.path}") != entry.hash) changed++
      }
    }
    // 當遠端已前進，只有內容相同時才可直接接上新基準。
    val base = dao.upload(game.id)?.base
    check(game.latestId == null || game.latestId == base || (changed == 0 && remote.isEmpty())) {
      "遠端有不同的進度，已停止上傳。可選擇「下載最新版」比對並備份本機存檔。"
    }
    val removedKeys = remote.keys.map { it.substringBefore('/') }.toSet()
    val emptied = scan.targets.filter { it.entries.isEmpty() && it.target.key in removedKeys }
      .map { it.target.key }.toSet()
    return Review(scan.copy(game = game), remote.keys.sorted(), changed, emptied)
  }

  fun submit(review: Review) {
    val expected = review.scan
    val game = verify(expected)
    check(game.latestId == expected.game.latestId) { "遠端版本已變更，請重新比較" }
    val current = scan(game)
    check(current.targets == expected.targets) { "本機存檔已變更，請重新掃描" }

    val state = dao.upload(game.id) ?: UploadState(game.id)
    val body = JSONObject().put("configVersion", game.configVersion)
      .put("baseSnapshotId", state.base ?: JSONObject.NULL)
    val targets = JSONArray()
    val blobs = mutableMapOf<String, Entry>()
    for (part in current.targets) {
      val entries = JSONArray()
      for (entry in part.entries) {
        entries.put(JSONObject().put("path", entry.path).put("hash", entry.hash)
          .put("size", entry.size).put("modifiedAt", entry.modifiedAt))
        blobs[entry.hash] = entry
      }
      val target = JSONObject().put("key", part.target.key).put("entries", entries)
      if (part.target.key in review.emptied) target.put("confirmEmpty", true)
      targets.put(target)
    }
    body.put("targets", targets)
    // 一定要在送出前記下 operationId，重啟後只有完全相同的請求可以沿用。
    val digest = body.toString().sha256()
    val operation = state.operation?.takeIf { state.digest == digest } ?: UUID.randomUUID().toString()
    body.put("operationId", operation)
    require(body.toString().toByteArray().size <= 16 * 1024 * 1024) { "存檔清單超過 16 MiB" }
    dao.saveUpload(state.copy(operation = operation, digest = digest))

    val created = api.json("POST", "/games/${game.id}/snapshots", body)
    val snapshot = created.getString("snapshotId")
    when (created.getString("status")) {
      "completed" -> Unit
      "pending" -> {
        val missing = created.getJSONArray("missingBlobHashes")
        val limit = created.getLong("maxUploadBytes").coerceAtMost(2L * 1024 * 1024)
        check(limit > 0)
        for (i in 0 until missing.length()) {
          val entry = checkNotNull(blobs[missing.getString(i)]) { "伺服器要求了清單以外的檔案" }
          transfer(entry, limit)
        }
        check(scan(game).targets == current.targets) { "上傳期間存檔已變更，請重新掃描" }
        val completed = api.json("POST", "/snapshots/$snapshot/complete")
        check(completed.getString("status") == "completed" && completed.getString("id") == snapshot)
      }
      "failed" -> {
        dao.saveUpload(UploadState(game.id, state.base))
        error("上傳已逾時，請重新比較後再上傳")
      }
      "conflicted" -> {
        dao.saveUpload(UploadState(game.id, state.base))
        throw ApiError(409, "snapshot_conflict", "兩個版本都已保存，請先處理同步衝突")
      }
      else -> error("無法辨識上傳狀態")
    }
    dao.saveUpload(UploadState(game.id, snapshot))
  }

  private fun transfer(entry: Entry, limit: Long) {
    var offset = api.offset(entry.hash) ?: return
    check(offset == 0L || offset in 1 until entry.size) { "伺服器續傳位置異常" }
    DataInputStream(documents.open(entry.documentId)).use { stream ->
      var remaining = offset
      while (remaining > 0) {
        val skipped = stream.skip(remaining)
        if (skipped > 0) remaining -= skipped else {
          stream.readByte()
          remaining--
        }
      }
      do {
        val chunk = ByteArray(minOf(limit, entry.size - offset).toInt())
        stream.readFully(chunk)
        if (api.putBlob(entry.hash, chunk, offset, entry.size)) return
        offset += chunk.size
      } while (offset < entry.size)
    }
    error("伺服器未確認檔案上傳完成")
  }
}
