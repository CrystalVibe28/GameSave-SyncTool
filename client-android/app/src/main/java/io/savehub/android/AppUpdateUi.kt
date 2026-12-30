package io.savehub.android

import android.text.format.Formatter
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.Button
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp

internal enum class AppUpdatePhase {
  IDLE, CHECKING, UP_TO_DATE, AVAILABLE, DOWNLOADING, READY, INSTALLING, FAILED
}

internal data class AppUpdateUiState(
  val settings: AppUpdateSettings = AppUpdateSettings(),
  val installedVersion: String = "",
  val phase: AppUpdatePhase = AppUpdatePhase.IDLE,
  val release: AppRelease? = null,
  val downloaded: Long = 0,
  val total: Long = 0,
  val message: String? = null,
  val canInstallPackages: Boolean = true
)

@Composable
internal fun AppUpdatePanel(model: SaveHubModel, installBlocked: Boolean) {
  val state = model.update
  val context = LocalContext.current
  var expanded by rememberSaveable { mutableStateOf(false) }
  Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
    Row(verticalAlignment = Alignment.CenterVertically) {
      Text("應用程式更新 · ${state.installedVersion}", Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
      TextButton(onClick = { expanded = !expanded }) { Text(if (expanded) "收合" else "更新設定") }
    }
    if (expanded) {
      UpdateOption("啟動時自動檢查更新", state.settings.autoCheck) {
        model.setUpdateSettings(state.settings.copy(autoCheck = it))
      }
      UpdateOption("發現新版時自動下載", state.settings.autoDownload) {
        model.setUpdateSettings(state.settings.copy(autoDownload = it))
      }
      Text(
        "僅從 GitHub 下載穩定版。驗證檔案與簽章後，仍需你確認安裝。",
        style = MaterialTheme.typography.bodyMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant
      )
    }
    when (state.phase) {
      AppUpdatePhase.CHECKING -> Text("正在檢查 GitHub 穩定版…")
      AppUpdatePhase.UP_TO_DATE -> Text("目前已是最新穩定版。")
      AppUpdatePhase.AVAILABLE -> Text("有新版本 ${state.release?.tag} 可供下載。")
      AppUpdatePhase.DOWNLOADING -> {
        Text("正在下載 ${state.release?.tag ?: "更新"}")
        if (state.total > 0) {
          LinearProgressIndicator(
            progress = { (state.downloaded.toFloat() / state.total).coerceIn(0f, 1f) },
            modifier = Modifier.fillMaxWidth()
          )
          Text("${Formatter.formatFileSize(context, state.downloaded)} / ${Formatter.formatFileSize(context, state.total)}")
        } else LinearProgressIndicator(Modifier.fillMaxWidth())
      }
      AppUpdatePhase.READY -> Text("已下載並驗證 ${state.release?.tag}，可以開始安裝。")
      AppUpdatePhase.INSTALLING -> Text("請在系統畫面確認安裝。")
      AppUpdatePhase.FAILED, AppUpdatePhase.IDLE -> Unit
    }
    state.message?.let {
      Text(it, color = if (state.phase == AppUpdatePhase.FAILED) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface)
    }
    if (needsInstallPermissionPrompt(state.phase == AppUpdatePhase.READY, state.canInstallPackages)) {
      Text("安裝前需要允許 SaveHub 安裝未知應用程式。", color = MaterialTheme.colorScheme.error)
    }
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), modifier = Modifier.fillMaxWidth()) {
      OutlinedButton(
        onClick = model::checkUpdate,
        enabled = state.phase != AppUpdatePhase.CHECKING && state.phase != AppUpdatePhase.DOWNLOADING &&
          state.phase != AppUpdatePhase.INSTALLING,
        modifier = Modifier.weight(1f)
      ) { Text("檢查更新") }
      if (state.phase == AppUpdatePhase.AVAILABLE || (state.phase == AppUpdatePhase.FAILED && state.release != null)) {
        Button(onClick = model::downloadUpdate, modifier = Modifier.weight(1f)) { Text("下載更新") }
      }
      if (state.phase == AppUpdatePhase.DOWNLOADING) {
        OutlinedButton(onClick = model::cancelUpdateDownload, modifier = Modifier.weight(1f)) { Text("取消下載") }
      }
      if (state.phase == AppUpdatePhase.READY) {
        Button(
          onClick = { if (state.canInstallPackages) model.installUpdate() else model.openUnknownSources() },
          enabled = !installBlocked,
          modifier = Modifier.weight(1f)
        ) { Text(if (state.canInstallPackages) "安裝更新" else "開啟安裝權限") }
      }
    }
    if (installBlocked && state.phase == AppUpdatePhase.READY) {
      Text(
        "同步、還原或復原進行中時不能安裝更新，以免中斷存檔寫入。",
        style = MaterialTheme.typography.bodyMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant
      )
    }
  }
}

@Composable
private fun UpdateOption(label: String, checked: Boolean, change: (Boolean) -> Unit) {
  Row(
    Modifier.fillMaxWidth().toggleable(value = checked, role = Role.Switch, onValueChange = change),
    verticalAlignment = Alignment.CenterVertically
  ) {
    Text(label, Modifier.weight(1f))
    Switch(checked = checked, onCheckedChange = null)
  }
}
