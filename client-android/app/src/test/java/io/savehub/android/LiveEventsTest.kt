package io.savehub.android

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.IOException
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger

class LiveEventsTest {
  private class FakeSocket(private val request: Request, val listener: WebSocketListener) : WebSocket {
    @Volatile var cancelled = false
    override fun request() = request
    override fun queueSize() = 0L
    override fun send(text: String): Boolean = error("client 不可送出資料訊息")
    override fun send(bytes: ByteString): Boolean = error("client 不可送出資料訊息")
    override fun close(code: Int, reason: String?) = true
    override fun cancel() {
      cancelled = true
    }

    fun open() = listener.onOpen(this, Response.Builder().request(request)
      .protocol(Protocol.HTTP_1_1).code(101).message("switching").build())
    fun message() = listener.onMessage(this, """{"type":"resync"}""")
    fun closing(code: Int) = listener.onClosing(this, code, "")
    fun refuse(code: Int) = listener.onFailure(this, IOException(), Response.Builder().request(request)
      .protocol(Protocol.HTTP_1_1).code(code).message("refused").build())
  }

  private val sockets = CopyOnWriteArrayList<FakeSocket>()
  private val factory = WebSocket.Factory { request, listener -> FakeSocket(request, listener).also { sockets += it } }

  private suspend fun until(condition: () -> Boolean) = withTimeout(10_000) { while (!condition()) delay(20) }

  private fun follow(server: String, reread: suspend () -> Unit = {}, test: suspend CoroutineScope.() -> Unit) = runBlocking {
    val job = launch(Dispatchers.Default) { followEvents({ eventsRequest(server, "secret") }, reread, factory) }
    try {
      test()
    } finally {
      job.cancel()
      job.join()
    }
  }

  @Test
  fun tokenIsSentOnlyInTheHeader() {
    val request = eventsRequest("https://save.example.com", "secret")
    assertEquals("Bearer secret", request.header("Authorization"))
    assertFalse(request.url.toString().contains("secret"))
    assertNull(request.url.query)
  }

  @Test
  fun backoffGrowsAndStaysWithinOneMinute() {
    repeat(100) {
      assertTrue(backoffMillis(0) in 500L..1_000L)
      assertTrue(backoffMillis(3) in 4_000L..8_000L)
      assertTrue(backoffMillis(1_000) in 30_000L..60_000L)
    }
  }

  @Test
  fun burstOfHintsCausesOneReread() {
    val reads = AtomicInteger()
    follow("https://burst.example.com", { reads.incrementAndGet() }) {
      until { sockets.size == 1 }
      assertEquals(1, reads.get())
      repeat(20) { sockets[0].message() }
      until { reads.get() == 2 }
      delay(1_500)
      assertEquals(2, reads.get())
    }
    assertTrue("離開前景必須關閉連線", sockets[0].cancelled)
  }

  @Test
  fun expiredTokenRereadsBeforeReconnecting() {
    val order = CopyOnWriteArrayList<String>()
    follow("https://expired.example.com", { order += "reread ${sockets.size}" }) {
      until { sockets.size == 1 }
      sockets[0].closing(4401)
      until { sockets.size == 2 }
      assertEquals(listOf("reread 0", "reread 1"), order.toList())
      assertTrue(sockets[0].cancelled)
    }
  }

  @Test
  fun replacedConnectionAndOldServerDoNotReconnect() {
    follow("https://replaced.example.com") {
      until { sockets.size == 1 }
      sockets[0].closing(4409)
      delay(2_000)
      assertEquals(1, sockets.size)
    }
    sockets.clear()
    follow("https://legacy.example.com") {
      until { sockets.size == 1 }
      sockets[0].refuse(404)
      delay(2_000)
      assertEquals(1, sockets.size)
    }
  }

  @Test
  fun successfulOpenResetsBackoffWithoutWaitingForAHint() {
    follow("https://open.example.com") {
      until { sockets.size == 1 }
      sockets[0].open()
      sockets[0].closing(1001)
      until { sockets.size == 2 }
    }
  }

  @Test
  fun lostSessionStopsFollowing() = runBlocking {
    val failure = runCatching {
      withTimeout(5_000) {
        followEvents({ null }, { throw ApiError(401, "token_invalid", "") }, factory)
      }
    }.exceptionOrNull()
    assertEquals(401, (failure as ApiError).status)
    assertTrue(sockets.isEmpty())
  }
}
