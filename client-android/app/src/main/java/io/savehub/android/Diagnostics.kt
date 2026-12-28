package io.savehub.android

import android.content.Context
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.CreateDocument
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

// 與 api/openapi.yaml 的 ErrorCode 相同。清單外的代碼可能來自代理，內容不可信，只輸出 HTTP 狀態。
private val knownErrorCodes = setOf(
  "invalid_credentials", "username_taken", "registration_disabled", "token_expired", "token_invalid",
  "device_not_found", "game_not_found", "game_archived",
  "sync_target_not_found", "duplicate_sync_target", "config_outdated", "target_link_required",
  "empty_target_unconfirmed", "snapshot_not_found", "snapshot_conflict", "snapshot_already_completed",
  "snapshot_already_failed", "snapshot_already_conflicted", "snapshot_not_completed", "snapshot_blobs_missing",
  "operation_id_reused", "latest_changed", "blob_not_found", "blob_hash_mismatch", "blob_too_large",
  "upload_too_large", "upload_offset_mismatch", "upload_in_progress", "range_not_satisfiable",
  "storage_full", "storage_unavailable", "quota_exceeded",
  "conflict_not_found", "conflict_already_resolved", "conflict_open",
  "game_catalog_entry_not_found", "game_catalog_submission_not_found", "game_catalog_duplicate_submission",
  "events_unavailable", "too_many_connections",
  "validation_error", "not_found", "rate_limited", "server_busy", "internal_error"
)

// 錯誤訊息可能帶有檔名、路徑或網址，因此只留代碼，或例外類型與本 app 原始碼的行號。
internal fun failureCode(e: Exception): String {
  if (e is ApiError) return if (e.code in knownErrorCodes) "HTTP ${e.status} ${e.code}" else "HTTP ${e.status}"
  val frame = e.stackTrace.firstOrNull { it.className.startsWith("io.savehub.android.") }
  return e.javaClass.simpleName + frame?.let { "@${it.fileName}:${it.lineNumber}" }.orEmpty()
}

// 只逐項放入白名單欄位。遊戲以清單順序編號，不輸出名稱、目標代號、路徑或任何識別碼。
internal fun gameDiagnostics(
  number: Int, game: Game, targets: Int, boundTargets: Int, upload: UploadState?, backups: Int, lastError: String?,
  quotaPaused: Boolean = false
): JSONObject = JSONObject()
  .put("number", number)
  .put("configVersion", game.configVersion)
  .put("hasRemoteVersion", game.latestId != null)
  .put("baseIsLatest", upload?.base != null && upload.base == game.latestId)
  .put("openConflictCount", game.conflicts)
  .put("hasMissingBlobs", game.hasMissingBlobs)
  .put("pendingUpload", upload != null &&
    (upload.operation != null || upload.pendingSnapshot != null || upload.pendingCreateDigest != null))
  .put("pendingPublish", upload?.pendingPublishSource != null)
  .put("quotaPaused", quotaPaused)
  .put("targets", targets)
  .put("boundTargets", boundTargets)
  .put("backups", backups)
  .put("lastError", lastError ?: JSONObject.NULL)

// 保存的待處理文字含遊戲名稱，只輸出對應的已知類別。
internal fun backgroundDiagnostics(state: BackgroundState): JSONObject {
  val known = Attention.entries.filter { it.text in state.attention }.map { it.name }
  val attention = if (known.isEmpty() && state.attention.isNotEmpty()) listOf("OTHER") else known
  return JSONObject()
    .put("enabled", state.enabled)
    .put("unmeteredOnly", state.unmetered)
    .put("chargingOnly", state.charging)
    .put("hasRun", state.lastRun != null)
    .put("retrying", state.retrying)
    .put("attention", JSONArray(attention))
}

/** failures 以遊戲 id 為鍵，與特定遊戲無關的錯誤用空字串。呼叫者必須持有 SyncRuntime.operations。 */
internal fun diagnosticsReport(
  context: Context, library: Library?, access: RootAccess, background: BackgroundState, failures: Map<String, String>
): String {
  val pause = QuotaPause(context)
  val games = library?.dao?.let { dao ->
    val bound = dao.bindings().map { it.targetId }.toSet()
    dao.games().mapIndexed { index, game ->
      val targets = dao.targets(game.id)
      gameDiagnostics(
        index + 1, game, targets.size, targets.count { it.id in bound }, dao.upload(game.id),
        dao.backups(game.id).size, failures[game.id], pause.paused(library.account.scope, game.id)
      )
    }
  }.orEmpty()
  return JSONObject()
    .put("version", context.packageManager.getPackageInfo(context.packageName, 0).versionName ?: JSONObject.NULL)
    .put("platform", "android")
    .put("sdk", Build.VERSION.SDK_INT)
    .put("loggedIn", library != null)
    .put("libraryAccess", access.name)
    .put("interruptedRestore", library?.dao?.pending() != null)
    .put("lastError", failures[""] ?: JSONObject.NULL)
    .put("backgroundSync", backgroundDiagnostics(background))
    .put("games", JSONArray(games))
    .toString(2)
}

/** 預覽後由使用者選擇儲存位置。寫入的內容就是預覽的文字，app 不會傳送。 */
@Composable
fun DiagnosticsExport(model: SaveHubModel) {
  val resolver = LocalContext.current.contentResolver
  val scope = rememberCoroutineScope()
  // shortcut: 預覽放在 Activity 的 saved state，遊戲數以千計時可能超過系統上限，屆時改放 ViewModel。
  var report by rememberSaveable { mutableStateOf<String?>(null) }
  var note by rememberSaveable { mutableStateOf<String?>(null) }
  var preparing by remember { mutableStateOf(false) }
  val picker = rememberLauncherForActivityResult(CreateDocument("application/json")) { uri ->
    val content = report
    if (uri != null && content != null) scope.launch {
      note = try {
        withContext(Dispatchers.IO) {
          checkNotNull(resolver.openOutputStream(uri, "wt")).use { it.write(content.toByteArray()) }
        }
        "已儲存診斷檔。app 不會自動傳送，是否分享由你決定。"
      } catch (e: CancellationException) {
        throw e
      } catch (_: Exception) {
        "無法寫入診斷檔，請刪除未完成的檔案，再換一個位置匯出。"
      }
      report = null
    }
  }
  OutlinedButton(
    onClick = {
      preparing = true
      note = null
      scope.launch {
        try {
          report = model.diagnostics()
        } catch (e: CancellationException) {
          throw e
        } catch (_: Exception) {
          note = "無法整理診斷資料，請重新開啟 app 後再試。"
        } finally {
          preparing = false
        }
      }
    },
    enabled = !preparing
  ) { Text(if (preparing) "整理中，同步進行時需等待" else "匯出診斷資料") }
  note?.let {
    Text(it, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
  }
  report?.let { content ->
    AlertDialog(
      onDismissRequest = { report = null },
      title = { Text("匯出診斷資料") },
      text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
          Text("以下是檔案的全部內容，不含帳號、伺服器網址、遊戲名稱、檔名或路徑。遊戲編號依「我的遊戲」的順序。")
          Text(content, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
        }
      },
      confirmButton = { Button(onClick = { picker.launch("savehub-diagnostics.json") }) { Text("選擇儲存位置") } },
      dismissButton = { TextButton(onClick = { report = null }) { Text("取消") } }
    )
  }
}
