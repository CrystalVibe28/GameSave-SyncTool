package io.savehub.android

import android.content.Intent
import android.database.Cursor
import android.database.MatrixCursor
import android.os.Bundle
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.provider.DocumentsProvider
import java.io.File
import java.io.FileNotFoundException

class FakeDocumentsProvider : DocumentsProvider() {
  override fun onCreate(): Boolean {
    context?.cacheDir?.let(tree::attach)
    return true
  }

  override fun queryRoots(projection: Array<out String>?): Cursor {
    return MatrixCursor(projection ?: emptyArray())
  }

  override fun queryDocument(documentId: String, projection: Array<out String>?): Cursor {
    tree.failIfNeeded()
    val node = tree.node(documentId) ?: throw FileNotFoundException(documentId)
    return cursor(projection, listOf(node))
  }

  override fun queryChildDocuments(
    parentDocumentId: String,
    projection: Array<out String>?,
    sortOrder: String?
  ): Cursor {
    tree.failIfNeeded()
    val parent = tree.node(parentDocumentId) ?: throw FileNotFoundException(parentDocumentId)
    if (!parent.directory) throw FileNotFoundException(parentDocumentId)
    return cursor(projection, tree.children(parentDocumentId))
  }

  override fun isChildDocument(parentDocumentId: String, documentId: String): Boolean {
    var current = tree.node(documentId)
    while (current != null) {
      if (current.id == parentDocumentId) return true
      current = current.parentId?.let(tree::node)
    }
    return false
  }

  override fun openDocument(
    documentId: String,
    mode: String,
    signal: android.os.CancellationSignal?
  ): ParcelFileDescriptor {
    tree.failIfNeeded()
    if (tree.failOpen) throw FileNotFoundException("供應者中斷讀取 $documentId")
    val node = tree.node(documentId) ?: throw FileNotFoundException(documentId)
    if (node.directory) throw FileNotFoundException(documentId)
    val file = tree.contentFile(node)
    if (mode.contains('w')) tree.onOpenForWrite?.invoke()
    if (mode.contains('w') && tree.truncateOnWrite) {
      file.writeBytes(ByteArray(0))
    }
    val access = ParcelFileDescriptor.parseMode(mode)
    return ParcelFileDescriptor.open(file, access)
  }

  override fun createDocument(parentDocumentId: String, mimeType: String, displayName: String): String {
    tree.failIfNeeded()
    val parent = tree.node(parentDocumentId) ?: throw FileNotFoundException(parentDocumentId)
    if (!parent.directory) throw FileNotFoundException(parentDocumentId)
    val name = if (tree.renameOnCreate) "$displayName.bin" else displayName
    return tree.add(parentDocumentId, name, mimeType == Document.MIME_TYPE_DIR).id
  }

  override fun deleteDocument(documentId: String) {
    tree.failIfNeeded()
    if (!tree.delete(documentId)) throw FileNotFoundException(documentId)
  }

  private fun cursor(projection: Array<out String>?, nodes: List<FakeNode>): Cursor {
    val columns = projection ?: DEFAULT_COLUMNS
    val cursor = MatrixCursor(columns)
    for (node in nodes) {
      cursor.addRow(columns.map { column -> node.value(column) }.toTypedArray())
    }
    val extras = Bundle()
    if (tree.loading) extras.putBoolean(DocumentsContract.EXTRA_LOADING, true)
    if (tree.error != null) extras.putString(DocumentsContract.EXTRA_ERROR, tree.error)
    cursor.extras = extras
    return cursor
  }

  companion object {
    const val AUTHORITY = "io.savehub.android.test.documents"
    const val ROOT_ID = "root"
    val tree = FakeTree()
    private val DEFAULT_COLUMNS = arrayOf(
      Document.COLUMN_DOCUMENT_ID,
      Document.COLUMN_DISPLAY_NAME,
      Document.COLUMN_MIME_TYPE,
      Document.COLUMN_SIZE,
      Document.COLUMN_LAST_MODIFIED,
      Document.COLUMN_FLAGS
    )
  }
}

data class FakeNode(
  val id: String,
  val parentId: String?,
  val name: String,
  val directory: Boolean,
  val mime: String,
  var flags: Int,
  var partial: Boolean = false
) {
  fun value(column: String): Any? = when (column) {
    Document.COLUMN_DOCUMENT_ID -> id
    Document.COLUMN_DISPLAY_NAME -> name
    Document.COLUMN_MIME_TYPE -> mime
    Document.COLUMN_SIZE -> if (directory) null else FakeDocumentsProvider.tree.size(id)
    Document.COLUMN_LAST_MODIFIED -> 1_704_067_200_000L
    Document.COLUMN_FLAGS -> flags or if (partial) Document.FLAG_PARTIAL else 0
    else -> null
  }
}

class FakeTree {
  private val nodes = linkedMapOf<String, FakeNode>()
  private val files = mutableMapOf<String, ByteArray>()
  private lateinit var rootDir: File
  var loading = false
  var error: String? = null
  var failOpen = false
  var failQuery = false
  var truncateOnWrite = false
  var onOpenForWrite: (() -> Unit)? = null
  var renameOnCreate = false

  fun attach(cacheDir: File) {
    if (!::rootDir.isInitialized) {
      rootDir = File(cacheDir, "fake-saf").apply { mkdirs() }
    }
  }

  fun reset() {
    nodes.clear()
    files.clear()
    loading = false
    error = null
    failOpen = false
    failQuery = false
    truncateOnWrite = false
    onOpenForWrite = null
    renameOnCreate = false
    if (::rootDir.isInitialized) {
      rootDir.deleteRecursively()
      rootDir.mkdirs()
    }
    add(null, "root", true, FakeDocumentsProvider.ROOT_ID)
  }

  fun seedLibrary() {
    reset()
    val saves = add(FakeDocumentsProvider.ROOT_ID, "saves", true)
    add(saves.id, "slot1.sav", false, bytes = "old".toByteArray())
    add(saves.id, "keep.sav", false, bytes = "keep".toByteArray())
    val cache = add(saves.id, "cache", true)
    add(cache.id, "skip.sav", false, bytes = "skip".toByteArray())
    val hidden = add(saves.id, ".savehub", true)
    add(hidden.id, "meta", false, bytes = "meta".toByteArray())
    add(FakeDocumentsProvider.ROOT_ID, "slot1.sav", false, bytes = "file".toByteArray())
  }

  fun failIfNeeded() {
    if (failQuery) throw FileNotFoundException("供應者查詢失敗")
  }

  fun node(id: String) = nodes[id]

  fun children(parentId: String) = nodes.values.filter { it.parentId == parentId }

  fun add(
    parentId: String?,
    name: String,
    directory: Boolean,
    id: String = if (parentId == null) name else "$parentId/$name",
    bytes: ByteArray = ByteArray(0)
  ): FakeNode {
    val flags = if (directory) {
      Document.FLAG_DIR_SUPPORTS_CREATE
    } else {
      Document.FLAG_SUPPORTS_WRITE or Document.FLAG_SUPPORTS_DELETE
    }
    val mime = if (directory) Document.MIME_TYPE_DIR else "application/octet-stream"
    val node = FakeNode(id, parentId, name, directory, mime, flags)
    nodes[id] = node
    if (!directory) {
      files[id] = bytes
      contentFile(node).writeBytes(bytes)
    }
    return node
  }

  fun delete(id: String): Boolean {
    val node = nodes[id] ?: return false
    children(id).toList().forEach { delete(it.id) }
    nodes.remove(id)
    files.remove(id)
    contentFile(node).delete()
    return true
  }

  fun contentFile(node: FakeNode): File {
    val file = File(rootDir, node.id.replace('/', '_'))
    if (!node.directory && !file.exists()) file.writeBytes(files[node.id] ?: ByteArray(0))
    return file
  }

  fun size(id: String) = contentFile(node(id)!!).length()

  fun read(id: String) = contentFile(node(id)!!).readBytes()

  fun write(id: String, bytes: ByteArray) {
    files[id] = bytes
    contentFile(node(id)!!).writeBytes(bytes)
  }
}

const val TREE_FLAGS =
  Intent.FLAG_GRANT_READ_URI_PERMISSION or
    Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
    Intent.FLAG_GRANT_PREFIX_URI_PERMISSION or
    Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
