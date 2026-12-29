package io.savehub.android

import android.app.Application
import android.app.NotificationManager
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class SyncNoticesTest {
  @Test fun onlyAttentionNotificationsOpenTheIssueFilter() {
    val app: Application = RuntimeEnvironment.getApplication()
    val notices = SyncNotices(app)
    val progress = notices.foreground(Transfer("同步中")).notification.contentIntent
    notices.attention(listOf("遊戲：需要選版"))
    val manager = checkNotNull(app.getSystemService(NotificationManager::class.java))
    val open = manager.activeNotifications.single().notification.contentIntent
    assertNotEquals(progress, open)
    val intent = shadowOf(open).savedIntent
    assertEquals(MainActivity::class.java.name, intent.component?.className)
    assertEquals("io.savehub.android.SHOW_ATTENTION", intent.action)
  }
}
