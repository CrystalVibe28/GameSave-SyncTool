package io.savehub.android

import android.content.ContentResolver
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import java.io.InputStream

data class Node(
  val id: String,
  val name: String,
  val directory: Boolean,
  val size: Long?,
  val modified: Long?,
  val partial: Boolean
)

data class Folder(val target: Target, val path: String, val children: List<Node>)

fun childPath(parent: String, name: String) = if (parent.isEmpty()) name else "$parent/$name"

class Documents(private val resolver: ContentResolver, val root: Uri) {
  private val rootId = DocumentsContract.getTreeDocumentId(root)
  private val columns = arrayOf(
    Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE,
    Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED, Document.COLUMN_FLAGS
  )

  fun authorize() {
    resolver.takePersistableUriPermission(root, Intent.FLAG_GRANT_READ_URI_PERMISSION)
    verifyAccess()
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
        val id = checkNotNull(cursor.getString(indices[0]))
        val name = checkNotNull(cursor.getString(indices[1]))
        val mime = checkNotNull(cursor.getString(indices[2]))
        val size = if (cursor.isNull(indices[3])) null else cursor.getLong(indices[3])
        val modified = if (cursor.isNull(indices[4])) null else cursor.getLong(indices[4])
        val flags = cursor.getInt(indices[5])
        val partial = Build.VERSION.SDK_INT >= 29 && (flags and Document.FLAG_PARTIAL) != 0
        nodes += Node(id, name, mime == Document.MIME_TYPE_DIR, size, modified, partial)
      }
      val extras = cursor.extras
      check(!extras.getBoolean(DocumentsContract.EXTRA_LOADING) && !extras.containsKey(DocumentsContract.EXTRA_ERROR)) {
        "檔案清單尚未完整，請稍後重試"
      }
      nodes
    }
  }

  fun stat(id: String): Node {
    val node = query(uri(id)).singleOrNull()
    check(node != null && node.id == id && !node.partial) { "找不到檔案或內容尚未完整" }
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

  fun resolve(path: String): Node {
    var current = stat(rootId)
    if (path.isEmpty()) return current
    for (part in path.split('/')) {
      check(current.directory) { "上層資料夾不存在" }
      current = checkNotNull(children(current.id).singleOrNull { it.name == part }) { "找不到「$path」，請重新指定位置" }
      check(!current.partial) { "「$part」尚未完整下載" }
    }
    return current
  }

  fun browse(target: Target, path: String): Folder {
    verifyAccess()
    val directory = resolve(path)
    check(directory.directory)
    val nodes = children(directory.id).filter { it.directory || !target.directory }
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
}
