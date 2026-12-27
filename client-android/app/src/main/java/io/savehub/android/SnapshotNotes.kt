package io.savehub.android

import org.json.JSONObject

const val MAX_SNAPSHOT_NOTE_CODE_POINTS = 500

class VersionActionException(message: String, cause: Throwable? = null) : IllegalStateException(message, cause)

fun parseSnapshotNote(data: JSONObject): String {
  if (!data.has("note") || data.isNull("note")) return ""
  val raw = data.get("note")
  require(raw is String) { "伺服器回傳的版本備註格式無效" }
  return raw
}

private fun isUnicodeSpace(codePoint: Int): Boolean =
  Character.isWhitespace(codePoint) || Character.isSpaceChar(codePoint) || codePoint == 0x0085

// 與 Go server 的 strings.TrimSpace 對齊，移除前後 Unicode 空白（含全形空白與 NBSP）。
fun trimUnicodeSpace(text: String): String {
  var start = 0
  var end = text.length
  while (start < end) {
    val cp = text.codePointAt(start)
    if (!isUnicodeSpace(cp)) break
    start += Character.charCount(cp)
  }
  while (end > start) {
    val cp = text.codePointBefore(end)
    if (!isUnicodeSpace(cp)) break
    end -= Character.charCount(cp)
  }
  return text.substring(start, end)
}

fun hasUnpairedSurrogate(text: String): Boolean {
  var i = 0
  while (i < text.length) {
    val ch = text[i]
    if (Character.isHighSurrogate(ch)) {
      if (i + 1 >= text.length || !Character.isLowSurrogate(text[i + 1])) return true
      i += 2
    } else if (Character.isLowSurrogate(ch)) {
      return true
    } else {
      i += 1
    }
  }
  return false
}

fun noteCodePointCount(raw: String): Int {
  val trimmed = trimUnicodeSpace(raw)
  return trimmed.codePointCount(0, trimmed.length)
}

fun validateNoteInput(raw: String): String? {
  val normalized = trimUnicodeSpace(raw)
  if ('\u0000' in normalized || hasUnpairedSurrogate(normalized)) {
    return "備註含有無效字元"
  }
  val count = normalized.codePointCount(0, normalized.length)
  if (count > MAX_SNAPSHOT_NOTE_CODE_POINTS) {
    return "備註移除前後空白後最多 $MAX_SNAPSHOT_NOTE_CODE_POINTS 個字元（目前 $count 個）"
  }
  return null
}

fun normalizeSnapshotNote(raw: String): String {
  val problem = validateNoteInput(raw)
  require(problem == null) { problem!! }
  return trimUnicodeSpace(raw)
}

internal fun isUnsupportedVersionEndpoint(error: ApiError): Boolean =
  (error.status == 404 && (error.code == "not_found" || error.code.isEmpty())) ||
    error.status == 405 || error.status == 501

internal fun explainNoteApiError(error: ApiError): String = when {
  isUnsupportedVersionEndpoint(error) ->
    "目前的伺服器版本尚未支援編輯版本備註，請升級伺服器後再試"
  error.code == "snapshot_not_found" ->
    "這個版本已不存在或已被清理，請重新整理歷史清單"
  error.code == "game_archived" ->
    "這款遊戲目前已封存，無法修改版本備註（封存期間僅可瀏覽、還原或匯出）"
  error.code == "snapshot_not_completed" ->
    "只能為已完成或保留中的衝突版本編輯備註"
  error.code == "token_invalid" || error.code == "token_expired" ->
    "登入已失效，請回到遊戲庫登出並重新登入"
  error.code == "validation_error" ->
    error.message?.takeIf { it.isNotBlank() }
      ?: "備註格式不符（移除前後空白後最多 $MAX_SNAPSHOT_NOTE_CODE_POINTS 個字元）"
  else -> error.message?.takeIf { it.isNotBlank() } ?: "更新備註失敗（HTTP ${error.status}）"
}

internal fun parseUpdatedNoteSnapshot(
  result: JSONObject,
  expectedGameId: String,
  expectedSnapshotId: String,
  expectedNote: String
): Version {
  val status = if (result.has("status") && !result.isNull("status")) result.getString("status") else ""
  check(
    result.optString("id") == expectedSnapshotId &&
      result.optString("gameId") == expectedGameId &&
      (status == "completed" || status == "conflicted") &&
      result.has("note") && !result.isNull("note")
  ) {
    "伺服器回傳的版本備註結果不一致，請重新整理歷史清單"
  }
  val version = versionOf(result)
  check(version.note == expectedNote) { "伺服器回傳的備註內容與送出不符，請重新整理歷史清單" }
  return version
}

class SnapshotNotes(private val api: Api) {
  fun update(gameId: String, snapshotId: String, rawNote: String): Version {
    val normalized = normalizeSnapshotNote(rawNote)
    val body = JSONObject().put("note", normalized)
    val result = try {
      api.json("PUT", "/snapshots/$snapshotId/note", body)
    } catch (e: ApiError) {
      if (isSessionExpiredError(e)) throw e
      throw VersionActionException(explainNoteApiError(e), e)
    }
    return parseUpdatedNoteSnapshot(result, gameId, snapshotId, normalized)
  }
}
