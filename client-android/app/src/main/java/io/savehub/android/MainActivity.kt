package io.savehub.android

import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.provider.DocumentsContract
import android.net.Uri
import android.text.format.Formatter
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts.CreateDocument
import androidx.compose.foundation.Image
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModelProvider
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter

class MainActivity : ComponentActivity() {
  private val model by lazy { ViewModelProvider(this)[SaveHubModel::class.java] }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    if (intent.action == SHOW_ATTENTION) model.showAttention()
  }

  override fun onStart() {
    super.onStart()
    model.onForeground(true)
  }

  override fun onResume() {
    super.onResume()
    model.refreshUpdatePermission()
  }

  override fun onStop() {
    model.onForeground(false)
    super.onStop()
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    if (savedInstanceState == null && intent.action == SHOW_ATTENTION) model.showAttention()
    enableEdgeToEdge()
    setContent {
      val colors = if (isSystemInDarkTheme()) darkColorScheme(
        primary = Color(0xFF8FB0FF), onPrimary = Color(0xFF101A30),
        background = Color(0xFF131B2C), surface = Color(0xFF1C2740),
        onSurface = Color(0xFFE8EDF8), onSurfaceVariant = Color(0xFFA3B0CB)
      ) else lightColorScheme(
        primary = Color(0xFF2456C7), background = Color(0xFFE6EBF4),
        surface = Color.White, onSurface = Color(0xFF17223B), onSurfaceVariant = Color(0xFF54617C)
      )
      MaterialTheme(colorScheme = colors) { SaveHub(model) }
    }
  }
}

private fun treeDisplay(uri: String) = runCatching {
  DocumentsContract.getTreeDocumentId(Uri.parse(uri))
}.getOrDefault(uri)

@Composable
private fun SaveHub(model: SaveHubModel) {
  val state = model.screen
  val picker = rememberLauncherForActivityResult(PickLibraryTree()) { uri ->
    if (uri != null) model.authorize(uri)
  }
  val exportSaver = rememberLauncherForActivityResult(CreateDocument("application/zip")) { uri ->
    if (uri != null) model.saveExport(uri)
  }
  BackHandler(enabled = state.game != null || state.serverSettings != null || state.busy != null) { model.back() }
  Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
    Column(
      Modifier.safeDrawingPadding().imePadding().padding(horizontal = 18.dp),
      horizontalAlignment = Alignment.CenterHorizontally
    ) {
      Row(
        Modifier.widthIn(max = 640.dp).fillMaxWidth().padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically
      ) {
        if (state.game != null || state.serverSettings != null) {
          TextButton(onClick = model::back) { Text("返回") }
        } else {
          Image(painterResource(R.drawable.savehub), contentDescription = null, modifier = Modifier.size(36.dp))
          Spacer(Modifier.width(10.dp))
        }
        Text(
          when {
            state.folder != null -> "選取存檔"
            state.serverSettings != null -> "伺服器與帳號管理"
            state.gameSettings != null -> "${state.game?.name ?: "遊戲"} · 設定"
            else -> state.game?.name ?: "SaveHub"
          },
          Modifier.weight(1f), style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.Bold
        )
        if (state.folder != null) {
          TextButton(onClick = model::cancelBrowser) { Text("取消") }
        } else if (state.serverSettings != null) {
          TextButton(onClick = model::refreshServerSettings) { Text("重新整理") }
        } else if (state.gameSettings != null) {
          TextButton(onClick = model::refreshGameSettings) { Text("重新整理") }
        } else if (state.conflicts != null) {
          TextButton(onClick = model::conflicts) { Text("重新整理") }
        } else if (state.historyFiles != null) {
          TextButton(onClick = { model.listHistoryFiles(state.historyFiles.version) }) { Text("重新整理") }
        } else if (state.versions != null) {
          TextButton(onClick = { model.versions(state.versions.source, state.versions.filter) }) { Text("重新整理") }
        } else if (state.account != null && state.pending == null) {
          TextButton(onClick = model::refresh) { Text("重新整理") }
          if (state.game == null) TextButton(onClick = model::logout) { Text("登出") }
        }
      }
      state.message?.let {
        Surface(
          Modifier.widthIn(max = 640.dp).fillMaxWidth().padding(bottom = 10.dp),
          shape = MaterialTheme.shapes.medium, color = MaterialTheme.colorScheme.secondaryContainer
        ) {
          Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(it)
            if (state.sessionExpired && state.account != null && state.pending == null &&
              state.serverSettings == null && state.gameSettings == null) {
              Button(onClick = model::logout) { Text("登出並重新登入") }
            }
          }
        }
      }
      Box(Modifier.widthIn(max = 640.dp).fillMaxWidth().weight(1f)) {
        when {
          state.account == null -> Login(model)
          state.pending != null -> Recovery(model, state.pending) { picker.launch(Uri.parse(state.pending.root)) }
          state.serverSettings != null -> ServerSettingsScreen(model, state, state.serverSettings)
          state.gameSettings != null && state.game != null -> GameManagementScreen(model, state, state.game, state.gameSettings)
          state.conflicts != null -> ConflictList(model, state.conflicts)
          state.historyFiles != null -> HistoryFiles(model, state.historyFiles)
          state.versions != null -> Versions(model, state.versions, checkNotNull(state.game))
          state.game?.remoteMissing == true -> RemoteMissing(model, state.game)
          state.folder != null -> Browser(model, state, state.folder)
          state.game == null -> Games(model, state) {
            picker.launch(state.root?.let { Uri.parse(it) })
          }
          else -> GameDetail(model, state, state.game) {
            picker.launch(state.root?.let { Uri.parse(it) })
          }
        }
      }
    }
  }
  state.busy?.let { label ->
    val transfer by model.transfer.collectAsState()
    val ongoing = model.ongoingTransfer.collectAsState().value
    val progress = ongoing?.progress?.collectAsState()?.value
    AlertDialog(
      onDismissRequest = {},
      confirmButton = {
        if (ongoing != null && ongoing === transfer && progress?.applying == false) {
          TextButton(onClick = ongoing::cancel) { Text("取消傳輸") }
        }
      },
      text = {
        Column(verticalArrangement = Arrangement.spacedBy(16.dp)) {
          Text(label)
          if (ongoing != null && progress != null) {
            TransferProgress(ongoing, progress, waiting = ongoing !== transfer)
          } else LinearProgressIndicator(Modifier.fillMaxWidth())
        }
      }
    )
  }
  state.review?.let { ConfirmUpload(model, it) }
  state.resumePreview?.let { ConfirmResume(model, it) }
  state.restore?.let { ConfirmRestore(model, it) }
  if (state.busy == null) {
    if (state.game != null && state.noteEdit != null) {
      EditVersionNoteDialog(
        game = state.game,
        edit = state.noteEdit,
        notice = state.message,
        onDismiss = { model.editNote(null) },
        onSave = { model.updateNote(state.noteEdit.version, it) }
      )
    }
    state.stagedExport?.let { staged ->
      ExportReadyDialog(
        staged = staged,
        notice = state.message,
        onPickDestination = { exportSaver.launch(staged.suggestedFileName) },
        onDismiss = model::cancelExport
      )
    }
  }
}

@Composable
private fun Panel(content: @Composable ColumnScope.() -> Unit) {
  Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.large) {
    Column(Modifier.padding(18.dp), verticalArrangement = Arrangement.spacedBy(10.dp), content = content)
  }
}

@Composable
private fun TransferProgress(transfer: Transfer, progress: Transfer.Progress, waiting: Boolean) {
  val context = LocalContext.current
  if (progress.applying) {
    Hint(APPLYING_MESSAGE)
    LinearProgressIndicator(Modifier.fillMaxWidth())
    return
  }
  if (waiting) Hint("正在等待「${transfer.label}」完成。")
  if (progress.total == 0L) {
    LinearProgressIndicator(Modifier.fillMaxWidth())
    return
  }
  LinearProgressIndicator(progress = { progress.done.toFloat() / progress.total }, modifier = Modifier.fillMaxWidth())
  Hint("${Formatter.formatFileSize(context, progress.done)} / ${Formatter.formatFileSize(context, progress.total)}")
  if (waiting) return
  Hint(if (transfer.resumable) "取消後會保留已傳輸的部分。已開始寫入本機時會先完成，避免存檔不完整。"
    else "進度為估計值。取消後會清除未完成的匯出檔，不影響遊戲存檔。")
}

@Composable
private fun Heading(title: String) {
  Text(title, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
}

@Composable
private fun Hint(text: String) {
  Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun Field(name: String, value: String, type: KeyboardType = KeyboardType.Text, change: (String) -> Unit) {
  OutlinedTextField(
    value = value, onValueChange = change, label = { Text(name) }, singleLine = true,
    keyboardOptions = KeyboardOptions(keyboardType = type), modifier = Modifier.fillMaxWidth(),
    visualTransformation = if (type == KeyboardType.Password) PasswordVisualTransformation() else VisualTransformation.None
  )
}

@Composable
private fun Login(model: SaveHubModel) {
  var server by rememberSaveable { mutableStateOf("https://") }
  var username by rememberSaveable { mutableStateOf("") }
  var password by remember { mutableStateOf("") }
  var device by rememberSaveable { mutableStateOf(Build.MODEL.take(64)) }
  Column(Modifier.verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) {
    Panel {
      Heading("連線到你的伺服器")
      Hint("登入後，即可手動同步 Winlator 或 mtool 的遊戲存檔。")
      Field("伺服器網址", server, KeyboardType.Uri) { server = it }
      Field("帳號", username) { username = it }
      Field("密碼", password, KeyboardType.Password) { password = it }
      Field("裝置名稱", device) { device = it.take(64) }
      Button(
        onClick = {
          model.login(server, username, password, device)
          password = ""
        },
        enabled = server.length > 8 && username.isNotBlank() && password.isNotEmpty() && device.isNotBlank(),
        modifier = Modifier.fillMaxWidth()
      ) { Text("登入") }
      DiagnosticsExport(model)
    }
    Panel { AppUpdatePanel(model, installBlocked = model.screen.busy != null) }
  }
}

private val spacing = Arrangement.spacedBy(12.dp)
private val insets = PaddingValues(bottom = 30.dp)

@Composable
private fun Games(model: SaveHubModel, state: Screen, pickRoot: () -> Unit) {
  val account = checkNotNull(state.account)
  var adding by rememberSaveable { mutableStateOf(false) }
  var catalogOpen by rememberSaveable { mutableStateOf(false) }
  var catalogInitialTab by rememberSaveable { mutableStateOf(CatalogInitialTab.SEARCH) }
  var filter by rememberSaveable(account.scope) { mutableStateOf("全部") }
  val now = System.currentTimeMillis()
  val games = state.filteredGames(filter, model.background, now)
  val list = rememberLazyListState()
  // 只在回到遊戲庫時消耗通知，不關閉復原、選版或授權畫面。
  LaunchedEffect(model.attentionRequested, state.busy, account.scope) {
    if (model.attentionRequested && state.busy == null) {
      filter = "需要處理"
      // 前兩項為遊戲庫設定與離線備份，接著是保留完整錯誤原因的背景同步面板。
      list.scrollToItem(2)
      model.attentionRequested = false
    }
  }
  LazyColumn(state = list, contentPadding = insets, verticalArrangement = spacing) {
    item {
      Panel {
        Heading(account.user)
        Hint(account.server)
        state.storage?.let { StorageCompactSummary(it) }
        OutlinedButton(onClick = model::openServerSettings) { Text("伺服器與帳號管理") }
        HorizontalDivider()
        Heading("本機遊戲庫")
        Hint(state.root?.let(::treeDisplay)
          ?: "建議選擇內部儲存空間的 Games 資料夾。下載和還原需要寫入權限。")
        if (state.rootAccess == RootAccess.REVOKED) {
          Text("遊戲庫權限已失效，請重新授權原本的資料夾或更換目錄。", color = MaterialTheme.colorScheme.error)
        } else if (state.rootAccess == RootAccess.READ_ONLY) {
          Text("目前僅有讀取權限，下載或還原前請重新授權並允許寫入。", color = MaterialTheme.colorScheme.error)
        }
        OutlinedButton(onClick = pickRoot) { Text(if (state.root == null) "選擇資料夾" else "重新授權或更換") }
        SavePathGuide(
          hasAuthorizedRoot = state.root != null && state.rootAccess != RootAccess.REVOKED,
          rootRevoked = state.rootAccess == RootAccess.REVOKED,
          onOpenEngineSuggest = {
            catalogInitialTab = CatalogInitialTab.SUGGEST
            catalogOpen = true
          }
        )
      }
    }
    item { Panel { OfflineBackupEntry(model) } }
    item { Panel { BackgroundSyncSettings(model.background, model::setBackground) } }
    item { Panel { DiagnosticsExport(model) } }
    item { Panel { AppUpdatePanel(model, installBlocked = state.busy != null || state.pending != null) } }
    item {
      Row(verticalAlignment = Alignment.CenterVertically) {
        Heading("我的遊戲 · ${games.size}")
        Spacer(Modifier.weight(1f))
        TextButton(onClick = {
          catalogInitialTab = CatalogInitialTab.SEARCH
          catalogOpen = true
        }) { Text("遊戲清單") }
        Spacer(Modifier.width(4.dp))
        Button(onClick = { adding = true }) { Text("新增遊戲") }
      }
    }
    item {
      Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = spacing) {
        for (label in listOf("全部", "最近遊玩", "需要處理", "已封存")) {
          FilterChip(selected = filter == label, onClick = { filter = label }, label = { Text(label) })
        }
      }
    }
    if (games.isEmpty()) item {
      Hint(if (state.games.isEmpty()) "尚無遊戲。新增遊戲後，指定要同步的存檔位置。" else "目前沒有符合條件的遊戲。")
    }
    items(games, key = { it.id }) {
      GameCard(it, state.activity[it.id], state.issue(it, model.background, now)) { model.select(it) }
    }
  }
  if (adding) AddDialog(null, { adding = false }) { name, _ ->
    adding = false
    model.createGame(name)
  }
  if (catalogOpen) {
    GameCatalogScreen(model, state, initialTab = catalogInitialTab) { catalogOpen = false }
  }
}

@Composable
private fun GameCard(game: Game, activity: GameActivity?, issue: String?, open: () -> Unit) {
  Surface(onClick = open, shape = MaterialTheme.shapes.large) {
    Column(Modifier.fillMaxWidth().padding(18.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
      Heading(game.name)
      Latest(game)
      if (game.isArchived) Hint("已封存")
      if (issue != null) Text(issue, color = MaterialTheme.colorScheme.error)
      activity?.let {
        val locations = if (it.total == 0) "待確認" else "${it.bound}/${it.total}"
        Hint("本機位置 $locations · 本機備份 ${it.backups} 份")
        Hint("本機基準 ${it.base?.takeLast(8) ?: "未建立"} · 遠端 ${game.latestId?.takeLast(8) ?: "無"}")
        if (it.compared > 0) Hint("上次比對 ${localTime(Instant.ofEpochMilli(it.compared).toString())}")
      }
    }
  }
}

private fun localTime(value: String) = runCatching {
  val time = instantOf(value).atZone(ZoneId.systemDefault())
  DateTimeFormatter.ofPattern("yyyy/MM/dd HH:mm:ss").format(time)
}.getOrDefault(value)

@Composable
private fun Latest(game: Game) {
  if (game.latestAt == null) {
    Hint("尚無遠端版本")
  } else {
    val date = localTime(game.latestAt)
    Hint("最新版本 · ${game.latestDevice} · $date · ${game.fileCount} 個檔案")
  }
  if (game.conflicts > 0) Text("有 ${game.conflicts} 筆待處理衝突", color = MaterialTheme.colorScheme.error)
}

@Composable
private fun AddDialog(game: Game?, dismiss: () -> Unit, submit: (String, Boolean) -> Unit) {
  var value by rememberSaveable { mutableStateOf("") }
  var directory by rememberSaveable { mutableStateOf(true) }
  AlertDialog(
    onDismissRequest = dismiss, title = { Text(if (game == null) "新增遊戲" else "新增同步目標") },
    text = {
      Column(verticalArrangement = spacing) {
        Field(if (game == null) "遊戲名稱" else "目標代號，例如 save", value) {
          value = it.take(if (game == null) 128 else 64)
        }
        if (game != null) {
          Hint("代號由所有裝置共用。若其他裝置已新增目標，請直接指定該目標的位置。")
          Row(horizontalArrangement = spacing) {
            FilterChip(selected = directory, onClick = { directory = true }, label = { Text("資料夾") })
            FilterChip(selected = !directory, onClick = { directory = false }, label = { Text("單一檔案") })
          }
        }
      }
    },
    confirmButton = { Button(onClick = { submit(value, directory) }, enabled = value.isNotBlank()) { Text("新增") } },
    dismissButton = { TextButton(onClick = dismiss) { Text("取消") } }
  )
}

// 遠端已找不到遊戲時只提供本機備份、匯出與結束遊玩。
@Composable
private fun RemoteMissing(model: SaveHubModel, game: Game) {
  var ending by remember(game.id) { mutableStateOf(false) }
  if (ending) AlertDialog(
    onDismissRequest = { ending = false },
    title = { Text("已完全關閉遊戲？") },
    text = { Text("會先備份本機存檔，再結束保護。這款遊戲會離開清單並暫停同步，不會自動重建或上傳。") },
    confirmButton = { Button(onClick = { ending = false; model.endPlay() }) { Text("已關閉，結束遊玩") } },
    dismissButton = { TextButton(onClick = { ending = false }) { Text("繼續保護") } }
  )
  LazyColumn(contentPadding = insets, verticalArrangement = spacing) {
    item {
      Panel {
        Heading(REMOTE_MISSING)
        Hint("仍保護這台裝置的存檔，重新開啟後也有效。結束遊玩後，這款遊戲會離開清單，本機存檔與備份都會保留。")
        Button(onClick = model::backupNow) { Text("備份本機進度") }
        OutlinedButton(onClick = { model.versions(Source.BACKUP) }) { Text("本機備份") }
        OutlinedButton(onClick = { ending = true }) { Text("結束遊玩") }
      }
    }
    item { Panel { OfflineBackupEntry(model) } }
  }
}

@Composable
private fun GameDetail(model: SaveHubModel, state: Screen, game: Game, pickRoot: () -> Unit) {
  var adding by rememberSaveable(game.id) { mutableStateOf(false) }
  var unbind by remember { mutableStateOf<Target?>(null) }
  var editingTarget by remember { mutableStateOf<Target?>(null) }
  var archiving by remember(game.id) { mutableStateOf(false) }
  // 封存期間只停用會改動伺服器的操作。下載、還原與指定位置照常。
  val writable = !game.isArchived && !state.playing && !state.fixed
  var ending by remember(game.id) { mutableStateOf(false) }
  state.playPreview?.let { preview ->
    AlertDialog(
      onDismissRequest = model::cancelPlay,
      title = { Text("從本機進度開始遊玩？") },
      text = {
        Column(verticalArrangement = spacing) {
          Text(when {
            preview.offline -> "目前離線，無法確認其他裝置的進度。"
            preview.differs -> "本機與伺服器的存檔不同。若要改用遠端進度，請先取消並同步。"
            else -> "兩邊的存檔相同。"
          })
          if (preview.revision == null) Text("目前只能保護本機，其他裝置仍可同時遊玩。")
          preview.device?.let { Text("「$it」正在遊玩。接管只解除占用，兩台的進度可能分岔。") }
          Text("開始後會暫停同步。請在遊戲中存檔並完全關閉遊戲後，手動結束遊玩。")
        }
      },
      confirmButton = {
        Button(onClick = { model.startPlay(preview) }, enabled = state.busy == null) {
          Text(if (preview.occupantId == null) "開始遊玩" else "確認接管並開始遊玩")
        }
      },
      dismissButton = { TextButton(onClick = model::cancelPlay) { Text("取消") } }
    )
  }
  if (ending) AlertDialog(
    onDismissRequest = { ending = false },
    title = { Text("已完全關閉遊戲？") },
    text = { Text("請確認 Winlator 等模擬器中的遊戲已關閉，接著會備份並重新比對。") },
    confirmButton = { Button(onClick = { ending = false; model.endPlay() }) { Text("已關閉，結束遊玩") } },
    dismissButton = { TextButton(onClick = { ending = false }) { Text("繼續保護") } }
  )
  LazyColumn(contentPadding = insets, verticalArrangement = spacing) {
    item {
      Panel {
        Heading(if (state.playing) "遊玩保護中" else if (state.fixed) "已固定本機版本"
          else if (state.deferred) "已保留兩份，等待選版" else "手動同步")
        Latest(game)
        if (state.playing) {
          Hint(if (state.localProtectionOnly) "目前僅保護本機，無法確認其他裝置的占用狀態。"
            else "已暫停上傳與換檔。請在遊戲完全關閉後結束遊玩。")
          Button(onClick = { ending = true }) { Text("結束遊玩並比對") }
        } else if (!game.isArchived && state.targets.any { it.hint != null }) {
          Button(onClick = model::previewPlay) { Text("開始遊玩") }
          OutlinedButton(onClick = { model.fixLocal(!state.fixed) }) {
            Text(if (state.fixed) "解除固定並重新比對" else "固定本機版本，暫停同步")
          }
        }
        if (state.deferred) {
          Hint("已暫停同步，重新開啟後仍有效。可比對後選版，或先核對兩端再恢復原排程。")
          Row(horizontalArrangement = spacing) {
            OutlinedButton(
              onClick = model::previewResume,
              enabled = writable && state.root != null && state.targets.any { it.hint != null }
            ) { Text("恢復同步") }
            TextButton(
              onClick = model::backupNow, enabled = state.root != null && state.targets.any { it.hint != null }
            ) { Text("備份本機進度") }
          }
        }
        game.archivedAt?.let {
          Text("已封存 · ${localTime(it)}", color = MaterialTheme.colorScheme.primary, fontWeight = FontWeight.Bold)
          Hint("所有裝置都已停止同步，伺服器不會清理歷史版本。仍可手動下載、還原到本機，或查看與匯出歷史版本。")
          Button(onClick = { model.setArchived(false) }, modifier = Modifier.fillMaxWidth()) { Text("解封遊戲") }
        }
        if (game.conflicts > 0) {
          Button(onClick = model::conflicts, enabled = writable, modifier = Modifier.fillMaxWidth()) { Text("處理同步衝突") }
        }
        if (game.hasMissingBlobs) {
          Hint("伺服器最新版缺少部分存檔內容。" + if (writable) {
            "可用這台裝置相同內容的檔案手動補傳，維持手動操作、不會自動重試。"
          } else "請先解封，再從持有相同檔案的裝置補傳。")
          OutlinedButton(
            onClick = model::repairMissing,
            enabled = writable && !state.deferred && state.root != null && state.targets.any { it.hint != null },
            modifier = Modifier.fillMaxWidth()
          ) { Text("補傳遺失的存檔") }
        }
        if (state.root == null) Hint("請先返回遊戲清單選擇本機遊戲庫。")
        if (state.rootAccess == RootAccess.REVOKED || state.rootAccess == RootAccess.READ_ONLY) {
          Text(
            if (state.rootAccess == RootAccess.REVOKED) "遊戲庫權限已失效，請重新授權原本的資料夾。"
            else "遊戲庫目前僅有讀取權限，下載或還原前請重新授權並允許寫入。",
            color = MaterialTheme.colorScheme.error
          )
          OutlinedButton(onClick = pickRoot) { Text("重新授權遊戲庫") }
        }
        if (state.targets.none { it.hint != null }) Hint("新增或選擇目標，再指定存檔位置。")
        state.scan?.let { scan ->
          HorizontalDivider()
          for (part in scan.targets) {
            val size = Formatter.formatFileSize(LocalContext.current, part.entries.sumOf { it.size })
            Text("${part.target.key} · ${part.entries.size} 個檔案 · $size")
          }
        }
        Row(horizontalArrangement = spacing) {
          OutlinedButton(
            onClick = model::scan, enabled = writable && state.root != null && state.targets.any { it.hint != null }
          ) { Text(if (state.scan == null) "掃描存檔" else "重新掃描") }
          Button(onClick = model::compare, enabled = writable && state.scan != null) { Text("比對進度") }
        }
        HorizontalDivider()
        OutlinedButton(
          onClick = { model.preview(Source.LATEST) },
          enabled = state.root != null && state.targets.any { it.hint != null },
          modifier = Modifier.fillMaxWidth()
        ) { Text("下載最新版") }
        Row(horizontalArrangement = spacing) {
          TextButton(onClick = { model.versions(Source.HISTORY) }) { Text("歷史版本") }
          TextButton(onClick = { model.versions(Source.BACKUP) }) { Text("本機備份") }
        }
        OutlinedButton(onClick = model::openGameSettings, enabled = writable, modifier = Modifier.fillMaxWidth()) {
          Text("遊戲設定與保留策略")
        }
        if (writable) TextButton(onClick = { archiving = true }) { Text("封存遊戲") }
      }
    }
    item {
      Heading("同步目標")
      if (state.targets.isNotEmpty()) Hint("若其他裝置已建立目標，請直接指定這台裝置的位置。")
    }
    items(state.setupTargets(), key = { it.id }) { target ->
      val binding = state.bindingFor(target)
      Panel {
        Heading("${target.key} · ${if (target.directory) "資料夾" else "檔案"}")
        Hint(binding?.relativePath ?: if (target.hint == null) "尚未指定本機位置" else "請重新指定本機位置")
        TargetRuleSummary(target)
        Row(horizontalArrangement = spacing) {
          OutlinedButton(onClick = { model.browse(target) }, enabled = state.root != null) { Text("指定位置") }
          if (target.hint != null) TextButton(onClick = { unbind = target }) { Text("解除綁定") }
        }
        if (target.directory) {
          TextButton(onClick = { editingTarget = target }, enabled = writable) { Text("編輯篩選規則") }
        }
      }
    }
    item {
      TextButton(onClick = { adding = true }, enabled = writable) {
        Text(if (state.targets.isEmpty()) "新增同步目標" else "新增另一個同步目標")
      }
    }
  }
  if (adding) AddDialog(game, { adding = false }) { key, directory ->
    adding = false
    model.createTarget(key, directory)
  }
  if (archiving) AlertDialog(
    onDismissRequest = { archiving = false }, title = { Text("封存「${game.name}」？") },
    text = {
      Column(verticalArrangement = spacing) {
        Text("所有裝置都會停止同步這款遊戲，直到解封為止。歷史版本會全部保留，本機存檔不會變更。")
        if (game.id in state.pendingConfirmGameIds) {
          Text("結果尚未確認的上傳會保留，解封後會先確認原結果，不會當成未送出。", color = MaterialTheme.colorScheme.error)
        }
        if (game.id in state.resumableUploadGameIds) {
          Text("尚未完成的分段續傳會中斷；解封後可用相同內容接續，不必當成待確認結果。", color = MaterialTheme.colorScheme.error)
        }
      }
    },
    confirmButton = { Button(onClick = { archiving = false; model.setArchived(true) }) { Text("封存") } },
    dismissButton = { TextButton(onClick = { archiving = false }) { Text("取消") } }
  )
  unbind?.let { target ->
    AlertDialog(
      onDismissRequest = { unbind = null }, title = { Text("解除「${target.key}」的綁定？") },
      text = { Text("這台裝置會停止同步此目標。現有存檔和遠端歷史都會保留。") },
      confirmButton = { Button(onClick = { unbind = null; model.unbind(target) }) { Text("解除綁定") } },
      dismissButton = { TextButton(onClick = { unbind = null }) { Text("取消") } }
    )
  }
  editingTarget?.let { target ->
    TargetRulesDialog(
      target = target,
      hasPendingUpload = game.id in state.pendingUploadGameIds,
      awaitingConfirm = game.id in state.pendingConfirmGameIds,
      resumableUpload = game.id in state.resumableUploadGameIds,
      onDismiss = { editingTarget = null },
      onSave = { includes, excludes ->
        editingTarget = null
        model.updateTargetPatterns(target, includes, excludes)
      }
    )
  }
}

@Composable
private fun Browser(model: SaveHubModel, state: Screen, folder: Folder) {
  val target = folder.target
  val game = state.game
  val gameName = game?.name.orEmpty()
  val writable = game != null && !game.isArchived
  val rootUri = state.root
  val rootAccess = state.rootAccess
  val context = LocalContext.current
  val scope = rememberCoroutineScope()
  var suggestExpanded by rememberSaveable(target.id) { mutableStateOf(false) }
  var scanning by remember(target.id) { mutableStateOf(false) }
  var scanJob by remember(target.id) { mutableStateOf<Job?>(null) }
  var scanError by remember(target.id) { mutableStateOf<String?>(null) }
  var report by remember(target.id, rootUri) { mutableStateOf<EngineSuggestionReport?>(null) }
  var previewCandidate by remember(target.id) { mutableStateOf<TargetPathCandidate?>(null) }
  var editingRulesHint by remember(target.id) { mutableStateOf<String?>(null) }
  var catalogPreviewPair by remember(target.id) { mutableStateOf<Pair<CatalogGame, CatalogDetailPrefill>?>(null) }

  val candidates = remember(report, gameName, target, state.bindings, rootUri) {
    if (report != null && rootUri != null) {
      rankSuggestionsForTarget(report!!, gameName, target, state.bindings, rootUri)
    } else emptyList()
  }
  val currentFolderGuard = remember(candidates, folder.path) {
    blockedGameRootCandidateForPath(candidates, folder.path)
  }

  fun openRulesEditorFor(candidate: TargetPathCandidate) {
    val includeList = candidate.suggestedIncludePatterns.joinToString("、")
    val excludeList = candidate.suggestedExcludePatterns.joinToString("、")
    editingRulesHint = "「${candidate.ruleName}」建議包含規則：$includeList（排除規則建議保留 $excludeList）。系統不會自動修改篩選；請核對後自行輸入並按「儲存規則」。"
  }

  fun openCatalogApplyFor(candidate: TargetPathCandidate) {
    val suggestion = candidate.suggestion
    catalogPreviewPair = suggestion.game to CatalogDetailPrefill(
      profileId = suggestion.profile.id,
      anchorSafPath = suggestion.anchorSafPath,
      suggestedGameName = suggestion.suggestedGameName,
      relativePathOverrides = suggestion.relativePathOverrides,
      evidenceSummary = suggestion.evidence,
      ambiguityNotes = suggestion.ambiguities
    )
  }

  Column(verticalArrangement = spacing) {
    Panel {
      Heading("為「${target.key}」選擇${if (target.directory) "資料夾" else "檔案"}")
      Hint(childPath("遊戲庫", folder.path))
      if (target.directory && folder.path.isNotEmpty()) {
        if (currentFolderGuard != null) {
          Text(
            currentFolderGuard.filterBlockReason
              ?: "此資料夾為遊戲根目錄且篩選規則與建議不一致，已禁止直接綁定。",
            color = MaterialTheme.colorScheme.error,
            style = MaterialTheme.typography.bodySmall
          )
          Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (writable) {
              Button(onClick = { openRulesEditorFor(currentFolderGuard) }) {
                Text("編輯「${target.key}」篩選規則")
              }
            }
            OutlinedButton(onClick = { openCatalogApplyFor(currentFolderGuard) }) {
              Text("改由清單套用規則")
            }
          }
          if (!writable) {
            Hint("遊戲目前已封存，須先解封後才能修改此目標的篩選規則。")
          }
        } else {
          Button(onClick = { model.bind(target, folder.path) }) { Text("使用此資料夾") }
        }
      }
      HorizontalDivider()
      TextButton(onClick = { suggestExpanded = !suggestExpanded }, modifier = Modifier.fillMaxWidth()) {
        Text(if (suggestExpanded) "收合依引擎建議位置" else "展開依引擎建議位置（Winlator / mtool）")
      }
      if (suggestExpanded) {
        if (rootUri == null || rootAccess == RootAccess.REVOKED) {
          Text("遊戲庫授權無效，不會探查本機資料夾。請先返回重新授權。", color = MaterialTheme.colorScheme.error)
        } else {
          Hint("會先比照清單頁向 NAS 檢查已核准規則（離線或舊版伺服器自動回退帳號快取或內建種子），再唯讀檢視已授權遊戲庫內的引擎標記與 Winlator／mtool 結構；絕不自動綁定、不默改篩選、不啟動同步。")
          OutlinedButton(
            onClick = {
              if (scanning) return@OutlinedButton
              scanning = true
              scanError = null
              scanJob = scope.launch {
                val activeJob = coroutineContext[Job]
                try {
                  report = model.catalogSession { api, lib, ctx ->
                    val bindings = lib.dao.bindings().filter { it.root == rootUri }
                      .map { CatalogExistingBinding(it.targetId, it.relativePath, it.documentId) }
                    scanAuthorizedLibraryForSuggestions(
                      context = ctx,
                      account = lib.account,
                      rootUri = rootUri,
                      existingBindings = bindings,
                      api = api,
                      isCancelled = { activeJob?.isActive == false }
                    )
                  }
                } catch (ce: CancellationException) {
                  throw ce
                } catch (e: Exception) {
                  scanError = explainCatalogError(e)
                } finally {
                  scanning = false
                  scanJob = null
                }
              }
            },
            enabled = !scanning,
            modifier = Modifier.fillMaxWidth()
          ) {
            Text(
              when {
                scanning -> "正在讀取清單並唯讀掃描已授權遊戲庫…"
                report == null -> "掃描已授權遊戲庫以建議位置"
                else -> "重新掃描建議位置"
              }
            )
          }
          if (scanning) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
            OutlinedButton(onClick = { scanJob?.cancel() }, modifier = Modifier.fillMaxWidth()) {
              Text("取消掃描")
            }
          }
          scanError?.let { Text("掃描失敗：$it", color = MaterialTheme.colorScheme.error) }
          report?.let { r ->
            val originLabel = when (r.catalogOrigin) {
              CatalogOrigin.NAS_APPROVED -> "NAS 已核准清單"
              CatalogOrigin.CACHE -> "本機帳號快取清單"
              CatalogOrigin.BUILTIN -> "內建種子清單"
            }
            Hint("比對規則：$originLabel · revision ${r.catalogRevision}（共 ${r.catalogRuleCount} 筆）")
            r.catalogNotice?.let { Hint(it) }
            if (r.warnings.isNotEmpty()) {
              r.warnings.forEach { Hint("掃描提醒：$it") }
            }
            if (candidates.isEmpty()) {
              Hint("未比對到符合此${if (target.directory) "資料夾" else "檔案"}目標的清單引擎位置。系統不猜測未確認路徑，請直接使用下方目錄手動瀏覽指定。")
            } else {
              LazyColumn(Modifier.heightIn(max = 280.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                items(candidates, key = { it.id }) { candidate ->
                  Surface(
                    Modifier.fillMaxWidth(),
                    shape = MaterialTheme.shapes.medium,
                    color = MaterialTheme.colorScheme.surfaceVariant
                  ) {
                    Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                      Text(
                        "${candidate.suggestedGameName} · ${candidate.ruleName}",
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.Bold
                      )
                      Text("建議位置：遊戲庫/${candidate.fullSafPath}", style = MaterialTheme.typography.bodyMedium)
                      Hint("信心：${suggestionConfidenceLabel(candidate.confidence)}")
                      val status = when {
                        !candidate.exists -> "此位置尚未建立（可先在遊戲內存檔一次，或改從下方手動選擇）"
                        !candidate.kindMatches -> "位置類型不符"
                        candidate.directory -> {
                          val sizeText = Formatter.formatFileSize(context, candidate.matchedBytes)
                          "已找到資料夾（約 ${candidate.matchedFiles} 個符合規則的檔案，$sizeText）"
                        }
                        else -> "已找到檔案（約 ${Formatter.formatFileSize(context, candidate.matchedBytes)}）"
                      }
                      Hint(status)
                      if (candidate.currentBindingMatch) {
                        Text("此目標目前已綁定於此位置。", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.bodySmall)
                      }
                      if (candidate.overlappingOtherBindings.isNotEmpty()) {
                        Text(
                          "與其他目標綁定重疊（${candidate.overlappingOtherBindings.joinToString("、")}），不可直接綁定。",
                          color = MaterialTheme.colorScheme.error,
                          style = MaterialTheme.typography.bodySmall
                        )
                      }
                      candidate.filterBlockReason?.let { reason ->
                        Text(reason, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
                      }
                      candidate.ambiguities.forEach {
                        Text("• $it", color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
                      }
                      Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        TextButton(onClick = {
                          val browseDest = when {
                            candidate.directory && candidate.exists -> candidate.fullSafPath
                            else -> candidate.fullSafPath.substringBeforeLast('/', "")
                          }
                          model.browse(target, browseDest)
                        }) { Text("前往檢視資料夾") }
                        if (candidate.requiresFilterAdjustmentBeforeBind) {
                          OutlinedButton(onClick = { previewCandidate = candidate }) {
                            Text("檢視安全阻擋與處理")
                          }
                        } else {
                          Button(
                            onClick = { previewCandidate = candidate },
                            enabled = candidate.bindableNow
                          ) { Text("預覽並確認綁定") }
                        }
                      }
                      if (candidate.requiresFilterAdjustmentBeforeBind) {
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                          if (writable) {
                            OutlinedButton(onClick = { openRulesEditorFor(candidate) }) {
                              Text("編輯「${target.key}」篩選規則")
                            }
                          }
                          TextButton(onClick = { openCatalogApplyFor(candidate) }) {
                            Text("改由清單套用規則")
                          }
                        }
                      }
                    }
                  }
                }
              }
            }
          }
        }
      }
    }
    key(folder.path) {
      LazyColumn(contentPadding = insets, verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (folder.children.isEmpty()) item { Hint("這裡沒有可選取的項目") }
        items(folder.children, key = { it.name }) { child ->
          val path = childPath(folder.path, child.name)
          Surface(
            onClick = { if (child.directory) model.browse(target, path) else model.bind(target, path) },
            shape = MaterialTheme.shapes.medium
          ) {
            Row(Modifier.fillMaxWidth().padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
              Text(child.name, Modifier.weight(1f))
              Hint(if (child.directory) "開啟 ›" else "選取")
            }
          }
        }
      }
    }
  }
  previewCandidate?.let { rawCandidate ->
    val candidate = candidates.find { it.id == rawCandidate.id } ?: rawCandidate
    var confirmed by remember(candidate.id, target.includes, target.excludes) { mutableStateOf(false) }
    val blockedByFilter = candidate.requiresFilterAdjustmentBeforeBind
    AlertDialog(
      onDismissRequest = { previewCandidate = null },
      title = { Text(if (blockedByFilter) "已禁止直接綁定遊戲根目錄" else "確認使用建議位置") },
      text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = spacing) {
          Text("遊戲：${gameName.ifBlank { "目前遊戲" }} · 目標：${target.key}（${if (target.directory) "資料夾" else "單一檔案"}）", fontWeight = FontWeight.Bold)
          Text("建議 SAF 位置：遊戲庫/${candidate.fullSafPath}")
          Hint("比對規則：${candidate.ruleName}（${candidate.profileId}）· ${suggestionLayoutLabel(candidate.layoutKind)}")
          Hint("信心：${suggestionConfidenceLabel(candidate.confidence)}")
          candidate.filterBlockReason?.let { reason ->
            Text(reason, color = MaterialTheme.colorScheme.error, fontWeight = FontWeight.Bold)
            if (writable) {
              Button(
                onClick = {
                  previewCandidate = null
                  openRulesEditorFor(candidate)
                },
                modifier = Modifier.fillMaxWidth()
              ) { Text("前往編輯「${target.key}」篩選規則") }
            } else {
              Hint("遊戲已封存，請先解封後再編輯篩選規則。")
            }
            OutlinedButton(
              onClick = {
                previewCandidate = null
                openCatalogApplyFor(candidate)
              },
              modifier = Modifier.fillMaxWidth()
            ) { Text("改由自架遊戲清單套用規則") }
          }
          if (candidate.evidence.isNotEmpty()) {
            Heading("判斷依據")
            candidate.evidence.forEach { Hint("• $it") }
          }
          if (candidate.ambiguities.isNotEmpty()) {
            Text("可能歧義（請核對後再確認）", color = MaterialTheme.colorScheme.error, fontWeight = FontWeight.Bold)
            candidate.ambiguities.forEach { Text("• $it", color = MaterialTheme.colorScheme.error) }
          }
          candidate.patternNote?.let { Hint("篩選規則提醒：$it") }
          candidate.warnings.forEach { Hint("提醒：$it") }
          if (!blockedByFilter && candidate.bindableNow) {
            Row(verticalAlignment = Alignment.CenterVertically) {
              Checkbox(checked = confirmed, onCheckedChange = { confirmed = it })
              Text("我已核對位置與依據，確認只將「${target.key}」綁定到此位置（不改動本機存檔，也不啟動同步）。")
            }
          }
        }
      },
      confirmButton = {
        if (!blockedByFilter) {
          Button(
            onClick = {
              previewCandidate = null
              model.bind(target, candidate.fullSafPath)
            },
            enabled = confirmed && candidate.bindableNow
          ) { Text("確認綁定") }
        }
      },
      dismissButton = { TextButton(onClick = { previewCandidate = null }) { Text(if (blockedByFilter) "關閉" else "取消") } }
    )
  }
  editingRulesHint?.let { hint ->
    if (game != null && writable) {
      TargetRulesDialog(
        target = target,
        hasPendingUpload = game.id in state.pendingUploadGameIds,
        awaitingConfirm = game.id in state.pendingConfirmGameIds,
        resumableUpload = game.id in state.resumableUploadGameIds,
        recommendedHint = hint,
        onDismiss = { editingRulesHint = null },
        onSave = { includes, excludes ->
          editingRulesHint = null
          model.updateTargetPatterns(target, includes, excludes)
        }
      )
    } else {
      editingRulesHint = null
    }
  }
  catalogPreviewPair?.let { detail ->
    GameCatalogScreen(
      model = model,
      state = state,
      initialTab = CatalogInitialTab.SUGGEST,
      initialDetail = detail,
      onDismiss = { catalogPreviewPair = null }
    )
  }
}

@Composable
private fun DeferChoice(model: SaveHubModel) {
  TextButton(onClick = model::defer, modifier = Modifier.fillMaxWidth()) { Text("保留兩份，稍後決定") }
  Hint("不更動任何一邊，並暫停這款遊戲的同步。")
}

@Composable
private fun ChooseDirection(model: SaveHubModel, review: Review, chooseLocal: () -> Unit) {
  val latest = review.latest
  val keys = review.downloadKeys
  val local = remember(review) { review.scan.choiceSummary(keys) }
  AlertDialog(
    onDismissRequest = model::back,
    title = { Text(when {
      review.first.isNotEmpty() -> "首次連結存檔"
      review.configChanged -> "同步設定已變更"
      else -> "遠端已有新進度"
    }) },
    text = {
      Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = spacing) {
        Heading(review.scan.game.name)
        Text("比對目標　${keys.joinToString("、")}")
        Heading("這台裝置選定的目標 · ${local.count} 個檔案 · ${Formatter.formatFileSize(LocalContext.current, local.bytes)}")
        Hint("存檔時間　${local.savedAt?.let(::localTime) ?: "無存檔"}")
        if (!review.downloadOnly && local.count > 0) {
          Hint("本機可能含尚未上傳的進度。採用遠端前會先建立本機備份。")
        }
        if (latest != null) {
          VersionSummary("伺服器最新版（整款遊戲）", latest, false, highlight = true)
        } else {
          Hint("伺服器目前沒有最新版，無法改用遠端內容。")
        }
        if (review.downloadOnly) {
          Hint(if (review.first.isNotEmpty()) "本機目標是空的，請先下載存檔，避免清空遠端進度。"
            else "本機沒有其他變更，建議下載遠端的新進度。")
        }
        if (review.configChanged) {
          Hint("設定版本已改變，無法把差異當成已確認的本機進度。請選擇要以哪一份為準，避免覆寫遠端。")
        }
        if (review.downloadRemoved.isNotEmpty()) {
          Text(
            "採用遠端將移除本機 ${review.downloadRemoved.size} 個檔案（含重新納入規則但遠端尚未收錄的檔案）：",
            color = MaterialTheme.colorScheme.error
          )
          LazyColumn(Modifier.heightIn(max = 140.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            items(review.downloadRemoved) { path -> Hint("本機移除　$path") }
          }
        }
        if (review.configChanged && review.changedPaths.isNotEmpty()) {
          Text("採用本機將改動遠端 ${review.changedPaths.size} 個檔案：", color = MaterialTheme.colorScheme.error)
          LazyColumn(Modifier.heightIn(max = 140.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            items(review.changedPaths) { path -> Hint("改動　$path") }
          }
        }
        if (review.configChanged && review.removed.isNotEmpty()) {
          Text("採用本機將從遠端移除 ${review.removed.size} 個檔案：", color = MaterialTheme.colorScheme.error)
          LazyColumn(Modifier.heightIn(max = 140.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            items(review.removed) { path -> Hint("遠端移除　$path") }
          }
        }
        if (canPreviewRemote(review)) {
          Button(onClick = { model.chooseRemote(review) }, modifier = Modifier.fillMaxWidth()) {
            Text("採用遠端 · 預覽下載")
          }
          Hint("只會套用上述目標。覆寫前會再次確認並備份本機存檔。")
        }
        if (!review.downloadOnly) {
          OutlinedButton(onClick = chooseLocal, modifier = Modifier.fillMaxWidth()) {
            Text(if (review.willConflict) "上傳本機並保留兩版" else "採用本機 · 預覽上傳")
          }
          Hint(if (review.willConflict) "其他進度也有變更。上傳後需在衝突清單選擇要保留的版本。"
            else "上傳會包含這台裝置所有已綁定的目標。原本的遠端版本會留在歷史中。")
        }
        DeferChoice(model)
      }
    },
    confirmButton = { TextButton(onClick = model::back) { Text("取消") } }
  )
}

@Composable
private fun ConfirmResume(model: SaveHubModel, plan: ResumePreview) {
  val review = plan.review
  AlertDialog(
    onDismissRequest = model::back,
    title = { Text("恢復「${review.scan.game.name}」的同步？") },
    text = {
      Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = spacing) {
        Latest(review.scan.game)
        Text("恢復後沿用原基準。若已啟用背景同步，本機新進度可能上傳到其他裝置。換檔前仍須確認遊戲已關閉。")
        if (plan.pending?.awaitingConfirm() == true) Hint("恢復後會先查證上次上傳的結果。")
        if (review.held) Hint("本機還原保護仍然有效。")
        Text("本機新增或變更 ${review.changed} 個檔案，僅伺服器有 ${review.removed.size} 個檔案。")
        if (review.changedPaths.isNotEmpty() || review.removed.isNotEmpty()) {
          LazyColumn(Modifier.heightIn(max = 200.dp)) {
            items(review.changedPaths) { Hint("新增或變更　$it") }
            items(review.removed) { Hint("僅伺服器有　$it") }
          }
        }
      }
    },
    confirmButton = { Button(onClick = { model.confirmResume(plan) }) { Text("確認恢復同步") } },
    dismissButton = { TextButton(onClick = model::back) { Text("取消") } }
  )
}

@Composable
private fun ConfirmUpload(model: SaveHubModel, review: Review) {
  var choseLocal by remember(review) { mutableStateOf(false) }
  if (!choseLocal && review.downloadKeys.isNotEmpty()) {
    ChooseDirection(model, review) { choseLocal = true }
    return
  }
  var confirmed by remember(review) { mutableStateOf(false) }
  val needsConfirm = review.historyWarning != null || review.held || review.removed.isNotEmpty() || review.emptied.isNotEmpty() ||
    (review.configChanged && review.changedPaths.isNotEmpty())
  AlertDialog(
    onDismissRequest = model::back, title = { Text("確認上傳「${review.scan.game.name}」") },
    text = {
      Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = spacing) {
        Latest(review.scan.game)
        if (review.historyWarning != null) Hint("無法核對 NAS 版本歷史。已封存舊請求，選擇本機會以新操作重新上傳並影響其他裝置。")
        if (review.mixed) Hint("中斷復原時發現新寫入，存檔可能混有不同進度。請先檢查所有檔案，或取消並還原備份。")
        else if (review.held) Hint("此為本機還原版本，確認上傳後才會發布給其他裝置。")
        if (review.first.isNotEmpty()) {
          Heading("以本機為準　${review.first.joinToString("、")}")
        }
        Text("全部綁定目標與遠端相比，新增或變更 ${review.changed} 個檔案，移除 ${review.removed.size} 個檔案。")
        if (review.configChanged) {
          Hint("同步設定已變更。下列項目尚未能判定為已確認進度，上傳前請再核對。")
        }
        if (review.willConflict) Hint("上傳後伺服器會保留兩個版本，待你解決衝突。")
        if (review.changedPaths.isNotEmpty() && (review.configChanged || review.willConflict)) {
          LazyColumn(Modifier.heightIn(max = 180.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            items(review.changedPaths) { path -> Hint("改動　$path") }
          }
        }
        if (review.removed.isNotEmpty()) {
          LazyColumn(Modifier.heightIn(max = 180.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            items(review.removed) { path -> Hint("移除　$path") }
          }
          Hint("若這些檔案先前被排除、最近才重新納入同步，請取消並改用「下載最新版」取得，避免從遠端移除。")
        }
        if (needsConfirm) {
          val confirmLabel = when {
            review.emptied.isNotEmpty() ->
              "我確認上傳的版本會清空目標「${review.emptied.joinToString("、")}」，並從遠端移除上述檔案"
            review.removed.isNotEmpty() ->
              "我確認上傳的版本要從遠端移除上述 ${review.removed.size} 個檔案"
            else ->
              "我確認上傳的版本要改動上述 ${review.changedPaths.size} 個檔案"
          }
          Row(verticalAlignment = Alignment.CenterVertically) {
            Checkbox(checked = confirmed, onCheckedChange = { confirmed = it })
            Text(confirmLabel, color = MaterialTheme.colorScheme.error)
          }
        }
        Hint("請先關閉遊戲。上傳前會再次檢查本機存檔。")
        if (review.changed > 0 || review.removed.isNotEmpty()) DeferChoice(model)
      }
    },
    confirmButton = {
      Button(onClick = { model.upload(review) }, enabled = !needsConfirm || confirmed) { Text("確認上傳") }
    },
    dismissButton = { TextButton(onClick = model::back) { Text("取消") } }
  )
}

@Composable
private fun Versions(model: SaveHubModel, list: VersionList, game: Game) {
  val local = list.source == Source.BACKUP
  val trashed = !local && list.filter == HistoryFilter.TRASHED
  // 離線快取只有摘要；還原、匯出、編輯備註、釘選與發布都需要伺服器。
  val online = list.cachedAt == null
  // 封存期間不可改動伺服器上的版本，本機備份不受影響。
  val writable = local || !game.isArchived
  var publishing by remember(list, game.latestId) { mutableStateOf<Version?>(null) }
  LazyColumn(contentPadding = insets, verticalArrangement = spacing) {
    item {
      Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Heading(if (local) "本機備份" else "歷史版本")
        if (!local) {
          Row(horizontalArrangement = spacing) {
            for (tab in HistoryFilter.entries) {
              FilterChip(
                selected = list.filter == tab,
                onClick = { if (list.filter != tab) model.versions(Source.HISTORY, tab) },
                label = { Text(tab.label) }
              )
            }
          }
        }
        val subtitle = when {
          !local && game.isArchived -> "遊戲已封存，伺服器不會清理這些版本。仍可還原到本機或匯出 ZIP；編輯備註、釘選與發布需先解封。"
          local -> "遊玩期間與還原前建立，可離線使用。每款遊戲保留最近 ${model.screen.backupLimit} 份，另保留釘選與找不到完整副本的備份，可能占用更多空間。"
          list.filter == HistoryFilter.COMPLETED -> "選擇版本以比對差異。從這裡還原只會影響本機；釘選的版本不會被自動清理。"
          list.filter == HistoryFilter.CONFLICTED ->
            "列出尚未解決的衝突版本，僅含當時提交的目標，可還原本機或發布為最新版。"
          else -> "寬限期內的淘汰或衝突落選版本，釘選即可救回至「已完成」分頁。"
        }
        Hint(subtitle)
        if (local && list.versions.isNotEmpty() && !model.screen.playing) {
          OutlinedButton(onClick = model::compareBackups) { Text("核對伺服器最新版") }
          Hint("只核對當下的最新版清單。相符不代表伺服器檔案可還原，核對結果不會用來清理備份。")
        }
        list.cachedAt?.let {
          Text(
            "目前顯示離線快取，讀取時間 ${localTime(Instant.ofEpochMilli(it).toString())}，可能不是最新狀態。連線後按「重新整理」才能還原、匯出、編輯備註、釘選或發布。",
            color = MaterialTheme.colorScheme.error
          )
        }
        if (local) BackupLimit(model.screen.backupLimit, model.screen.games, list.backupRows, model::setBackupLimit)
      }
    }
    if (list.versions.isEmpty()) {
      val empty = when {
        local -> "尚無本機備份"
        list.filter == HistoryFilter.COMPLETED -> "尚無歷史版本"
        list.filter == HistoryFilter.CONFLICTED -> "尚無保留中的衝突版本"
        else -> "目前沒有待清理的版本"
      }
      item { Panel { Hint(empty) } }
    }
    items(list.versions, key = { it.id }) { version ->
      Panel {
        if (online && !local && version.id == game.latestId) {
          Text("伺服器最新版", color = MaterialTheme.colorScheme.primary, fontWeight = FontWeight.Bold)
        }
        if (!local && version.status == "conflicted") {
          Text(
            if (trashed) "衝突落選版本 · 寬限期內" else "衝突版本 · 僅含當時提交的目標",
            color = MaterialTheme.colorScheme.error,
            fontWeight = FontWeight.Medium
          )
        }
        if (version.pinned) {
          Text("已釘選（不自動清理）", color = MaterialTheme.colorScheme.primary)
        }
        Heading("${version.device} · ${version.count} 個檔案")
        if (local) Hint(when (list.backupComparison?.get(version.id)) {
          true -> "與最新版相符"
          false -> "與最新版不同，可能含未上傳進度"
          null -> if (list.backupComparison == null) "尚未核對" else "無法核對"
        })
        version.savedAt?.let { Hint("存檔時間　${localTime(it)}") }
        Hint("${if (local) "備份" else "上傳"}時間　${localTime(version.time)}")
        version.purgeAt?.let { Hint("預計清理　${localTime(it)}") }
        if (!local) VersionNoteBlock(version.note)
        if (online) Row(horizontalArrangement = spacing) {
          if (!game.remoteMissing) {
            OutlinedButton(onClick = { model.preview(list.source, version.id) }) { Text("比對本機存檔") }
          }
          if (!local) {
            TextButton(onClick = { model.listHistoryFiles(version) }) { Text("選擇檔案還原") }
          }
          if (writable && trashed) {
            Button(onClick = { model.pin(version, true) }) { Text("釘選救回") }
          } else if (writable) {
            TextButton(onClick = {
              if (local) model.pinBackup(version, !version.pinned) else model.pin(version, !version.pinned)
            }) { Text(if (version.pinned) "取消釘選" else "釘選") }
          }
        }
        if (online && !local) {
          VersionHistoryNoteAndExportActions(
            version = version,
            noteWritable = noteWritable(game, version),
            exportable = exportable(version),
            onEditNote = { model.editNote(version) },
            onExport = { model.prepareExport(version) }
          )
        }
        if (online && writable && !local && !trashed && game.latestId != null && version.id != game.latestId) {
          TextButton(onClick = { publishing = version }) { Text("發布為最新版") }
        }
      }
    }
  }
  publishing?.let { version ->
    AlertDialog(
      onDismissRequest = { publishing = null },
      title = { Text("將「${game.name}」的歷史版本發布為最新版？") },
      text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = spacing) {
          Latest(game)
          HorizontalDivider()
          Heading("將發布的版本 · ${version.device}")
          version.savedAt?.let { Hint("存檔時間　${localTime(it)}") }
          Hint("上傳時間　${localTime(version.time)} · ${version.count} 個檔案")
          Text("此版本未包含的同步目標會沿用目前最新版。")
          Text("其他裝置下次同步時會看到這個版本。本機存檔不會被修改。")
        }
      },
      confirmButton = {
        Button(onClick = { publishing = null; model.publish(version) }) { Text("確認發布") }
      },
      dismissButton = { TextButton(onClick = { publishing = null }) { Text("取消") } }
    )
  }
}

@Composable
private fun BackupLimit(
  limit: Int, games: List<Game>, rows: List<Backup>, save: (Int, List<Backup>, Set<String>) -> Unit
) {
  var text by rememberSaveable(limit) { mutableStateOf(limit.toString()) }
  val value = text.toIntOrNull()?.takeIf { it in BACKUP_LIMITS }
  Field("保留份數（${BACKUP_LIMITS.first}–${BACKUP_LIMITS.last}，適用所有遊戲）", text, KeyboardType.Number) {
    text = it.filter(Char::isDigit).take(2)
  }
  var confirming by remember(value, rows) { mutableStateOf(false) }
  OutlinedButton(onClick = {
    if (value != null && value < limit) confirming = true else save(checkNotNull(value), emptyList(), emptySet())
  }, enabled = value != null && value != limit) { Text("儲存保留份數") }
  if (confirming && value != null) {
    val candidates = remember(rows, value) { retentionCandidates(rows, value) }
    val names = remember(games) { games.associate { it.id to it.name } }
    var pins by remember(candidates) { mutableStateOf(emptySet<String>()) }
    AlertDialog(
      onDismissRequest = { confirming = false },
      title = { Text("所有遊戲都調低為 $value 份？") },
      text = {
        Column(verticalArrangement = spacing) {
          Hint("超額備份共 ${candidates.size} 份。勾選要釘選的備份，釘選不占份數。")
          LazyColumn(Modifier.heightIn(max = 260.dp)) {
            items(candidates, key = { it.id }) { row ->
              Row(verticalAlignment = Alignment.CenterVertically) {
                Checkbox(checked = row.id in pins, onCheckedChange = { checked ->
                  pins = if (checked) pins + row.id else pins - row.id
                })
                Text("${names[row.gameId] ?: row.gameId} · ${row.files} 個檔案\n${localTime(Instant.ofEpochMilli(row.created).toString())}")
              }
            }
          }
          Hint("現在不會刪除備份。日後只清理能驗證另有完整本機副本的未釘選備份。")
        }
      },
      confirmButton = { TextButton(onClick = {
        confirming = false
        save(value, candidates, pins)
      }) { Text("套用釘選並調低份數") } },
      dismissButton = { TextButton(onClick = { confirming = false }) { Text("取消") } }
    )
  }
}

@Composable
private fun HistoryFiles(model: SaveHubModel, list: HistoryFileList) {
  LazyColumn(contentPadding = insets, verticalArrangement = spacing) {
    item {
      Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Heading("選擇要還原的檔案")
        Hint("${list.version.device} · ${localTime(list.version.time)}")
        list.version.savedAt?.let { Hint("存檔時間　${localTime(it)}") }
        Hint("只會把選定的一個檔案寫回本機。其他檔案、遠端版本和同步基準都不會改變，也不會自動發布。")
      }
    }
    if (list.files.isEmpty()) {
      item { Panel { Hint("此版本沒有可列出的檔案") } }
    }
    items(list.files, key = { "${it.targetKey}/${it.path}" }) { file ->
      val blocked = snapshotFileBlockReason(list.scan, file)
      Panel {
        Heading(file.display)
        file.modifiedAt?.let { Hint("存檔時間　${localTime(it)}") }
        Hint("大小　${file.blob.size} 位元組")
        if (blocked != null) {
          Text(blocked, color = MaterialTheme.colorScheme.error)
        } else {
          Button(onClick = { model.previewFile(file) }) { Text("預覽還原此檔") }
        }
      }
    }
  }
}

@Composable
private fun ConfirmRestore(model: SaveHubModel, plan: RestorePlan) {
  val latest = plan.source == Source.LATEST
  val single = plan.filePick != null
  val changes = plan.changes
  val added = changes.count { it.old == null }
  val removed = changes.count { it.new == null }
  val overwritten = changes.size - added - removed
  val destructive = removed + overwritten > 0
  val needsConfirm = changes.isNotEmpty()
  val ordered = remember(plan) { changes.sortedBy { it.new != null } }
  var confirmed by remember(plan) { mutableStateOf(false) }
  AlertDialog(
    onDismissRequest = model::back,
    title = { Text(when {
      latest -> "下載最新版"
      single -> "還原單一檔案"
      else -> "還原至本機"
    }) },
    text = {
      Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = spacing) {
        Heading(plan.scan.game.name)
        Text("${plan.version.device} · ${localTime(plan.version.time)}")
        plan.version.savedAt?.let { Hint("存檔時間　${localTime(it)}") }
        Hint("套用目標　${plan.selected.joinToString("、") { it.target.key }}")
        plan.filePick?.let { pick ->
          Hint("選定檔案　${if (pick.path == ".") pick.targetKey else "${pick.targetKey}/${pick.path}"}")
          Text("只會寫入這一個檔案。其他本機檔案不會被覆寫或移除。")
        }
        if (plan.source == Source.HISTORY && plan.version.status == "conflicted") {
          Hint("此為衝突版本，僅會套用當時提交且本機已綁定的目標。")
        }
        if (!latest) Hint("遠端與同步基準都會維持原狀，也不會自動發布。")
        if (latest && plan.historyWarning != null) Hint("無法核對 NAS 版本歷史。確認後會以目前的伺服器版本為準，舊請求將另行保存。")
        if (latest && !plan.advanceBase) Hint("還有其他目標尚未同步，套用後請再比對一次。")
        if (changes.isEmpty()) {
          Text(if (latest) "內容相同，確認後會記錄同步版本。" else "本機內容已相同，無需還原。")
        } else {
          Text(if (single) {
            if (added == 1) "將新增 1 個檔案" else "將覆寫 1 個檔案"
          } else {
            "新增 $added 個、覆寫 $overwritten 個、移除 $removed 個檔案"
          })
          LazyColumn(Modifier.heightIn(max = 180.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            items(ordered) { change ->
              val action = when {
                change.new == null -> "移除"
                change.old == null -> "新增"
                else -> "覆寫"
              }
              Hint("$action　${change.location.display}")
            }
          }
          Hint("請先關閉遊戲。套用前會在「本機備份」自動備份${if (single) "此目標" else ""}，" +
            "保留最近 ${model.screen.backupLimit} 份、釘選的備份及無法驗證另有副本的備份。")
          if (removed > 0) {
            Hint("若曾將原排除的檔案重新納入同步規則，而此版本未收錄該檔案，套用時會將其從本機移除，請先核對移除清單。")
          }
          if (needsConfirm) {
            Row(verticalAlignment = Alignment.CenterVertically) {
              Checkbox(checked = confirmed, onCheckedChange = { confirmed = it })
              Text(
                if (single) "我已關閉遊戲，確認只還原上述這一個檔案" else "我已關閉遊戲，確認套用上述存檔變更",
                color = MaterialTheme.colorScheme.error
              )
            }
          }
          if (latest) DeferChoice(model)
        }
      }
    },
    confirmButton = {
      if (latest || changes.isNotEmpty()) {
        Button(onClick = { model.restore(plan) }, enabled = !needsConfirm || confirmed) {
          Text(if (latest) "確認同步" else "確認還原")
        }
      } else {
        TextButton(onClick = model::back) { Text("關閉") }
      }
    },
    dismissButton = {
      if (latest || changes.isNotEmpty()) TextButton(onClick = model::back) { Text("取消") }
    }
  )
}

@Composable
private fun Recovery(model: SaveHubModel, job: RestoreJob, authorize: () -> Unit) {
  var confirmed by remember(job) { mutableStateOf(false) }
  Column(Modifier.verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) {
    Panel {
      Heading("上次還原中斷")
      Text("同步已暫停。請先關閉遊戲，再復原上次操作前的存檔。")
      Hint("無法辨識的變更會保留在原處。復原後仍可從本機備份取回原始存檔。")
      Hint("原遊戲庫　${treeDisplay(job.root)}")
      Row(verticalAlignment = Alignment.CenterVertically) {
        Checkbox(checked = confirmed, onCheckedChange = { confirmed = it })
        Text("已核對原遊戲庫並關閉遊戲，同意回復已寫入和未寫完的存檔")
      }
      Button(onClick = model::recover, enabled = confirmed, modifier = Modifier.fillMaxWidth()) { Text("復原中斷的操作") }
      OutlinedButton(onClick = authorize, modifier = Modifier.fillMaxWidth()) { Text("重新授權原遊戲庫") }
      DiagnosticsExport(model)
    }
  }
}

@Composable
private fun VersionSummary(title: String, version: Version, fromHere: Boolean, highlight: Boolean = false) {
  val colors = MaterialTheme.colorScheme
  Surface(
    modifier = Modifier.fillMaxWidth(),
    color = if (highlight) colors.primaryContainer else colors.surfaceVariant,
    shape = MaterialTheme.shapes.medium
  ) {
    Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(5.dp)) {
      Heading(title)
      val size = Formatter.formatFileSize(LocalContext.current, version.totalBytes)
      Text("${version.device}${if (fromHere) "（本機）" else ""} · ${version.count} 個檔案 · $size")
      Text("存檔時間　${version.savedAt?.let(::localTime) ?: "無存檔"}", style = MaterialTheme.typography.bodyMedium)
      Text("上傳時間　${localTime(version.time)}", style = MaterialTheme.typography.bodyMedium)
    }
  }
}

@Composable
private fun ConflictList(model: SaveHubModel, conflicts: List<Conflict>) {
  var selection by remember(conflicts) { mutableStateOf<Pair<Conflict, Resolution>?>(null) }
  LazyColumn(contentPadding = insets, verticalArrangement = spacing) {
    item {
      Heading("同步衝突")
      Hint(if (conflicts.isEmpty()) "目前沒有待處理的衝突。" else
        "請比較存檔時間與上傳時間。衝突版本是上傳當時的副本，不包含之後的本機變更。")
      if (conflicts.isNotEmpty()) DeferChoice(model)
    }
    items(conflicts, key = { it.id }) { conflict ->
      Panel {
        Heading("衝突目標 · ${conflict.keys.joinToString("、")}")
        VersionSummary("衝突版本", conflict.submitted, conflict.fromHere)
        VersionSummary("伺服器最新版", conflict.latest, conflict.latestFromHere, highlight = true)
        OutlinedButton(
          onClick = { selection = conflict to Resolution.SUBMITTED }, modifier = Modifier.fillMaxWidth()
        ) { Text("採用衝突版本") }
        OutlinedButton(
          onClick = { selection = conflict to Resolution.LATEST }, modifier = Modifier.fillMaxWidth()
        ) { Text("保留伺服器最新版") }
      }
    }
  }
  selection?.let { (conflict, choice) ->
    val submitted = choice == Resolution.SUBMITTED
    AlertDialog(
      onDismissRequest = { selection = null },
      title = { Text("確認解決衝突？") },
      text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = spacing) {
          if (submitted) {
            VersionSummary("選擇的衝突版本", conflict.submitted, conflict.fromHere)
            Text("伺服器會將這份副本發布為最新版，其他裝置同步時會收到此版本。本機存檔不會變更。")
          } else {
            VersionSummary("保留伺服器最新版", conflict.latest, conflict.latestFromHere, highlight = true)
            Text("未採用的衝突版本將進入伺服器的清理寬限期。")
            Hint(if (conflict.fromHere) "接著會比對本機存檔，確認後才會套用。" else "這台裝置的存檔不會變更。")
          }
        }
      },
      confirmButton = {
        Button(onClick = { selection = null; model.resolve(conflict, choice) }) { Text("確認選擇") }
      },
      dismissButton = { TextButton(onClick = { selection = null }) { Text("取消") } }
    )
  }
}
