package io.savehub.android

import java.io.File
import java.io.InputStream
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicBoolean
import javax.net.ssl.HttpsURLConnection

private val REDIRECTS = setOf(301, 302, 303, 307, 308)

internal class AppUpdateClient(
  private val userAgent: String,
  private val store: AppUpdateStore,
  private val open: (String) -> HttpsURLConnection = { java.net.URL(it).openConnection() as HttpsURLConnection }
) {
  fun fetchLatest(now: Long = System.currentTimeMillis()): AppRelease {
    val waitUntil = store.rateLimitUntil()
    if (now < waitUntil) throw AppUpdateException("GitHub 更新檢查次數已達上限，請稍後再試")
    val cached = store.cachedRelease()
    val reply = get(
      UPDATE_LATEST_URL,
      api = true,
      tag = "",
      etag = cached?.first,
      maxBytes = UPDATE_MAX_JSON_BYTES
    )
    val body = when (reply.status) {
      304 -> cached?.second ?: throw AppUpdateException("GitHub 沒有回傳可用的發行資料")
      200 -> reply.body ?: throw AppUpdateException("GitHub 沒有回傳發行資料")
      404 -> throw AppUpdateException("找不到 GitHub 穩定版發行")
      403, 429 -> {
        store.saveRateLimitUntil(reply.retryAt ?: (now + 3_600_000L))
        throw AppUpdateException("GitHub 更新檢查次數已達上限，請稍後再試")
      }
      else -> throw AppUpdateException("無法讀取 GitHub 穩定版（HTTP ${reply.status}）")
    }
    if (reply.status == 200) store.saveReleaseCache(reply.etag, body)
    return parseLatestRelease(body)
  }

  fun download(
    release: AppRelease,
    destination: File,
    cancelled: AtomicBoolean,
    onProgress: (downloaded: Long, total: Long) -> Unit
  ) {
    destination.parentFile?.mkdirs()
    val partial = File(destination.parentFile, "${destination.name}.part")
    if (partial.exists()) partial.delete()
    try {
      val digest = MessageDigest.getInstance("SHA-256")
      var downloaded = 0L
      var url = release.downloadUrl
      var hops = 0
      while (true) {
        if (cancelled.get()) throw AppUpdateException("已取消下載")
        val uri = if (hops == 0) requireApkDownloadUrl(url, release.tag, initial = true)
        else requireApkDownloadUrl(url, release.tag, initial = false)
        val connection = connect(uri.toString(), api = false, etag = null)
        try {
          val status = connection.responseCode
          if (status in REDIRECTS) {
            url = resolveUpdateRedirect(uri, connection.getHeaderField("Location"), hops, release.tag, api = false).toString()
            hops++
            continue
          }
          if (status != 200) throw AppUpdateException("無法下載正式 APK（HTTP $status）")
          val length = connection.contentLengthLong
          if (length > 0 && length != release.apkSize) throw AppUpdateException("正式 APK 大小與 GitHub 附件不符")
          connection.inputStream.use { input ->
            partial.outputStream().use { output ->
              copyLimited(input, output, release.apkSize, cancelled) { read, chunk ->
                digest.update(chunk, 0, read)
                downloaded += read
                onProgress(downloaded, release.apkSize)
              }
            }
          }
          break
        } finally {
          connection.disconnect()
        }
      }
      if (downloaded != release.apkSize) throw AppUpdateException("下載的 APK 大小與 GitHub 附件不符")
      val hex = digest.digest().joinToString("") { "%02x".format(it) }
      if (hex != release.sha256) throw AppUpdateException("下載的 APK 與 GitHub SHA-256 不符")
      if (destination.exists()) destination.delete()
      if (!partial.renameTo(destination)) {
        partial.copyTo(destination, overwrite = true)
        partial.delete()
      }
      verifyDownloadedApk(destination, release)
    } catch (error: Exception) {
      partial.delete()
      if (destination.exists() && destination.length() != release.apkSize) destination.delete()
      throw error
    }
  }

  private data class Reply(
    val status: Int,
    val body: String?,
    val etag: String?,
    val retryAt: Long?
  )

  private fun get(url: String, api: Boolean, tag: String, etag: String?, maxBytes: Int): Reply {
    var current = url
    var hops = 0
    while (true) {
      val uri = if (api) requireLatestApiUrl(current) else requireApkDownloadUrl(current, tag, hops == 0)
      val connection = connect(uri.toString(), api, etag.takeIf { hops == 0 })
      try {
        val status = connection.responseCode
        if (status in REDIRECTS) {
          current = resolveUpdateRedirect(uri, connection.getHeaderField("Location"), hops, tag, api).toString()
          hops++
          continue
        }
        val retryAt = retryAt(connection)
        if (status == 304) return Reply(status, null, connection.getHeaderField("ETag") ?: etag, retryAt)
        val stream = if (status in 200..299) connection.inputStream else connection.errorStream
        val body = stream?.use { readLimited(it, maxBytes) }
        return Reply(status, body, connection.getHeaderField("ETag"), retryAt)
      } finally {
        connection.disconnect()
      }
    }
  }

  private fun connect(url: String, api: Boolean, etag: String?): HttpsURLConnection {
    val connection = open(url)
    connection.instanceFollowRedirects = false
    connection.useCaches = false
    connection.connectTimeout = 15_000
    connection.readTimeout = 60_000
    connection.requestMethod = "GET"
    connection.setRequestProperty("User-Agent", userAgent)
    connection.setRequestProperty("Accept", if (api) "application/vnd.github+json" else "application/octet-stream")
    connection.setRequestProperty("X-GitHub-Api-Version", "2022-11-28")
    connection.setRequestProperty("Accept-Encoding", "identity")
    if (!etag.isNullOrBlank()) connection.setRequestProperty("If-None-Match", etag)
    return connection
  }

  private fun retryAt(connection: HttpsURLConnection): Long? {
    val retryAfter = connection.getHeaderField("Retry-After")?.toLongOrNull()
    if (retryAfter != null && retryAfter >= 0) return System.currentTimeMillis() + retryAfter * 1000
    val remaining = connection.getHeaderField("X-RateLimit-Remaining")
    val reset = connection.getHeaderField("X-RateLimit-Reset")?.toLongOrNull()
    if (remaining == "0" && reset != null) return reset * 1000
    return null
  }

  private fun readLimited(input: InputStream, maxBytes: Int): String {
    val output = java.io.ByteArrayOutputStream()
    val buffer = ByteArray(16 * 1024)
    var total = 0
    while (true) {
      val read = input.read(buffer)
      if (read < 0) break
      total += read
      if (total > maxBytes) throw AppUpdateException("GitHub 發行資料過大")
      output.write(buffer, 0, read)
    }
    return output.toString("UTF-8")
  }

  private fun copyLimited(
    input: InputStream,
    output: java.io.OutputStream,
    expected: Long,
    cancelled: AtomicBoolean,
    onChunk: (Int, ByteArray) -> Unit
  ) {
    val buffer = ByteArray(64 * 1024)
    var total = 0L
    while (true) {
      if (cancelled.get()) throw AppUpdateException("已取消下載")
      val read = input.read(buffer)
      if (read < 0) break
      total += read
      if (total > expected) throw AppUpdateException("下載的 APK 超過 GitHub 附件大小")
      output.write(buffer, 0, read)
      onChunk(read, buffer)
    }
  }
}
