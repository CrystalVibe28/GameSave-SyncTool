package io.savehub.android

import android.net.Uri
import android.text.format.Formatter
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import java.time.LocalDate
import java.time.ZoneId
import java.time.format.DateTimeFormatter

private val catalogSpacing = Arrangement.spacedBy(10.dp)

enum class CatalogInitialTab { SEARCH, SUGGEST }

data class CatalogDetailPrefill(
  val profileId: String,
  val anchorSafPath: String,
  val suggestedGameName: String,
  val relativePathOverrides: Map<String, String> = emptyMap(),
  val evidenceSummary: List<String> = emptyList(),
  val ambiguityNotes: List<String> = emptyList()
)

private sealed interface CatalogPage {
  data object Search : CatalogPage
  data object Suggest : CatalogPage
  data class Detail(
    val game: CatalogGame,
    val session: Int,
    val prefill: CatalogDetailPrefill? = null,
    val returnToSuggest: Boolean = false
  ) : CatalogPage
  data class ApplyResult(
    val result: CatalogApplyResult,
    val game: CatalogGame,
    val prefill: CatalogDetailPrefill? = null,
    val returnToSuggest: Boolean = false
  ) : CatalogPage
  data class NewSubmission(val session: Int, val seed: CatalogGameDraft? = null) : CatalogPage
  data object MySubmissions : CatalogPage
}

private fun catalogTimeText(value: String): String = runCatching {
  val time = instantOf(value).atZone(ZoneId.systemDefault())
  DateTimeFormatter.ofPattern("yyyy/MM/dd HH:mm").format(time)
}.getOrDefault(value)

@Composable
private fun CatalogCard(
  modifier: Modifier = Modifier,
  content: @Composable ColumnScope.() -> Unit
) {
  Surface(modifier = modifier.fillMaxWidth(), shape = MaterialTheme.shapes.large) {
    Column(Modifier.padding(16.dp), verticalArrangement = catalogSpacing, content = content)
  }
}

@Composable
private fun CatalogHeading(text: String) {
  Text(text, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
}

@Composable
private fun CatalogHint(text: String) {
  Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun CatalogError(text: String) {
  Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.error)
}

@Composable
private fun CatalogInfoBanner(text: String) {
  Surface(
    Modifier.fillMaxWidth(),
    shape = MaterialTheme.shapes.medium,
    color = MaterialTheme.colorScheme.secondaryContainer
  ) { Text(text, Modifier.padding(12.dp), style = MaterialTheme.typography.bodyMedium) }
}

@Composable
fun GameCatalogScreen(
  model: SaveHubModel,
  state: Screen,
  initialTab: CatalogInitialTab = CatalogInitialTab.SEARCH,
  initialDetail: Pair<CatalogGame, CatalogDetailPrefill>? = null,
  onDismiss: () -> Unit
) {
  val context = LocalContext.current.applicationContext
  val scope = rememberCoroutineScope()
  var page by remember(initialTab, initialDetail) {
    mutableStateOf<CatalogPage>(
      when {
        initialDetail != null -> CatalogPage.Detail(
          game = initialDetail.first,
          session = 0,
          prefill = initialDetail.second,
          returnToSuggest = initialTab == CatalogInitialTab.SUGGEST
        )
        initialTab == CatalogInitialTab.SUGGEST -> CatalogPage.Suggest
        else -> CatalogPage.Search
      }
    )
  }
  var sessionCounter by remember { mutableIntStateOf(0) }
  var loaded by remember { mutableStateOf<CatalogLoadedCatalog?>(null) }
  var loadingCatalog by remember { mutableStateOf(false) }
  var notice by remember { mutableStateOf<String?>(null) }

  val refreshCatalog: (Boolean) -> Unit = { forceDownload ->
    if (!loadingCatalog) {
      loadingCatalog = true
      scope.launch {
        try {
          val result = model.catalogSession { api, lib, ctx ->
            loadCatalogFromSource(ctx, CatalogRemote(api), CatalogCache(ctx, lib.account), forceDownload)
          }
          loaded = result
          notice = result.notice
        } catch (ce: CancellationException) {
          throw ce
        } catch (e: Exception) {
          notice = explainCatalogError(e)
        } finally {
          loadingCatalog = false
        }
      }
    }
  }

  LaunchedEffect(Unit) {
    val initial = try {
      model.catalogSession { _, lib, ctx ->
        val cached = CatalogCache(ctx, lib.account).load()
        if (cached != null) {
          CatalogLoadedCatalog(
            games = cached.games, revision = cached.revision, origin = CatalogOrigin.CACHE,
            notice = "已先顯示本機快取的已核准清單，正在檢查 NAS 是否有更新…"
          )
        } else {
          val builtin = loadBuiltinCatalog(ctx)
          CatalogLoadedCatalog(
            games = builtin.games, revision = builtin.revision, origin = CatalogOrigin.BUILTIN,
            notice = "正在連線 NAS 取得已核准清單…"
          )
        }
      }
    } catch (ce: CancellationException) {
      throw ce
    } catch (_: Exception) {
      val builtin = loadBuiltinCatalog(context)
      CatalogLoadedCatalog(
        games = builtin.games, revision = builtin.revision, origin = CatalogOrigin.BUILTIN,
        notice = "暫時無法使用本機快取，先以內建種子清單顯示。"
      )
    }
    loaded = initial
    refreshCatalog(false)
  }

  fun backInside(): Boolean {
    return when (val current = page) {
      CatalogPage.Search, CatalogPage.Suggest -> false
      is CatalogPage.Detail -> {
        page = if (current.returnToSuggest) CatalogPage.Suggest else CatalogPage.Search
        true
      }
      is CatalogPage.ApplyResult -> {
        page = if (current.returnToSuggest) CatalogPage.Suggest else CatalogPage.Search
        true
      }
      is CatalogPage.NewSubmission -> {
        page = if (initialTab == CatalogInitialTab.SUGGEST) CatalogPage.Suggest else CatalogPage.Search
        true
      }
      CatalogPage.MySubmissions -> {
        page = if (initialTab == CatalogInitialTab.SUGGEST) CatalogPage.Suggest else CatalogPage.Search
        true
      }
    }
  }

  BackHandler(enabled = !loadingCatalog) {
    if (!backInside()) onDismiss()
  }

  Dialog(onDismissRequest = { if (!loadingCatalog) onDismiss() }, properties = DialogProperties(usePlatformDefaultWidth = false)) {
    Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
      Column(Modifier.fillMaxSize().imePadding().padding(horizontal = 16.dp, vertical = 10.dp)) {
        val isTopTab = page == CatalogPage.Search || page == CatalogPage.Suggest ||
          page is CatalogPage.NewSubmission || page == CatalogPage.MySubmissions
        Row(
          Modifier.widthIn(max = 720.dp).fillMaxWidth().align(Alignment.CenterHorizontally),
          verticalAlignment = Alignment.CenterVertically
        ) {
          if (!isTopTab) {
            TextButton(onClick = { if (!backInside()) onDismiss() }) { Text("返回") }
          }
          Text(
            when (page) {
              CatalogPage.Suggest -> "依引擎建議路徑"
              CatalogPage.Search, CatalogPage.MySubmissions, is CatalogPage.NewSubmission -> "自架遊戲清單"
              is CatalogPage.Detail -> "規則預覽與套用"
              is CatalogPage.ApplyResult -> "套用結果"
            },
            Modifier.weight(1f),
            style = MaterialTheme.typography.headlineSmall,
            fontWeight = FontWeight.Bold
          )
          TextButton(onClick = onDismiss) { Text("關閉") }
        }

        val currentPage = page
        if (isTopTab) {
          Row(
            Modifier.widthIn(max = 720.dp).fillMaxWidth().align(Alignment.CenterHorizontally).horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
          ) {
            FilterChip(selected = currentPage == CatalogPage.Suggest, onClick = { page = CatalogPage.Suggest }, label = { Text("依引擎建議") })
            FilterChip(selected = currentPage == CatalogPage.Search, onClick = { page = CatalogPage.Search }, label = { Text("搜尋規則") })
            FilterChip(selected = currentPage == CatalogPage.MySubmissions, onClick = { page = CatalogPage.MySubmissions }, label = { Text("我的投稿") })
            FilterChip(
              selected = currentPage is CatalogPage.NewSubmission,
              onClick = {
                sessionCounter += 1
                page = CatalogPage.NewSubmission(sessionCounter, null)
              },
              label = { Text("投稿新規則") }
            )
          }
        }

        Box(Modifier.widthIn(max = 720.dp).fillMaxWidth().weight(1f).align(Alignment.CenterHorizontally)) {
          Column(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            if (loadingCatalog) LinearProgressIndicator(Modifier.fillMaxWidth())
            notice?.let { text ->
              Surface(
                Modifier.fillMaxWidth(),
                shape = MaterialTheme.shapes.medium,
                color = MaterialTheme.colorScheme.secondaryContainer
              ) {
                Row(Modifier.padding(horizontal = 12.dp, vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                  Text(text, Modifier.weight(1f), style = MaterialTheme.typography.bodySmall)
                  TextButton(onClick = { notice = null }) { Text("關閉") }
                }
              }
            }
            Box(Modifier.weight(1f)) {
              when (val current = page) {
                CatalogPage.Suggest -> CatalogSuggestPage(
                  model = model,
                  state = state,
                  loaded = loaded,
                  refreshEnabled = !loadingCatalog,
                  onRefreshCatalog = { refreshCatalog(true) },
                  onPreviewSuggestion = { suggestion ->
                    sessionCounter += 1
                    page = CatalogPage.Detail(
                      game = suggestion.game,
                      session = sessionCounter,
                      prefill = CatalogDetailPrefill(
                        profileId = suggestion.profile.id,
                        anchorSafPath = suggestion.anchorSafPath,
                        suggestedGameName = suggestion.suggestedGameName,
                        relativePathOverrides = suggestion.relativePathOverrides,
                        evidenceSummary = suggestion.evidence,
                        ambiguityNotes = suggestion.ambiguities
                      ),
                      returnToSuggest = true
                    )
                  },
                  onOpenSearch = { page = CatalogPage.Search },
                  onOpenSubmission = {
                    sessionCounter += 1
                    page = CatalogPage.NewSubmission(sessionCounter, null)
                  },
                  onClose = onDismiss
                )
                CatalogPage.Search -> CatalogSearchPage(
                  loaded = loaded,
                  refreshEnabled = !loadingCatalog,
                  onRefresh = { refreshCatalog(true) },
                  onSelect = { game ->
                    sessionCounter += 1
                    page = CatalogPage.Detail(game, sessionCounter)
                  }
                )
                is CatalogPage.Detail -> key(current.session) {
                  CatalogDetailPage(
                    model = model,
                    state = state,
                    game = current.game,
                    prefill = current.prefill,
                    onTemplateSubmission = { seed ->
                      sessionCounter += 1
                      page = CatalogPage.NewSubmission(sessionCounter, seed)
                    },
                    onApplied = { result ->
                      page = CatalogPage.ApplyResult(
                        result = result,
                        game = current.game,
                        prefill = current.prefill,
                        returnToSuggest = current.returnToSuggest
                      )
                    }
                  )
                }
                is CatalogPage.ApplyResult -> CatalogApplyResultPage(
                  result = current.result,
                  onRetryPreview = {
                    sessionCounter += 1
                    page = CatalogPage.Detail(
                      game = current.game,
                      session = sessionCounter,
                      prefill = current.prefill,
                      returnToSuggest = current.returnToSuggest
                    )
                  },
                  onContinueSearch = { page = if (current.returnToSuggest) CatalogPage.Suggest else CatalogPage.Search },
                  onClose = onDismiss
                )
                is CatalogPage.NewSubmission -> key(current.session) {
                  CatalogSubmissionFormPage(
                    model = model,
                    initialDraft = current.seed,
                    onGoToMySubmissions = { page = CatalogPage.MySubmissions }
                  )
                }
                CatalogPage.MySubmissions -> CatalogMySubmissionsPage(model)
              }
            }
          }
        }
      }
    }
  }
}

// ── 依引擎自動建議路徑頁 ──

@Composable
private fun CatalogSuggestPage(
  model: SaveHubModel,
  state: Screen,
  loaded: CatalogLoadedCatalog?,
  refreshEnabled: Boolean,
  onRefreshCatalog: () -> Unit,
  onPreviewSuggestion: (EnginePathSuggestion) -> Unit,
  onOpenSearch: () -> Unit,
  onOpenSubmission: () -> Unit,
  onClose: () -> Unit
) {
  val context = LocalContext.current
  val scope = rememberCoroutineScope()
  val rootUri = state.root
  val rootAccess = state.rootAccess
  var scanning by remember { mutableStateOf(false) }
  var scanJob by remember { mutableStateOf<Job?>(null) }
  var scanError by remember { mutableStateOf<String?>(null) }
  var report by remember(rootUri) { mutableStateOf<EngineSuggestionReport?>(null) }

  val rootPicker = rememberLauncherForActivityResult(PickLibraryTree()) { uri ->
    if (uri != null) model.authorize(uri)
  }

  fun runScan() {
    val activeRoot = rootUri ?: return
    if (scanning || rootAccess == RootAccess.REVOKED) return
    scanning = true
    scanError = null
    scanJob = scope.launch {
      val activeJob = coroutineContext[Job]
      try {
        val result = model.catalogSession { api, lib, ctx ->
          val bindings = lib.dao.bindings().filter { it.root == activeRoot }
            .map { CatalogExistingBinding(it.targetId, it.relativePath, it.documentId) }
          scanAuthorizedLibraryForSuggestions(
            context = ctx,
            account = lib.account,
            rootUri = activeRoot,
            existingBindings = bindings,
            loadedCatalog = loaded,
            api = api,
            isCancelled = { activeJob?.isActive == false }
          )
        }
        report = result
      } catch (ce: CancellationException) {
        throw ce
      } catch (e: Exception) {
        scanError = explainCatalogError(e)
      } finally {
        scanning = false
        scanJob = null
      }
    }
  }

  LazyColumn(contentPadding = PaddingValues(bottom = 28.dp), verticalArrangement = catalogSpacing) {
    item {
      CatalogCard {
        CatalogHeading("依引擎自動建議存檔位置（Winlator / mtool）")
        CatalogHint("只唯讀檢視你已授權的 SAF 遊戲庫，比對自架 NAS 或內建清單中的引擎標記（例如 RPG Maker MV、MZ、VX Ace）與 Winlator／mtool 常見目錄結構。絕不探查未授權路徑、不改動檔案、不自動綁定，也不會啟動同步。")
        if (loaded != null) {
          val originText = when (loaded.origin) {
            CatalogOrigin.NAS_APPROVED -> "NAS 已核准清單"
            CatalogOrigin.CACHE -> "本機快取清單"
            CatalogOrigin.BUILTIN -> "內建種子清單"
          }
          CatalogHint("目前比對規則來源：$originText · revision ${loaded.revision}（共 ${loaded.games.size} 筆規則）")
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
          OutlinedButton(onClick = onRefreshCatalog, enabled = refreshEnabled && !scanning) { Text("更新清單規則") }
          OutlinedButton(onClick = onOpenSearch, enabled = !scanning) { Text("手動搜尋規則") }
        }
      }
    }

    if (rootUri == null || rootAccess == RootAccess.REVOKED) {
      item {
        CatalogCard {
          CatalogHeading("需要先授權遊戲庫才能建議路徑")
          CatalogError(
            if (rootAccess == RootAccess.REVOKED) "原本授權的遊戲庫權限已失效。SaveHub 不會在無權限狀態下探查本機目錄。"
            else "尚未授權任何遊戲庫資料夾。SaveHub 只會讀取你以系統選擇器明確授權的目錄樹，不會掃描裝置儲存空間或 /Android/data。"
          )
          Button(
            onClick = { rootPicker.launch(rootUri?.let { Uri.parse(it) }) },
            modifier = Modifier.fillMaxWidth()
          ) { Text(if (rootUri == null) "選擇並授權遊戲庫資料夾" else "重新授權遊戲庫資料夾") }
          CatalogHint("建議授權存放遊戲的上層共享資料夾（例如 Games 或 MTool/Games）。若暫不授權，也可點上方「手動搜尋規則」查閱各引擎常見位置。")
        }
      }
    } else {
      item {
        CatalogCard {
          CatalogHeading("已授權遊戲庫唯讀掃描")
          if (rootAccess == RootAccess.READ_ONLY) {
            CatalogInfoBanner("目前遊戲庫僅有讀取權限：仍可唯讀偵測並預覽建議路徑；未來需要下載或還原時，請重新授權並允許寫入。")
            OutlinedButton(onClick = { rootPicker.launch(Uri.parse(rootUri)) }, modifier = Modifier.fillMaxWidth()) {
              Text("重新授權遊戲庫並允許寫入")
            }
          }
          Button(
            onClick = ::runScan,
            enabled = !scanning && loaded != null,
            modifier = Modifier.fillMaxWidth()
          ) {
            Text(
              when {
                scanning -> "正在唯讀掃描已授權遊戲庫…"
                report == null -> "開始掃描已授權遊戲庫"
                else -> "重新掃描遊戲庫"
              }
            )
          }
          if (scanning) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
            OutlinedButton(onClick = { scanJob?.cancel() }, modifier = Modifier.fillMaxWidth()) {
              Text("取消掃描")
            }
          }
          scanError?.let { CatalogError("掃描未完成：$it") }
          report?.let { r ->
            if (loaded != null && (r.catalogRevision != loaded.revision || r.catalogOrigin != loaded.origin)) {
              CatalogInfoBanner("清單規則已更新，可按「重新掃描遊戲庫」改用最新規則重新比對。")
            }
            CatalogHint("已檢視 ${r.scannedDirectories} 個目錄 · 找到 ${r.suggestions.size} 筆路徑建議 · ${r.unmatchedFolders.size} 個未比對到規則的資料夾。")
            r.warnings.forEach { CatalogInfoBanner("掃描提醒：$it") }
          }
        }
      }

      val currentReport = report
      if (currentReport != null) {
        if (currentReport.suggestions.isEmpty()) {
          item {
            CatalogCard {
              CatalogHeading("未比對到已核准清單中的引擎規則")
              CatalogHint("在已授權遊戲庫內沒有找到符合目前清單引擎標記或 Winlator 共享結構的存檔位置。SaveHub 不會猜測或虛構未確認的路徑。")
              CatalogHint("常見原因：遊戲使用未收錄的引擎、Winlator 遊戲將存檔留在容器內部 C: 槽（尚未對應到共享磁碟），或遊戲尚未產生過存檔。")
            }
          }
        }

        items(currentReport.suggestions, key = { it.id }) { suggestion ->
          CatalogCard {
            Row(verticalAlignment = Alignment.CenterVertically) {
              Column(Modifier.weight(1f)) {
                Text(suggestion.suggestedGameName, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
                CatalogHint("${suggestion.game.name} · ${suggestionLayoutLabel(suggestion.layoutKind)}")
              }
              Text(
                when (suggestion.confidence) {
                  SuggestionConfidence.HIGH -> "高信心"
                  SuggestionConfidence.MEDIUM -> "中信心"
                  SuggestionConfidence.LOW -> "低信心"
                },
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.Bold,
                color = when (suggestion.confidence) {
                  SuggestionConfidence.HIGH -> MaterialTheme.colorScheme.primary
                  SuggestionConfidence.MEDIUM -> MaterialTheme.colorScheme.onSurfaceVariant
                  SuggestionConfidence.LOW -> MaterialTheme.colorScheme.error
                }
              )
            }
            CatalogHint("信心評估：${suggestionConfidenceLabel(suggestion.confidence)}")
            CatalogHint("建議錨點：${if (suggestion.anchorSafPath.isEmpty()) "（遊戲庫根目錄本身）" else "遊戲庫/${suggestion.anchorSafPath}"}")

            Text("具體建議位置", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
            suggestion.targets.forEach { t ->
              Surface(
                Modifier.fillMaxWidth(),
                shape = MaterialTheme.shapes.medium,
                color = MaterialTheme.colorScheme.surfaceVariant
              ) {
                Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                  Text(
                    "${t.key} · ${if (t.directory) "資料夾" else "單一檔案"} · ${if (t.fullSafPath.isEmpty()) "（不可直接綁定根目錄）" else "遊戲庫/${t.fullSafPath}"}",
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.Bold
                  )
                  val statusText = when {
                    t.fullSafPath.isEmpty() -> "不可直接綁定遊戲庫根目錄，請改授權上一層資料夾"
                    !t.exists -> "本機尚未找到此位置（可先於遊戲內存檔一次，或進預覽調整路徑）"
                    !t.kindMatches -> "位置存在但類型不符（需要${if (t.directory) "資料夾" else "單一檔案"}）"
                    t.directory -> {
                      val sizeText = Formatter.formatFileSize(context, t.matchedBytes)
                      val more = if (t.scanTruncated) "（部分估算）" else ""
                      "位置存在 · 目前符合篩選的檔案約 ${t.matchedFiles} 個（$sizeText）$more"
                    }
                    else -> "檔案存在（約 ${Formatter.formatFileSize(context, t.matchedBytes)}）"
                  }
                  CatalogHint(statusText)
                  CatalogHint(catalogPatternSummary(CatalogTarget(t.key, t.kind, t.resolvedRelativePath, t.includePatterns, t.excludePatterns)))
                  if (t.overlappingBindings.isNotEmpty()) {
                    CatalogError("與本機既有綁定重疊：${t.overlappingBindings.joinToString("、")}")
                  }
                  t.notes.filterNot { it.startsWith("與本機既有綁定位置重疊") }.forEach { CatalogHint("• $it") }
                }
              }
            }

            if (suggestion.evidence.isNotEmpty()) {
              Text("判斷依據", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
              suggestion.evidence.forEach { CatalogHint("• $it") }
            }
            if (suggestion.ambiguities.isNotEmpty()) {
              Surface(
                Modifier.fillMaxWidth(),
                shape = MaterialTheme.shapes.medium,
                color = MaterialTheme.colorScheme.errorContainer
              ) {
                Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                  Text("可能歧義（請務必核對）", fontWeight = FontWeight.Bold, style = MaterialTheme.typography.titleSmall, color = MaterialTheme.colorScheme.onErrorContainer)
                  suggestion.ambiguities.forEach {
                    Text("• $it", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onErrorContainer)
                  }
                }
              }
            }
            suggestion.warnings.forEach { CatalogInfoBanner("提醒：$it") }

            Button(
              onClick = { onPreviewSuggestion(suggestion) },
              modifier = Modifier.fillMaxWidth()
            ) {
              Text(if (suggestion.hasBindableTarget) "預覽並確認套用" else "預覽並手動調整路徑")
            }
          }
        }

        if (currentReport.unmatchedFolders.isNotEmpty()) {
          item {
            CatalogCard {
              CatalogHeading("未比對到引擎規則的資料夾（${currentReport.unmatchedFolders.size}）")
              CatalogHint("以下資料夾未符合目前清單的引擎標記或規則。系統不猜測未知引擎的存檔位置；請依下方手動退路處理：")
              currentReport.unmatchedFolders.take(20).forEach { folder ->
                val suffix = if (folder.alreadyBound) "（此資料夾內已有手動綁定）" else ""
                CatalogHint("• 遊戲庫/${folder.relativePath}$suffix")
              }
              if (currentReport.unmatchedFolders.size > 20) {
                CatalogHint("（另有 ${currentReport.unmatchedFolders.size - 20} 個未列出）")
              }
            }
          }
        }
      }
    }

    item {
      CatalogCard {
        CatalogHeading("不支援或未識別時的手動退路（Winlator / mtool）")
        CatalogHint("1. Winlator：若遊戲把存檔存在 Wine 容器內部的 C:（例如 Documents、Saved Games、AppData），Android SAF 無法直接讀取容器私有區。請先在 Winlator 容器磁碟設定將共享資料夾掛載到容器，確認遊戲寫入該共享資料夾後，再回 SaveHub 手動指定位置。")
        CatalogHint("2. mtool：請確認授權的是 MTool/Games 或其上層資料夾。若外掛或特殊封裝改寫了存檔路徑，請先在遊戲內存檔一次，再從遊戲頁按「指定位置」手動瀏覽挑選。")
        CatalogHint("3. 未收錄引擎或遊戲：你隨時可在遊戲頁手動「新增目標 → 指定位置」，或到「投稿新規則」提供經公開來源核對的規則給 NAS 管理員審核。")
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
          OutlinedButton(onClick = onOpenSearch) { Text("搜尋完整清單") }
          OutlinedButton(onClick = onOpenSubmission) { Text("投稿新規則") }
        }
        TextButton(onClick = onClose) { Text("關閉清單，改由遊戲頁手動指定位置") }
      }
    }
  }
}

// ── 搜尋頁 ──

@Composable
private fun CatalogSearchPage(
  loaded: CatalogLoadedCatalog?,
  refreshEnabled: Boolean,
  onRefresh: () -> Unit,
  onSelect: (CatalogGame) -> Unit
) {
  var query by rememberSaveable { mutableStateOf("") }
  var onlyGameRoot by rememberSaveable { mutableStateOf(false) }

  if (loaded == null) {
    Column(Modifier.fillMaxSize(), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.Center) {
      CircularProgressIndicator()
      Spacer(Modifier.height(12.dp))
      CatalogHint("正在讀取清單…")
    }
    return
  }

  val results = remember(loaded.games, query, onlyGameRoot) {
    val matched = searchCatalogGames(loaded.games, query)
    if (onlyGameRoot) matched.filter { g -> g.profiles.any { it.base == "game_root" } } else matched
  }

  LazyColumn(contentPadding = PaddingValues(bottom = 24.dp), verticalArrangement = catalogSpacing) {
    item {
      CatalogCard {
        val originText = when (loaded.origin) {
          CatalogOrigin.NAS_APPROVED -> "NAS 已核准清單"
          CatalogOrigin.CACHE -> "本機快取的已核准清單（離線或舊版相容）"
          CatalogOrigin.BUILTIN -> "內建種子清單（離線備援）"
        }
        CatalogHeading("$originText · revision ${loaded.revision}")
        CatalogHint("共 ${loaded.games.size} 筆已核准規則。投稿在 NAS 管理員核准前不會出現在這裡。")
        if (!loaded.serverSupported) {
          Text(
            "相容模式：伺服器目前無法提供清單 API（舊版或離線）。你仍可搜尋並套用本機規則；手動同步完全不受影響。",
            color = MaterialTheme.colorScheme.primary,
            style = MaterialTheme.typography.bodyMedium
          )
        }
        OutlinedButton(onClick = onRefresh, enabled = refreshEnabled) { Text("從 NAS 更新已核准清單") }
      }
    }
    item {
      CatalogCard {
        OutlinedTextField(
          value = query,
          onValueChange = { query = it.take(MAX_CATALOG_QUERY_CHARS) },
          label = { Text("搜尋遊戲名稱、別名、ID 或引擎") },
          singleLine = true,
          modifier = Modifier.fillMaxWidth()
        )
        FilterChip(
          selected = onlyGameRoot,
          onClick = { onlyGameRoot = !onlyGameRoot },
          label = { Text("只看可直接對應遊戲目錄的 profile（game_root）") }
        )
        CatalogHint("搜尋不分大小寫，依完全相符、前綴、子字串、引擎名稱排序。套用前必須由你確認位置與篩選規則，不會自動連結。")
      }
    }
    if (results.isEmpty()) {
      item { CatalogHint("找不到符合「$query」的已核准規則。你可以到「投稿新規則」投稿，由 NAS 管理員審核後生效。") }
    }
    items(results, key = { it.id }) { game ->
      CatalogCard {
        Row(verticalAlignment = Alignment.CenterVertically) {
          Text(game.name, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
          Text(catalogKindLabel(game.kind), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
        }
        if (game.aliases.isNotEmpty()) CatalogHint("別名：${game.aliases.joinToString("、")}")
        game.engine?.let { CatalogHint("引擎：$it") }
        val rootProfiles = game.profiles.count { it.base == "game_root" }
        CatalogHint(
          "${game.profiles.size} 個 profile" +
            if (rootProfiles > 0) "（其中 $rootProfiles 個為 game_root，可直接對應遊戲目錄）" else "（位置需手動指定 SAF 相對目錄）"
        )
        OutlinedButton(onClick = { onSelect(game) }, modifier = Modifier.fillMaxWidth()) { Text("預覽規則與選擇位置") }
      }
    }
  }
}

// ── 規則預覽與確認套用頁 ──

@Composable
private fun CatalogDetailPage(
  model: SaveHubModel,
  state: Screen,
  game: CatalogGame,
  prefill: CatalogDetailPrefill? = null,
  onTemplateSubmission: (CatalogGameDraft) -> Unit,
  onApplied: (CatalogApplyResult) -> Unit
) {
  val context = LocalContext.current
  val scope = rememberCoroutineScope()
  val rootUri = state.root
  val rootAccess = state.rootAccess

  var profileId by remember {
    val preferred = prefill?.profileId?.let { id -> game.profiles.firstOrNull { it.id == id } }
    mutableStateOf((preferred ?: game.profiles.firstOrNull { it.base == "game_root" } ?: game.profiles.first()).id)
  }
  val profile = game.profiles.firstOrNull { it.id == profileId } ?: game.profiles.first()

  var existingGames by remember { mutableStateOf(state.games.map { CatalogExistingGame(it.id, it.name, it.isArchived) }) }
  var existingBindings by remember { mutableStateOf(emptyList<CatalogExistingBinding>()) }
  var refreshNonce by remember { mutableIntStateOf(0) }

  LaunchedEffect(refreshNonce) {
    try {
      val pair = model.catalogSession { _, lib, _ ->
        runCatching { lib.refreshGames() }
        val games = lib.dao.games().map { CatalogExistingGame(it.id, it.name, it.isArchived) }
        val bindings = lib.dao.bindings().map { CatalogExistingBinding(it.targetId, it.relativePath, it.documentId) }
        Pair(games, bindings)
      }
      existingGames = pair.first
      existingBindings = pair.second
    } catch (ce: CancellationException) {
      throw ce
    } catch (_: Exception) {
      // 預覽可沿用已知的本機清單；套用前仍會即時向伺服器預檢。
    }
  }

  Column(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
    CatalogHeading(game.name)
    Text("規則 ID：${game.id} · ${catalogKindLabel(game.kind)}")

    if (game.profiles.size > 1) {
      Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        game.profiles.forEach { p ->
          FilterChip(selected = p.id == profile.id, onClick = { profileId = p.id }, label = { Text("${p.id}（${if (p.base == "game_root") "game_root" else "手動指定"}）") })
        }
      }
    }

    Box(Modifier.weight(1f)) {
      key(profile.id) {
    val matchedPrefill = prefill?.takeIf { it.profileId == profile.id }
    var anchorSafPath by remember { mutableStateOf<String?>(matchedPrefill?.anchorSafPath) }
    var anchorText by remember { mutableStateOf(matchedPrefill?.anchorSafPath.orEmpty()) }
    var overrides by remember { mutableStateOf(matchedPrefill?.relativePathOverrides.orEmpty()) }
    var selectedKeys by remember { mutableStateOf<Set<String>?>(null) }
    var linkError by remember { mutableStateOf<String?>(null) }
    var nameEdited by remember { mutableStateOf(false) }
    val initialGameName = matchedPrefill?.suggestedGameName?.ifBlank { null } ?: game.name
    var gameName by remember { mutableStateOf(initialGameName) }
    var gameChoice by remember { mutableStateOf<CatalogGameChoice>(CatalogGameChoice.NewGame(initialGameName)) }
    var showExistingPicker by remember { mutableStateOf(false) }
    var browserOpen by remember { mutableStateOf(false) }
    var browsePath by remember { mutableStateOf("") }
    var browseChildren by remember { mutableStateOf<List<Node>>(emptyList()) }
    var browseError by remember { mutableStateOf<String?>(null) }
    var topFolders by remember { mutableStateOf<List<String>>(emptyList()) }
    var remoteTargets by remember { mutableStateOf(emptyList<CatalogExistingTarget>()) }
    var remoteTargetsLoadedFor by remember { mutableStateOf<String?>(null) }
    var inspection by remember { mutableStateOf(emptyMap<String, CatalogSafInspection>()) }
    var inspecting by remember { mutableStateOf(false) }
    var completedSignature by remember { mutableStateOf<String?>(null) }
    var applying by remember { mutableStateOf(false) }
    var applyError by remember { mutableStateOf<String?>(null) }

    val rootPicker = rememberLauncherForActivityResult(PickLibraryTree()) { uri ->
      if (uri != null) model.authorize(uri)
    }

    LaunchedEffect(rootUri, rootAccess) {
      if (rootUri == null || rootAccess == RootAccess.REVOKED) return@LaunchedEffect
      val folders = runCatching {
        model.catalogSession { _, _, ctx ->
          val docs = Documents(ctx.contentResolver, Uri.parse(rootUri))
          docs.verifyAccess()
          val rootNode = docs.resolve("")
          docs.children(rootNode.id).filter { it.directory && !it.partial && !it.virtual }
            .map { it.name }.sortedBy { it.lowercase() }
        }
      }.getOrDefault(emptyList())
      topFolders = folders
    }

    LaunchedEffect(browserOpen, browsePath, rootUri) {
      if (!browserOpen || rootUri == null) return@LaunchedEffect
      browseError = null
      val loadedChildren = runCatching {
        model.catalogSession { _, _, ctx ->
          val docs = Documents(ctx.contentResolver, Uri.parse(rootUri))
          docs.verifyAccess()
          val dir = docs.resolve(browsePath)
          if (!dir.directory) error("上層不是資料夾")
          docs.children(dir.id).filter { it.directory && !it.partial && !it.virtual }
            .sortedBy { it.name.lowercase() }
        }
      }.getOrElse {
        browseError = "無法讀取資料夾：${explainCatalogError(it)}"
        emptyList()
      }
      browseChildren = loadedChildren
    }

    LaunchedEffect(gameChoice, refreshNonce) {
      val choice = gameChoice
      val targetKey = if (choice is CatalogGameChoice.ExistingGame) choice.gameId else "new"
      remoteTargetsLoadedFor = null
      remoteTargets = if (choice is CatalogGameChoice.ExistingGame) {
        runCatching {
          model.catalogSession { api, _, _ -> fetchCatalogExistingTargets(api, choice.gameId) }
        }.getOrDefault(emptyList())
      } else emptyList()
      remoteTargetsLoadedFor = targetKey
    }

    val signature = buildString {
      append(profile.id).append('|').append(anchorSafPath.orEmpty()).append('|')
      overrides.entries.sortedBy { it.key }.forEach { append(it.key).append('=').append(it.value).append(';') }
    }

    LaunchedEffect(signature, refreshNonce) {
      val anchor = anchorSafPath
      completedSignature = null
      if (anchor == null || rootUri == null || rootAccess == RootAccess.REVOKED) {
        inspection = emptyMap()
        completedSignature = signature
        return@LaunchedEffect
      }
      delay(300)
      inspecting = true
      val effectiveTargets = profile.targets.map { t -> t.copy(relativePath = overrides[t.key] ?: t.relativePath) }
      inspection = try {
        model.catalogSession { _, _, ctx -> inspectCatalogTargets(ctx, rootUri, anchor, profile, effectiveTargets) }
      } catch (ce: CancellationException) {
        inspecting = false
        throw ce
      } catch (e: Exception) {
        val msg = explainCatalogError(e)
        profile.targets.associate { t ->
          t.key to CatalogSafInspection(
            fullSafPath = joinCatalogPath(anchor, overrides[t.key] ?: t.relativePath),
            exists = false, kindMatches = false, matchedFiles = 0, matchedBytes = 0L,
            missingMarkers = emptyList(), scanTruncated = false, error = msg
          )
        }
      }
      completedSignature = signature
      inspecting = false
    }

    val anchorProvided = anchorSafPath != null
    val defaultSelectedKeys: Set<String> = if (!anchorProvided) emptySet() else {
      profile.targets.mapNotNull { t ->
        val info = inspection[t.key]
        if (info != null && info.exists && info.kindMatches && info.error == null) t.key else null
      }.toSet()
    }
    val effectiveSelectedKeys = selectedKeys ?: defaultSelectedKeys
    // 錨點、目標路徑簽章、遊戲歸屬、遊戲名稱或勾選集合變更時，確認勾選一律失效，須重新確認。
    var confirmed by remember(signature, gameChoice, gameName, effectiveSelectedKeys) { mutableStateOf(false) }
    val plan = planCatalogTargets(
      anchorSafPath = anchorSafPath.orEmpty(),
      targets = profile.targets,
      selectedKeys = effectiveSelectedKeys,
      overrides = overrides,
      existingRemoteTargets = remoteTargets,
      existingBindings = existingBindings
    ).withInspection(inspection, gameChoice, existingGames)

    val selectedUninspected = plan.items.any { item ->
      item.selected && !item.duplicate && inspection[item.key] == null
    }
    val currentChoice = gameChoice
    val remoteReady = currentChoice !is CatalogGameChoice.ExistingGame || remoteTargetsLoadedFor == currentChoice.gameId
    val confirmReady = plan.canConfirm && anchorProvided && !inspecting && remoteReady &&
      completedSignature == signature && !selectedUninspected

    LazyColumn(contentPadding = PaddingValues(bottom = 28.dp), verticalArrangement = catalogSpacing) {
      if (matchedPrefill != null) {
        item {
          CatalogCard {
            CatalogHeading("來自依引擎路徑建議（尚未套用）")
            CatalogHint("以下已預填建議的錨點位置與遊戲名稱，但尚未建立遊戲或綁定。請核對實際位置、依據與歧義後，在最下方勾選確認才套用（綁定維持 linked=false，不會自動同步）。")
            matchedPrefill.evidenceSummary.forEach { CatalogHint("• $it") }
            matchedPrefill.ambiguityNotes.forEach { CatalogError("• $it") }
          }
        }
      }
      item {
        CatalogCard {
          CatalogHeading("1. 選擇規則 profile")
          CatalogHint("平台標記：${catalogPlatformsLabel(profile.platforms)} · 環境：${catalogRuntimeLabel(profile.runtime)}")
          CatalogHint("基底位置：${catalogBaseLabel(profile.base)}")
          CatalogInfoBanner(catalogBaseMappingHint(profile.base))
          CatalogHint("規則建議 anchorPath（相對於基底）：${displayRelativePath(profile.anchorPath)}")
          if (profile.markers.isNotEmpty()) {
            val missing = inspection.values.firstOrNull()?.missingMarkers
            Text("識別標記（markers）", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
            profile.markers.forEach { marker ->
              val label = when {
                !anchorProvided || missing == null -> "（選擇錨點後檢查） $marker"
                marker in missing -> "✗ 缺少：$marker"
                else -> "✓ 已找到：$marker"
              }
              Text(
                label,
                style = MaterialTheme.typography.bodySmall,
                color = if (missing != null && marker in missing) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant
              )
            }
            CatalogHint("缺少 marker 只作警示，不阻止你確認套用非標準部署的存檔位置。")
          }
          if (profile.installDirNames.isNotEmpty()) CatalogHint("常見安裝資料夾名稱：${profile.installDirNames.joinToString("、")}")
          profile.note?.let { CatalogInfoBanner("規則注意事項：$it") }
          linkError?.let { CatalogError(it) }
          Text("公開資料來源（只在你點擊時開啟連結，不會自動連線）", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
          val uriHandler = LocalUriHandler.current
          game.sources.forEach { source ->
            Column {
              Text("${source.title}（${catalogSourceKindLabel(source.kind)} · 查證 ${source.verifiedAt}）", style = MaterialTheme.typography.bodySmall)
              TextButton(onClick = {
                linkError = if (runCatching { uriHandler.openUri(source.url) }.isFailure) "無法開啟瀏覽器，請確認裝置已安裝瀏覽器。" else null
              }) {
                Text("開啟來源網址 ↗", style = MaterialTheme.typography.bodySmall)
              }
            }
          }
        }
      }

      item {
        CatalogCard {
          CatalogHeading("2. 指定 SAF 錨點目錄（在已授權遊戲庫內）")
          state.message?.let { CatalogHint(it) }
          if (rootUri == null || rootAccess == RootAccess.REVOKED) {
            Text("尚未授權可用的遊戲庫資料夾。請用系統選擇器授權存放 Winlator／mtool 遊戲的上層目錄（例如共享的 Games 資料夾）。")
            OutlinedButton(onClick = { rootPicker.launch(rootUri?.let { Uri.parse(it) }) }, modifier = Modifier.fillMaxWidth()) {
              Text("選擇並授權遊戲庫資料夾")
            }
          } else {
            if (rootAccess == RootAccess.READ_ONLY) {
              CatalogHint("目前遊戲庫僅有讀取權限：仍可用清單建立並上傳存檔；之後若要下載或還原，請再重新授權寫入。")
              OutlinedButton(onClick = { rootPicker.launch(Uri.parse(rootUri)) }, modifier = Modifier.fillMaxWidth()) {
                Text("重新授權遊戲庫並允許寫入")
              }
            }
            Text(
              "目前錨點相對路徑：" + when (anchorSafPath) {
                null -> "尚未指定"
                "" -> "遊戲庫根目錄（由下方目標相對路徑指定子目錄）"
                else -> "遊戲庫/$anchorSafPath"
              },
              style = MaterialTheme.typography.bodyMedium,
              fontWeight = FontWeight.Bold
            )
            if (profile.base == "game_root" && topFolders.isNotEmpty()) {
              CatalogHint("快速選擇遊戲資料夾（遊戲庫第一層子目錄）：")
              Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                topFolders.forEach { folder ->
                  FilterChip(
                    selected = anchorSafPath == joinCatalogPath(folder, profile.anchorPath),
                    onClick = {
                      val mapped = joinCatalogPath(folder, profile.anchorPath)
                      anchorSafPath = mapped
                      anchorText = mapped
                      selectedKeys = null
                      confirmed = false
                      if (!nameEdited && game.kind == "engine") {
                        gameName = folder
                        if (gameChoice is CatalogGameChoice.NewGame) gameChoice = CatalogGameChoice.NewGame(folder)
                      }
                    },
                    label = { Text(folder) }
                  )
                }
              }
            }
            OutlinedTextField(
              value = anchorText,
              onValueChange = { value ->
                anchorText = value
                val cleaned = value.trim().trim('/')
                anchorSafPath = cleaned.ifEmpty { null }
                selectedKeys = null
                confirmed = false
              },
              label = { Text("錨點相對路徑（相對於遊戲庫，例如 MyGame 或 MyGame/save）") },
              singleLine = true,
              isError = anchorText.isNotEmpty() && checkCatalogRelativePath(anchorText.trim().trim('/'), allowEmpty = false) != null,
              modifier = Modifier.fillMaxWidth()
            )
            if (anchorText.isNotEmpty()) {
              anchorText.trim('/').let { cleaned ->
                checkCatalogRelativePath(cleaned, allowEmpty = false)?.let { CatalogError(it) }
              }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
              OutlinedButton(onClick = {
                browserOpen = !browserOpen
                if (browserOpen) browsePath = anchorSafPath.orEmpty()
              }) { Text(if (browserOpen) "收合資料夾瀏覽" else "從遊戲庫瀏覽選擇") }
            }
            if (browserOpen) {
              HorizontalDivider()
              CatalogHint("瀏覽位置：" + if (browsePath.isEmpty()) "（遊戲庫根目錄）" else "遊戲庫/$browsePath")
              Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                if (browsePath.isNotEmpty()) {
                  OutlinedButton(onClick = { browsePath = browsePath.substringBeforeLast('/', "") }) { Text("上一層") }
                }
                Button(
                  onClick = {
                    val chosen = browsePath.trim('/')
                    if (chosen.isNotEmpty()) {
                      anchorSafPath = chosen
                      anchorText = chosen
                      selectedKeys = null
                      confirmed = false
                    }
                  },
                  enabled = browsePath.isNotEmpty()
                ) { Text("選此資料夾為錨點") }
              }
              if (browseError != null) CatalogError(checkNotNull(browseError))
              if (browseChildren.isEmpty() && browseError == null) CatalogHint("這裡沒有可選的子資料夾（或正在載入）。")
              browseChildren.forEach { child ->
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                  Text(child.name, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                  TextButton(onClick = { browsePath = joinCatalogPath(browsePath, child.name) }) { Text("進入 ›") }
                }
              }
            }
          }
        }
      }

      item {
        CatalogCard {
          CatalogHeading("3. 選擇要建立或套用到哪一款遊戲")
          Row(verticalAlignment = Alignment.CenterVertically) {
            RadioButton(
              selected = gameChoice is CatalogGameChoice.NewGame,
              onClick = { gameChoice = CatalogGameChoice.NewGame(gameName); selectedKeys = null; confirmed = false }
            )
            Text("新增一款遊戲到伺服器", style = MaterialTheme.typography.bodyMedium)
          }
          if (gameChoice is CatalogGameChoice.NewGame) {
            OutlinedTextField(
              value = gameName,
              onValueChange = { value ->
                gameName = value
                nameEdited = true
                gameChoice = CatalogGameChoice.NewGame(value)
                confirmed = false
              },
              label = { Text("遊戲名稱") },
              singleLine = true,
              isError = plan.gameNameError != null,
              modifier = Modifier.fillMaxWidth()
            )
            plan.gameNameError?.let { CatalogError(it) }
          }
          OutlinedButton(onClick = { showExistingPicker = !showExistingPicker }) {
            Text(if (showExistingPicker) "收合既有遊戲選單" else "改套用到既有遊戲（不修改既有目標）")
          }
          if (showExistingPicker || gameChoice is CatalogGameChoice.ExistingGame) {
            val applicable = existingGames.filterNot { it.archived }
            if (applicable.isEmpty()) CatalogHint("尚無可套用的既有遊戲。")
            if (applicable.size < existingGames.size) CatalogHint("已封存的遊戲未列出，須先解封才能套用。")
            applicable.take(100).forEach { g ->
              Row(verticalAlignment = Alignment.CenterVertically) {
                RadioButton(
                  selected = (gameChoice as? CatalogGameChoice.ExistingGame)?.gameId == g.id,
                  onClick = { gameChoice = CatalogGameChoice.ExistingGame(g.id, g.name); selectedKeys = null; confirmed = false }
                )
                Text(
                  g.name + (if (g.name.equals(gameName.trim(), ignoreCase = true)) "（同名）" else ""),
                  style = MaterialTheme.typography.bodyMedium
                )
              }
            }
            if (applicable.size > 100) CatalogHint("僅列出前 100 款；其餘遊戲請先從主畫面手動新增對應遊戲。")
          }
          plan.gameWarnings.forEach { CatalogInfoBanner(it) }
        }
      }

      item {
        CatalogCard {
          Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
              CatalogHeading("4. 正體中文規則預覽與目標確認")
              CatalogHint("顯示的是相對於 SAF 遊戲庫的相對位置；不會把絕對路徑或檔案送給伺服器作為投稿。")
            }
            TextButton(onClick = { refreshNonce += 1 }) { Text("重新檢查") }
          }
          if (inspecting) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
              CircularProgressIndicator(Modifier.width(18.dp).height(18.dp))
              CatalogHint("正在唯讀檢查 SAF 位置與符合規則的檔案數…")
            }
          }
          if (plan.duplicateItems.isNotEmpty()) {
            Surface(
              Modifier.fillMaxWidth(),
              shape = MaterialTheme.shapes.medium,
              color = MaterialTheme.colorScheme.secondaryContainer
            ) {
              Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text("重複項目（將略過，絕不覆寫或修改）", fontWeight = FontWeight.Bold, style = MaterialTheme.typography.titleSmall)
                plan.duplicateItems.forEach { dup ->
                  Text("• ${dup.key}：${dup.duplicateReason}", style = MaterialTheme.typography.bodySmall)
                }
              }
            }
          }
        }
      }

      items(plan.items, key = { it.key }) { item ->
        CatalogCard {
          Row(verticalAlignment = Alignment.CenterVertically) {
            Checkbox(
              checked = item.selected,
              enabled = !item.duplicate,
              onCheckedChange = { checked ->
                val next = effectiveSelectedKeys.toMutableSet()
                if (checked) next.add(item.key) else next.remove(item.key)
                selectedKeys = next
                confirmed = false
              }
            )
            Column(Modifier.weight(1f)) {
              Text("${item.key} · ${if (item.directory) "資料夾目標" else "單一檔案目標"}", fontWeight = FontWeight.Bold)
              if (item.duplicate) Text("重複項：本次略過", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.bodySmall)
            }
          }
          OutlinedTextField(
            value = item.relativePath,
            onValueChange = { value ->
              overrides = overrides + (item.key to value)
              confirmed = false
            },
            label = { Text("相對於錨點的相對路徑（資料夾可留空代表錨點本身）") },
            singleLine = true,
            enabled = !item.duplicate,
            isError = item.selected && item.blockingIssues.isNotEmpty() && item.relativePath.isNotEmpty(),
            modifier = Modifier.fillMaxWidth()
          )
          Text("遊戲庫相對位置：${if (item.fullSafPath.isEmpty()) "（空—不可直接綁定根目錄）" else item.fullSafPath}", style = MaterialTheme.typography.bodyMedium)
          CatalogHint(catalogPatternSummary(CatalogTarget(item.key, item.kind, item.relativePath, item.includePatterns, item.excludePatterns)))

          val info = inspection[item.key]
          if (info != null && !item.duplicate) {
            when {
              info.error != null -> CatalogError("檢查結果：${info.error}")
              !info.exists -> CatalogHint("本機位置檢查：尚未存在。因 Android 綁定需要現有位置，請先調整路徑或建立資料夾後再套用。")
              !info.kindMatches -> CatalogError("本機位置檢查：已存在，但類型與${if (item.directory) "資料夾" else "單一檔案"}目標不符。")
              !item.directory -> CatalogHint("本機位置檢查：已找到這個檔案（大小約 ${Formatter.formatFileSize(context, info.matchedBytes)}）。")
              else -> {
                val sizeText = Formatter.formatFileSize(context, info.matchedBytes)
                val more = if (info.scanTruncated) "（部分掃描估算，僅供參考）" else ""
                CatalogHint("本機位置檢查：已找到資料夾，目前符合篩選的檔案約 ${info.matchedFiles} 個（$sizeText）$more。")
              }
            }
          }
          item.warnings.forEach { CatalogInfoBanner("注意：$it") }
          if (item.selected && !item.duplicate) {
            item.blockingIssues.forEach { CatalogError("阻擋原因：$it") }
          } else if (!item.duplicate && item.blockingIssues.isNotEmpty()) {
            item.blockingIssues.forEach { CatalogHint("未勾選原因：$it") }
          }
        }
      }

      item {
        CatalogCard {
          applyError?.let { CatalogError(it) }
          Row(verticalAlignment = Alignment.CenterVertically) {
            Checkbox(checked = confirmed, onCheckedChange = { confirmed = it })
            Text(
              "我已檢查上述位置與篩選規則，確認建立並綁定這些目標（綁定後保持未連結 linked=false，不會自動同步）。",
              style = MaterialTheme.typography.bodyMedium
            )
          }
          if (!confirmReady) {
            CatalogHint("確認條件：至少勾選一個無阻擋問題的目標、指定錨點目錄、名稱合法，且本機位置檢查已完成。")
          }
          Button(
            onClick = {
              if (!confirmReady || applying) return@Button
              val root = rootUri ?: return@Button
              val itemsToRun = plan.items.filter { it.selected || it.duplicate }
              val choiceSnapshot = gameChoice
              applying = true
              applyError = null
              scope.launch {
                try {
                  val result = model.catalogSession { api, lib, ctx ->
                    executeCatalogApply(api, lib, ctx, root, choiceSnapshot, itemsToRun)
                  }
                  model.refresh()
                  applying = false
                  onApplied(result)
                } catch (ce: CancellationException) {
                  applying = false
                  throw ce
                } catch (e: Exception) {
                  applying = false
                  applyError = explainCatalogError(e)
                }
              }
            },
            enabled = confirmReady && confirmed && !applying,
            modifier = Modifier.fillMaxWidth()
          ) {
            if (applying) Text("正在建立與綁定…") else Text("確認套用 ${plan.applicableItems.size} 個目標")
          }
          HorizontalDivider()
          TextButton(onClick = { onTemplateSubmission(CatalogGameDraft.fromCatalogGame(game)) }, enabled = !applying) {
            Text("以此規則為範本投稿新規則")
          }
        }
      }
    }
      }
    }
  }
}

// ── 套用結果頁（明確顯示部分失敗、重複項、未連結提醒） ──

@Composable
private fun CatalogApplyResultPage(
  result: CatalogApplyResult,
  onRetryPreview: () -> Unit,
  onContinueSearch: () -> Unit,
  onClose: () -> Unit
) {
  Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = catalogSpacing) {
    CatalogCard {
      CatalogHeading("「${result.gameName}」套用結果")
      Text(if (result.createdGame) "本次新建了遊戲" else "套用至既有遊戲", style = MaterialTheme.typography.bodyMedium)
      result.gameId?.let { CatalogHint("遊戲 ID：$it") }
      HorizontalDivider()
      Text(
        "成功建立並綁定（未連結）：${result.applied.size}　重複略過：${result.duplicates.size}　失敗：${result.failed.size}　未執行：${result.notRun.size}",
        fontWeight = FontWeight.Bold
      )
      result.gameError?.let { CatalogError(it) }
      if (result.hasPartialFailure) {
        CatalogInfoBanner(
          "部分項目未完成。為了保護其他裝置與遠端歷史，SaveHub 不會自動刪除已建立的遊戲或伺服器目標；已建立但未完成綁定的目標仍保持未連結，不會被自動同步。請依下方明細檢查後再決定補綁或手動清理。"
        )
      }
      if (result.cacheRefreshFailed) {
        CatalogHint("本機遊戲快取稍後重新整理即可更新，不影響伺服器上已完成的結果。")
      }
      if (result.requiresFirstLinkConfirmation && result.applied.isNotEmpty()) {
        Surface(
          Modifier.fillMaxWidth(),
          shape = MaterialTheme.shapes.medium,
          color = MaterialTheme.colorScheme.primaryContainer
        ) {
          Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text("接下來請完成首次連結確認", fontWeight = FontWeight.Bold)
            Text("1. 所有新綁定的目標皆為 linked=false，尚未連結遠端進度，也不會自動上傳或下載。")
            Text("2. 關閉遊戲後回到該遊戲頁，按「掃描存檔」再按「比對進度」。")
            Text("3. 核對後選擇方向。若本機目標是空的而遠端有存檔，請選擇採用遠端／下載，避免以空目錄覆蓋遠端進度。")
          }
        }
      }
    }

    if (result.applied.isNotEmpty()) {
      CatalogCard {
        CatalogHeading("已建立並綁定（${result.applied.size}）")
        result.applied.forEach { item ->
          Text("✓ ${item.key}", fontWeight = FontWeight.Bold)
          CatalogHint("SAF 相對位置：${item.relativePath} · 目標 ID：${item.targetId}")
        }
      }
    }

    if (result.duplicates.isNotEmpty()) {
      CatalogCard {
        CatalogHeading("重複項略過（${result.duplicates.size}，未覆寫）")
        result.duplicates.forEach { item ->
          Text("• ${item.key}", fontWeight = FontWeight.Bold)
          CatalogHint(item.reason)
        }
      }
    }

    if (result.failed.isNotEmpty()) {
      CatalogCard {
        CatalogHeading("部分失敗明細（${result.failed.size}）")
        result.failed.forEach { item ->
          CatalogError("✗ ${item.key}（階段：${catalogStageLabel(item.stage)}）")
          CatalogHint(item.reason)
          item.targetId?.let { CatalogHint("已在伺服器建立的目標 ID：$it") }
        }
      }
    }

    if (result.notRun.isNotEmpty()) {
      CatalogCard {
        CatalogHeading("未執行項目（${result.notRun.size}）")
        result.notRun.forEach { item ->
          Text("• ${item.key}", fontWeight = FontWeight.Bold)
          CatalogHint(item.reason)
        }
      }
    }

    if (result.hasPartialFailure || result.gameError != null) {
      OutlinedButton(onClick = onRetryPreview, modifier = Modifier.fillMaxWidth()) {
        Text("返回預覽調整路徑或重試（已存在的 key 會自動列為重複略過）")
      }
    }
    Button(onClick = onContinueSearch, modifier = Modifier.fillMaxWidth()) { Text("返回清單繼續搜尋") }
    OutlinedButton(onClick = onClose, modifier = Modifier.fillMaxWidth()) { Text("關閉自架清單，回遊戲列表") }
  }
}

// ── 我的投稿 ──

@Composable
private fun CatalogMySubmissionsPage(model: SaveHubModel) {
  var statusFilter by remember { mutableStateOf<String?>(null) }
  var pageNum by remember { mutableIntStateOf(1) }
  var nonce by remember { mutableIntStateOf(0) }
  var data by remember { mutableStateOf<CatalogSubmissionPage?>(null) }
  var error by remember { mutableStateOf<String?>(null) }
  var loading by remember { mutableStateOf(false) }

  LaunchedEffect(statusFilter, pageNum, nonce) {
    loading = true
    error = null
    try {
      data = model.catalogSession { api, _, _ -> CatalogRemote(api).listMySubmissions(statusFilter, pageNum, 50) }
    } catch (ce: CancellationException) {
      throw ce
    } catch (e: CatalogUnsupportedException) {
      data = null
      error = "此 NAS 伺服器尚未啟用清單投稿功能（舊版相容模式），無法查詢投稿狀態。"
    } catch (e: Exception) {
      error = explainCatalogError(e)
    }
    loading = false
  }

  Column(Modifier.fillMaxSize(), verticalArrangement = catalogSpacing) {
    CatalogCard {
      CatalogHeading("我的投稿狀態")
      CatalogHint("審核與駁回只能由 NAS 管理員在伺服器本機執行 savehub-api catalog approve / reject。App 不提供 HTTP 審核權限；核准前內容不會進入一般搜尋。")
      Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        FilterChip(selected = statusFilter == null, onClick = { statusFilter = null; pageNum = 1 }, label = { Text("全部") })
        FilterChip(selected = statusFilter == "pending", onClick = { statusFilter = "pending"; pageNum = 1 }, label = { Text("待審") })
        FilterChip(selected = statusFilter == "approved", onClick = { statusFilter = "approved"; pageNum = 1 }, label = { Text("已核准") })
        FilterChip(selected = statusFilter == "rejected", onClick = { statusFilter = "rejected"; pageNum = 1 }, label = { Text("已駁回") })
      }
      Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        OutlinedButton(onClick = { nonce += 1 }, enabled = !loading) { Text("重新整理") }
        data?.let { CatalogHint("共 ${it.total} 筆 · 第 $pageNum / ${it.totalPages} 頁") }
      }
    }
    if (loading) LinearProgressIndicator(Modifier.fillMaxWidth())
    error?.let { CatalogError(it) }
    val list = data?.submissions.orEmpty()
    LazyColumn(contentPadding = PaddingValues(bottom = 24.dp), verticalArrangement = catalogSpacing, modifier = Modifier.weight(1f)) {
      if (!loading && error == null && list.isEmpty()) {
        item { CatalogHint("目前沒有符合條件的投稿。") }
      }
      items(list, key = { it.id }) { sub ->
        var expanded by remember(sub.id) { mutableStateOf(false) }
        CatalogCard {
          Row(verticalAlignment = Alignment.CenterVertically) {
            Text(sub.game.name, Modifier.weight(1f), style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
            Text(
              catalogStatusLabel(sub.status),
              color = when (sub.status) {
                "rejected" -> MaterialTheme.colorScheme.error
                "approved" -> MaterialTheme.colorScheme.primary
                else -> MaterialTheme.colorScheme.onSurfaceVariant
              },
              style = MaterialTheme.typography.labelLarge,
              fontWeight = FontWeight.Bold
            )
          }
          CatalogHint("清單 ID（slug）：${sub.game.id} · 投稿時間：${catalogTimeText(sub.createdAt)}")
          if (sub.status == "rejected" && sub.reviewNote.isNotBlank()) {
            CatalogError("駁回原因：${sub.reviewNote}")
          } else if (sub.reviewNote.isNotBlank()) {
            CatalogHint("管理員備註：${sub.reviewNote}")
          } else if (sub.status == "pending") {
            CatalogHint("目前等待 NAS 管理員在伺服器本機審核。審核前不會出現在搜尋中。")
          }
          sub.catalogEntryId?.let { CatalogHint("核准後的規則 ID：$it") }
          if (sub.reviewedAt != null) CatalogHint("審核時間：${catalogTimeText(sub.reviewedAt)}")
          TextButton(onClick = { expanded = !expanded }) { Text(if (expanded) "收合投稿內容" else "檢視投稿內容") }
          if (expanded) {
            Text(sub.game.toPrettyJson(), style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
          }
        }
      }
      if ((data?.totalPages ?: 1) > 1) {
        item {
          Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            OutlinedButton(onClick = { if (pageNum > 1) pageNum -= 1 }, enabled = pageNum > 1 && !loading) { Text("上一頁") }
            OutlinedButton(onClick = { if (pageNum < (data?.totalPages ?: 1)) pageNum += 1 }, enabled = pageNum < (data?.totalPages ?: 1) && !loading) { Text("下一頁") }
          }
        }
      }
    }
  }
}

// ── 投稿表單與預覽 ──

private fun baseShortLabel(base: String): String = when (base) {
  "game_root" -> "遊戲目錄"
  "user_profile" -> "使用者目錄"
  "documents" -> "文件目錄"
  "app_data" -> "%APPDATA%"
  "local_app_data" -> "%LOCALAPPDATA%"
  "home" -> "Linux 家目錄"
  "xdg_data_home" -> "XDG 資料目錄"
  "proton_user" -> "Proton 使用者目錄"
  else -> base
}

@Composable
private fun CatalogSubmissionFormPage(
  model: SaveHubModel,
  initialDraft: CatalogGameDraft?,
  onGoToMySubmissions: () -> Unit
) {
  val scope = rememberCoroutineScope()
  var draft by remember { mutableStateOf(initialDraft ?: blankSubmissionDraft()) }
  var previewDraft by remember { mutableStateOf<CatalogGameDraft?>(null) }
  var previewConfirmed by remember { mutableStateOf(false) }
  var submitting by remember { mutableStateOf(false) }
  var submitError by remember { mutableStateOf<String?>(null) }
  var submitDuplicate by remember { mutableStateOf(false) }
  var submitted by remember { mutableStateOf<CatalogSubmission?>(null) }

  fun updateProfile(index: Int, change: (CatalogProfileDraft) -> CatalogProfileDraft) {
    draft = draft.copy(profiles = draft.profiles.mapIndexed { i, p -> if (i == index) change(p) else p })
  }

  fun updateTarget(pi: Int, ti: Int, change: (CatalogTargetDraft) -> CatalogTargetDraft) {
    updateProfile(pi) { p -> p.copy(targets = p.targets.mapIndexed { j, t -> if (j == ti) change(t) else t }) }
  }

  val previewBuild = if (previewDraft != null) remember(previewDraft) { previewDraft!!.build() } else null
  val draftDirty = previewDraft != null && previewDraft != draft

  Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = catalogSpacing) {
    CatalogCard {
      CatalogHeading("投稿遊戲規則給 NAS 管理員")
      CatalogHint("只提交規則 metadata（名稱、別名、來源、相對路徑與 glob），絕不附上本機絕對路徑、SAF URI 或任何存檔檔案。來源網址僅供閱讀者參考，server 不會主動抓取。")
      CatalogInfoBanner("審核方式：投稿送出後固定為 pending（待審核），不會立即出現在搜尋中。只有 NAS 管理員在伺服器本機執行 savehub-api catalog approve 或 reject 才會生效；App 沒有任何 HTTP 核准或駁回功能。")
      OutlinedButton(onClick = {
        draft = blankSubmissionDraft()
        previewDraft = null
        previewConfirmed = false
        submitted = null
        submitError = null
      }, enabled = !submitting) { Text("重設為空白表單") }
    }

    if (submitted != null) {
      val sub = submitted!!
      CatalogCard {
        CatalogHeading("投稿已送出")
        CatalogInfoBanner("目前狀態：${catalogStatusLabel(sub.status)}。在 NAS 管理員核准前不會進入一般搜尋。")
        Text("投稿編號：${sub.id}")
        Text("清單 ID（slug）：${sub.game.id}")
        if (sub.reviewNote.isNotBlank()) CatalogHint("管理員備註：${sub.reviewNote}")
        Button(onClick = onGoToMySubmissions, modifier = Modifier.fillMaxWidth()) { Text("查看我的投稿") }
        OutlinedButton(onClick = {
          submitted = null
          draft = blankSubmissionDraft()
          previewDraft = null
          previewConfirmed = false
        }, modifier = Modifier.fillMaxWidth()) { Text("再投一筆新規則") }
      }
    } else {

    CatalogCard {
      CatalogHeading("基本資料")
      OutlinedTextField(
        value = draft.id,
        onValueChange = { draft = draft.copy(id = it) },
        label = { Text("清單 ID（slug，如 my-game，必填）") },
        singleLine = true,
        modifier = Modifier.fillMaxWidth()
      )
      Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedButton(onClick = { draft = draft.copy(id = suggestCatalogSlug(draft.name)) }) { Text("由英文名稱產生 slug") }
      }
      OutlinedTextField(
        value = draft.name,
        onValueChange = { draft = draft.copy(name = it) },
        label = { Text("遊戲或引擎名稱 name（必填，1–128 字）") },
        singleLine = true,
        modifier = Modifier.fillMaxWidth()
      )
      Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        FilterChip(selected = draft.kind == "game", onClick = { draft = draft.copy(kind = "game") }, label = { Text("單一遊戲") })
        FilterChip(selected = draft.kind == "engine", onClick = { draft = draft.copy(kind = "engine") }, label = { Text("遊戲引擎") })
      }
      OutlinedTextField(
        value = draft.aliasesText,
        onValueChange = { draft = draft.copy(aliasesText = it) },
        label = { Text("別名 aliases（以逗號或換行分隔，不可與名稱重複）") },
        modifier = Modifier.fillMaxWidth()
      )
      OutlinedTextField(
        value = draft.engine,
        onValueChange = { draft = draft.copy(engine = it) },
        label = { Text("引擎名稱 engine（選填，留空不送出）") },
        singleLine = true,
        modifier = Modifier.fillMaxWidth()
      )
      OutlinedTextField(
        value = draft.steamAppIdText,
        onValueChange = { draft = draft.copy(steamAppIdText = it.filter { c -> c.isDigit() }.take(10)) },
        label = { Text("Steam App ID（選填正整數；Proton profile 必填）") },
        singleLine = true,
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
        modifier = Modifier.fillMaxWidth()
      )
    }

    CatalogCard {
      CatalogHeading("公開來源 sources（1–16 筆）")
      CatalogHint("僅接受 https:// 且不含帳密（userinfo）的公開網址。請勿填入個人內網或私人路徑。")
      draft.sources.forEachIndexed { index, source ->
        HorizontalDivider()
        Text("來源 ${index + 1}", fontWeight = FontWeight.Bold)
        OutlinedTextField(
          value = source.url,
          onValueChange = { url -> draft = draft.copy(sources = draft.sources.mapIndexed { i, s -> if (i == index) s.copy(url = url) else s }) },
          label = { Text("網址（https://…）") },
          singleLine = true,
          keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
          modifier = Modifier.fillMaxWidth()
        )
        OutlinedTextField(
          value = source.title,
          onValueChange = { title -> draft = draft.copy(sources = draft.sources.mapIndexed { i, s -> if (i == index) s.copy(title = title) else s }) },
          label = { Text("來源標題") },
          singleLine = true,
          modifier = Modifier.fillMaxWidth()
        )
        Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
          CATALOG_SOURCE_KINDS.forEach { kind ->
            FilterChip(
              selected = source.kind == kind,
              onClick = { draft = draft.copy(sources = draft.sources.mapIndexed { i, s -> if (i == index) s.copy(kind = kind) else s }) },
              label = { Text(catalogSourceKindLabel(kind)) }
            )
          }
        }
        OutlinedTextField(
          value = source.verifiedAt,
          onValueChange = { date -> draft = draft.copy(sources = draft.sources.mapIndexed { i, s -> if (i == index) s.copy(verifiedAt = date) else s }) },
          label = { Text("查證日期 verifiedAt（YYYY-MM-DD）") },
          singleLine = true,
          modifier = Modifier.fillMaxWidth()
        )
        if (draft.sources.size > 1) {
          TextButton(onClick = { draft = draft.copy(sources = draft.sources.filterIndexed { i, _ -> i != index }) }) { Text("移除此來源") }
        }
      }
      OutlinedButton(
        onClick = { draft = draft.copy(sources = draft.sources + CatalogSourceDraft(verifiedAt = LocalDate.now().toString())) },
        enabled = draft.sources.size < 16
      ) { Text("新增來源") }
    }

    draft.profiles.forEachIndexed { pi, profile ->
      CatalogCard {
        Row(verticalAlignment = Alignment.CenterVertically) {
          Text("Profile ${pi + 1}", Modifier.weight(1f), style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
          if (draft.profiles.size > 1) {
            TextButton(onClick = { draft = draft.copy(profiles = draft.profiles.filterIndexed { i, _ -> i != pi }) }) { Text("移除 Profile") }
          }
        }
        OutlinedTextField(
          value = profile.id,
          onValueChange = { v -> updateProfile(pi) { it.copy(id = v) } },
          label = { Text("profile id（slug，如 local-game-dir）") },
          singleLine = true,
          modifier = Modifier.fillMaxWidth()
        )
        Text("platforms（規則平台標記，僅允許 windows / linux）", style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold)
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
          FilterChip(
            selected = "windows" in profile.platforms,
            onClick = {
              updateProfile(pi) {
                it.copy(platforms = if ("windows" in it.platforms) it.platforms - "windows" else it.platforms + "windows")
              }
            },
            label = { Text("Windows（含 Winlator 來源）") }
          )
          FilterChip(
            selected = "linux" in profile.platforms,
            onClick = {
              updateProfile(pi) {
                it.copy(platforms = if ("linux" in it.platforms) it.platforms - "linux" else it.platforms + "linux")
              }
            },
            label = { Text("Linux") }
          )
        }
        CatalogHint("注意：清單格式不支援 android 平台值（填入會被拒絕）。Android 上的套用位置由 SAF 相對路徑指定。")
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
          CATALOG_RUNTIMES.forEach { runtime ->
            FilterChip(
              selected = profile.runtime == runtime,
              onClick = {
                updateProfile(pi) {
                  if (runtime == "proton") it.copy(runtime = "proton", platforms = listOf("linux"), base = "proton_user")
                  else it.copy(runtime = runtime, base = if (it.base == "proton_user") "game_root" else it.base)
                }
              },
              label = { Text(if (runtime == "native") "原生 native" else "Proton") }
            )
          }
        }
        Text("基底 base", style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold)
        Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
          CATALOG_LOCATION_BASES.forEach { base ->
            FilterChip(
              selected = profile.base == base,
              onClick = { updateProfile(pi) { it.copy(base = base) } },
              label = { Text(baseShortLabel(base)) }
            )
          }
        }
        CatalogHint(catalogBaseLabel(profile.base))
        OutlinedTextField(
          value = profile.anchorPath,
          onValueChange = { v -> updateProfile(pi) { it.copy(anchorPath = v) } },
          label = { Text("anchorPath（相對於基底的相對路徑；留空代表基底本身）") },
          singleLine = true,
          modifier = Modifier.fillMaxWidth()
        )
        OutlinedTextField(
          value = profile.markersText,
          onValueChange = { v -> updateProfile(pi) { it.copy(markersText = v) } },
          label = { Text("markers 識別檔／目錄相對路徑（每行一筆）") },
          modifier = Modifier.fillMaxWidth()
        )
        OutlinedTextField(
          value = profile.installDirNamesText,
          onValueChange = { v -> updateProfile(pi) { it.copy(installDirNamesText = v) } },
          label = { Text("installDirNames 安裝資料夾名（選填，每行一個，僅 game_root 可用）") },
          modifier = Modifier.fillMaxWidth()
        )
        OutlinedTextField(
          value = profile.note,
          onValueChange = { v -> updateProfile(pi) { it.copy(note = v) } },
          label = { Text("note 說明（選填 1–512 字，留空不送出；不可含絕對路徑）") },
          modifier = Modifier.fillMaxWidth()
        )

        HorizontalDivider()
        Text("目標 targets（${profile.targets.size} / 32）", fontWeight = FontWeight.Bold)
        profile.targets.forEachIndexed { ti, target ->
          Surface(
            Modifier.fillMaxWidth(),
            shape = MaterialTheme.shapes.medium,
            color = MaterialTheme.colorScheme.surfaceVariant
          ) {
            Column(Modifier.padding(12.dp), verticalArrangement = catalogSpacing) {
              Row(verticalAlignment = Alignment.CenterVertically) {
                Text("目標 ${ti + 1}", Modifier.weight(1f), fontWeight = FontWeight.Bold)
                if (profile.targets.size > 1) {
                  TextButton(onClick = {
                    updateProfile(pi) { p -> p.copy(targets = p.targets.filterIndexed { j, _ -> j != ti }) }
                  }) { Text("移除") }
                }
              }
              OutlinedTextField(
                value = target.key,
                onValueChange = { v -> updateTarget(pi, ti) { it.copy(key = v) } },
                label = { Text("key（小寫英數字與 - _，如 save）") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth()
              )
              Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                FilterChip(selected = target.kind == "directory", onClick = { updateTarget(pi, ti) { it.copy(kind = "directory") } }, label = { Text("資料夾") })
                FilterChip(selected = target.kind == "file", onClick = { updateTarget(pi, ti) { it.copy(kind = "file") } }, label = { Text("單一檔案") })
              }
              OutlinedTextField(
                value = target.relativePath,
                onValueChange = { v -> updateTarget(pi, ti) { it.copy(relativePath = v) } },
                label = { Text("relativePath（相對於 anchor；資料夾可空，檔案必填；拒絕絕對路徑）") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth()
              )
              OutlinedTextField(
                value = target.includeText,
                onValueChange = { v -> updateTarget(pi, ti) { it.copy(includeText = v) } },
                label = { Text("includePatterns（每行一筆 glob；留空預設 **/*）") },
                modifier = Modifier.fillMaxWidth()
              )
              OutlinedTextField(
                value = target.excludeText,
                onValueChange = { v -> updateTarget(pi, ti) { it.copy(excludeText = v) } },
                label = { Text("excludePatterns（選填，每行一筆 glob）") },
                modifier = Modifier.fillMaxWidth()
              )
            }
          }
        }
        OutlinedButton(
          onClick = {
            updateProfile(pi) { p ->
              p.copy(targets = p.targets + CatalogTargetDraft(key = "target-${p.targets.size + 1}"))
            }
          },
          enabled = profile.targets.size < 32
        ) { Text("新增同步目標") }
      }
    }

    OutlinedButton(
      onClick = { draft = draft.copy(profiles = draft.profiles + CatalogProfileDraft(id = "profile-${draft.profiles.size + 1}")) },
      enabled = draft.profiles.size < 16,
      modifier = Modifier.fillMaxWidth()
    ) { Text("新增 Profile（最多 16 個）") }

    CatalogCard {
      Button(
        onClick = {
          previewDraft = draft
          previewConfirmed = false
          submitError = null
          submitDuplicate = false
        },
        modifier = Modifier.fillMaxWidth()
      ) { Text("檢查並產生投稿預覽") }

      submitError?.let { CatalogError(it) }
      if (submitDuplicate) {
        OutlinedButton(onClick = onGoToMySubmissions, modifier = Modifier.fillMaxWidth()) { Text("前往「我的投稿」查看待審項目") }
      }

      if (previewBuild != null) {
        HorizontalDivider()
        CatalogHeading("投稿預覽（與實際送出 JSON 相同）")
        if (draftDirty) {
          CatalogError("表單在預覽後又有修改。請重新按「檢查並產生投稿預覽」，確認最新內容後才能送出。")
        }
        if (!previewBuild.valid) {
          Text("尚有 ${previewBuild.errors.size} 項驗證問題需修正：", color = MaterialTheme.colorScheme.error, fontWeight = FontWeight.Bold)
          previewBuild.errors.forEach { CatalogError("• $it") }
        } else {
          Text("JSON 大小：${previewBuild.sizeBytes} bytes（上限 256 KiB）", style = MaterialTheme.typography.bodySmall)
          CatalogHint(
            "將送出：ID ${previewBuild.game.id} · ${previewBuild.game.name}（${catalogKindLabel(previewBuild.game.kind)}）· " +
              "${previewBuild.game.profiles.size} 個 profile · 送出的平台標記僅為 ${previewBuild.game.profiles.flatMap { it.platforms }.toSet().joinToString("、")}"
          )
          Text("以下為完整 JSON 內容（不含 status 欄位，審核狀態由伺服器固定設為 pending）：", fontWeight = FontWeight.Bold, style = MaterialTheme.typography.bodyMedium)
          Text(previewBuild.game.toPrettyJson(), style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
          CatalogInfoBanner("待審提示：送出後狀態固定為 pending，需 NAS 管理員在伺服器本機執行 savehub-api catalog approve 才會進入已核准清單。若同 slug 已有你的待審投稿，伺服器會回 409 重複拒絕而不覆寫原投稿。")
          Row(verticalAlignment = Alignment.CenterVertically) {
            Checkbox(checked = previewConfirmed, onCheckedChange = { previewConfirmed = it })
            Text("我已逐項預覽上述 JSON，確認不含絕對路徑、憑證或敏感資訊，並同意以「待審核」狀態送審。")
          }
          Button(
            onClick = {
              val build = draft.build()
              if (!build.valid || draft != previewDraft || submitting) return@Button
              submitting = true
              submitError = null
              submitDuplicate = false
              scope.launch {
                try {
                  submitted = model.catalogSession { api, _, _ -> CatalogRemote(api).submit(build.game) }
                  previewConfirmed = false
                } catch (ce: CancellationException) {
                  throw ce
                } catch (e: CatalogUnsupportedException) {
                  submitError = "此 NAS 伺服器尚未啟用清單投稿功能（舊版相容模式），無法送出投稿。"
                } catch (e: Exception) {
                  submitError = explainCatalogError(e)
                  if (e is ApiError && (e.code == "game_catalog_duplicate_submission" || e.status == 409)) submitDuplicate = true
                } finally {
                  submitting = false
                }
              }
            },
            enabled = previewBuild.valid && !draftDirty && previewConfirmed && !submitting,
            modifier = Modifier.fillMaxWidth()
          ) { Text(if (submitting) "送出投稿中…" else "確認送出投稿（進入待審）") }
        }
      }
    }
    }
  }
}

private fun blankSubmissionDraft(): CatalogGameDraft =
  CatalogGameDraft(sources = listOf(CatalogSourceDraft(verifiedAt = LocalDate.now().toString())))
