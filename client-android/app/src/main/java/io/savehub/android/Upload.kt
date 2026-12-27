package io.savehub.android

import org.json.JSONArray
import org.json.JSONObject
import java.io.DataInputStream
import java.util.UUID

data class Scan(val game: Game, val targets: List<ScannedTarget>)

data class Review(
  val scan: Scan,
  val removed: List<String>,
  val changed: Int,
  val emptied: Set<String>,
  val latest: Version?,
  val previousBase: String?,
  val unlinked: Set<String>,
  val first: Set<String>,
  val remoteChanges: Set<String>,
  val downloadOnly: Boolean,
  val remoteRemoved: Map<String, List<String>> = emptyMap()
) {
  val willConflict get() = remoteChanges.isNotEmpty() && !downloadOnly
  val downloadKeys: Set<String> get() {
    val emptyFirst = first.intersect(emptied)
    return emptyFirst.ifEmpty { first.ifEmpty { remoteChanges } }
  }
  val downloadRemoved: List<String> get() =
    downloadKeys.flatMap { remoteRemoved[it].orEmpty() }.sorted()
}

class Upload(private val library: Library, private val api: Api, private val documents: Documents) {
  private companion object {
    const val MAX_UPLOAD_CONFLICT_RETRIES = 5
  }

  private val dao = library.dao

  fun scan(game: Game) = Scan(game, Scanner(documents).scan(dao.targets(game.id), dao.bindings()))

  private fun verify(scan: Scan): SyncConfig {
    val config = library.refreshConfig(scan.game.id)
    val bound = dao.targets(scan.game.id).filter { it.hint != null }
    check(config.game.configVersion == scan.game.configVersion && bound == scan.targets.map { it.target }) {
      "同步目標已變更，請重新掃描"
    }
    if (config.game.conflicts > 0 && Conflicts(library, api).hasOwnConflict(scan.game.id)) {
      throw ApiError(409, "conflict_open", "請先處理這台裝置的衝突")
    }
    return config
  }

  fun review(scan: Scan): Review {
    library.reconcilePendingUpload(scan.game.id)
    val (game, unlinked) = verify(scan)
    val upload = dao.upload(game.id)
    val base = upload?.base
    val linking = upload?.linkingIds?.split(',').orEmpty().toSet()
    val latest = game.latestId?.let { api.json("GET", "/games/${game.id}/latest") }
    check(latest?.getString("id") == game.latestId) { "版本已變更，請重新比對" }
    val remote = latest?.manifestFor(game.id).orEmpty()
    // 只有其他裝置推進了版本才讀舊清單。基準已被清除時，不能假定兩邊相同。
    val previous = if (base != null && latest != null && base != game.latestId) {
      try {
        val original = api.json("GET", "/snapshots/$base")
        check(original.getString("id") == base) { "同步基準版本不符" }
        original.manifestFor(game.id)
      } catch (e: ApiError) {
        if (e.code != "snapshot_not_found") throw e
        null
      }
    } else remote

    val first = mutableSetOf<String>()
    val remoteChanges = mutableSetOf<String>()
    val emptied = mutableSetOf<String>()
    val removed = mutableListOf<String>()
    val remoteRemoved = mutableMapOf<String, List<String>>()
    var changed = 0
    var localChanges = false
    for (part in scan.targets) {
      val key = part.target.key
      val ours = part.entries.associate { it.path to it.hash }
      // 上傳差異使用完整清單（含因新規則停止同步的路徑），三方比對則套用目前的篩選規則。
      val rows = remote[key].orEmpty()
      val raw = rows.associate { it.getString("path") to it.getString("hash") }
      val theirs = remoteFiles(part.target, rows).mapValues { it.value.hash }
      val localOnly = (ours.keys - theirs.keys).sorted().map { "$key/$it" }
      if (localOnly.isNotEmpty()) remoteRemoved[key] = localOnly
      if (ours == raw) continue
      changed += ours.count { (path, hash) -> raw[path] != hash }
      removed += (raw.keys - ours.keys).map { "$key/$it" }
      if (ours.isEmpty()) emptied += key
      if (raw.isNotEmpty() && (key in unlinked || base == null || part.target.id in linking)) {
        first += key
        continue
      }
      if (ours == theirs) continue
      if (key !in remote) {
        localChanges = true
        continue
      }
      val old = if (previous === remote) theirs else
        remoteFiles(part.target, previous?.get(key).orEmpty()).mapValues { it.value.hash }
      if (previous == null || old != ours) localChanges = true
      if (previous == null || old != theirs) remoteChanges += key
    }
    // 遠端缺少本機現有檔案（例如先前排除、現已重新納入同步規則的檔案）時，不強制僅下載，保留上傳選擇。
    val downloadWillRemove = remoteChanges.any { it in remoteRemoved }
    val downloadOnly = first.any { it in emptied } ||
      (first.isEmpty() && remoteChanges.isNotEmpty() && !localChanges && !downloadWillRemove)
    return Review(scan.copy(game = game), removed.sorted(), changed, emptied, latest?.let(::versionOf),
      base, unlinked, first, remoteChanges, downloadOnly, remoteRemoved)
  }

  fun submit(review: Review) {
    check(!review.downloadOnly) { "請先下載遠端存檔" }
    val expected = review.scan
    val (game, unlinked) = verify(expected)
    check(game.latestId == expected.game.latestId && unlinked == review.unlinked) {
      "遠端版本或連結狀態已變更，請重新比對"
    }
    val current = scan(game)
    check(current.targets == expected.targets) { "本機存檔已變更，請重新掃描" }

    val state = dao.upload(game.id) ?: UploadState(game.id)
    check(state.pendingSnapshot == null && state.pendingCreateDigest == null && state.base == review.previousBase) {
      "同步基準已變更，請重新比對"
    }
    // 首次選本機，或其他已連結目標的遠端內容沒變，才可採用已確認的最新版。
    // 任一舊目標有未同步進度就保留原基準，讓伺服器保存兩個版本。
    val base = if (review.willConflict) state.base else expected.game.latestId
    val body = JSONObject().put("configVersion", game.configVersion)
      .put("baseSnapshotId", base ?: JSONObject.NULL)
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
    val payload = body.toString()
    require(payload.toByteArray().size <= 16 * 1024 * 1024) { "存檔清單超過 16 MiB" }
    // PUT linked=true 和建立版本不是同一筆交易。斷線後仍要讓使用者重新確認這些目標。
    val linking = current.targets.filter { it.target.key in review.first }
    val linkingIds = linking.takeIf { it.isNotEmpty() }?.joinToString(",") { it.target.id }
    val prepared = state.copy(operation = operation, digest = digest, linkingIds = linkingIds)
    dao.saveUpload(prepared)
    if (linking.isNotEmpty()) library.link(linking)

    // 送出建立快照前先持久化完整請求（含 operationId），即使無變更回應遺失且其他裝置推進最新版，也能原樣重送。
    val createDigest = library.savePendingCreate(game.id, payload)
    dao.saveUpload(prepared.copy(pendingCreateDigest = createDigest))
    val created = try {
      api.json("POST", "/games/${game.id}/snapshots", body)
    } catch (e: ApiError) {
      if (library.isTerminalClientError(e)) {
        library.clearPendingCreateFile(game.id)
        val resetOp = e.code == "operation_id_reused"
        dao.saveUpload(prepared.copy(
          operation = if (resetOp) null else operation,
          digest = if (resetOp) null else digest,
          pendingCreateDigest = null
        ))
      }
      throw e
    }
    val snapshot = created.getString("snapshotId")
    library.clearPendingCreateFile(game.id)
    when (created.getString("status")) {
      "completed" -> Unit
      "pending" -> {
        dao.saveUpload(prepared.copy(pendingCreateDigest = null))
        val missing = created.getJSONArray("missingBlobHashes")
        val limit = created.getLong("maxUploadBytes").coerceAtMost(2L * 1024 * 1024)
        check(limit > 0)
        for (i in 0 until missing.length()) {
          val entry = checkNotNull(blobs[missing.getString(i)]) { "伺服器要求了清單以外的檔案" }
          transfer(entry, limit)
        }
        check(scan(game).targets == current.targets) { "上傳期間存檔已變更，請重新掃描" }
        // 送出 complete 前先持久化 snapshotId，即使回應遺失或中斷也能於下次比對前協調。
        dao.saveUpload(prepared.copy(pendingCreateDigest = null, pendingSnapshot = snapshot))
        val completed = try {
          api.json("POST", "/snapshots/$snapshot/complete")
        } catch (e: ApiError) {
          when (e.code) {
            "snapshot_conflict" -> dao.saveUpload(UploadState(
              gameId = game.id,
              base = state.base,
              pendingPublishSource = state.pendingPublishSource,
              pendingPublishExpected = state.pendingPublishExpected
            ))
            "snapshot_already_failed", "snapshot_not_found", "snapshot_blobs_missing" ->
              dao.saveUpload(UploadState(
                gameId = game.id,
                base = state.base,
                linkingIds = linkingIds,
                pendingPublishSource = state.pendingPublishSource,
                pendingPublishExpected = state.pendingPublishExpected
              ))
          }
          throw e
        }
        check(completed.getString("status") == "completed" && completed.getString("id") == snapshot)
      }
      "failed" -> {
        dao.saveUpload(UploadState(
          gameId = game.id,
          base = state.base,
          linkingIds = linkingIds,
          pendingPublishSource = state.pendingPublishSource,
          pendingPublishExpected = state.pendingPublishExpected
        ))
        error("上傳已逾時，請重新比較後再上傳")
      }
      "conflicted" -> {
        dao.saveUpload(UploadState(
          gameId = game.id,
          base = state.base,
          pendingPublishSource = state.pendingPublishSource,
          pendingPublishExpected = state.pendingPublishExpected
        ))
        throw ApiError(409, "snapshot_conflict", "兩個版本都已保存，請先處理同步衝突")
      }
      else -> error("無法辨識上傳狀態")
    }
    dao.saveUpload(UploadState(
      gameId = game.id,
      base = snapshot,
      pendingPublishSource = state.pendingPublishSource,
      pendingPublishExpected = state.pendingPublishExpected
    ))
  }

  private fun transfer(entry: Entry, limit: Long) {
    var conflicts = 0
    while (true) {
      var offset = api.offset(entry.hash, entry.size) ?: return
      check(offset == 0L || offset in 1 until entry.size) { "伺服器續傳位置異常" }
      try {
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
      } catch (e: ApiError) {
        val retryable = e.status == 409 &&
          (e.code == "upload_offset_mismatch" || e.code == "upload_in_progress")
        if (!retryable || ++conflicts > MAX_UPLOAD_CONFLICT_RETRIES) throw e
        if (e.code == "upload_in_progress") {
          try {
            Thread.sleep(minOf(500L * conflicts, 2_000L))
          } catch (interrupted: InterruptedException) {
            Thread.currentThread().interrupt()
            throw e
          }
        }
      }
    }
  }
}
