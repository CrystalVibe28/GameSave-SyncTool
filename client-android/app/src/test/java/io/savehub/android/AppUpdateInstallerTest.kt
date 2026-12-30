package io.savehub.android

import android.app.Application
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class AppUpdateInstallerTest {
  private val app: Application = RuntimeEnvironment.getApplication()

  @Test
  fun readsInstalledPackageAndUnknownSourcesIntent() {
    val installer = AppUpdateInstaller(app)
    val installed = installer.installed()
    assertEquals(UPDATE_PACKAGE, installed.packageName)
    assertEquals(app.packageManager.getPackageInfo(app.packageName, 0).versionName, installed.versionName)
    val intent = installer.unknownSourcesIntent()
    assertEquals("package:$UPDATE_PACKAGE", intent.data.toString())
    shadowOf(app.packageManager).setCanRequestPackageInstalls(false)
    assertFalse(installer.canRequestInstalls())
    shadowOf(app.packageManager).setCanRequestPackageInstalls(true)
    assertTrue(installer.canRequestInstalls())
  }
}
