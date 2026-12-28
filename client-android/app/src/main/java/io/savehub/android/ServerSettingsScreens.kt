package io.savehub.android

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import java.time.ZoneId
import java.time.format.DateTimeFormatter

private val settingsSpacing = Arrangement.spacedBy(12.dp)
private val settingsInsets = PaddingValues(bottom = 30.dp)

@Composable
private fun SettingsPanel(content: @Composable ColumnScope.() -> Unit) {
  Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.large) {
    Column(Modifier.padding(18.dp), verticalArrangement = Arrangement.spacedBy(10.dp), content = content)
  }
}

@Composable
private fun SettingsHeading(title: String) {
  Text(title, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
}

@Composable
private fun SettingsHint(text: String) {
  Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun SettingsField(
  label: String,
  value: String,
  type: KeyboardType = KeyboardType.Text,
  singleLine: Boolean = true,
  minLines: Int = 1,
  maxLines: Int = if (singleLine) 1 else 6,
  enabled: Boolean = true,
  onChange: (String) -> Unit
) {
  OutlinedTextField(
    value = value,
    onValueChange = onChange,
    label = { Text(label) },
    singleLine = singleLine,
    minLines = minLines,
    maxLines = maxLines,
    enabled = enabled,
    keyboardOptions = KeyboardOptions(keyboardType = type),
    modifier = Modifier.fillMaxWidth(),
    visualTransformation = if (type == KeyboardType.Password) {
      PasswordVisualTransformation()
    } else {
      VisualTransformation.None
    }
  )
}

private fun formatSettingsTime(value: String): String = runCatching {
  val time = instantOf(value).atZone(ZoneId.systemDefault())
  DateTimeFormatter.ofPattern("yyyy/MM/dd HH:mm:ss").format(time)
}.getOrDefault(value)

@Composable
fun SessionExpiredBanner(onRelogin: () -> Unit) {
  Surface(
    modifier = Modifier.fillMaxWidth(),
    shape = MaterialTheme.shapes.medium,
    color = MaterialTheme.colorScheme.errorContainer
  ) {
    Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
      Text(
        "登入工作階段已失效",
        style = MaterialTheme.typography.titleSmall,
        fontWeight = FontWeight.Bold,
        color = MaterialTheme.colorScheme.onErrorContainer
      )
      Text(
        "可能已在其他裝置修改密碼、撤銷此裝置或登入憑證已過期。請登出並重新登入；本機存檔與備份不受影響。",
        style = MaterialTheme.typography.bodyMedium,
        color = MaterialTheme.colorScheme.onErrorContainer
      )
      Button(onClick = onRelogin) { Text("登出並重新登入") }
    }
  }
}

@Composable
fun StorageCompactSummary(storage: StorageInfo) {
  val quotaLine = when {
    storage.hasQuotaInfo && storage.quotaBytes != null && storage.quotaUsedBytes != null ->
      "儲存配額　${formatByteCount(storage.quotaUsedBytes)} / ${formatByteCount(storage.quotaBytes)}"
    storage.hasQuotaInfo && storage.quotaBytes == null ->
      "儲存配額　無限制（已計入 ${formatByteCount(storage.quotaUsedBytes ?: storage.usedBytes)}）"
    else ->
      "伺服器用量　${formatByteCount(storage.usedBytes)} · NAS 可用 ${formatByteCount(storage.freeBytes)}"
  }
  val warn = storage.uploadBlockedReason != null || storage.isQuotaNearLimit
  Text(
    quotaLine,
    style = MaterialTheme.typography.bodyMedium,
    color = if (warn) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant
  )
  storage.uploadBlockedReason?.let {
    Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
  }
}

@Composable
fun TargetRuleSummary(target: Target) {
  if (!target.directory) {
    SettingsHint("單一檔案目標不套用篩選規則")
    return
  }
  val includes = remember(target.includes) { runCatching { parseStoredPatterns(target.includes) }.getOrDefault(emptyList()) }
  val excludes = remember(target.excludes) { runCatching { parseStoredPatterns(target.excludes) }.getOrDefault(emptyList()) }
  val legacyCount = remember(includes, excludes) {
    legacyPatterns(includes).size + legacyPatterns(excludes).size
  }
  SettingsHint("篩選規則　包含 ${includes.size} 條 · 排除 ${excludes.size} 條")
  if (legacyCount > 0) {
    Text(
      "含 $legacyCount 條舊版非跨平台規則，Android 掃描時會中止；可編輯規則逐步替換。",
      style = MaterialTheme.typography.bodySmall,
      color = MaterialTheme.colorScheme.error
    )
  }
}

@Composable
fun TargetRulesDialog(
  target: Target,
  hasPendingUpload: Boolean,
  awaitingConfirm: Boolean = false,
  resumableUpload: Boolean = false,
  recommendedHint: String? = null,
  onDismiss: () -> Unit,
  onSave: (List<String>, List<String>) -> Unit
) {
  val originalIncludes = remember(target.id, target.includes) {
    runCatching { parseStoredPatterns(target.includes) }.getOrDefault(emptyList())
  }
  val originalExcludes = remember(target.id, target.excludes) {
    runCatching { parseStoredPatterns(target.excludes) }.getOrDefault(emptyList())
  }
  val originalLegacyIncludes = remember(originalIncludes) { legacyPatterns(originalIncludes) }
  val originalLegacyExcludes = remember(originalExcludes) { legacyPatterns(originalExcludes) }

  var includeText by rememberSaveable(target.id, target.includes) {
    mutableStateOf(originalIncludes.joinToString("\n"))
  }
  var excludeText by rememberSaveable(target.id, target.excludes) {
    mutableStateOf(originalExcludes.joinToString("\n"))
  }
  var pendingAcknowledged by remember(target.id, hasPendingUpload) { mutableStateOf(false) }

  val parsedIncludes = remember(includeText, originalIncludes) {
    parsePatternLines(includeText, originalIncludes.toSet())
  }
  val parsedExcludes = remember(excludeText, originalExcludes) {
    parsePatternLines(excludeText, originalExcludes.toSet())
  }
  val includeCheck = remember(parsedIncludes, originalIncludes) {
    validateTargetPatterns("包含規則", parsedIncludes, originalIncludes)
  }
  val excludeCheck = remember(parsedExcludes, originalExcludes) {
    validateTargetPatterns("排除規則", parsedExcludes, originalExcludes)
  }
  val canSave = includeCheck.valid && excludeCheck.valid && (!hasPendingUpload || pendingAcknowledged)

  AlertDialog(
    onDismissRequest = onDismiss,
    title = { Text("編輯「${target.key}」篩選規則") },
    text = {
      Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = settingsSpacing) {
        if (!recommendedHint.isNullOrBlank()) {
          Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = MaterialTheme.shapes.small,
            color = MaterialTheme.colorScheme.secondaryContainer
          ) {
            Text(recommendedHint, Modifier.padding(10.dp), style = MaterialTheme.typography.bodySmall)
          }
        }
        SettingsHint("每行一條規則，相對於目標目錄且不分大小寫。支援一般名稱與 /、每段最多一個 *、開頭 **/ 與結尾 /**（例如 **/*、**/*.sav、cache/**、*.tmp）。")
        SettingsHint("不支援 ?、[]、{} 與 \\；例如 *.{sav,dat} 請拆成 *.sav 與 *.dat 兩行。新增排除規則只會停止同步符合的檔案，不會刪除本機存檔。")
        if (originalLegacyIncludes.isNotEmpty() || originalLegacyExcludes.isNotEmpty()) {
          Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = MaterialTheme.shapes.small,
            color = MaterialTheme.colorScheme.secondaryContainer
          ) {
            Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
              Text("偵測到舊版伺服器規則", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
              SettingsHint("原欄位既有舊規則可原樣保留送回，方便逐步替換；但 Android 掃描遇到非跨平台舊規則時仍會中止。")
              if (originalLegacyIncludes.isNotEmpty()) {
                SettingsHint("原包含舊規則：${originalLegacyIncludes.joinToString("、")}")
              }
              if (originalLegacyExcludes.isNotEmpty()) {
                SettingsHint("原排除舊規則：${originalLegacyExcludes.joinToString("、")}")
              }
            }
          }
        }
        SettingsField(
          label = "包含規則（includePatterns，留空表示全部包含）",
          value = includeText,
          singleLine = false,
          minLines = 3,
          maxLines = 6
        ) { includeText = it }
        includeCheck.error?.let {
          Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
        }
        SettingsField(
          label = "排除規則（excludePatterns）",
          value = excludeText,
          singleLine = false,
          minLines = 3,
          maxLines = 6
        ) { excludeText = it }
        excludeCheck.error?.let {
          Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
        }
        if (includeCheck.keptLegacy.isNotEmpty() || excludeCheck.keptLegacy.isNotEmpty()) {
          val kept = includeCheck.keptLegacy + excludeCheck.keptLegacy
          SettingsHint("將原樣保留 ${kept.size} 條既有舊規則：${kept.joinToString("、")}")
        }
        if (hasPendingUpload) {
          Row(verticalAlignment = Alignment.CenterVertically) {
            Checkbox(checked = pendingAcknowledged, onCheckedChange = { pendingAcknowledged = it })
            Text(
              pendingUploadWarning(awaitingConfirm, resumableUpload)
                ?: "此遊戲有未完成的上傳作業，儲存新規則會變更設定版本，我確認仍要儲存",
              style = MaterialTheme.typography.bodySmall,
              color = MaterialTheme.colorScheme.error
            )
          }
        }
      }
    },
    confirmButton = {
      Button(
        onClick = { onSave(parsedIncludes, parsedExcludes) },
        enabled = canSave
      ) { Text("儲存規則") }
    },
    dismissButton = { TextButton(onClick = onDismiss) { Text("取消") } }
  )
}

@Composable
fun ServerSettingsScreen(
  model: SaveHubModel,
  state: Screen,
  settings: ServerSettingsState
) {
  val expired = settings.sessionExpired || state.sessionExpired
  val disabled = expired || state.busy != null
  var revoking by remember { mutableStateOf<DeviceInfo?>(null) }
  var currentPassword by remember { mutableStateOf("") }
  var newPassword by remember { mutableStateOf("") }
  var confirmPassword by remember { mutableStateOf("") }

  val passwordError = remember(currentPassword, newPassword, confirmPassword) {
    if (currentPassword.isEmpty() && newPassword.isEmpty() && confirmPassword.isEmpty()) null
    else validatePasswordChange(currentPassword, newPassword, confirmPassword)
  }

  LazyColumn(contentPadding = settingsInsets, verticalArrangement = settingsSpacing) {
    if (expired) {
      item { SessionExpiredBanner(onRelogin = model::logout) }
    }
    if (settings.pendingUploadGames.isNotEmpty()) {
      item {
        val confirmNames = state.games.filter { it.id in state.pendingConfirmGameIds }.map { it.name }
        val resumeNames = state.games.filter { it.id in state.resumableUploadGameIds }.map { it.name }
        Surface(
          modifier = Modifier.fillMaxWidth(),
          shape = MaterialTheme.shapes.medium,
          color = MaterialTheme.colorScheme.secondaryContainer
        ) {
          Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text("偵測到尚未完成的上傳作業", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
            pendingUploadWarning(confirmNames.isNotEmpty(), resumeNames.isNotEmpty())?.let { SettingsHint(it) }
            if (confirmNames.isNotEmpty()) SettingsHint("待確認：${confirmNames.joinToString("、")}")
            if (resumeNames.isNotEmpty()) SettingsHint("單純續傳：${resumeNames.joinToString("、")}")
          }
        }
      }
    }

    // 1. 儲存空間與配額
    item {
      SettingsPanel {
        SettingsHeading("儲存空間與配額")
        settings.storageError?.let { error ->
          Text(error, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium)
          OutlinedButton(onClick = model::refreshServerSettings, enabled = !disabled) { Text("重試讀取") }
        }
        settings.storage?.let { storage ->
          Text(
            "儲存區狀態　${storage.statusLabel}",
            color = if (storage.status == "ok") MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.error,
            fontWeight = FontWeight.Medium
          )
          SettingsHint("個人健康存檔用量（去重後）　${formatByteCount(storage.usedBytes)}")
          SettingsHint("NAS 磁碟空間　可用 ${formatByteCount(storage.freeBytes)} / 總計 ${formatByteCount(storage.totalBytes)}")
          HorizontalDivider()
          if (storage.hasQuotaInfo) {
            if (storage.quotaBytes != null) {
              val used = storage.quotaUsedBytes ?: storage.usedBytes
              Text(
                "使用者儲存配額　${formatByteCount(used)} / ${formatByteCount(storage.quotaBytes)}",
                color = if (storage.isQuotaExceeded || storage.isQuotaNearLimit) {
                  MaterialTheme.colorScheme.error
                } else {
                  MaterialTheme.colorScheme.onSurface
                },
                fontWeight = FontWeight.Medium
              )
              val fraction = (storage.quotaRatio ?: 0.0).toFloat().coerceIn(0f, 1f)
              LinearProgressIndicator(
                progress = { fraction },
                modifier = Modifier.fillMaxWidth(),
                color = if (storage.isQuotaExceeded || storage.isQuotaNearLimit) {
                  MaterialTheme.colorScheme.error
                } else {
                  MaterialTheme.colorScheme.primary
                }
              )
              if (storage.isQuotaExceeded) {
                Text(
                  "已達配額上限，上傳會收到 quota_exceeded 並中止。請調整遊戲保留策略或等待寬限期清理。",
                  style = MaterialTheme.typography.bodySmall,
                  color = MaterialTheme.colorScheme.error
                )
              } else if (storage.isQuotaNearLimit) {
                Text(
                  "配額使用率已達 80% 以上，建議檢視各遊戲保留策略或不需要的歷史版本。",
                  style = MaterialTheme.typography.bodySmall,
                  color = MaterialTheme.colorScheme.error
                )
              }
              SettingsHint("計入配額的去重容量包含寬限期內的軟刪除遊戲、待清理版本、無引用檔案與待修復紀錄。")
            } else {
              Text("使用者儲存配額　無限制", fontWeight = FontWeight.Medium)
              storage.quotaUsedBytes?.let { used ->
                SettingsHint("計入配額去重容量　${formatByteCount(used)}（含寬限期內項目）")
              }
            }
          } else {
            SettingsHint("此伺服器版本未回傳配額欄位（quotaBytes / quotaUsedBytes），僅顯示 NAS 磁碟與個人用量。")
          }
          storage.uploadBlockedReason?.let { reason ->
            Text(reason, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
          }
        }
      }
    }

    // 2. 已登入裝置管理
    item {
      SettingsPanel {
        SettingsHeading("裝置管理 · ${settings.devices.size}")
        SettingsHint("撤銷裝置會立即使其工作階段失效並移除遠端目標綁定；該裝置先前建立的歷史版本與本機存檔都會保留。")
        settings.devicesError?.let { error ->
          Text(error, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium)
          OutlinedButton(onClick = model::refreshServerSettings, enabled = !disabled) { Text("重試讀取裝置") }
        }
        if (settings.devices.isEmpty() && settings.devicesError == null) {
          SettingsHint("目前沒有已登入的裝置紀錄。")
        }
        for (device in settings.devices) {
          HorizontalDivider()
          Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
              Text(device.name, Modifier.weight(1f), fontWeight = FontWeight.Bold)
              if (device.isCurrent) {
                Text("目前裝置", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.labelMedium)
              }
            }
            SettingsHint("平台　${device.platformLabel}")
            SettingsHint("最後活動　${formatSettingsTime(device.lastSeenAt)}")
            SettingsHint("加入時間　${formatSettingsTime(device.createdAt)}")
            OutlinedButton(
              onClick = { revoking = device },
              enabled = !disabled
            ) {
              Text(if (device.isCurrent) "撤銷此裝置並登出" else "撤銷裝置")
            }
          }
        }
      }
    }

    // 3. 已刪除遊戲（寬限期救回）
    item {
      SettingsPanel {
        SettingsHeading("已刪除的遊戲（寬限期內救回）")
        SettingsHint("刪除的遠端遊戲會保留在寬限期（預設 7 天）內，期滿後連同伺服器歷史版本永久刪除。刪除遠端遊戲不會影響本機存檔。")
        settings.deletedGamesError?.let { error ->
          Text(error, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium)
          OutlinedButton(onClick = model::refreshServerSettings, enabled = !disabled) { Text("重試讀取") }
        }
        if (settings.deletedGames.isEmpty() && settings.deletedGamesError == null) {
          SettingsHint("目前沒有寬限期內可救回的遊戲。")
        }
        for (deleted in settings.deletedGames) {
          HorizontalDivider()
          Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(deleted.name, fontWeight = FontWeight.Bold)
            deleted.deletedAt?.let { SettingsHint("刪除時間　${formatSettingsTime(it)}") }
            if (deleted.latestAt != null) {
              SettingsHint("最後版本　${deleted.latestDevice ?: "未知裝置"} · ${formatSettingsTime(deleted.latestAt)} · ${deleted.fileCount} 個檔案")
            }
            Button(
              onClick = { model.restoreDeletedGame(deleted) },
              enabled = !disabled
            ) { Text("救回遊戲") }
          }
        }
      }
    }

    // 4. 修改密碼
    item {
      SettingsPanel {
        SettingsHeading("修改密碼")
        SettingsHint("修改成功後，其他裝置的登入工作階段會立即失效並須重新登入；目前這台裝置不受影響。新密碼須為 8 到 128 個字元。")
        SettingsField("目前密碼", currentPassword, KeyboardType.Password, enabled = !disabled) {
          currentPassword = it
        }
        SettingsField("新密碼（8–128 字元）", newPassword, KeyboardType.Password, enabled = !disabled) {
          newPassword = it
        }
        SettingsField("確認新密碼", confirmPassword, KeyboardType.Password, enabled = !disabled) {
          confirmPassword = it
        }
        passwordError?.let {
          Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
        }
        val canSubmitPassword = !disabled &&
          currentPassword.isNotEmpty() &&
          newPassword.isNotEmpty() &&
          confirmPassword.isNotEmpty() &&
          passwordError == null
        Button(
          onClick = {
            val cur = currentPassword
            val next = newPassword
            val confirm = confirmPassword
            currentPassword = ""
            newPassword = ""
            confirmPassword = ""
            model.changePassword(cur, next, confirm)
          },
          enabled = canSubmitPassword,
          modifier = Modifier.fillMaxWidth()
        ) { Text("更新密碼") }
      }
    }
  }

  revoking?.let { device ->
    var confirmCurrent by remember(device.id) { mutableStateOf(false) }
    val needsCheck = device.isCurrent
    AlertDialog(
      onDismissRequest = { revoking = null },
      title = { Text(if (device.isCurrent) "撤銷目前使用的裝置？" else "撤銷裝置「${device.name}」？") },
      text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = settingsSpacing) {
          SettingsHint("裝置名稱　${device.name}（${device.platformLabel}）")
          if (device.isCurrent) {
            Text(
              "你正在撤銷目前使用的這台裝置。確認後此裝置會立即登出、清除本機工作階段，並移除伺服器上此裝置的目標綁定。",
              color = MaterialTheme.colorScheme.error
            )
            if (settings.pendingUploadGames.isNotEmpty()) {
              Text(
                pendingUploadWarning(
                  state.pendingConfirmGameIds.isNotEmpty(),
                  state.resumableUploadGameIds.isNotEmpty()
                ) ?: "注意：目前有尚未完成的上傳作業（${settings.pendingUploadGames.joinToString("、")}）。",
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodySmall
              )
            }
            SettingsHint("本機存檔與備份不會被刪除。")
            Row(verticalAlignment = Alignment.CenterVertically) {
              Checkbox(checked = confirmCurrent, onCheckedChange = { confirmCurrent = it })
              Text("我確認要撤銷目前裝置並登出")
            }
          } else {
            Text("撤銷後，該裝置會立即無法同步且遠端綁定會被移除。該裝置先前建立的歷史版本與本機存檔都會保留。")
          }
        }
      },
      confirmButton = {
        Button(
          onClick = {
            revoking = null
            model.revokeDevice(device)
          },
          enabled = !needsCheck || confirmCurrent,
          colors = if (device.isCurrent) {
            ButtonDefaults.buttonColors(
              containerColor = MaterialTheme.colorScheme.error,
              contentColor = MaterialTheme.colorScheme.onError
            )
          } else {
            ButtonDefaults.buttonColors()
          }
        ) { Text(if (device.isCurrent) "確認撤銷並登出" else "確認撤銷") }
      },
      dismissButton = { TextButton(onClick = { revoking = null }) { Text("取消") } }
    )
  }
}

@Composable
fun GameManagementScreen(
  model: SaveHubModel,
  state: Screen,
  game: Game,
  settings: GameSettingsState
) {
  val expired = settings.sessionExpired || state.sessionExpired
  val disabled = expired || state.busy != null || game.isArchived
  val hasPendingUpload = settings.hasPendingUpload || (game.id in state.pendingUploadGameIds)
  val awaitingConfirm = game.id in state.pendingConfirmGameIds
  val resumableUpload = game.id in state.resumableUploadGameIds

  var gameName by rememberSaveable(game.id, game.name) { mutableStateOf(game.name) }
  var maxSnapshotsText by rememberSaveable(game.id, settings.retention?.maxSnapshots) {
    mutableStateOf(settings.retention?.maxSnapshots?.toString().orEmpty())
  }
  var keepDailyDaysText by rememberSaveable(game.id, settings.retention?.keepDailyDays) {
    mutableStateOf(settings.retention?.keepDailyDays?.toString().orEmpty())
  }

  var confirmRetention by remember { mutableStateOf<Pair<Int, Int>?>(null) }
  var editingTarget by remember { mutableStateOf<Target?>(null) }
  var deletingTarget by remember { mutableStateOf<Target?>(null) }
  var deletingGame by remember { mutableStateOf(false) }

  val nameError = remember(gameName) { validateGameName(gameName) }
  val retentionCheck = remember(maxSnapshotsText, keepDailyDaysText, settings.retention) {
    if (settings.retention == null) null
    else validateRetention(maxSnapshotsText, keepDailyDaysText, settings.retention)
  }

  LazyColumn(contentPadding = settingsInsets, verticalArrangement = settingsSpacing) {
    if (expired) {
      item { SessionExpiredBanner(onRelogin = model::logout) }
    }
    if (hasPendingUpload) {
      item {
        Surface(
          modifier = Modifier.fillMaxWidth(),
          shape = MaterialTheme.shapes.medium,
          color = MaterialTheme.colorScheme.secondaryContainer
        ) {
          Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(
              if (awaitingConfirm) "此遊戲有待確認的上傳結果" else "此遊戲有尚未完成的分段續傳",
              style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold
            )
            SettingsHint(
              pendingUploadWarning(awaitingConfirm, resumableUpload)
                ?: "建議先返回遊戲頁完成或確認同步狀態。"
            )
          }
        }
      }
    }

    // 1. 遊戲資訊（重新命名）
    item {
      SettingsPanel {
        SettingsHeading("遊戲資訊")
        SettingsField("遊戲名稱", gameName, enabled = !disabled) { gameName = it.take(128) }
        nameError?.let {
          Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
        }
        Button(
          onClick = { model.renameGame(gameName) },
          enabled = !disabled && nameError == null && gameName.trim() != game.name
        ) { Text("更新名稱") }
      }
    }

    // 2. 伺服器保留策略
    item {
      SettingsPanel {
        SettingsHeading("伺服器保留策略")
        SettingsHint("控制此遊戲在伺服器上自動保留的歷史版數（不含釘選與未解決衝突的版本）。每日保留依 UTC 分日，0 表示關閉。")
        settings.retentionError?.let { error ->
          Text(error, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium)
          OutlinedButton(onClick = model::refreshGameSettings, enabled = !disabled) { Text("重試讀取保留策略") }
        }
        settings.retention?.let { retention ->
          SettingsHint("目前伺服器設定　最多 ${retention.maxSnapshots} 版 · 近 ${retention.keepDailyDays} 天每日最後一版")
          SettingsField("最大保留版數（1–1000）", maxSnapshotsText, KeyboardType.Number, enabled = !disabled) {
            maxSnapshotsText = it.filter(Char::isDigit).take(4)
          }
          SettingsField("每日最後一版保留天數（0–365，0 為關閉）", keepDailyDaysText, KeyboardType.Number, enabled = !disabled) {
            keepDailyDaysText = it.filter(Char::isDigit).take(3)
          }
          retentionCheck?.error?.let {
            Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
          }
          if (retentionCheck?.lowersRetention == true) {
            Text(
              "調降保留上限時，超出的未釘選舊版本會立即移入待清理寬限期（預設 7 天後永久刪除），期間仍可釘選救回。本機存檔不受影響。",
              style = MaterialTheme.typography.bodySmall,
              color = MaterialTheme.colorScheme.error
            )
          }
          val changed = retentionCheck != null &&
            retentionCheck.error == null &&
            (retentionCheck.maxSnapshots != retention.maxSnapshots ||
              retentionCheck.keepDailyDays != retention.keepDailyDays)
          Button(
            onClick = {
              val maxVal = checkNotNull(retentionCheck?.maxSnapshots)
              val daysVal = checkNotNull(retentionCheck?.keepDailyDays)
              if (retentionCheck?.lowersRetention == true) {
                confirmRetention = maxVal to daysVal
              } else {
                model.updateRetention(maxVal, daysVal)
              }
            },
            enabled = !disabled && changed
          ) { Text("儲存保留策略") }
        }
      }
    }

    // 3. 遠端同步目標管理
    item {
      SettingsPanel {
        SettingsHeading("遠端同步目標 · ${state.targets.size}")
        SettingsHint("編輯規則或移除目標會對所有裝置生效並遞增設定版本。不會刪除任何裝置上的本機存檔。")
        if (state.targets.isEmpty()) {
          SettingsHint("此遊戲目前沒有同步目標。")
        }
        for (target in state.targets) {
          HorizontalDivider()
          Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text("${target.key} · ${if (target.directory) "資料夾" else "單一檔案"}", fontWeight = FontWeight.Bold)
            TargetRuleSummary(target)
            Row(horizontalArrangement = settingsSpacing) {
              if (target.directory) {
                OutlinedButton(
                  onClick = { editingTarget = target },
                  enabled = !disabled
                ) { Text("編輯規則") }
              }
              TextButton(
                onClick = { deletingTarget = target },
                enabled = !disabled
              ) { Text("移除遠端目標", color = MaterialTheme.colorScheme.error) }
            }
          }
        }
      }
    }

    // 4. 刪除遠端遊戲
    item {
      SettingsPanel {
        SettingsHeading("刪除遠端遊戲")
        Text(
          "軟刪除會立即將此遊戲從所有裝置的列表隱藏並停止同步；寬限期（預設 7 天）內可在「伺服器與帳號管理」救回，期滿後伺服器會永久刪除所有歷史版本。",
          style = MaterialTheme.typography.bodyMedium,
          color = MaterialTheme.colorScheme.onSurfaceVariant
        )
        Text(
          "此操作不會刪除手機或其他裝置上的本機存檔與備份。",
          style = MaterialTheme.typography.bodyMedium,
          fontWeight = FontWeight.Medium
        )
        Button(
          onClick = { deletingGame = true },
          enabled = !disabled,
          colors = ButtonDefaults.buttonColors(
            containerColor = MaterialTheme.colorScheme.error,
            contentColor = MaterialTheme.colorScheme.onError
          ),
          modifier = Modifier.fillMaxWidth()
        ) { Text("刪除遠端遊戲") }
      }
    }
  }

  confirmRetention?.let { (maxVal, daysVal) ->
    AlertDialog(
      onDismissRequest = { confirmRetention = null },
      title = { Text("確認調降保留策略？") },
      text = {
        Column(verticalArrangement = settingsSpacing) {
          Text("即將調整為：最多保留 $maxVal 版，近 $daysVal 天每日最後一版。")
          Text(
            "超出的未釘選舊版本會立即移入待清理寬限期（預設 7 天後永久刪除），期間仍可釘選救回。本機存檔與備份不受影響。",
            color = MaterialTheme.colorScheme.error
          )
        }
      },
      confirmButton = {
        Button(onClick = {
          confirmRetention = null
          model.updateRetention(maxVal, daysVal)
        }) { Text("確認更新") }
      },
      dismissButton = { TextButton(onClick = { confirmRetention = null }) { Text("取消") } }
    )
  }

  editingTarget?.let { target ->
    TargetRulesDialog(
      target = target,
      hasPendingUpload = hasPendingUpload,
      awaitingConfirm = awaitingConfirm,
      resumableUpload = resumableUpload,
      onDismiss = { editingTarget = null },
      onSave = { includes, excludes ->
        editingTarget = null
        model.updateTargetPatterns(target, includes, excludes)
      }
    )
  }

  deletingTarget?.let { target ->
    var confirmed by remember(target.id) { mutableStateOf(false) }
    AlertDialog(
      onDismissRequest = { deletingTarget = null },
      title = { Text("移除遠端目標「${target.key}」？") },
      text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = settingsSpacing) {
          Text(
            "此操作對所有裝置生效：之後的新版本將不再包含「${target.key}」，且伺服器不提供復原已移除的目標設定。",
            color = MaterialTheme.colorScheme.error
          )
          Text("既有歷史版本與各裝置上的本機存檔都不會被刪除。")
          if (hasPendingUpload) {
            Text(
              pendingUploadWarning(awaitingConfirm, resumableUpload)
                ?: "注意：此遊戲有尚未完成的上傳作業，移除目標會變更設定版本。",
              color = MaterialTheme.colorScheme.error,
              style = MaterialTheme.typography.bodySmall
            )
          }
          Row(verticalAlignment = Alignment.CenterVertically) {
            Checkbox(checked = confirmed, onCheckedChange = { confirmed = it })
            Text("我了解此操作影響所有裝置且目標設定無法自動復原，本機存檔不會被刪除")
          }
        }
      },
      confirmButton = {
        Button(
          onClick = {
            deletingTarget = null
            model.deleteRemoteTarget(target)
          },
          enabled = confirmed,
          colors = ButtonDefaults.buttonColors(
            containerColor = MaterialTheme.colorScheme.error,
            contentColor = MaterialTheme.colorScheme.onError
          )
        ) { Text("確認移除目標") }
      },
      dismissButton = { TextButton(onClick = { deletingTarget = null }) { Text("取消") } }
    )
  }

  if (deletingGame) {
    var confirmed by remember(game.id) { mutableStateOf(false) }
    AlertDialog(
      onDismissRequest = { deletingGame = false },
      title = { Text("刪除遠端遊戲「${game.name}」？") },
      text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = settingsSpacing) {
          Text(
            "此遊戲會立即從所有裝置的列表消失並停止同步。寬限期（預設 7 天）內可在「伺服器與帳號管理」救回，期滿後連同伺服器上的所有歷史版本永久刪除。",
            color = MaterialTheme.colorScheme.error
          )
          Text("這不會刪除本機存檔、遊戲資料夾或本機備份。")
          if (game.conflicts > 0) {
            Text(
              "此遊戲仍有 ${game.conflicts} 筆未解決衝突。",
              color = MaterialTheme.colorScheme.error,
              style = MaterialTheme.typography.bodySmall
            )
          }
          if (hasPendingUpload) {
            Text(
              pendingUploadWarning(awaitingConfirm, resumableUpload)
                ?: "此遊戲有尚未完成的上傳作業。",
              color = MaterialTheme.colorScheme.error,
              style = MaterialTheme.typography.bodySmall
            )
          }
          Row(verticalAlignment = Alignment.CenterVertically) {
            Checkbox(checked = confirmed, onCheckedChange = { confirmed = it })
            Text("我了解這會停用遠端同步並在寬限期後永久清除伺服器歷史版本，且不會刪除本機存檔")
          }
        }
      },
      confirmButton = {
        Button(
          onClick = {
            deletingGame = false
            model.deleteRemoteGame(game)
          },
          enabled = confirmed,
          colors = ButtonDefaults.buttonColors(
            containerColor = MaterialTheme.colorScheme.error,
            contentColor = MaterialTheme.colorScheme.onError
          )
        ) { Text("確認刪除遠端遊戲") }
      },
      dismissButton = { TextButton(onClick = { deletingGame = false }) { Text("取消") } }
    )
  }
}
