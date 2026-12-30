package io.savehub.android

import org.json.JSONObject
import java.io.IOException
import java.time.Instant
import java.util.UUID

data class PlayPreview(
  val scan: Scan,
  val base: String?,
  val revision: Long?,
  val occupantId: String?,
  val device: String?,
  val offline: Boolean,
  val differs: Boolean
)

internal fun Library.playing(id: String) = settings.getString("play:$id", null)?.let(::JSONObject)
internal fun Library.fixed(id: String) = settings.getBoolean("fixed:$id", false)

internal fun Library.deferred(id: String) = settings.getBoolean("deferred:$id", false)

// 「稍後決定」只暫停傳輸，不改變基準、待確認請求或其他保護。
internal fun Library.setDeferred(id: String, deferred: Boolean) {
  check(deferred || !remoteMissing(id)) { "$REMOTE_MISSING，目前只能備份、匯出與結束遊玩" }
  if (!deferred) {
    requireStopped(id)
    check(!settings.contains(rescueCheckKey(id))) { "請連線核對遊玩後的遠端進度，再恢復同步" }
  }
  check(settings.edit().putBoolean("deferred:$id", deferred).commit()) { "無法保存稍後選版狀態" }
}

internal fun Library.remoteMissing(id: String) = dao.game(id)?.remoteMissing == true

// 先記下「稍後決定」再標記。即使遊戲被其他裝置救回或 app 重新啟動，仍須由使用者比對選版或恢復同步。
internal fun Library.markRemoteMissing(id: String) {
  setDeferred(id, true)
  dao.markMissing(id)
}

internal fun Library.requireStopped(id: String) {
  check(playing(id) == null) { "遊玩保護中，請先關閉遊戲並結束遊玩" }
}

// choosing 代表使用者已重新比對並選定版本，只能略過「稍後決定」的暫停。
internal fun Library.requireWritable(id: String, choosing: Boolean = false) {
  requireEarlierRecoveryDone(id)
  requireStopped(id)
  check(!fixed(id)) { "使用本機固定版本中，請先解除固定並重新比對" }
  if (!deferred(id)) return
  check(choosing) { "已保留兩份並暫停同步，請先重新比對選版或恢復同步" }
  // 選版會結束上傳紀錄，不能在原請求結果不明時代為捨棄。歷史無法確認時，原請求已另行封存。
  check(historyWarning(id) != null || dao.upload(id)?.awaitingConfirm() != true) {
    "請先恢復同步，以確認先前的上傳結果"
  }
}

// 遊玩階段與帳號、裝置隔離。系統停止 app 或暫停續期時，本機保護仍保留。
internal class PlayProtection(private val library: Library, private val api: Api, private val documents: Documents) {
  private val dao = library.dao
  private val upload = Upload(library, api, documents)

  fun preview(game: Game): PlayPreview {
    val id = game.id
    library.requireEarlierRecoveryDone(id)
    library.requireStopped(id)
    check(dao.pending() == null && !library.needsRecoveryChoice(id)) { "請先處理中斷復原並選擇版本" }
    val state = dao.upload(id)
    check(state?.pendingCreateDigest == null && state?.pendingSnapshot == null && state?.pendingPublishSource == null) {
      "上次同步結果尚未確認，請先重新比對"
    }
    check(!game.isArchived && game.conflicts == 0) { "請先解除封存或處理衝突" }
    val local = upload.scan(game)
    return try {
      val review = upload.review(local, settleConfig = false)
      check(review.scan.game.conflicts == 0) { "請先處理版本衝突" }
      val lease = try {
        api.json("GET", "/games/$id/play-session")
      } catch (e: ApiError) {
        if (e.status != 404 || e.code != "not_found") throw e
        null
      }
      val other = lease?.optJSONObject("session")
      PlayPreview(review.scan, state?.base, lease?.getLong("revision"), other?.getString("sessionId"),
        other?.getString("deviceName"), false, review.changed > 0 || review.removed.isNotEmpty())
    } catch (_: IOException) {
      PlayPreview(local, state?.base, null, null, null, true, true)
    }
  }

  // rescue 是這次遊玩要核對的救回識別碼。升級前開始的遊玩沒有紀錄，一律視為無法核對。
  private fun persist(id: String, value: JSONObject?, rescue: String? = null) {
    val key = rescueCheckKey(id)
    val edit = library.settings.edit().putString("play:$id", value?.toString())
    if (!library.settings.contains(key)) edit.putString(key, rescue.orEmpty())
    check(edit.commit()) { "無法保存遊玩狀態" }
  }

  fun start(plan: PlayPreview, takeOver: Boolean): Boolean {
    val game = plan.scan.game
    val id = game.id
    check(plan.occupantId == null || takeOver) { "請先確認接管其他裝置的遊玩階段" }
    val fresh = preview(game)
    check(fresh == plan) { "本機、遠端或遊玩裝置已變更，請重新比對" }
    val session = JSONObject().put("sessionId", UUID.randomUUID().toString())
      .put("baseId", plan.base ?: JSONObject.NULL).put("startedAt", Instant.now().toString())
      .put("sourceId", if (plan.differs) JSONObject.NULL else game.latestId ?: JSONObject.NULL)
    fun started(leased: Boolean): Boolean {
      val time = Instant.parse(session.getString("startedAt")).toEpochMilli()
      library.settings.edit().putLong("last-played:$id", time).apply()
      return leased
    }
    // 上一次遊玩後還沒連線核對時，沿用較早的識別碼。
    val checking = library.settings.contains(rescueCheckKey(id))
    persist(id, session, library.knownRescue(id))
    if (plan.revision == null) return started(false)
    val body = JSONObject().put("action", "start").put("sessionId", session.getString("sessionId"))
      .put("expectedRevision", plan.revision).put("expectedLatestSnapshotId", game.latestId ?: JSONObject.NULL)
    plan.occupantId?.let { body.put("expectedSessionId", it) }
    try {
      val result = api.json("PUT", "/games/$id/play-session", body)
      if (result.optJSONObject("session")?.optString("sessionId") != session.getString("sessionId")) return started(false)
      persist(id, session.put("revision", result.getLong("revision")))
      return started(true)
    } catch (e: ApiError) {
      if (e.status in 400..499 && e.status !in listOf(408, 429)) {
        persist(id, null)
        if (!checking) library.settings.edit().remove(rescueCheckKey(id)).commit()
        throw e
      }
    } catch (_: IOException) {
      // 伺服器可能已受理，本機保護不可解除。
    }
    return started(false)
  }

  private fun update(id: String, session: JSONObject, action: String) {
    // 遠端遊戲已消失時不再聯絡伺服器，只處理本機。
    if (library.remoteMissing(id)) return
    try {
      if (session.isNull("revision")) {
        // 沒有租約時，結束前仍要確認遊戲是否已被刪除，才能決定是否保留暫停。
        if (action == "end") api.json("GET", "/games/$id")
        return
      }
      val body = JSONObject().put("action", action).put("sessionId", session.getString("sessionId"))
        .put("expectedRevision", session.getLong("revision"))
      api.json("PUT", "/games/$id/play-session", body)
      if (session.has("unconfirmed")) persist(id, session.apply { remove("unconfirmed") })
    } catch (e: Exception) {
      if (e is ApiError && e.code == "game_not_found") return library.markRemoteMissing(id)
      if (e is ApiError && e.code == "play_session_changed") session.remove("revision")
      persist(id, session.put("unconfirmed", true))
    }
  }

  fun renew(game: Game) {
    val session = library.playing(game.id)
    if (session != null) update(game.id, session, "renew")
    if (session != null || library.fixed(game.id) || library.deferred(game.id)) backup(game)
  }

  // 沒有任何存檔時不建立空備份，回傳 false。
  fun backup(game: Game): Boolean {
    check(dao.pending() == null) { "請先處理中斷復原" }
    val targets = awaitStableSave(upload.scan(game).targets, api.transfer.value) { upload.scan(game).targets }
    if (targets.all { it.entries.isEmpty() }) return false
    val scan = Scan(game, targets)
    Backups(library, documents, game.id).saveProgress(scan) {
      check(upload.scan(game) == scan) { "備份期間存檔已變更，請稍後重試" }
    }
    return true
  }

  fun end(game: Game) {
    val id = game.id
    val session = checkNotNull(library.playing(id)) { "尚未開始遊玩" }
    val base = if (session.isNull("baseId")) null else session.getString("baseId")
    check(dao.upload(id)?.base == base) { "遊玩基準已變更，已保留本機存檔" }
    backup(game)
    update(id, session, "end")
    persist(id, null)
  }
}
