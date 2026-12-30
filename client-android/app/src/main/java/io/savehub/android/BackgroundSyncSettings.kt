package io.savehub.android

import android.Manifest
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import java.time.ZoneId
import java.time.format.DateTimeFormatter

@Composable
fun BackgroundSyncSettings(state: BackgroundState, change: (enabled: Boolean, unmetered: Boolean, charging: Boolean, backgroundKiB: Int) -> Unit) {
  // 拒絕通知仍可排程，待處理事項會留在這個面板。
  val askNotifications = rememberLauncherForActivityResult(RequestPermission()) {}
  Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
    Option("背景同步", state.enabled) {
      if (it && Build.VERSION.SDK_INT >= 33) askNotifications.launch(Manifest.permission.POST_NOTIFICATIONS)
      change(it, state.unmetered, state.charging, state.backgroundKiB)
    }
    if (!state.enabled) {
      Note("預設關閉，只在你手動操作時同步。開啟後約每 6 小時檢查一次已綁定的遊戲。")
      return@Column
    }
    Option("只使用不計量網路（例如 Wi-Fi）", state.unmetered) { change(true, it, state.charging, state.backgroundKiB) }
    Option("只在充電時執行", state.charging) { change(true, state.unmetered, it, state.backgroundKiB) }
    var text by rememberSaveable(state.backgroundKiB) { mutableStateOf(state.backgroundKiB.toString()) }
    val limit = text.toIntOrNull()
    OutlinedTextField(
      value = text, onValueChange = { text = it.filter(Char::isDigit).take(10) },
      label = { Text("背景上下載合計上限（KiB/s）") },
      keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
      singleLine = true, isError = limit == null, modifier = Modifier.fillMaxWidth()
    )
    Note("0 表示不限速。下次背景工作起生效，手動同步不受影響。")
    OutlinedButton(enabled = limit != null && limit != state.backgroundKiB,
      onClick = { change(true, state.unmetered, state.charging, checkNotNull(limit)) }) { Text("儲存限速") }
    Note("只上傳新增或變更的存檔，或下載本機沒有的檔案。需要選邊、覆寫或移除時會通知你處理，不會自動決定。")
    state.lastRun?.let {
      Note("上次檢查　${DateTimeFormatter.ofPattern("yyyy/MM/dd HH:mm").format(it.atZone(ZoneId.systemDefault()))}")
    }
    if (state.retrying) Note("部分遊戲暫時無法同步，稍後會再試。")
    if (state.attention.isNotEmpty()) Text(state.attention, color = MaterialTheme.colorScheme.error)
  }
}

@Composable
private fun Option(label: String, checked: Boolean, change: (Boolean) -> Unit) {
  Row(
    Modifier.fillMaxWidth().toggleable(value = checked, role = Role.Switch, onValueChange = change),
    verticalAlignment = Alignment.CenterVertically
  ) {
    Text(label, Modifier.weight(1f))
    Switch(checked = checked, onCheckedChange = null)
  }
}

@Composable
private fun Note(text: String) {
  Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}
