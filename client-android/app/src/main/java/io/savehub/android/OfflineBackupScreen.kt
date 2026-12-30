package io.savehub.android

import android.content.Context
import android.net.Uri
import android.text.format.DateUtils
import android.text.format.Formatter
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.CreateDocument
import androidx.activity.result.contract.ActivityResultContracts.OpenDocument
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import java.io.File
import java.io.IOException
import java.time.LocalDate

data class OfflineState(
  val busy: String? = null,
  val message: String? = null,
  val names: Map<String, String> = emptyMap(),
  val backups: List<Backup> = emptyList(),
  val revoked: List<RevokedDevice> = emptyList(),
  val plan: List<OfflineBackup>? = null,
  val staged: StagedImport? = null
)

// 使用 ViewModel 的 scope，旋轉畫面時不會丟失進行中的匯出或匯入結果。
class OfflineBackupController(private val model: SaveHubModel) {
  private val screenTransfer = MutableStateFlow<Transfer?>(null)
  val transfer = screenTransfer.asStateFlow()
  var state by mutableStateOf(OfflineState())
    private set

  private fun run(
    label: String, after: () -> Unit = {}, work: (Api, Library, Context, Transfer) -> OfflineState
  ) {
    if (state.busy != null) return
    state = state.copy(busy = label, message = null)
    model.viewModelScope.launch {
      val next = try {
        model.catalogSession { api, library, context ->
          val transfer = Transfer(label, resumable = false) {
            if (it.progress.value.total > LARGE_TRANSFER) TransferWorker.start(context, it)
          }
          api.track(transfer, screenTransfer) { work(api, library, context, transfer) }
        }
      } catch (e: CancellationException) {
        throw e
      } catch (e: Exception) {
        state.copy(plan = null, staged = state.staged?.takeIf { it.file.exists() }, message = explain(e))
      }
      state = next.copy(busy = null)
      after()
    }
  }

  private fun explain(e: Exception) = when {
    e is TransferCancelled -> "已取消，既有備份未變更。"
    e is ApiError && isSessionExpiredError(e) -> "登入已失效，請登出並重新登入後再試"
    e is IOException -> "讀寫或連線失敗，請檢查網路、手機空間與檔案權限後再試。既有備份未變更。"
    e is SecurityException -> "無法存取所選檔案，請重新選擇"
    else -> e.message ?: "操作失敗，既有備份未變更"
  }

  private fun list(api: Api, library: Library, context: Context, message: String? = null) = OfflineState(
    message = message,
    names = library.dao.allGames().associate { it.id to it.name },
    backups = library.dao.allBackups(),
    revoked = RevokedDevices(context, library, api).find()
  )

  fun load() {
    if (state.busy != null) return
    dismiss()
    // 換帳號時不可先顯示前一個帳號的清單。
    state = OfflineState()
    run("讀取本機備份") { api, library, context, _ -> list(api, library, context) }
  }

  fun dismiss() {
    if (state.busy != null) return
    state.staged?.file?.delete()
    state = state.copy(plan = null, staged = null, message = null)
  }

  fun prepare(rows: List<Backup>) = run("檢查備份") { _, library, _, transfer ->
    state.copy(plan = OfflineBackups(library, transfer).load(rows))
  }

  fun export(uri: Uri) {
    val plan = state.plan
    if (plan == null) {
      state = state.copy(message = "選擇位置期間 app 可能被系統終止，請重新匯出，並刪除所選位置可能留下的空檔。")
      return
    }
    run("匯出並驗證備份") { api, library, context, transfer ->
      // 選擇位置期間備份可能已被清理，或帳號已變更，因此重新讀取。
      val ids = plan.map { it.id }.toSet()
      val rows = library.dao.allBackups().filter { it.id in ids }
      check(rows.size == ids.size) { "備份清單已變更，請重新匯出，並刪除所選位置可能留下的空檔" }
      val offline = OfflineBackups(library, transfer)
      offline.exportTo(context, api, uri, offline.load(rows))
      list(api, library, context, "已匯出並驗證 ${rows.size} 份備份。檔案未加密，請妥善保管。")
    }
  }

  fun pick(uri: Uri) = run("讀取並檢查備份檔") { api, library, context, transfer ->
    val resolver = context.contentResolver
    val size = SnapshotExporter(context, api).querySafMeta(resolver, uri).second
    // 和版本匯出共用暫存目錄，登出或重新開啟 app 時會一併清除。
    val directory = File(context.cacheDir, "savehub-exports")
    val staged = checkNotNull(resolver.openInputStream(uri)) { "無法開啟所選檔案" }
      .use { OfflineBackups(library, transfer).stage(it, directory, size) }
    state.copy(staged = staged)
  }

  fun import(staged: StagedImport) = run("解壓並驗證備份") { api, library, context, transfer ->
    val count = OfflineBackups(library, transfer).import(staged)
    list(api, library, context, "已匯入 $count 份備份，略過 ${staged.items.size - count} 份。遊戲存檔、同步設定與伺服器都未變更。")
  }

  // 認領後可能出現待復原的操作，由主畫面重新讀取並切換到復原頁。
  fun claim(device: RevokedDevice) = run("確認裝置並找回備份", after = model::refresh) { api, library, context, _ ->
    val devices = RevokedDevices(context, library, api)
    val result = devices.claim(device)
    val blocked = device.pending && devices.find().any { it.account == device.account && it.pending }
    list(api, library, context, buildString {
      append("已找回 ${result.claimed} 份備份。還原前請重新指定各遊戲的存檔位置。")
      if (blocked) append("\n舊裝置的復原備份未通過驗證。受影響遊戲仍暫停同步與換檔，請保留原資料，可先匯出其他完好備份。")
      if (device.mixed) append("\n中斷復原後的進度仍須重新比對選版。")
      if (result.damaged > 0) append("\n有 ${result.damaged} 份內容損毀或衝突，已保留在原處。")
    })
  }
}

@Composable
private fun Note(text: String, error: Boolean = false) = Text(
  text, style = MaterialTheme.typography.bodyMedium,
  color = if (error) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant
)

@Composable
private fun Title(text: String) = Text(text, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)

private fun revokedText(devices: List<RevokedDevice>) =
  "找到這台手機在裝置撤銷前留下的 ${devices.sumOf { it.backups }} 份備份" +
    when {
      devices.any { it.pending } -> "，以及尚未復原的中斷還原。請先找回並復原，再同步存檔。"
      devices.any { it.mixed } -> "，以及尚未確認的混合進度。請先找回並重新比對選版。"
      else -> "。"
    }

@Composable
fun OfflineBackupEntry(model: SaveHubModel) {
  val controller = model.offlineBackups
  var open by rememberSaveable { mutableStateOf(false) }
  LaunchedEffect(model.screen.account) { controller.load() }
  Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
    Title("離線備份")
    Note("解除安裝或清除資料會刪除手機內的本機備份。可先匯出成 ZIP，之後再匯入。")
    val revoked = controller.state.revoked
    if (revoked.isNotEmpty()) Note(revokedText(revoked), error = true)
    OutlinedButton(onClick = { controller.load(); open = true }) { Text(if (revoked.isEmpty()) "匯出或匯入備份" else "找回舊備份") }
  }
  if (open) Dialog(
    onDismissRequest = { controller.dismiss(); open = false },
    properties = DialogProperties(usePlatformDefaultWidth = false, dismissOnClickOutside = false)
  ) {
    Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
      OfflineBackupScreen(model, controller) { controller.dismiss(); open = false }
    }
  }
}

@Composable
private fun OfflineBackupScreen(model: SaveHubModel, controller: OfflineBackupController, close: () -> Unit) {
  val state = controller.state
  val idle = state.busy == null
  var claiming by remember { mutableStateOf<RevokedDevice?>(null) }
  val saver = rememberLauncherForActivityResult(CreateDocument("application/zip")) { if (it != null) controller.export(it) }
  val opener = rememberLauncherForActivityResult(OpenDocument()) { if (it != null) controller.pick(it) }
  Column(Modifier.safeDrawingPadding().padding(horizontal = 18.dp)) {
    Row(Modifier.fillMaxWidth().padding(vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
      Text("離線備份", Modifier.weight(1f), style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.Bold)
      TextButton(onClick = close, enabled = idle) { Text("關閉") }
    }
    LazyColumn(verticalArrangement = Arrangement.spacedBy(12.dp)) {
      state.message?.let { item { Text(it) } }
      items(state.revoked, key = { it.account.deviceId }) { device ->
        Note(revokedText(listOf(device)), error = true)
        Button(onClick = { claiming = device }, enabled = idle) { Text("確認並找回") }
      }
      item {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
          Note("匯出與匯入不需連線，也不會改動遊戲存檔。單一 ZIP 上限為 100,000 個檔案、總計 32 GiB、單檔 8 GiB。")
          Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Button(onClick = { controller.prepare(state.backups) }, enabled = idle && state.backups.isNotEmpty()) {
              Text("匯出全部")
            }
            // 部分檔案供應者不會把 ZIP 標成 application/zip。
            OutlinedButton(onClick = { opener.launch(arrayOf("*/*")) }, enabled = idle) { Text("匯入 ZIP") }
          }
        }
      }
      if (state.backups.isEmpty() && idle) item { Note("尚無本機備份。還原或下載覆寫存檔前會自動建立。") }
      for ((gameId, rows) in state.backups.groupBy { it.gameId }) {
        item(key = gameId) {
          HorizontalDivider()
          Row(verticalAlignment = Alignment.CenterVertically) {
            Title("${state.names[gameId] ?: "已不在清單的遊戲"} · ${rows.size} 份")
            TextButton(onClick = { controller.prepare(rows) }, enabled = idle) { Text("匯出這款遊戲") }
          }
        }
        items(rows, key = { it.id }) { row ->
          Row(verticalAlignment = Alignment.CenterVertically) {
            Note("${localTime(row.created)} · ${row.files} 個檔案${if (row.pinned) " · 已釘選" else ""}")
            TextButton(onClick = { controller.prepare(listOf(row)) }, enabled = idle) { Text("匯出這份") }
          }
        }
      }
    }
  }
  state.busy?.let { Progress(model, it) }
  if (idle) {
    state.plan?.let { plan ->
      val games = plan.map { it.gameId }.distinct()
      val name = suggestedExportFileName(
        if (games.size == 1) "${plan.first().gameName}-備份" else "全部備份", LocalDate.now().toString().replace("-", "")
      )
      ExportDialog(plan, controller::dismiss) { saver.launch(name) }
    }
    state.staged?.let { ImportDialog(it, state.message, controller::dismiss) { controller.import(it) } }
  }
  claiming?.let { device ->
    AlertDialog(
      onDismissRequest = { claiming = null },
      title = { Text("找回撤銷前的備份？") },
      text = {
        Text("會連線確認舊裝置已撤銷，再把備份移到目前的登入。舊的存檔位置與同步進度不會沿用，還原前需重新指定位置。" +
          if (device.pending) "\n\n還有一筆中斷的還原，找回後須重新選取原遊戲庫並完成復原。" else "")
      },
      confirmButton = { Button(onClick = { claiming = null; controller.claim(device) }) { Text("找回") } },
      dismissButton = { TextButton(onClick = { claiming = null }) { Text("取消") } }
    )
  }
}

@Composable
private fun localTime(time: Long) = DateUtils.formatDateTime(
  LocalContext.current, time, DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_YEAR or DateUtils.FORMAT_SHOW_TIME
)

@Composable
private fun sizeText(bytes: Long) = Formatter.formatFileSize(LocalContext.current, bytes)

@Composable
private fun Progress(model: SaveHubModel, label: String) {
  val current = model.offlineBackups.transfer.collectAsState().value
  AlertDialog(
    onDismissRequest = {},
    confirmButton = { current?.let { TextButton(onClick = it::cancel) { Text("取消") } } },
    text = {
      Column(verticalArrangement = Arrangement.spacedBy(16.dp)) {
        Text(if (current == null) "$label（等待其他操作完成）" else label)
        if (current == null) {
          LinearProgressIndicator(Modifier.fillMaxWidth())
        } else {
          val progress by current.progress.collectAsState()
          if (progress.total == 0L) LinearProgressIndicator(Modifier.fillMaxWidth())
          else LinearProgressIndicator({ progress.done.toFloat() / progress.total }, Modifier.fillMaxWidth())
        }
      }
    }
  )
}

@Composable
private fun ExportDialog(plan: List<OfflineBackup>, dismiss: () -> Unit, choose: () -> Unit) = AlertDialog(
  onDismissRequest = dismiss,
  title = { Text("匯出 ${plan.size} 份備份") },
  text = {
    Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
      Text("${plan.sumOf { it.files.size }} 個檔案，約 ${sizeText(plan.sumOf { it.bytes })}。")
      Text("ZIP 未加密，拿到檔案的人都能看到遊戲名稱、檔名、備註與完整存檔內容。", color = MaterialTheme.colorScheme.error)
      Note("不含帳號、伺服器網址、登入資訊與這台手機的資料夾位置。請存到存檔資料夾以外的位置，並確認空間足夠。")
    }
  },
  confirmButton = { Button(onClick = choose) { Text("選擇儲存位置") } },
  dismissButton = { TextButton(onClick = dismiss) { Text("取消") } }
)

@Composable
private fun ImportDialog(staged: StagedImport, notice: String?, dismiss: () -> Unit, import: () -> Unit) {
  val groups = staged.items.groupBy { it.status }
  val fresh = groups[ImportStatus.NEW].orEmpty().map { it.backup }
  AlertDialog(
    onDismissRequest = dismiss,
    properties = DialogProperties(dismissOnClickOutside = false),
    title = { Text("匯入離線備份") },
    text = {
      Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        notice?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        for ((status, items) in groups) {
          Title("${status.label} · ${items.size} 份")
          for ((game, rows) in items.groupBy { it.backup.gameName }) {
            val pinned = rows.count { it.backup.pinned }
            Note("$game · ${rows.size} 份${if (pinned > 0) "，其中 $pinned 份已釘選" else ""}")
            for (note in rows.map { it.backup.note }.filter { it.isNotEmpty() }) Note("備註：$note")
          }
        }
        if (fresh.isNotEmpty()) {
          Text("解壓後約 ${sizeText(fresh.sumOf { it.bytes })}。只會加入「本機備份」，不會改動存檔、同步設定或伺服器。")
          Note("下次還原後，只會清理超過保留份數、未釘選且已有完整本機副本的備份。其餘會繼續占用手機空間。")
        }
      }
    },
    confirmButton = { Button(onClick = import, enabled = fresh.isNotEmpty()) { Text("匯入 ${fresh.size} 份") } },
    dismissButton = { TextButton(onClick = dismiss) { Text("取消") } }
  )
}
