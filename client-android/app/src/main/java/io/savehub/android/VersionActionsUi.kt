package io.savehub.android

import android.text.format.Formatter
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import java.time.ZoneId
import java.time.format.DateTimeFormatter

private fun formatVersionTimestamp(value: String): String = runCatching {
  val time = instantOf(value).atZone(ZoneId.systemDefault())
  DateTimeFormatter.ofPattern("yyyy/MM/dd HH:mm:ss").format(time)
}.getOrDefault(value)

@Composable
fun VersionNoteBlock(note: String) {
  if (note.isEmpty()) return
  Surface(
    modifier = Modifier.fillMaxWidth(),
    shape = MaterialTheme.shapes.small,
    color = MaterialTheme.colorScheme.surfaceVariant
  ) {
    Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
      Text(
        "版本備註",
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        fontWeight = FontWeight.Bold
      )
      Text(note, style = MaterialTheme.typography.bodyMedium)
    }
  }
}

private fun stored(version: Version) = version.status == "completed" || version.status == "conflicted"

// 備註會寫入伺服器，匯出只讀取，因此封存時只停用備註。
fun noteWritable(game: Game, version: Version) = !game.isArchived && stored(version)
fun exportable(version: Version) = stored(version)

@Composable
fun VersionHistoryNoteAndExportActions(
  version: Version,
  noteWritable: Boolean,
  exportable: Boolean,
  onEditNote: () -> Unit,
  onExport: () -> Unit
) {
  Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
    OutlinedButton(onClick = onExport, enabled = exportable) { Text("匯出 ZIP") }
    TextButton(onClick = onEditNote, enabled = noteWritable) {
      Text(if (version.note.isEmpty()) "新增備註" else "編輯備註")
    }
  }
}

@Composable
private fun DialogNotice(text: String) {
  Surface(
    modifier = Modifier.fillMaxWidth(),
    shape = MaterialTheme.shapes.medium,
    color = MaterialTheme.colorScheme.errorContainer
  ) {
    Text(
      text,
      modifier = Modifier.padding(12.dp),
      style = MaterialTheme.typography.bodySmall,
      color = MaterialTheme.colorScheme.onErrorContainer
    )
  }
}

@Composable
fun EditVersionNoteDialog(
  game: Game,
  edit: NoteEdit,
  notice: String?,
  onDismiss: () -> Unit,
  onSave: (String) -> Unit
) {
  val version = edit.version
  var draft by remember(edit) { mutableStateOf(edit.draft) }
  val validationError = validateNoteInput(draft)
  val count = noteCodePointCount(draft)
  // 編輯期間可能被其他裝置封存。只停用編輯與儲存，保留草稿供複製或解封後送出。
  val writable = noteWritable(game, version)
  AlertDialog(
    onDismissRequest = onDismiss,
    properties = DialogProperties(dismissOnClickOutside = false),
    title = { Text("編輯版本備註") },
    text = {
      Column(
        Modifier.verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(10.dp)
      ) {
        if (game.isArchived) {
          DialogNotice("遊戲已封存，無法編輯或儲存備註。內容會保留到關閉此視窗為止，可先複製；若由其他裝置解封，即可在此繼續編輯與儲存。")
        } else if (!notice.isNullOrBlank()) DialogNotice(notice)
        Text(game.name, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
        Text(
          "${version.device} · ${formatVersionTimestamp(version.time)} · ${version.count} 個檔案",
          style = MaterialTheme.typography.bodySmall,
          color = MaterialTheme.colorScheme.onSurfaceVariant
        )
        OutlinedTextField(
          value = draft,
          onValueChange = { draft = it },
          readOnly = !writable,
          label = { Text("備註內容（可換行，留空可清空）") },
          minLines = 3,
          maxLines = 6,
          isError = validationError != null,
          modifier = Modifier.fillMaxWidth()
        )
        if (validationError != null) {
          Text(
            validationError,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.error
          )
        } else {
          Text(
            "移除前後空白後 $count / $MAX_SNAPSHOT_NOTE_CODE_POINTS 個字元（Unicode 碼點）。備註只供辨識，不影響保留策略。",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant
          )
        }
        if (writable && draft.isNotEmpty()) {
          TextButton(onClick = { draft = "" }) { Text("清空內容") }
        }
      }
    },
    confirmButton = {
      Button(onClick = { onSave(draft) }, enabled = writable && validationError == null) { Text("儲存") }
    },
    dismissButton = {
      TextButton(onClick = onDismiss) { Text("取消") }
    }
  )
}

@Composable
fun ExportReadyDialog(
  staged: StagedExport,
  notice: String?,
  onPickDestination: () -> Unit,
  onDismiss: () -> Unit
) {
  val context = LocalContext.current
  val archiveSize = Formatter.formatFileSize(context, staged.archiveBlob.size)
  val unpackedSize = Formatter.formatFileSize(context, staged.manifest.totalUncompressedBytes)
  val targetsText = if (staged.scope.coveredTargetKeys.isEmpty()) "無"
  else staged.scope.coveredTargetKeys.joinToString("、")
  AlertDialog(
    onDismissRequest = onDismiss,
    // 關閉會清掉已下載的內容，不可因誤觸外部而觸發。
    properties = DialogProperties(dismissOnClickOutside = false),
    title = { Text("已驗證匯出 ZIP") },
    text = {
      Column(
        Modifier.verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(10.dp)
      ) {
        if (!notice.isNullOrBlank()) DialogNotice(notice)
        Text(
          staged.manifest.gameName,
          style = MaterialTheme.typography.titleSmall,
          fontWeight = FontWeight.Bold
        )
        Text(
          "${staged.manifest.snapshot.device} · ${formatVersionTimestamp(staged.manifest.snapshot.time)}",
          style = MaterialTheme.typography.bodySmall,
          color = MaterialTheme.colorScheme.onSurfaceVariant
        )
        Text(
          "ZIP 大小：$archiveSize · ${staged.manifest.files.size} 個檔案（解壓總計 $unpackedSize）",
          style = MaterialTheme.typography.bodyMedium
        )
        Text(
          "已透過 ZipFile 完成中央目錄、manifest（v${staged.manifest.formatVersion}）、項目清單、大小與逐檔 SHA-256 驗證。",
          style = MaterialTheme.typography.bodySmall,
          color = MaterialTheme.colorScheme.onSurfaceVariant
        )
        HorizontalDivider()
        Text("涵蓋目標（targetKeys）：$targetsText", style = MaterialTheme.typography.bodyMedium)
        if (staged.scope.emptyTargetKeys.isNotEmpty()) {
          Text(
            "無檔案的目標（僅列於 manifest.json）：${staged.scope.emptyTargetKeys.joinToString("、")}",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant
          )
        }
        val warning = staged.scope.partialWarning
        if (warning != null) {
          DialogNotice(warning)
        } else {
          Text(
            "提醒：匯出範圍一律以 manifest.json 內的 targetKeys 與 files 為準（救回的衝突版本即使顯示已完成，也可能只含部分目標）。",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant
          )
        }
        HorizontalDivider()
        Text(
          "請勿存到已綁定的存檔資料夾或其子資料夾，否則 ZIP 可能被當成存檔同步到其他裝置。app 不一定能辨識所有這類位置。",
          style = MaterialTheme.typography.bodyMedium,
          fontWeight = FontWeight.Bold
        )
        Text(
          "將透過系統檔案選擇器建立新檔（建議檔名：${staged.suggestedFileName}）。" +
            "不會覆寫既有非空檔案、不會解壓至遊戲存檔路徑，也不會變更同步基準。" +
            "Android SAF 無法原子改名；寫入後會讀回比對長度與 SHA-256，開始寫入後若失敗會嘗試清除未完成的檔案，但部分檔案供應者可能不支援自動刪除。" +
            "開始寫入前就停止時不會刪除所選檔案，可能留下空檔，請自行確認處理。" +
            "寫入期間 app 若被終止，所選位置可能留下不完整的 ZIP，請刪除後重新匯出。",
          style = MaterialTheme.typography.bodySmall,
          color = MaterialTheme.colorScheme.onSurfaceVariant
        )
      }
    },
    confirmButton = {
      Button(onClick = onPickDestination) { Text("選擇位置並儲存 ZIP") }
    },
    dismissButton = {
      TextButton(onClick = onDismiss) { Text("取消") }
    }
  )
}
