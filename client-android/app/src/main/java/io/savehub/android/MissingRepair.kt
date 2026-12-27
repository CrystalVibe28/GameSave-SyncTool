package io.savehub.android

import org.json.JSONArray
import org.json.JSONObject
import java.io.DataInputStream
import java.util.UUID

/**
 * 使用者手動觸發的最新版缺檔補傳。Android 不排程自動補傳，也不在這裡重試迴圈。
 * 只使用已綁定且符合篩選規則的本機掃描結果；未綁定、已排除或本機內容不同的檔案不會被上傳或覆寫遠端清單。
 */
class MissingRepair(private val library: Library, private val api: Api, private val documents: Documents) {
  private companion object {
    // 伺服器 MAX_UPLOAD_BYTES 下限為 1 MiB；按 hash 直接補傳時不知道伺服器目前上限，使用下限值。
    const val BY_HASH_CHUNK = 1024L * 1024L
  }

  private val dao = library.dao

  fun repair(game: Game): String {
    check(dao.pending() == null) { "請先復原上次中斷的操作" }
    val config = library.refreshConfig(game.id)
    val freshGame = config.game
    if (!freshGame.hasMissingBlobs) return "伺服器最新版目前已完整，不需要補傳。"
    if (freshGame.conflicts > 0 && Conflicts(library, api).hasOwnConflict(game.id)) {
      throw ApiError(409, "conflict_open", "請先處理這台裝置的衝突")
    }

    val scanned = Scanner(documents).scan(dao.targets(game.id), dao.bindings())
    val latestData = api.json("GET", "/games/${game.id}/latest")
    check(latestData.getString("id") == freshGame.latestId) { "版本已變更，請重新操作" }
    val remote = latestData.manifestFor(game.id)

    // 與 server checkTargets 的相同判定一致：提交清單必須等於遠端完整清單，不能漏掉被本機規則排除的遠端檔案。
    val exact = scanned.all { part ->
      val rows = remote[part.target.key].orEmpty()
      val ours = part.entries.associate { it.path to it.hash }
      val theirs = rows.associate { it.getString("path") to it.getString("hash") }
      ours == theirs && part.entries.size == rows.size
    }
    return if (exact) repairExact(freshGame, scanned) else repairByHash(freshGame, scanned, remote)
  }

  private fun repairExact(game: Game, scanned: List<ScannedTarget>): String {
    val entries = JSONArray()
    for (part in scanned) {
      val list = JSONArray()
      for (entry in part.entries) {
        list.put(JSONObject().put("path", entry.path).put("hash", entry.hash)
          .put("size", entry.size).put("modifiedAt", entry.modifiedAt))
      }
      // 已確認本機與遠端完整清單相同，不會把非空遠端目標清空。
      entries.put(JSONObject().put("key", part.target.key).put("entries", list).put("confirmEmpty", false))
    }
    val body = JSONObject()
      .put("configVersion", game.configVersion)
      .put("baseSnapshotId", game.latestId ?: JSONObject.NULL)
      .put("targets", entries)
      .put("operationId", UUID.randomUUID().toString())
    require(body.toString().toByteArray().size <= 16 * 1024 * 1024) { "存檔清單超過 16 MiB" }

    val created = api.json("POST", "/games/${game.id}/snapshots", body)
    when (created.getString("status")) {
      // 200：缺檔只在未提交（未綁定）目標；這台裝置補不了，絕不可重試建立版本。
      "completed" -> {
        val fresh = library.refreshGame(game.id)
        return if (!fresh.hasMissingBlobs) "伺服器最新版已完整，無需補傳。"
        else UNREPAIRABLE_UNBOUND
      }
      "pending" -> Unit
      "failed" -> error("補傳版本已逾時，請重新比較後再操作")
      "conflicted" -> throw ApiError(409, "snapshot_conflict", "兩個版本都已保存，請先處理同步衝突")
      else -> error("無法辨識補傳狀態")
    }

    val snapshot = created.getString("snapshotId")
    val missing = created.getJSONArray("missingBlobHashes")
    val blobs = mutableMapOf<String, Entry>()
    for (part in scanned) for (entry in part.entries) blobs[entry.hash] = entry
    val limit = created.getLong("maxUploadBytes").coerceAtMost(2L * 1024 * 1024)
    check(limit > 0) { "伺服器上傳分段大小無效" }

    var unavailable = 0
    try {
      for (i in 0 until missing.length()) {
        val entry = blobs[missing.getString(i)]
        if (entry != null) transfer(entry, limit) else unavailable++
      }
      check(Scanner(documents).scan(dao.targets(game.id), dao.bindings()) == scanned) {
        "補傳期間存檔已變更，已放棄修復版本，請重新掃描"
      }
    } catch (e: Exception) {
      runCatching { api.json("POST", "/snapshots/$snapshot/fail") }
      throw e
    }

    if (unavailable > 0) {
      // 有缺檔本機提供不了時絕不 complete，避免把本機缺的項目變成新版本清單。
      runCatching { api.json("POST", "/snapshots/$snapshot/fail") }
      val fresh = library.refreshGame(game.id)
      return if (!fresh.hasMissingBlobs) "遺失的檔案已由其他裝置補齊，伺服器最新版已完整。"
      else "這台裝置找不到部分遺失檔案的相同本機內容，已放棄修復版本。請確認路徑綁定與篩選規則，或讓持有完整存檔的裝置同步。"
    }

    val completed = api.json("POST", "/snapshots/$snapshot/complete")
    check(completed.getString("status") == "completed" && completed.getString("id") == snapshot) {
      "伺服器未確認修復版本完成"
    }
    // 沒有未完成的一般上傳操作時，記下內容相同的新基準；本機檔案完全沒有改動。
    if (dao.upload(game.id)?.operation == null) dao.saveUpload(UploadState(game.id, snapshot))

    val fresh = library.refreshGame(game.id)
    return if (!fresh.hasMissingBlobs) "已補傳遺失的存檔內容並完成修復。本機檔案未變更。"
    else "已補上本機提交的缺檔，但其他未提交目標仍有遺失內容。請在持有完整存檔的裝置同步；不會自動重試。"
  }

  private fun repairByHash(game: Game, scanned: List<ScannedTarget>, remote: Map<String, List<JSONObject>>): String {
    // 遠端有本機篩選規則排除的檔案時，若建立並 complete 版本會把它們從最新版移除。
    // 改為直接按 hash 補上與遠端相同內容的 blob，不建立或完成任何 snapshot。
    val candidates = linkedMapOf<String, Entry>()
    for (part in scanned) {
      val localByPath = part.entries.associateBy { it.path }
      val coveredRemote = remoteFiles(part.target, remote[part.target.key].orEmpty())
      for ((path, blob) in coveredRemote) {
        val entry = localByPath[path]
        if (entry != null && entry.hash == blob.hash && entry.size == blob.size) {
          candidates.getOrPut(blob.hash) { entry }
        }
      }
    }
    for (entry in candidates.values) transfer(entry, BY_HASH_CHUNK)

    val fresh = library.refreshGame(game.id)
    return if (!fresh.hasMissingBlobs) {
      "已按檔案內容補傳缺少的 blob，伺服器最新版已恢復完整。未建立新版本，本機檔案與篩選外的項目都未變更。"
    } else {
      "已補傳本機有相同內容的部分，但伺服器最新版仍缺少其他檔案（可能位於未綁定或已排除的路徑，或本機內容不同）。不會自動重試；請在持有完整檔案且已綁定路徑的裝置同步。"
    }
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

private const val UNREPAIRABLE_UNBOUND =
  "遺失的檔案位於這台裝置未綁定或已從遊戲移除的目標，這台裝置無法補傳。請在持有這些檔案且已綁定路徑的裝置同步；不會自動重試。"
