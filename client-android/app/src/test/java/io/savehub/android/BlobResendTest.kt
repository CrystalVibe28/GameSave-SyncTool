package io.savehub.android

import android.app.Application
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.net.URL
import javax.net.ssl.HttpsURLConnection

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class BlobResendTest {
  private val app: Application = RuntimeEnvironment.getApplication()
  private val sent = mutableListOf<String>()

  private inner class Connection(url: String) : HttpsURLConnection(URL(url)) {
    private val status by lazy {
      val put = requestMethod == "PUT"
      sent += "$requestMethod ${getURL().path}"
      if (put && sent.count { it.startsWith("PUT") } == 1) 401 else if (put) 204 else 200
    }
    override fun getResponseCode() = status
    override fun getOutputStream() = ByteArrayOutputStream()
    override fun getInputStream() =
      ByteArrayInputStream("""{"accessToken":"a","refreshToken":"r"}""".toByteArray())
    override fun getErrorStream() =
      ByteArrayInputStream("""{"error":{"code":"token_expired","message":"逾期"}}""".toByteArray())
    override fun getHeaderField(name: String?): String? = null
    override fun getHeaderFields() = emptyMap<String, List<String>>()
    override fun connect() = Unit
    override fun disconnect() = Unit
    override fun usingProxy() = false
    override fun getCipherSuite() = ""
    override fun getLocalCertificates() = null
    override fun getServerCertificates() = emptyArray<java.security.cert.Certificate>()
  }

  private val api = object : Api(object : SessionStore(app) {
    override fun save(session: JSONObject) = Unit
    override fun load() = JSONObject("""
      {"server":"https://save.example.com","user":"tester","userId":"u1","deviceId":"d1","refreshToken":"r"}
    """)
  }) {
    override fun connect(url: String) = Connection(url)
  }

  @Test
  fun expiredTokenRechecksBeforeSendingTheChunkAgain() {
    api.restore()
    var checks = 0
    assertTrue(api.putBlob("h", ByteArray(2), 0, 2) { checks++ })
    assertEquals(2, checks)
    assertEquals(2, sent.count { it.startsWith("PUT") })
  }

  @Test
  fun changedServerFoundAfterRefreshStopsTheResend() {
    api.restore()
    var checks = 0
    assertThrows(IllegalStateException::class.java) {
      api.putBlob("h", ByteArray(2), 0, 2) { check(++checks == 1) { "NAS 已變更" } }
    }
    assertEquals(1, sent.count { it.startsWith("PUT") })
  }
}
