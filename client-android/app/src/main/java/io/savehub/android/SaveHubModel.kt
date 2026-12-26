package io.savehub.android

import android.app.Application
import android.net.Uri
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.IOException

data class Screen(
  val account: Account? = null,
  val root: String? = null,
  val games: List<Game> = emptyList(),
  val game: Game? = null,
  val targets: List<Target> = emptyList(),
  val bindings: List<Binding> = emptyList(),
  val folder: Folder? = null,
  val scan: Scan? = null,
  val review: Review? = null,
  val busy: String? = null,
  val message: String? = null
)

class SaveHubModel(application: Application) : AndroidViewModel(application) {
  private val api = Api(SessionStore(application))
  private val resolver = application.contentResolver
  private var library: Library? = null
  private val current get() = checkNotNull(library)

  var screen by mutableStateOf(Screen())
    private set

  init {
    action("開啟遊戲庫") {
      api.restore()?.let { connect(it) } ?: Screen()
    }
  }

  private fun action(label: String, work: (Screen) -> Screen) {
    if (screen.busy != null) return
    val before = screen.copy(message = null, review = null)
    screen = before.copy(busy = label)
    viewModelScope.launch {
      screen = try {
        withContext(Dispatchers.IO) { work(before) }
      } catch (cancelled: CancellationException) {
        throw cancelled
      } catch (e: Exception) {
        before.copy(scan = null, message = explain(e))
      }
    }
  }

  private fun explain(e: Exception): String = when (e) {
    is ApiError -> when (e.code) {
      "token_invalid", "token_expired" -> "登入已失效，請回到遊戲庫登出並重新登入"
      "target_link_required" -> "此位置與遠端存檔不同，已停止上傳"
      "empty_target_unconfirmed" -> "為避免清空遠端目標，已停止上傳"
      else -> e.message ?: "伺服器無法處理請求"
    }
    is SecurityException -> "無法讀取遊戲庫，請重新授權原本的資料夾"
    is IOException -> "讀寫失敗，請檢查網路和存檔位置後重試"
    is IllegalArgumentException, is IllegalStateException -> e.message ?: "操作失敗"
    else -> "無法完成操作，請重新登入或稍後重試"
  }

  private fun cached(id: String? = null): Screen {
    val games = current.dao.games()
    val selected = games.find { it.id == id }
    return Screen(
      account = current.account, root = current.root, games = games, game = selected,
      targets = selected?.let { current.dao.targets(it.id) }.orEmpty(),
      bindings = current.dao.bindings()
    )
  }

  private fun connect(account: Account): Screen {
    library?.close()
    library = Library(getApplication(), account, api)
    return reload(null)
  }

  private fun reload(id: String?): Screen {
    return try {
      if (id == null) current.refreshGames() else current.refreshGame(id)
      cached(id)
    } catch (e: Exception) {
      cached(id).copy(message = "顯示本機快取。進度未更新。\n${explain(e)}")
    }
  }

  fun login(server: String, user: String, password: String, device: String) = action("登入中") {
    connect(api.login(server, user, password, device))
  }

  fun logout() = action("登出中") {
    val failure = runCatching { api.logout() }.exceptionOrNull()
    current.close()
    library = null
    Screen(message = if (failure != null) "已離開帳號，無法確認伺服器登出狀態" else null)
  }

  fun refresh() = action("更新中") { reload(it.game?.id) }
  fun select(game: Game) = action("讀取同步目標") { reload(game.id) }
  fun createGame(name: String) = action("新增遊戲") { cached(current.createGame(name).id) }

  fun createTarget(key: String, directory: Boolean) = action("新增同步目標") {
    val id = checkNotNull(it.game).id
    current.createTarget(id, key.trim(), directory)
    cached(id)
  }

  private fun documents(): Documents {
    val uri = checkNotNull(current.root) { "請先選取遊戲庫資料夾" }
    return Documents(resolver, Uri.parse(uri))
  }

  fun authorize(uri: Uri) = action("保存遊戲庫權限") {
    Documents(resolver, uri).authorize()
    current.setRoot(uri.toString())
    cached().copy(message = "已保存遊戲庫。更換根目錄後，請重新指定各遊戲的存檔位置。")
  }

  fun browse(target: Target, path: String = "") = action("讀取資料夾") {
    it.copy(folder = documents().browse(target, path), scan = null)
  }

  fun bind(target: Target, path: String) = action("指定存檔位置") {
    current.bind(target, documents().binding(target, path))
    cached(target.gameId)
  }

  fun unbind(target: Target) = action("解除綁定") {
    current.unbind(target)
    cached(target.gameId)
  }

  fun back() {
    if (screen.busy != null) return
    val folder = screen.folder
    when {
      screen.review != null -> screen = screen.copy(review = null)
      folder != null && folder.path.isNotEmpty() -> browse(folder.target, folder.path.substringBeforeLast('/', ""))
      folder != null -> screen = screen.copy(folder = null, message = null)
      else -> screen = screen.copy(game = null, targets = emptyList(), scan = null, message = null)
    }
  }

  fun cancelBrowser() {
    if (screen.busy == null) screen = screen.copy(folder = null, message = null)
  }

  private fun uploader() = Upload(current, api, documents())

  fun scan() = action("掃描存檔並計算 SHA-256") {
    val scan = uploader().scan(checkNotNull(it.game))
    it.copy(scan = scan)
  }

  fun compare() = action("比對遠端版本") {
    val review = uploader().review(checkNotNull(it.scan))
    cached(review.scan.game.id).copy(scan = review.scan, review = review)
  }

  fun upload(review: Review) = action("複查並上傳存檔") {
    uploader().submit(review)
    val updated = reload(review.scan.game.id)
    updated.copy(message = updated.message ?: "已同步至伺服器")
  }

  override fun onCleared() {
    library?.close()
    super.onCleared()
  }
}
