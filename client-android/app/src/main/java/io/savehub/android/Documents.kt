package io.savehub.android

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.webkit.MimeTypeMap
import androidx.activity.result.contract.ActivityResultContracts.OpenDocumentTree
import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.io.SyncFailedException

enum class RootAccess { NONE, READ_WRITE, READ_ONLY, REVOKED }

data class Node(
  val id: String,
  val name: String,
  val directory: Boolean,
  val size: Long?,
  val modified: Long?,
  val partial: Boolean,
  val virtual: Boolean,
  val flags: Int,
  val mime: String
)

data class Folder(val target: Target, val path: String, val children: List<Node>)

fun childPath(parent: String, name: String) = if (parent.isEmpty()) name else "$parent/$name"

fun releaseTreePermission(resolver: ContentResolver, uri: Uri) {
  val flags = Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
  runCatching { resolver.releasePersistableUriPermission(uri, flags) }
}

/** 遊戲庫與清單共用：要求可持久的讀寫授權，避免只拿到一次性讀取。 */
internal class PickLibraryTree : OpenDocumentTree() {
  override fun createIntent(context: Context, input: Uri?): Intent {
    val initial = input?.let {
      runCatching {
        if (DocumentsContract.isTreeUri(it)) {
          DocumentsContract.buildDocumentUriUsingTree(it, DocumentsContract.getTreeDocumentId(it))
        } else it
      }.getOrDefault(it)
    }
    return super.createIntent(context, initial).addFlags(
      Intent.FLAG_GRANT_READ_URI_PERMISSION or
        Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
        Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION or
        Intent.FLAG_GRANT_PREFIX_URI_PERMISSION
    )
  }
}

class Documents(private val resolver: ContentResolver, val root: Uri) {
  private val rootId = run {
    require(DocumentsContract.isTreeUri(root)) { "請透過系統檔案選擇器選取資料夾" }
    DocumentsContract.getTreeDocumentId(root)
  }
  private val columns = arrayOf(
    Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE,
    Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED, Document.COLUMN_FLAGS
  )

  fun accessState(): RootAccess {
    val permission = resolver.persistedUriPermissions.find { it.uri == root } ?: return RootAccess.REVOKED
    if (!permission.isReadPermission) return RootAccess.REVOKED
    return if (permission.isWritePermission) RootAccess.READ_WRITE else RootAccess.READ_ONLY
  }

  fun authorize(requireWrite: Boolean = false): Boolean {
    resolver.takePersistableUriPermission(root, Intent.FLAG_GRANT_READ_URI_PERMISSION)
    val grantedWrite = try {
      resolver.takePersistableUriPermission(root, Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
      true
    } catch (_: SecurityException) {
      // 唯讀供應者仍可掃描及上傳。
      false
    }
    verifyAccess()
    val writable = grantedWrite && resolver.persistedUriPermissions.any { it.uri == root && it.isWritePermission }
    if (requireWrite) {
      check(writable) { "此操作需要寫入權限，請重新授權原本的資料夾並允許寫入" }
    }
    return writable
  }

  fun verifyWrite() {
    verifyAccess()
    check(resolver.persistedUriPermissions.any { it.uri == root && it.isWritePermission }) {
      "缺少寫入權限，請返回遊戲庫重新授權原本的資料夾"
    }
  }

  fun verifyAccess() {
    check(resolver.persistedUriPermissions.any { it.uri == root && it.isReadPermission }) {
      "遊戲庫讀取權限已失效，請重新選取原本的資料夾"
    }
    check(stat(rootId).directory) { "遊戲庫不是資料夾" }
  }

  private fun uri(id: String) = DocumentsContract.buildDocumentUriUsingTree(root, id)

  // DocumentFile.listFiles() 會在供應者失敗時回傳部分結果，不能用來判定檔案已刪除。
  private fun query(uri: Uri): List<Node> {
    val cursor = checkNotNull(resolver.query(uri, columns, null, null, null)) { "無法讀取遊戲庫" }
    return cursor.use {
      val indices = columns.map { column -> cursor.getColumnIndexOrThrow(column) }
      val nodes = mutableListOf<Node>()
      while (cursor.moveToNext()) {
        val id = checkNotNull(cursor.getString(indices[0])) { "檔案清單缺少識別碼" }
        val name = checkNotNull(cursor.getString(indices[1])) { "檔案清單缺少名稱" }
        val mime = checkNotNull(cursor.getString(indices[2])) { "檔案清單缺少類型" }
        val size = if (cursor.isNull(indices[3])) null else cursor.getLong(indices[3]).takeIf { it >= 0 }
        val modified = if (cursor.isNull(indices[4])) null else cursor.getLong(indices[4])
        val flags = if (cursor.isNull(indices[5])) 0 else cursor.getInt(indices[5])
        val partial = Build.VERSION.SDK_INT >= 29 && (flags and Document.FLAG_PARTIAL) != 0
        val virtual = (flags and Document.FLAG_VIRTUAL_DOCUMENT) != 0
        nodes += Node(id, name, mime == Document.MIME_TYPE_DIR, size, modified, partial, virtual, flags, mime)
      }
      check(cursor.count == nodes.size) { "檔案清單不完整，請稍後重試" }
      val extras = cursor.extras
      if (extras != null) {
        val loading = extras.getBoolean(DocumentsContract.EXTRA_LOADING)
        val hasError = extras.containsKey(DocumentsContract.EXTRA_ERROR)
        val total = extras.getInt(ContentResolver.EXTRA_TOTAL_COUNT, -1)
        check(!loading && !hasError && (total < 0 || total == nodes.size)) {
          "檔案清單尚未完整，請稍後重試"
        }
      }
      nodes
    }
  }

  fun stat(id: String): Node {
    val node = query(uri(id)).singleOrNull()
    check(node != null && node.id == id && !node.partial) { "找不到檔案或內容尚未完整" }
    check(!node.virtual) { "不支援虛擬檔案「${node.name}」" }
    return node
  }

  fun children(id: String): List<Node> {
    val nodes = query(DocumentsContract.buildChildDocumentsUriUsingTree(root, id))
    val names = mutableSetOf<String>()
    return nodes.filterNot { it.name.equals(".savehub", ignoreCase = true) }.onEach {
      val name = it.name
      check(name.isNotEmpty() && name != "." && name != ".." && '/' !in name && '\u0000' !in name &&
        names.add(name) && it.id != id) { "遊戲庫內有重複或無效的名稱「$name」" }
    }
  }

  // 只採信供應者回報的階層；documentId 是不透明字串，不從中猜測路徑。無法確認時拋出例外或回傳 false。
  fun contains(directoryId: String, documentId: String): Boolean {
    if (Build.VERSION.SDK_INT >= 29) {
      return DocumentsContract.isChildDocument(resolver, uri(directoryId), uri(documentId))
    }
    val seen = mutableSetOf(directoryId)
    val folders = ArrayDeque(seen)
    while (folders.isNotEmpty()) {
      for (node in children(folders.removeLast())) {
        if (node.id == documentId) return true
        if (node.directory && seen.add(node.id)) folders.add(node.id)
      }
    }
    return false
  }

  fun resolve(path: String): Node {
    var current = stat(rootId)
    if (path.isEmpty()) return current
    for (part in path.split('/')) {
      check(current.directory) { "上層資料夾不存在" }
      current = checkNotNull(children(current.id).singleOrNull { it.name == part }) { "找不到「$path」，請重新指定位置" }
      check(!current.partial) { "「$part」尚未完整下載" }
      check(!current.virtual) { "不支援虛擬檔案「$part」" }
    }
    return current
  }

  fun browse(target: Target, path: String): Folder {
    verifyAccess()
    val directory = resolve(path)
    check(directory.directory)
    val nodes = children(directory.id).filter { !it.virtual && (it.directory || !target.directory) }
      .sortedWith(compareByDescending<Node> { it.directory }.thenBy { it.name.lowercase() })
    return Folder(target, path, nodes)
  }

  fun binding(target: Target, path: String): Binding {
    require(path.isNotEmpty()) { "請選擇遊戲庫內的存檔位置" }
    val node = resolve(path)
    check(node.directory == target.directory) { "同步目標類型不符" }
    val hint = "SAF/$path"
    require(hint.codePointCount(0, hint.length) <= 1024) { "存檔位置過長" }
    return Binding(target.id, root.toString(), path, node.id, hint)
  }

  fun open(id: String): InputStream = checkNotNull(resolver.openInputStream(uri(id))) { "無法開啟存檔" }

  private fun Node.requireFlag(flag: Int) {
    check((flags and flag) != 0) { "檔案供應者不允許修改「$name」" }
  }

  private fun create(parent: Node, name: String, directory: Boolean, originalMime: String?): Node {
    parent.requireFlag(Document.FLAG_DIR_SUPPORTS_CREATE)
    val type = if (directory) Document.MIME_TYPE_DIR else originalMime
      ?: MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase())
      ?: "application/octet-stream"
    val created = try {
      checkNotNull(DocumentsContract.createDocument(resolver, uri(parent.id), type, name)) {
        "無法建立「$name」"
      }
    } catch (e: SecurityException) {
      throw e
    } catch (e: Exception) {
      throw IllegalStateException("無法建立「$name」：${e.message ?: "請檢查寫入權限或儲存空間"}", e)
    }
    val id = DocumentsContract.getDocumentId(created)
    val child = children(parent.id).singleOrNull { it.id == id }
    if (child == null || child.name != name || child.directory != directory || child.partial || child.virtual ||
      (directory && (child.flags and Document.FLAG_DIR_SUPPORTS_CREATE) == 0) ||
      (!directory && ((child.flags and Document.FLAG_SUPPORTS_DELETE) == 0 ||
        (child.flags and Document.FLAG_SUPPORTS_WRITE) == 0))) {
      // 有些供應者會附加副檔名。只清理由這次建立、尚未寫入的空檔。
      if (child != null && !child.directory && !child.partial && !child.virtual && child.size == 0L &&
        (child.flags and Document.FLAG_SUPPORTS_DELETE) != 0 &&
        runCatching { content(child)?.size == 0L }.getOrDefault(false)) {
        runCatching { DocumentsContract.deleteDocument(resolver, created) }
      }
      error("供應者無法建立可安全復原的「$name」，請檢查存檔位置")
    }
    return child
  }

  // 逐層在已授權的綁定目錄內查詢，不從遠端路徑推導 documentId。
  fun locate(
    location: Location, createMissing: Boolean = false, preflight: Boolean = false,
    beforeCreateFile: () -> Unit = {}
  ): Node? {
    var node = resolve(location.rootPath)
    check(node.id == location.rootId && node.directory == (location.path != ".")) { "同步目標已更換" }
    if (!node.directory) return node
    val parts = location.path.split('/')
    for ((index, name) in parts.withIndex()) {
      portable(name, location.path)
      require(!name.equals(".savehub", true))
      val directory = index != parts.lastIndex
      val matches = children(node.id).filter { fold(it.name) == fold(name) }
      check(!createMissing || directory || matches.isEmpty()) { "「${location.display}」已被其他程式建立" }
      val found = when {
        matches.isNotEmpty() -> matches.singleOrNull()
        createMissing -> {
          if (!directory) beforeCreateFile()
          create(node, name, directory, location.originalMime)
        }
        else -> {
          if (preflight) node.requireFlag(Document.FLAG_DIR_SUPPORTS_CREATE)
          return null
        }
      }
      check(found != null && found.name == name && found.directory == directory && !found.partial && !found.virtual) {
        "本機路徑「${location.display}」有大小寫、虛擬檔案或類型衝突"
      }
      if (preflight && !directory) node.requireFlag(Document.FLAG_DIR_SUPPORTS_CREATE)
      node = found
    }
    return node
  }

  fun preflight(change: Change) {
    val node = locate(change.location, preflight = change.old == null || change.new == null)
    check(node?.id == change.oldId) { "存檔位置已改變，請重新比對" }
    node?.requireFlag(if (change.new == null) Document.FLAG_SUPPORTS_DELETE else Document.FLAG_SUPPORTS_WRITE)
  }

  fun content(node: Node?): Blob? = node?.let { this.open(it.id).use { input -> input.digest() } }

  fun replace(change: Change, directory: File, beforeWrite: () -> Unit) {
    val location = change.location
    val blob = change.new
    // 暫存驗證可能耗時。最後再查實際路徑和內容，通過後才把這一檔記為已開始寫入。
    fun verifiedOriginal(): Node? {
      val current = locate(location)
      check(current?.id == change.oldId && content(current) == change.old) {
        "「${location.display}」已變更，停止套用"
      }
      return current
    }
    if (blob == null) {
      val node = verifiedOriginal() ?: return
      check(location.path != "." && !node.directory)
      node.requireFlag(Document.FLAG_SUPPORTS_DELETE)
      beforeWrite()
      val deleted = try {
        DocumentsContract.deleteDocument(resolver, uri(node.id))
      } catch (e: SecurityException) {
        throw e
      } catch (e: Exception) {
        throw IllegalStateException("無法移除「${location.display}」：${e.message ?: "請檢查寫入權限"}", e)
      }
      check(deleted && locate(location) == null) {
        "無法移除「${location.display}」"
      }
      return
    }
    val source = File(directory, blob.hash)
    check(blob.matches(source)) { "暫存或備份檔案已損毀" }
    val node = verifiedOriginal()
    val target = node ?: checkNotNull(locate(location, createMissing = true, beforeCreateFile = beforeWrite))
    check(!target.directory && !target.virtual)
    target.requireFlag(Document.FLAG_SUPPORTS_WRITE)
    if (node != null) beforeWrite()
    try {
      source.inputStream().use { input ->
        checkNotNull(resolver.openOutputStream(uri(target.id), "wt")) { "無法寫入「${location.display}」" }.use { output ->
          input.copyExactly(output, blob.size)
          output.flush()
          if (output is FileOutputStream) {
            try {
              output.fd.sync()
            } catch (_: SyncFailedException) {
              // 部分 SAF 供應者不支援 fsync，改由下方讀回校驗確保內容一致。
            }
          }
        }
      }
    } catch (e: SecurityException) {
      throw e
    } catch (e: Exception) {
      throw IllegalStateException("寫入「${location.display}」失敗：${e.message ?: "請檢查儲存空間與資料夾權限"}", e)
    }
    check(content(locate(location)) == blob) { "寫入「${location.display}」後驗證失敗" }
  }
}
