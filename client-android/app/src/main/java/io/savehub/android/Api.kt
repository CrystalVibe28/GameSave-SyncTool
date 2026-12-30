package io.savehub.android

import kotlinx.coroutines.flow.MutableStateFlow
import org.json.JSONObject
import java.io.File
import java.io.InputStream
import java.net.URI
import java.net.URL
import java.util.zip.GZIPInputStream
import javax.net.ssl.HttpsURLConnection

class ApiError(val status: Int, val code: String, message: String) : Exception(message)

data class Account(val server: String, val user: String, val userId: String, val deviceId: String)

private data class Reply(val status: Int, val body: String, val offset: Long?, val contentLength: Long?) {
  fun json() = if (body.isBlank()) JSONObject() else JSONObject(body)

  fun checked(): Reply {
    if (status in 200..299) return this
    val error = runCatching { json().getJSONObject("error") }.getOrNull()
    throw ApiError(status, error?.optString("code").orEmpty(), error?.optString("message") ?: "HTTP $status")
  }
}

// 整個程序只用 SyncRuntime.api 這一個實例，且所有呼叫都要持有 SyncRuntime.operations，避免同時使用同一枚 refresh token。
// open 只供測試替換伺服器回應。
open class Api(private val store: SessionStore) {
  val transfer = MutableStateFlow<Transfer?>(null)
  private var session: JSONObject? = null
  private var accessToken: String? = null

  fun restore(): Account? {
    session = store.load()
    return session?.let { account(it) }
  }

  private fun account(data: JSONObject) = Account(
    data.getString("server"), data.getString("user"), data.getString("userId"), data.getString("deviceId")
  )

  fun login(address: String, username: String, password: String, device: String): Account {
    val server = address.trim().trimEnd('/')
    val uri = runCatching { URI(server) }.getOrNull()
    require(uri != null && uri.scheme == "https" && uri.host != null && uri.userInfo == null &&
      uri.rawQuery == null && uri.rawFragment == null && uri.rawPath.isNullOrEmpty()) {
      "請輸入 HTTPS 伺服器根網址，例如 https://save.example.com"
    }
    val body = JSONObject().put("username", username.trim()).put("password", password)
      .put("deviceName", device.trim()).put("platform", "android").put("installationId", store.installationId())
    val result = postAuth(server, "login", body)
    val user = result.getJSONObject("user")
    val data = JSONObject().put("server", server).put("user", user.getString("username"))
      .put("userId", user.getString("id")).put("deviceId", result.getJSONObject("device").getString("id"))
    updateTokens(data, result)
    return account(data)
  }

  private fun updateTokens(data: JSONObject, tokens: JSONObject) {
    val access = tokens.getString("accessToken")
    data.put("refreshToken", tokens.getString("refreshToken"))
    store.save(data)
    session = data
    accessToken = access
  }

  private fun postAuth(server: String, action: String, body: JSONObject) =
    send(server, "POST", "/auth/$action", null, body.toString().toByteArray()).checked().json()

  private fun refresh(data: JSONObject) {
    val body = JSONObject().put("refreshToken", data.getString("refreshToken"))
    updateTokens(data, postAuth(data.getString("server"), "refresh", body))
  }

  fun logout() {
    val data = session
    try {
      if (data != null) {
        postAuth(data.getString("server"), "logout", JSONObject().put("refreshToken", data.getString("refreshToken")))
      }
    } finally {
      session = null
      accessToken = null
      store.clear()
    }
  }

  // open 只供測試模擬伺服器回應。
  open fun json(method: String, path: String, body: JSONObject? = null): JSONObject =
    request(method, path, body?.toString()?.toByteArray()).checked().json()

  // 尚無有效 token 時回傳 null。換發只由 request 處理，不在這裡另開流程。
  fun events() = session?.let { data -> accessToken?.let { eventsRequest(data.getString("server"), it) } }

  fun download(blob: Blob, file: File) {
    val transfer = transfer.value
    transfer?.check()
    if (blob.matches(file)) {
      transfer?.advance(blob.size)
      return
    }
    if (file.exists() && file.length() >= blob.size) file.delete()
    val first = Download(blob, file, resume = true, transfer = transfer)
    val reply = request("GET", "/blobs/${blob.hash}", download = first)
    if (reply.status == 416 && first.offset > 0) {
      file.delete()
      request("GET", "/blobs/${blob.hash}", download = Download(blob, file, resume = false, transfer = transfer)).checked()
      return
    }
    reply.checked()
  }

  open fun offset(hash: String, expectedSize: Long? = null): Long? {
    val response = request("HEAD", "/blobs/$hash")
    val offset = if (response.status == 404) response.offset ?: 0L else {
      response.checked()
      if (expectedSize != null && response.contentLength != null) {
        check(response.contentLength == expectedSize) { "伺服器上的檔案大小與清單不符" }
      }
      null
    }
    transfer.value?.advance(offset ?: expectedSize ?: 0L)
    return offset
  }

  // beforeSend 在每次實際送出前呼叫，包含換發 token 後的重送。
  open fun putBlob(
    hash: String, chunk: ByteArray, start: Long, size: Long, beforeSend: () -> Unit = {}
  ): Boolean {
    transfer.value?.check()
    val end = start + chunk.size
    val range = if (start == 0L && end == size) null else "bytes $start-${end - 1}/$size"
    val response = request("PUT", "/blobs/$hash", chunk, true, range, beforeSend = beforeSend).checked()
    if (response.status != 204) {
      check(response.status == 202 && response.offset == end && end < size) { "伺服器上傳進度異常" }
    }
    transfer.value?.advance(chunk.size.toLong())
    return response.status == 204
  }

  internal fun getStream(path: String, handler: StreamHandler) {
    request("GET", path, stream = handler).checked()
  }

  private fun request(
    method: String, path: String, body: ByteArray? = null, blob: Boolean = false, range: String? = null,
    download: Download? = null, stream: StreamHandler? = null, beforeSend: () -> Unit = {}
  ): Reply {
    val data = checkNotNull(session) { "請重新登入" }
    val server = data.getString("server")
    if (accessToken == null) refresh(data)
    beforeSend()
    val reply = send(server, method, path, accessToken, body, blob, range, download, stream)
    val code = if (reply.status == 401) {
      runCatching { reply.json().getJSONObject("error").optString("code") }.getOrNull()
    } else null
    if (reply.status != 401 || code == "invalid_credentials") return reply
    refresh(data)
    beforeSend()
    return send(server, method, path, accessToken, body, blob, range, download, stream)
  }

  // open 只供測試替換連線。
  internal open fun connect(url: String) = URL(url).openConnection() as HttpsURLConnection

  private fun send(
    server: String, method: String, path: String, token: String?, body: ByteArray?,
    blob: Boolean = false, range: String? = null, download: Download? = null, stream: StreamHandler? = null
  ): Reply {
    val connection = connect("$server/api/v1$path")
    try {
      connection.instanceFollowRedirects = false
      connection.useCaches = false
      connection.connectTimeout = 15_000
      connection.readTimeout = 60_000
      connection.requestMethod = method
      download?.configure(connection)
      stream?.configure(connection)
      if (token != null) connection.setRequestProperty("Authorization", "Bearer $token")
      if (range != null) connection.setRequestProperty("Content-Range", range)
      if (body != null) {
        connection.doOutput = true
        connection.setRequestProperty("Content-Type", if (blob) "application/octet-stream" else "application/json")
        connection.setFixedLengthStreamingMode(body.size)
        val active = if (blob) transfer.value else null
        connection.outputStream.use { output ->
          if (active == null) output.write(body) else {
            var offset = 0
            while (offset < body.size) {
              active.check()
              val length = active.blockSize(body.size - offset)
              active.consume(length)
              output.write(body, offset, length)
              offset += length
            }
          }
        }
      }
      val status = connection.responseCode
      val text = when {
        stream != null && status in 200..299 -> {
          stream.receive(connection, status)
          ""
        }
        download != null && status in 200..299 -> {
          download.receive(connection, status)
          ""
        }
        method == "HEAD" || status == 204 -> ""
        status in 200..299 -> readText(connection, connection.inputStream)
        else -> readText(connection, connection.errorStream)
      }
      return Reply(
        status,
        text,
        connection.getHeaderField("Upload-Offset")?.toLongOrNull(),
        connection.contentLengthLong.takeIf { it >= 0 }
      )
    } finally {
      connection.disconnect()
    }
  }

  private fun readText(connection: HttpsURLConnection, stream: InputStream?): String {
    if (stream == null) return ""
    return stream.use { raw ->
      if (connection.contentLengthLong == 0L) return ""
      val encodings = parseContentEncodings(connection.headerFields)
      val decoded: InputStream = when {
        encodings.isEmpty() -> raw
        encodings == listOf("gzip") -> GZIPInputStream(raw)
        else -> error("伺服器回傳不支援的內容編碼（${encodings.joinToString(", ")}）")
      }
      decoded.bufferedReader().use { it.readText() }
    }
  }
}
