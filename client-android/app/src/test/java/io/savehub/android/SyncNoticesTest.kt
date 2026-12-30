package io.savehub.android

import android.app.Application
import android.app.NotificationManager
import android.content.Intent
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.withLock
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class SyncNoticesTest {
  @Test fun oldNotificationsCannotCancelTheNextTransferEvenWithTheSameLabel() {
    val app: Application = RuntimeEnvironment.getApplication()
    val notices = SyncNotices(app)
    val api = SyncRuntime.api(app)
    val receiver = CancelTransferReceiver()
    fun cancel(transfer: Transfer) = notices.foreground(transfer).notification.actions.single().actionIntent
    val first = Transfer("背景同步")
    val old = api.track(first) { cancel(first) }
    val next = Transfer("背景同步")
    api.track(next) {
      val current = cancel(next)
      receiver.onReceive(app, shadowOf(old).savedIntent)
      next.check()
      // 升級前的通知沒有識別碼，也不可取消新的傳輸。
      receiver.onReceive(app, Intent(app, CancelTransferReceiver::class.java))
      next.check()
      assertNotEquals(old, current)
      assertEquals(current, cancel(next))
      receiver.onReceive(app, shadowOf(current).savedIntent)
      assertThrows(TransferCancelled::class.java) { next.check() }
    }
  }

  @Test fun aScreenWaitingForTheSyncLockCannotCancelTheCurrentTransfer() = runBlocking {
    val app: Application = RuntimeEnvironment.getApplication()
    val api = SyncRuntime.api(app)
    SyncRuntime.operations.withLock {
      // 即使兩個畫面的操作同名，也只能取消自己的傳輸。
      api.track(Transfer("開啟遊戲庫")) {
        val model = SaveHubModel(app)
        try {
          assertNotNull(model.screen.busy)
          assertNull(model.transfer.value)
        } finally {
          model.viewModelScope.cancel()
        }
      }
    }
  }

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
