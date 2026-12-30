package io.savehub.android

import android.app.Application
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class AppUpdateStoreTest {
  private val app: Application = RuntimeEnvironment.getApplication()

  @Test
  fun settingsDefaultOffAndPersist() {
    val store = AppUpdateStore(app)
    assertEquals(AppUpdateSettings(), store.settings())
    store.save(AppUpdateSettings(autoCheck = true, autoDownload = true))
    val reloaded = AppUpdateStore(app)
    assertTrue(reloaded.settings().autoCheck)
    assertTrue(reloaded.settings().autoDownload)
    reloaded.save(AppUpdateSettings(autoCheck = true, autoDownload = false))
    assertTrue(AppUpdateStore(app).settings().autoCheck)
    assertFalse(AppUpdateStore(app).settings().autoDownload)
  }

  @Test
  fun notModifiedReusesCachedReleaseWithoutRedirect() {
    val store = AppUpdateStore(app)
    val url = "https://github.com/CrystalVibe28/GameSave-SyncTool/releases/download/v0.0.3/$UPDATE_APK_NAME"
    store.saveReleaseCache("tag", """
      {"tag_name":"v0.0.3","assets":[{"name":"$UPDATE_APK_NAME","state":"uploaded",
        "browser_download_url":"$url","size":123,"digest":"sha256:${"b".repeat(64)}"}]}
    """.trimIndent())
    val client = AppUpdateClient("test", store) {
      object : javax.net.ssl.HttpsURLConnection(java.net.URL(it)) {
        override fun connect() = Unit
        override fun disconnect() = Unit
        override fun usingProxy() = false
        override fun getCipherSuite() = ""
        override fun getLocalCertificates() = null
        override fun getServerCertificates() = null
        override fun getHeaderField(name: String?) = null
        override fun getResponseCode(): Int {
          assertEquals("tag", getRequestProperty("If-None-Match"))
          return 304
        }
      }
    }
    assertEquals("0.0.3", client.fetchLatest().versionName)
  }

  @Test
  fun cachesReleaseBodyAndRateLimit() {
    val store = AppUpdateStore(app)
    assertNull(store.cachedRelease())
    store.saveReleaseCache("W/\"abc\"", """{"tag_name":"v0.0.3"}""")
    assertEquals("W/\"abc\"" to """{"tag_name":"v0.0.3"}""", store.cachedRelease())
    store.saveRateLimitUntil(1_800_000_000_000)
    assertEquals(1_800_000_000_000, AppUpdateStore(app).rateLimitUntil())
  }
}
