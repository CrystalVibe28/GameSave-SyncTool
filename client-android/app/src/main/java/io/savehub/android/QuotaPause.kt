package io.savehub.android

import android.content.Context

internal fun isQuotaExceeded(e: Exception) = e is ApiError && e.code == "quota_exceeded"

// 以遠端版本、設定版本、同步基準與本機掃描內容判斷是否有實質變更。
internal fun quotaFingerprint(scan: Scan, base: String?): String {
  val files = scan.targets.sortedBy { it.target.key }.joinToString(";") { part ->
    part.target.key + "=" + part.entries.sortedBy { it.path }.joinToString(",") { "${it.path}:${it.hash}:${it.size}" }
  }
  return "${scan.game.latestId}|${scan.game.configVersion}|$base|$files".sha256()
}

/** 依帳號與遊戲保存配額暫停指紋。背景排程不可因 6 小時週期重送同一筆超額上傳。 */
internal class QuotaPause(context: Context) {
  private val prefs = context.applicationContext.getSharedPreferences("quota-pause", Context.MODE_PRIVATE)

  private fun key(scope: String, gameId: String) = "$scope|$gameId"

  fun stored(scope: String, gameId: String): String? = prefs.getString(key(scope, gameId), null)

  fun paused(scope: String, gameId: String) = stored(scope, gameId) != null

  fun pause(scope: String, gameId: String, fingerprint: String) {
    prefs.edit().putString(key(scope, gameId), fingerprint).apply()
  }

  fun clear(scope: String, gameId: String) {
    prefs.edit().remove(key(scope, gameId)).apply()
  }

  fun clearAccount(scope: String) {
    val prefix = "$scope|"
    val editor = prefs.edit()
    prefs.all.keys.filter { it.startsWith(prefix) }.forEach { editor.remove(it) }
    editor.apply()
  }
}
