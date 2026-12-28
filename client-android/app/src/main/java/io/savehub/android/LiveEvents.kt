package io.savehub.android

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.HttpUrl
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import java.util.concurrent.TimeUnit
import kotlin.random.Random

private const val POLL_MILLIS = 60_000L
private const val CONNECTED_POLL_MILLIS = 5 * 60_000L
private const val MERGE_MILLIS = 1_000L
private const val SUPERSEDED = 4409

// 函式庫不會告知收到伺服器的 ping，因此由 client 定期送出，才能在 75 秒內察覺斷線。
private val client by lazy {
  OkHttpClient.Builder().followRedirects(false).followSslRedirects(false).pingInterval(30, TimeUnit.SECONDS).build()
}

// 舊版伺服器沒有此端點，本次執行期間不再嘗試。
@Volatile private var unsupported: HttpUrl? = null

// token 只能放在標頭；放進 URL 會留在代理或存取記錄。
internal fun eventsRequest(server: String, token: String) =
  Request.Builder().url("$server/api/v1/events").header("Authorization", "Bearer $token").build()

internal fun backoffMillis(failures: Int): Long {
  val limit = (1_000L shl failures.coerceIn(0, 6)).coerceAtMost(POLL_MILLIS)
  return limit / 2 + Random.nextLong(limit / 2 + 1)
}

// code 是握手的 HTTP 狀態或 WebSocket 關閉碼，兩者範圍不重疊；連線中斷時為 0。
private class Ended(val code: Int, val retryAfterMillis: Long = 0) : Exception()

/**
 * 登入且 app 在前景時持續執行，由呼叫者取消。事件只提示提早重讀，內容不使用，因此不解析；
 * 未連線時每分鐘輪詢，連線時每 5 分鐘輪詢。登入失效時拋出 ApiError。
 *
 * 每次重連前都先重讀：access token 過期或換新時，由 REST 唯一的換發流程處理，再以新 token 連線。
 */
internal suspend fun followEvents(
  request: suspend () -> Request?, reread: suspend () -> Unit, sockets: WebSocket.Factory = client
) {
  var failures = 0
  while (true) {
    attempt(reread)
    val next = request()
    var ended: Ended? = null
    if (next != null && next.url != unsupported) {
      ended = listen(sockets, next, reread) { failures = 0 }
      if (ended.code == 404) unsupported = next.url
    }
    if (ended?.code == SUPERSEDED || (next != null && next.url == unsupported)) poll(Long.MAX_VALUE, reread)
    else poll(maxOf(backoffMillis(failures++), ended?.retryAfterMillis ?: 0), reread)
  }
}

private suspend fun poll(millis: Long, reread: suspend () -> Unit) {
  var left = millis
  while (left > POLL_MILLIS) {
    delay(POLL_MILLIS)
    attempt(reread)
    left -= POLL_MILLIS
  }
  delay(left)
}

private suspend fun attempt(reread: suspend () -> Unit) {
  try {
    reread()
  } catch (e: CancellationException) {
    throw e
  } catch (e: Exception) {
    // 其他失敗保留目前畫面，下一次輪詢會再試。
    if (e is ApiError && e.status == 401) throw e
  }
}

private suspend fun listen(
  sockets: WebSocket.Factory, request: Request, reread: suspend () -> Unit, connected: () -> Unit
): Ended {
  // 重讀期間的多則提示會合併成一則，結束後再讀一次。
  val hints = Channel<Unit>(Channel.CONFLATED)
  val socket = sockets.newWebSocket(request, object : WebSocketListener() {
    override fun onOpen(webSocket: WebSocket, response: Response) {
      connected()
    }

    override fun onMessage(webSocket: WebSocket, text: String) {
      hints.trySend(Unit)
    }

    override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
      hints.close(Ended(code))
    }

    override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
      val seconds = response?.header("Retry-After")?.toLongOrNull()?.coerceIn(0, 3_600) ?: 0
      hints.close(Ended(response?.code ?: 0, seconds * 1_000))
    }
  })
  try {
    while (true) {
      val hint = withTimeoutOrNull(CONNECTED_POLL_MILLIS) { hints.receiveCatching() }
      if (hint != null) {
        if (hint.isClosed) return hint.exceptionOrNull() as Ended
        connected()
        delay(MERGE_MILLIS)
        hints.tryReceive()
      }
      attempt(reread)
    }
  } finally {
    socket.cancel()
  }
}
