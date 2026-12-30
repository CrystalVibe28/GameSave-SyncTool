package io.savehub.android

import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.net.URI
import java.security.MessageDigest

internal const val UPDATE_PACKAGE = "io.savehub.android"
internal const val UPDATE_APK_NAME = "savehub-android.apk"
internal const val UPDATE_LATEST_URL =
  "https://api.github.com/repos/CrystalVibe28/GameSave-SyncTool/releases/latest"
internal const val UPDATE_RELEASE_CERT_SHA256 =
  "d70ff983bdd1deb0e1247b5ce2e5a96fdc6d54daac952654131e92e4ae50d807"
internal const val UPDATE_MAX_JSON_BYTES = 1_048_576
internal const val UPDATE_MAX_APK_BYTES = 80L * 1024 * 1024
internal const val UPDATE_MAX_REDIRECTS = 5

internal class AppUpdateException(message: String) : IOException(message)

internal data class AppRelease(
  val tag: String,
  val versionName: String,
  val apkSize: Long,
  val sha256: String,
  val downloadUrl: String
)

internal data class InstalledApp(
  val packageName: String,
  val versionName: String,
  val versionCode: Long,
  val certSha256: Set<String>
)

internal data class ArchiveApp(
  val packageName: String,
  val versionName: String,
  val versionCode: Long,
  val certSha256: Set<String>
)

private val STABLE_TAG = Regex("^v(0|[1-9]\\d*)\\.(0|[1-9]\\d*)\\.(0|[1-9]\\d*)$")
private val SHA256_HEX = Regex("^[0-9a-f]{64}$")
private val DOWNLOAD_HOSTS = setOf(
  "github.com",
  "objects.githubusercontent.com",
  "release-assets.githubusercontent.com",
  "github-releases.githubusercontent.com"
)

internal fun parseStableVersion(tagOrName: String): String {
  val value = tagOrName.trim()
  val version = if (value.startsWith("v")) {
    if (!STABLE_TAG.matches(value)) throw AppUpdateException("發行標籤不是穩定版版本號")
    value.substring(1)
  } else {
    if (!STABLE_TAG.matches("v$value")) throw AppUpdateException("版本號不是穩定版格式")
    value
  }
  return version
}

internal fun compareStableVersions(left: String, right: String): Int {
  val a = parseStableVersion(left).split('.').map { it.toInt() }
  val b = parseStableVersion(right).split('.').map { it.toInt() }
  for (i in 0..2) {
    val diff = a[i].compareTo(b[i])
    if (diff != 0) return diff
  }
  return 0
}

internal fun parseSha256Digest(digest: String?): String {
  val value = digest?.trim().orEmpty()
  if (!value.startsWith("sha256:")) throw AppUpdateException("GitHub 附件缺少 SHA-256 摘要")
  val hex = value.substring(7).lowercase()
  if (!SHA256_HEX.matches(hex)) throw AppUpdateException("GitHub 附件的 SHA-256 摘要格式不正確")
  return hex
}

internal fun sha256Hex(bytes: ByteArray): String =
  MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

internal fun sha256Hex(file: File): String {
  val digest = MessageDigest.getInstance("SHA-256")
  file.inputStream().use { input ->
    val buffer = ByteArray(64 * 1024)
    while (true) {
      val read = input.read(buffer)
      if (read < 0) break
      digest.update(buffer, 0, read)
    }
  }
  return digest.digest().joinToString("") { "%02x".format(it) }
}

internal fun requireHttpsUrl(raw: String, allowedHosts: Set<String>): URI {
  val uri = runCatching { URI(raw) }.getOrNull()
    ?: throw AppUpdateException("更新網址無效")
  if (uri.scheme != "https" || uri.host.isNullOrBlank() || uri.userInfo != null || uri.fragment != null) {
    throw AppUpdateException("更新只接受不含帳密的 HTTPS 網址")
  }
  if (uri.host.lowercase() !in allowedHosts) throw AppUpdateException("更新網址不在允許的 GitHub 主機")
  return uri
}

internal fun requireLatestApiUrl(raw: String = UPDATE_LATEST_URL): URI =
  requireHttpsUrl(raw, setOf("api.github.com")).also {
    if (it.rawPath != "/repos/CrystalVibe28/GameSave-SyncTool/releases/latest" || it.rawQuery != null) {
      throw AppUpdateException("只能查詢指定倉庫的最新穩定版")
    }
  }

internal fun requireApkDownloadUrl(raw: String, tag: String, initial: Boolean): URI {
  val uri = requireHttpsUrl(raw, DOWNLOAD_HOSTS)
  if (!initial) return uri
  val expected = "/CrystalVibe28/GameSave-SyncTool/releases/download/$tag/$UPDATE_APK_NAME"
  if (uri.host.lowercase() != "github.com" || uri.rawPath != expected || uri.rawQuery != null) {
    throw AppUpdateException("正式 APK 下載網址與發行標籤不符")
  }
  return uri
}

internal fun resolveUpdateRedirect(current: URI, location: String?, hops: Int, tag: String, api: Boolean): URI {
  if (hops >= UPDATE_MAX_REDIRECTS) throw AppUpdateException("更新下載重新導向次數過多")
  val target = location?.trim().orEmpty()
  if (target.isEmpty()) throw AppUpdateException("更新下載缺少重新導向位置")
  val next = current.resolve(target).toString()
  return if (api) requireHttpsUrl(next, setOf("api.github.com"))
  else requireApkDownloadUrl(next, tag, initial = false)
}

internal fun parseLatestRelease(body: String): AppRelease {
  if (body.length > UPDATE_MAX_JSON_BYTES) throw AppUpdateException("GitHub 發行資料過大")
  val json = try {
    JSONObject(body)
  } catch (_: Exception) {
    throw AppUpdateException("GitHub 發行資料不是有效 JSON")
  }
  if (json.optBoolean("draft") || json.optBoolean("prerelease")) {
    throw AppUpdateException("最新發行不是穩定版")
  }
  val tag = json.optString("tag_name")
  if (!STABLE_TAG.matches(tag)) throw AppUpdateException("發行標籤不是穩定版版本號")
  val versionName = parseStableVersion(tag)
  val assets = json.optJSONArray("assets") ?: throw AppUpdateException("最新穩定版沒有附件")
  val matches = (0 until assets.length()).map { assets.getJSONObject(it) }
    .filter { it.optString("name") == UPDATE_APK_NAME }
  if (matches.isEmpty()) throw AppUpdateException("最新穩定版沒有 $UPDATE_APK_NAME")
  if (matches.size > 1) throw AppUpdateException("最新穩定版有重複的 $UPDATE_APK_NAME")
  val asset = matches.single()
  if (asset.optString("state") != "uploaded") throw AppUpdateException("正式 APK 尚未上傳完成")
  val size = asset.optLong("size")
  if (size <= 0L || size > UPDATE_MAX_APK_BYTES) throw AppUpdateException("正式 APK 大小超出允許範圍")
  val sha256 = parseSha256Digest(asset.optString("digest").takeIf { it.isNotBlank() && it != "null" })
  val downloadUrl = asset.optString("browser_download_url")
  requireApkDownloadUrl(downloadUrl, tag, initial = true)
  return AppRelease(tag, versionName, size, sha256, downloadUrl)
}

internal fun newerRelease(installedVersionName: String, release: AppRelease): AppRelease? =
  if (compareStableVersions(release.versionName, installedVersionName) > 0) release else null

internal fun verifyDownloadedApk(file: File, release: AppRelease) {
  if (!file.isFile) throw AppUpdateException("找不到已下載的正式 APK")
  if (file.length() != release.apkSize) throw AppUpdateException("下載的 APK 大小與 GitHub 附件不符")
  if (sha256Hex(file) != release.sha256) throw AppUpdateException("下載的 APK 與 GitHub SHA-256 不符")
}

internal fun verifyApkIdentity(installed: InstalledApp, archive: ArchiveApp, release: AppRelease) {
  if (installed.packageName != UPDATE_PACKAGE || archive.packageName != UPDATE_PACKAGE) {
    throw AppUpdateException("下載的 APK 不是 SaveHub 套件")
  }
  if (archive.versionName != release.versionName) {
    throw AppUpdateException("APK 版本名稱與穩定版標籤不符")
  }
  if (archive.versionCode <= installed.versionCode) {
    throw AppUpdateException("APK 版本代碼沒有高於目前安裝的版本")
  }
  if (archive.certSha256 != setOf(UPDATE_RELEASE_CERT_SHA256)) {
    throw AppUpdateException("下載的 APK 不是 SaveHub 正式簽章")
  }
  if (installed.certSha256 != setOf(UPDATE_RELEASE_CERT_SHA256)) {
    throw AppUpdateException(
      "目前安裝的 SaveHub 簽章與 GitHub 正式版不同，無法覆蓋更新。" +
        "這常見於 debug 測試包。請先把重要存檔同步到伺服器，或匯出到位於 app 私有目錄外的位置。" +
        "解除安裝會清除本機資料、設定、遊戲庫授權、未完成操作與 app 內備份，請勿把解除安裝當成預設升級步驟。"
    )
  }
}

internal fun explainUpdateFailure(error: Exception): String = when (error) {
  is AppUpdateException -> error.message ?: "更新失敗"
  else -> error.message?.takeIf { it.isNotBlank() } ?: "無法完成更新檢查"
}

internal fun needsInstallPermissionPrompt(downloaded: Boolean, canInstallPackages: Boolean) =
  downloaded && !canInstallPackages
