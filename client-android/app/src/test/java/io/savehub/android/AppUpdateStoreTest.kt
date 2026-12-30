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
  fun cachesReleaseBodyAndRateLimit() {
    val store = AppUpdateStore(app)
    assertNull(store.cachedRelease())
    store.saveReleaseCache("W/\"abc\"", """{"tag_name":"v0.0.3"}""")
    assertEquals("W/\"abc\"" to """{"tag_name":"v0.0.3"}""", store.cachedRelease())
    store.saveRateLimitUntil(1_800_000_000_000)
    assertEquals(1_800_000_000_000, AppUpdateStore(app).rateLimitUntil())
  }
}
