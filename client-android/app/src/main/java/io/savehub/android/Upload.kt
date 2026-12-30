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
  val remoteRemoved: Map<String, List<String>> = emptyMap(),
  val excluded: Map<String, List<JSONObject>> = emptyMap(),
  val changedPaths: List<String> = emptyList(),
  val configChanged: Boolean = false,
  val remoteNames: Map<String, Map<String, String>> = emptyMap(),
  val historyWarning: String? = null,
  val held: Boolean = false,
  val mixed: Boolean = false,
  val rescueId: String = ""
) {
  val willConflict get() = remoteChanges.isNotEmpty() && !downloadOnly && historyWarning == null

  // 首次選本機，或其他已連結目標的遠端內容沒變，才可採用已確認的最新版。
  // 任一舊目標有未同步進度就保留原基準，讓伺服器保存兩個版本；原基準已是最新版時伺服器會直接接受，因此改送 null。
  val uploadBase: String? get() {
    val latestId = scan.game.latestId
    return if (willConflict) previousBase.takeIf { it != latestId } else latestId
  }
  val downloadKeys: Set<String> get() {
    val emptyFirst = first.intersect(emptied)
    return emptyFirst.ifEmpty { first.ifEmpty { remoteChanges } }
  }
  val downloadRemoved: List<String> get() =
    downloadKeys.flatMap { remoteRemoved[it].orEmpty() }.sorted()
}

internal const val MAX_UPLOAD_CONFLICT_RETRIES = 5

// open 只供測試替換本機掃描結果。
open class Upload(private val library: Library, private val api: Api, private val documents: Documents) {

  private val dao = library.dao

  protected open fun pause(millis: Long) = Thread.sleep(millis)

  open fun scan(game: Game): Scan =
    Scan(game, Scanner(documents, api.transfer.value).scan(dao.targets(game.id), dao.bindings()))

  private fun verify(scan: Scan): SyncConfig {
    val config = library.refreshConfig(scan.game.id)
    config.game.requireActive()
    val bound = dao.targets(scan.game.id).filter { it.hint != null }
    check(config.game.configVersion == scan.game.configVersion && bound == scan.targets.map { it.target }) {
      "同步目標已變更，請重新掃描"
    }
    if (config.game.conflicts > 0 && Conflicts(library, api).hasOwnConflict(scan.game.id)) {
      throw ApiError(409, "conflict_open", "請先處理這台裝置的衝突")
    }
    return config
  }

  fun review(scan: Scan, settleConfig: Boolean = true): Review {
    library.reconcilePendingUpload(scan.game.id)
    val (game, unlinked) = verify(scan)
    val rescueId = library.knownRescue(game.id)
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
    val excluded = mutableMapOf<String, List<JSONObject>>()
    val changedPaths = mutableListOf<String>()
    val remoteNames = mutableMapOf<String, Map<String, String>>()
    var changed = 0
    var localChanges = false
    val configChanged = !isConfigSettled(library.confirmedConfigVersion(game.id), game.configVersion, base)
    for (part in scan.targets) {
      val key = part.target.key
      val ours = part.entries.associate { it.path to Blob(it.hash, it.size) }
      val rows = remote[key].orEmpty()
      val covered = remoteFiles(part.target, rows)
      val theirs = covered.forLocalPaths(ours.keys)
      // 遠端被規則排除的檔案不參與比較，上傳時原樣帶入，否則伺服器會當成刪除。
      excluded[key] = rows.filter { it.getString("path") !in covered }
      // 可比較的內容相同就會送出與遠端一致的清單；只剩被排除檔案的未連結目標也由伺服器直接連結。
      if (ours == theirs) {
        // 伺服器以完整路徑比對首次連結。沿用遠端拼字，避免同內容被當成不同版本。
        remoteNames[key] = covered.keys.associateBy(::fold)
        continue
      }
      val localOnly = (ours.keys - theirs.keys).sorted().map { "$key/$it" }
      if (localOnly.isNotEmpty()) remoteRemoved[key] = localOnly
      val diffs = ours.filter { (path, blob) -> theirs[path] != blob }.keys.sorted().map { "$key/$it" }
      changed += diffs.size
      changedPaths += diffs
      removed += (theirs.keys - ours.keys).map { "$key/$it" }
      if (ours.isEmpty()) emptied += key
      if (rows.isNotEmpty() && (key in unlinked || base == null || part.target.id in linking)) {
        first += key
        continue
      }
      if (key !in remote) {
        localChanges = true
        continue
      }
      val old = if (previous === remote) theirs else
        remoteFiles(part.target, previous?.get(key).orEmpty()).forLocalPaths(ours.keys)
      if (previous == null || old != ours) localChanges = true
      if (previous == null || old != theirs) remoteChanges += key
      // 設定版本未確認時，本機缺少或不同的遠端檔案可能從未同步過，不能當成已確認的更動去覆寫。
      // 首次連結與遠端沒有的目標已在前面處理；只新增遠端沒有的檔案不會覆寫任何內容。
      if (configChanged && theirs.any { (path, blob) -> ours[path] != blob }) remoteChanges += key
    }
    val history = library.historyWarning(game.id)
    val held = library.held(scan.copy(game = game))
    if (history != null && game.latestId != null) first += scan.targets.map { it.target.key }.filter { it in remote }
    val allSame = changed == 0 && removed.isEmpty()
    if (settleConfig && history == null && !held && !library.deferred(game.id) && (!configChanged || allSame)) library.confirmConfig(game.id, game.configVersion)
    // 只有遠端移除且基準清楚時仍走下載預覽，須列出刪檔並取得換檔確認。
    val downloadOnly = first.any { it in emptied } ||
      (first.isEmpty() && remoteChanges.isNotEmpty() && !localChanges && !configChanged)
    val result = Review(scan.copy(game = game), removed.sorted(), changed, emptied, latest?.let(::versionOf),
      base, unlinked, first, remoteChanges, downloadOnly, remoteRemoved, excluded, changedPaths.sorted(),
      configChanged, remoteNames, history, held, library.needsRecoveryChoice(game.id), rescueId)
    library.settings.edit().putLong("last-compared:${game.id}", System.currentTimeMillis()).apply()
    return result
  }

  // 背景同步必須傳入 settleConfig = false，只有使用者操作才能確認設定版本。
  fun submit(review: Review, settleConfig: Boolean = true) {
    check(!review.downloadOnly) { "請先下載遠端存檔" }
    val expected = review.scan
    library.requireWritable(expected.game.id, choosing = settleConfig)
    val (game, unlinked) = verify(expected)
    check(library.knownRescue(game.id) == review.rescueId) { "遠端遊戲已變更或曾被救回，請重新比對" }
    check(game.latestId == expected.game.latestId && unlinked == review.unlinked) {
      "遠端版本或連結狀態已變更，請重新比對"
    }
    val current = Scan(game, awaitStableSave(expected.targets, api.transfer.value, ::pause) {
      scan(game).targets.also { check(it == expected.targets) { "本機存檔已變更，請重新掃描" } }
    })
    check(current.targets == expected.targets) { "本機存檔已變更，請重新掃描" }
    // 掃描可能很久；取消後不可再連結、建立版本或送出 complete。
    api.transfer.value?.check()

    val currentGame = api.json("GET", "/games/${game.id}")
    library.requireNotRescued(game.id, currentGame)
    check(library.knownRescue(game.id) == review.rescueId) { "遠端遊戲已變更或曾被救回，請重新比對" }
    val verified = library.checkHistory(game.id, currentGame, api)
    check(parseGame(currentGame).let { it.latestId == game.latestId && it.configVersion == game.configVersion && !it.isArchived }) {
      "伺服器版本或設定已變更，請重新比對"
    }
    check(review.historyWarning == library.historyWarning(game.id)) { "NAS 版本歷史已變更，請重新比對" }
    if (!verified) check(settleConfig) { "無法確認 NAS 版本歷史，請手動比對並選版" }
    check(settleConfig || !library.held(current)) { "本機已還原，請先確認要發布的版本" }
    val recorded = dao.upload(game.id)
    val state = if (verified && recorded != null) recorded else UploadState(game.id, base = recorded?.base)
    check(state.pendingSnapshot == null && state.pendingCreateDigest == null && state.base == review.previousBase) {
      "同步基準已變更，請重新比對"
    }
    fun accepted() {
      review.historyWarning?.let { library.acceptHistory(game.id, it) }
      if (settleConfig) {
        library.confirmConfig(game.id, game.configVersion)
      }
      library.releaseHold(game.id)
      if (library.deferred(game.id)) library.setDeferred(game.id, false)
    }
    val body = JSONObject().put("configVersion", game.configVersion)
      .put("baseSnapshotId", review.uploadBase ?: JSONObject.NULL)
    val targets = JSONArray()
    val blobs = mutableMapOf<String, Entry>()
    for (part in current.targets) {
      val carried = review.excluded[part.target.key].orEmpty()
      val names = review.remoteNames[part.target.key].orEmpty()
      val paths = alignDirectories(part.entries.map { names[fold(it.path)] ?: it.path } +
        carried.map { it.getString("path") })
      val entries = JSONArray()
      for ((path, entry) in paths.zip(part.entries)) {
        entries.put(JSONObject().put("path", path).put("hash", entry.hash)
          .put("size", entry.size).put("modifiedAt", entry.modifiedAt))
        blobs[entry.hash] = entry
      }
      for ((path, item) in paths.drop(part.entries.size).zip(carried)) {
        entries.put(JSONObject().put("path", path).put("hash", item.getString("hash"))
          .put("size", item.getLong("size")).put("modifiedAt", item.getString("modifiedAt")))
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
    api.transfer.value?.check()
    if (linking.isNotEmpty()) {
      // 連結期間取消仍需重新確認目標，但尚未建立的新版本不能標成可續傳。
      dao.saveUpload(state.copy(linkingIds = linkingIds))
      library.link(linking)
      api.transfer.value?.check()
    }

    // 記錄待確認請求到送出之間不可再因取消退出，否則下次比對會把從未送出的請求當成回應遺失而重送。
    // 到真正成功或確定衝突才解除「稍後決定」，避免取消、失聯或中斷後失去暫停。
    // 送出前先保存完整請求。即使內容無變更而回應遺失，且其他裝置已推進最新版，也能原樣重送。
    val prepared = state.copy(operation = operation, digest = digest, linkingIds = linkingIds)
    val pending = prepared.copy(pendingCreateDigest = library.savePendingCreate(game.id, payload))
    dao.saveUpload(pending)
    val created = try {
      library.create(pending, body)
    } catch (e: ApiError) {
      if (e.code == "snapshot_conflict" && dao.upload(game.id)?.awaitingConfirm() != true && library.deferred(game.id)) {
        library.setDeferred(game.id, false)
      }
      throw e
    }
    when (created.getString("status")) {
      "completed" -> {
        accepted()
        return
      }
      "failed" -> error("上傳已逾時，請重新比較後再上傳")
      "conflicted" -> {
        if (library.deferred(game.id)) library.setDeferred(game.id, false)
        throw ApiError(409, "snapshot_conflict", "兩個版本都已保存，請先處理同步衝突")
      }
    }
    val hashes = created.getJSONArray("missingBlobHashes")
    val missingHashes = List(hashes.length()) { hashes.getString(it) }
    val missing = missingLocalUploads(missingHashes, blobs)
    if (missing == null) {
      abandonMissingRemoteBlobs(game.id, created.getString("snapshotId"))
      error("伺服器缺少這台裝置沒有的檔案，請讓持有這些檔案的裝置補傳")
    }
    val limit = created.getLong("maxUploadBytes").coerceAtMost(2L * 1024 * 1024)
    check(limit > 0)
    // 按 hash 上傳時伺服器看不到遊戲 ID，每段送出前和完成前都必須重查。
    fun recheck() {
      val data = api.json("GET", "/games/${game.id}")
      library.requireNotRescued(game.id, data)
      library.checkHistory(game.id, data, api)
      val fresh = parseGame(data)
      fresh.requireActive()
      check(library.knownRescue(game.id) == review.rescueId &&
        library.historyWarning(game.id) == review.historyWarning && fresh.configVersion == game.configVersion) {
        "NAS 或同步設定已變更，已停止上傳"
      }
    }
    api.transfer.value?.begin(missing.sumOf { it.size })
    for (entry in missing) {
      withStableUpload(library.gameDirectory(game.id), entry, api.transfer.value, documents::open) { copy ->
        transfer(entry, limit, copy, ::recheck)
      }
    }
    check(scan(game).targets == current.targets) { "上傳期間存檔已變更，請重新掃描" }
    recheck()
    // 取消時保留已建立版本的續傳資訊，不可讓下次比對代為送出 complete。
    api.transfer.value?.check()
    val ready = prepared.copy(pendingSnapshot = created.getString("snapshotId"))
    // 若成為衝突，使用者選擇採用本機後才能確認這次的設定。
    if (settleConfig) library.rememberSubmission(game.id, created.getString("snapshotId"), game.configVersion)
    dao.saveUpload(ready)
    try {
      library.complete(ready)
    } catch (e: ApiError) {
      if (e.code == "snapshot_conflict" && dao.upload(game.id)?.awaitingConfirm() != true && library.deferred(game.id)) {
        library.setDeferred(game.id, false)
      }
      throw e
    }
    accepted()
  }

  private fun abandonMissingRemoteBlobs(gameId: String, snapshotId: String) {
    try {
      api.json("POST", "/snapshots/$snapshotId/fail")
    } catch (_: Exception) {
      // 通知失敗時仍保留原基準；未確認的 complete 不可在這裡清掉。
    }
    val state = dao.upload(gameId) ?: return
    if (state.pendingSnapshot != null) return
    dao.saveUpload(state.settled(linkingIds = state.linkingIds))
  }

  private fun transfer(entry: Entry, limit: Long, copy: java.io.File, beforePut: () -> Unit) {
    var conflicts = 0
    var progressed = false
    while (true) {
      var offset = api.offset(entry.hash, entry.size) ?: return
      check(offset == 0L || offset in 1 until entry.size) { "伺服器續傳位置異常" }
      try {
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
            progressed = true
            conflicts = uploadConflictRetriesAfterProgress(conflicts, true)
          } while (offset < entry.size)
        }
        error("伺服器未確認檔案上傳完成")
      } catch (e: ApiError) {
        val retryable = e.status == 409 &&
          (e.code == "upload_offset_mismatch" || e.code == "upload_in_progress")
        val next = nextUploadConflictRetry(conflicts, progressed, retryable) ?: throw e
        conflicts = next
        progressed = false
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

internal fun missingLocalUploads(missingHashes: List<String>, blobs: Map<String, Entry>): List<Entry>? {
  val missing = missingHashes.map { blobs[it] }
  return if (missing.any { it == null }) null else missing.filterNotNull()
}

internal fun uploadConflictRetriesAfterProgress(conflicts: Int, progressed: Boolean) =
  if (progressed) 0 else conflicts

internal fun nextUploadConflictRetry(conflicts: Int, progressed: Boolean, retryable: Boolean): Int? {
  if (!retryable) return null
  val next = uploadConflictRetriesAfterProgress(conflicts, progressed) + 1
  return next.takeIf { it <= MAX_UPLOAD_CONFLICT_RETRIES }
}

internal fun canPreviewRemote(review: Review) = review.latest != null

internal fun isConfigSettled(confirmed: Int?, current: Int, base: String?) =
  confirmed == current || (confirmed == null && base == null)
