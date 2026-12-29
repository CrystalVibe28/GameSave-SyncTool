package io.savehub.android

import org.json.JSONObject

data class Conflict(
  val id: String,
  val gameId: String,
  val fromHere: Boolean,
  val latestFromHere: Boolean,
  val submitted: Version,
  val latest: Version,
  val keys: List<String>
)

enum class Resolution(val wire: String) {
  SUBMITTED("keep_local"),
  LATEST("keep_remote")
}

class Conflicts(private val library: Library, private val api: Api) {
  private val deviceId = library.account.deviceId

  private fun openIds(gameId: String): Map<String, String> {
    val ids = linkedMapOf<String, String>()
    var page = 1
    do {
      val data = api.json("GET", "/conflicts?gameId=$gameId&status=open&page=$page&perPage=100")
      for (row in data.getJSONArray("conflicts").objects()) {
        check(row.getString("gameId") == gameId)
        ids[row.getString("id")] = row.getString("deviceId")
      }
      page++
    } while (page <= data.getJSONObject("meta").getInt("totalPages"))
    return ids
  }

  fun hasOwnConflict(gameId: String) = deviceId in openIds(gameId).values

  fun open(gameId: String): List<Conflict> =
    openIds(gameId).keys.mapNotNull { detail(gameId, it) }.sortedByDescending { it.fromHere }

  private fun detail(gameId: String, id: String): Conflict? {
    val data = api.json("GET", "/conflicts/$id")
    val conflict = data.getJSONObject("conflict")
    if (conflict.getString("status") != "open") return null
    val submitted = data.getJSONObject("localSnapshot")
    val latest = data.getJSONObject("latestSnapshot")
    check(conflict.getString("id") == id && conflict.getString("gameId") == gameId &&
      submitted.getString("gameId") == gameId && latest.getString("gameId") == gameId &&
      submitted.getString("id") == conflict.getString("localSnapshotId") &&
      submitted.getString("deviceId") == conflict.getString("deviceId") &&
      submitted.getString("status") == "conflicted" && latest.getString("status") == "completed") {
      "伺服器回傳的衝突版本不一致，請重新整理"
    }
    val keys = submitted.getJSONArray("targetKeys")
    return Conflict(
      id, gameId, conflict.getString("deviceId") == deviceId, latest.getString("deviceId") == deviceId,
      versionOf(submitted), versionOf(latest), List(keys.length()) { keys.getString(it) }
    )
  }

  fun resolve(conflict: Conflict, choice: Resolution): String {
    library.requireWritable(conflict.gameId, choosing = true)
    check(library.checkHistory(conflict.gameId, api.json("GET", "/games/${conflict.gameId}"), api)) {
      "請先重新比對 NAS 版本歷史"
    }
    // 衝突發生時的 remoteSnapshotId 可能已過期，只能採用畫面上看到的 latestSnapshot.id。
    val body = JSONObject().put("resolution", choice.wire).put("expectedLatestSnapshotId", conflict.latest.id)
    val result = api.json("POST", "/conflicts/${conflict.id}/resolve", body)
    check(result.getString("id") == conflict.id && result.getString("gameId") == conflict.gameId &&
      result.getString("localSnapshotId") == conflict.submitted.id &&
      result.getString("status") == "resolved" && result.getString("resolution") == choice.wire &&
      !result.isNull("resultSnapshotId")) { "無法確認衝突處理結果，請重新整理" }
    val resultId = result.getString("resultSnapshotId")
    if (conflict.fromHere) {
      // 清除已結束的上傳作業。選遠端時要等實際套用完成，才能更新基準。
      val state = library.dao.upload(conflict.gameId) ?: UploadState(conflict.gameId)
      val submittedKeys = conflict.keys.toSet()
      val allCovered = library.dao.targets(conflict.gameId).all { it.hint == null || it.key in submittedKeys }
      val adopted = choice == Resolution.SUBMITTED && allCovered
      library.dao.saveUpload(state.settled(if (adopted) resultId else state.base))
      // 不確認的話，之後每次修改都會再被當成設定變更而產生假衝突。
      if (adopted) library.confirmSubmission(conflict.gameId, conflict.submitted.id)
      // 選遠端時，取消後續的下載預覽仍要保留兩邊，實際套用後才解除。
      if (choice == Resolution.SUBMITTED && library.deferred(conflict.gameId)) library.setDeferred(conflict.gameId, false)
    }
    return resultId
  }
}
