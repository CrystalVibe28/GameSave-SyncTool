package io.savehub.android

import org.json.JSONObject
import java.io.DataInputStream

/**
 * 使用者手動觸發的最新版缺檔補傳。Android 不排程自動補傳，也不在這裡重試迴圈。
 * 一律直接按 hash 補上 blob，不建立或 complete snapshot：多台裝置同時補傳不會假衝突，
 * 也不改動本機上傳狀態、同步基準或遠端 manifest。
 */
class MissingRepair(private val library: Library, private val api: Api, private val documents: Documents) {
  private companion object {
    // 伺服器 MAX_UPLOAD_BYTES 下限為 1 MiB；按 hash 直接補傳時不知道伺服器目前上限，使用下限值。
    const val BY_HASH_CHUNK = 1024L * 1024L
  }

  private val dao = library.dao

  fun repair(game: Game): String {
    library.requireWritable(game.id)
    check(dao.pending() == null) { "請先復原上次中斷的操作" }
    val freshGame = library.refreshConfig(game.id).game
    // 按 hash 補傳不屬於任何遊戲，伺服器無法代為拒絕，只能由這裡停止。
    freshGame.requireActive()
    check(library.historyWarning(game.id) == null) { "請先重新比對 NAS 版本歷史" }
    if (!freshGame.hasMissingBlobs) return "伺服器最新版目前已完整，不需要補傳。"
    if (freshGame.conflicts > 0 && Conflicts(library, api).hasOwnConflict(game.id)) {
      throw ApiError(409, "conflict_open", "請先處理這台裝置的衝突")
    }

    // Scanner 只掃已綁定且符合篩選規則的路徑，並核對本機 SAF binding、文件 id 與類型。
    val scanner = Scanner(documents, api.transfer.value)
    fun scan() = scanner.scan(dao.targets(game.id), dao.bindings())
    val scanned = awaitStableSave(scan(), api.transfer.value, scan = ::scan)
    // 身份與版本限制：只處理剛剛確認過旗標的那個最新版本；manifestFor 也驗證 gameId 與 completed 狀態。
    val latestData = api.json("GET", "/games/${game.id}/latest")
    check(latestData.getString("id") == freshGame.latestId) { "版本已變更，請重新操作" }
    val remote: Map<String, List<JSONObject>> = latestData.manifestFor(game.id)

    // 只挑路徑、hash、size 都與遠端清單相同且符合篩選規則的本機檔案；本機新進度與排除路徑都不會被上傳。
    val candidates = linkedMapOf<String, Entry>()
    for (part in scanned) {
      val localByPath = part.entries.associateBy { fold(it.path) }
      val coveredRemote = remoteFiles(part.target, remote[part.target.key].orEmpty())
      for ((path, blob) in coveredRemote) {
        val entry = localByPath[fold(path)]
        if (entry != null && entry.hash == blob.hash && entry.size == blob.size) {
          candidates.getOrPut(blob.hash) { entry }
        }
      }
    }

    // 按 hash 上傳時伺服器看不到遊戲 ID。每段送出前和回報結果前都必須重查。
    val expected = library.settings.getString("history:${game.id}", null)
    val expectedRescue = library.knownRescue(game.id)
    fun recheck(): Game {
      val data = api.json("GET", "/games/${game.id}")
      library.requireNotRescued(game.id, data)
      val trusted = library.checkHistory(game.id, data, api)
      val current = parseGame(data)
      current.requireActive()
      check(trusted && library.knownRescue(game.id) == expectedRescue &&
        library.settings.getString("history:${game.id}", null) == expected &&
        current.latestId == freshGame.latestId && current.configVersion == freshGame.configVersion) {
        "NAS 或版本設定已變更，請重新比對"
      }
      return current
    }

    api.transfer.value?.begin(candidates.values.sumOf { it.size })
    var inProgress = false
    for (entry in candidates.values) {
      try {
        val offset = api.offset(entry.hash, entry.size) ?: continue
        withStableUpload(library.gameDirectory(game.id), entry, api.transfer.value, documents::open) { copy ->
          transfer(entry, BY_HASH_CHUNK, copy, offset) { recheck() }
        }
      } catch (e: ApiError) {
        when (e.code) {
          // 其他裝置正在補同一個 blob；不當成失敗，最後統一重讀旗標
          "upload_in_progress" -> inProgress = true
          "blob_hash_mismatch" -> {
            library.refreshGame(game.id)
            return "本機存檔在補傳期間變更或與預期內容不符，已停止上傳。請關閉遊戲並重新掃描後再手動補傳。"
          }
          else -> throw e
        }
      }
    }

    val fresh = recheck()
    return when {
      !fresh.hasMissingBlobs ->
        "已按檔案內容補傳缺少的 blob，伺服器最新版已恢復完整。未建立新版本或改變同步基準，本機檔案未變更。"
      inProgress ->
        "其他裝置正在補傳部分缺少的檔案，目前伺服器仍顯示缺檔。本次未建立版本也不會自動重試，請稍後手動重新檢查。"
      else ->
        "已補傳本機有相同內容的部分，但伺服器最新版仍缺少其他檔案（可能位於未綁定或已移除的目標、已排除的路徑，或本機內容不同）。不會自動重試；請在持有完整檔案且已綁定路徑的裝置同步，或從備份還原。"
    }
  }

  private fun transfer(entry: Entry, limit: Long, copy: java.io.File, start: Long, beforePut: () -> Unit) {
    var offset = start
    check(offset == 0L || offset in 1 until entry.size) { "伺服器續傳位置異常" }
    DataInputStream(copy.inputStream()).use { stream ->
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
        if (api.putBlob(entry.hash, chunk, offset, entry.size, beforePut)) return
        offset += chunk.size
      } while (offset < entry.size)
    }
    error("伺服器未確認檔案上傳完成")
  }
}
