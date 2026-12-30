package io.savehub.android

import android.content.Context

internal data class AppUpdateSettings(
  val autoCheck: Boolean = false,
  val autoDownload: Boolean = false
)

internal class AppUpdateStore(context: Context) {
  private val prefs = context.applicationContext.getSharedPreferences("app-update", Context.MODE_PRIVATE)

  fun settings() = AppUpdateSettings(
    autoCheck = prefs.getBoolean(AUTO_CHECK, false),
    autoDownload = prefs.getBoolean(AUTO_DOWNLOAD, false)
  )

  fun save(settings: AppUpdateSettings) {
    check(
      prefs.edit()
        .putBoolean(AUTO_CHECK, settings.autoCheck)
        .putBoolean(AUTO_DOWNLOAD, settings.autoDownload)
        .commit()
    ) { "無法保存更新設定" }
  }

  fun cachedRelease(): Pair<String, String>? {
    val etag = prefs.getString(ETAG, null) ?: return null
    val body = prefs.getString(BODY, null) ?: return null
    return etag to body
  }

  fun saveReleaseCache(etag: String?, body: String) {
    val editor = prefs.edit().putString(BODY, body)
    if (etag.isNullOrBlank()) editor.remove(ETAG) else editor.putString(ETAG, etag)
    check(editor.commit()) { "無法保存更新檢查結果" }
  }

  fun rateLimitUntil(): Long = prefs.getLong(RATE_LIMIT_UNTIL, 0)

  fun saveRateLimitUntil(until: Long) {
    check(prefs.edit().putLong(RATE_LIMIT_UNTIL, until).commit()) { "無法保存更新流量限制" }
  }

  companion object {
    private const val AUTO_CHECK = "autoCheck"
    private const val AUTO_DOWNLOAD = "autoDownload"
    private const val ETAG = "etag"
    private const val BODY = "body"
    private const val RATE_LIMIT_UNTIL = "rateLimitUntil"
  }
}
