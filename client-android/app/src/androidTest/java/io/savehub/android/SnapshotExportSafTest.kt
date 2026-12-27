package io.savehub.android

import android.net.Uri
import android.provider.DocumentsContract
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File

@RunWith(AndroidJUnit4::class)
class SnapshotExportSafTest {
  private val app = InstrumentationRegistry.getInstrumentation().targetContext
  private val tree = FakeDocumentsProvider.tree
  private val treeUri: Uri =
    DocumentsContract.buildTreeDocumentUri(FakeDocumentsProvider.AUTHORITY, FakeDocumentsProvider.ROOT_ID)
  private val api = Api(SessionStore(app))
  private val exporter = SnapshotExporter(app, api)
  private val content = ByteArray(200_000) { it.toByte() }
  private lateinit var temp: File
  private lateinit var staged: StagedExport

  @Before
  fun setUp() {
    tree.attach(app.cacheDir)
    tree.reset()
    app.grantUriPermission(app.packageName, treeUri, TREE_FLAGS)
    temp = File.createTempFile("export", ".zip.tmp", app.cacheDir).apply { writeBytes(content) }
    val version = Version("snap", "phone", "2026-01-02T00:00:00Z", null, 0)
    val manifest = VerifiedExportManifest(
      1, "2026-01-02T00:00:00Z", "game", "Game", version, "completed", listOf("save"), emptyList(), 0
    )
    staged = StagedExport(
      temp, content.inputStream().use { it.digest() }, "savehub.zip", manifest,
      buildExportScopeSummary(manifest, listOf("save"))
    )
  }

  @After
  fun tearDown() {
    temp.delete()
  }

  private fun document(
    bytes: ByteArray = ByteArray(0), name: String = "savehub-out.zip", parent: String = FakeDocumentsProvider.ROOT_ID
  ): Pair<String, Uri> {
    val id = tree.add(parent, name, false, bytes = bytes).id
    return id to DocumentsContract.buildDocumentUriUsingTree(treeUri, id)
  }

  private fun write(uri: Uri, vararg bindings: Binding) =
    exporter.writeToSaf(app.contentResolver, uri, staged, bindings.toList())

  private fun bind(documentId: String) = Binding("target", treeUri.toString(), "saves", documentId, "SAF/saves")

  @Test
  fun writesVerifiedArchiveToNewDocument() {
    val (id, uri) = document()
    assertEquals("savehub-out.zip", write(uri).displayName)
    assertArrayEquals(content, tree.read(id))
  }

  @Test
  fun existingOrUnreadableDocumentIsNeitherOverwrittenNorDeleted() {
    val existing = "既有內容".toByteArray()
    val (id, uri) = document(existing)
    assertThrows(RejectedDestinationException::class.java) { write(uri) }
    assertFalse(exporter.deleteLeftover(app.contentResolver, uri))
    assertArrayEquals(existing, tree.read(id))

    tree.write(id, ByteArray(0))
    tree.failOpen = true
    val error = assertThrows(RejectedDestinationException::class.java) { write(uri) }
    assertTrue(error.message!!.contains("殘留空檔"))
    assertFalse(exporter.deleteLeftover(app.contentResolver, uri))
    assertNotNull(tree.node(id))
  }

  @Test
  fun boundDirectoryAndItsDescendantsAreRejectedButSiblingsAreNot() {
    val saves = tree.add(FakeDocumentsProvider.ROOT_ID, "saves", true).id
    val nested = tree.add(saves, "slot", true).id
    for (parent in listOf(saves, nested)) {
      val (id, uri) = document(parent = parent)
      assertThrows(RejectedDestinationException::class.java) { write(uri, bind(saves)) }
      assertNull(tree.node(id))
    }
    // 名稱前綴相同的旁系資料夾不可誤判。
    val sibling = tree.add(FakeDocumentsProvider.ROOT_ID, "saves-export", true).id
    val (id, uri) = document(parent = sibling)
    write(uri, bind(saves))
    assertArrayEquals(content, tree.read(id))
  }

  @Test
  fun rejectedDestinationKeepsEmptyFilesNotCreatedByExport() {
    val saves = tree.add(FakeDocumentsProvider.ROOT_ID, "saves", true).id
    val (id, uri) = document(name = "slot1.sav", parent = saves)
    val error = assertThrows(RejectedDestinationException::class.java) { write(uri, bind(saves)) }
    assertTrue(error.message!!.contains("slot1.sav"))
    assertNotNull(tree.node(id))
    // 直接選到已綁定的單檔目標也要拒絕。
    assertThrows(RejectedDestinationException::class.java) { write(uri, bind(id)) }
    assertNotNull(tree.node(id))
  }

  @Test
  fun cancellingWhileHashingWritingOrReadingBackRemovesTheDocument() {
    for (processed in listOf(1L, content.size + 1L, content.size * 2 + 1L)) {
      val (id, uri) = document()
      lateinit var transfer: Transfer
      transfer = Transfer("匯出", stopped = { transfer.progress.value.done >= processed }, resumable = false)
      val error = assertThrows(VersionActionException::class.java) { api.track(transfer) { write(uri) } }
      assertTrue(error.cause is TransferCancelled)
      assertNull(tree.node(id))
    }
  }

  @Test
  fun cancellingBeforeWritingKeepsAnEmptyFileWithAnotherName() {
    val (id, uri) = document(name = "mine.zip")
    val transfer = Transfer("匯出", resumable = false, onBegin = { it.cancel() })
    assertThrows(VersionActionException::class.java) { api.track(transfer) { write(uri) } }
    assertNotNull(tree.node(id))
  }

  // 較舊 Android 的 Instant.parse 會拒絕非 Z 時區，JVM 測試看不出差異。
  @Test
  fun offsetTimestampsAreAccepted() {
    assertEquals(instantOf("2026-01-02T00:00:00Z"), instantOf("2026-01-02T08:00:00+08:00"))
  }

  @Test
  fun missingStagedArchiveRemovesTheEmptyDocument() {
    val (id, uri) = document()
    temp.delete()
    assertThrows(VersionActionException::class.java) { write(uri) }
    assertNull(tree.node(id))
  }
}
