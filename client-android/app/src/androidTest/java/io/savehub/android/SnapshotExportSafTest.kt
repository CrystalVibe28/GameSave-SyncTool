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

  private fun document(bytes: ByteArray = ByteArray(0)): Pair<String, Uri> {
    val id = tree.add(FakeDocumentsProvider.ROOT_ID, "out.zip", false, bytes = bytes).id
    return id to DocumentsContract.buildDocumentUriUsingTree(treeUri, id)
  }

  private fun write(uri: Uri) = exporter.writeToSaf(app.contentResolver, uri, staged)

  @Test
  fun writesVerifiedArchiveToNewDocument() {
    val (id, uri) = document()
    assertEquals("out.zip", write(uri).displayName)
    assertArrayEquals(content, tree.read(id))
  }

  @Test
  fun existingOrUnreadableDocumentIsNeitherOverwrittenNorDeleted() {
    val existing = "既有內容".toByteArray()
    val (id, uri) = document(existing)
    assertThrows(ExistingDestinationException::class.java) { write(uri) }
    assertFalse(exporter.deleteIfEmpty(app.contentResolver, uri))
    assertArrayEquals(existing, tree.read(id))

    tree.write(id, ByteArray(0))
    tree.failOpen = true
    assertThrows(ExistingDestinationException::class.java) { write(uri) }
    assertFalse(exporter.deleteIfEmpty(app.contentResolver, uri))
    assertNotNull(tree.node(id))
  }

  @Test
  fun cancellingRemovesTheUnfinishedDocument() {
    val (id, uri) = document()
    val transfer = Transfer("匯出", resumable = false, onBegin = { it.cancel() })
    val error = assertThrows(VersionActionException::class.java) { api.track(transfer) { write(uri) } }
    assertTrue(error.cause is TransferCancelled)
    assertNull(tree.node(id))
  }

  @Test
  fun missingStagedArchiveRemovesTheEmptyDocument() {
    val (id, uri) = document()
    temp.delete()
    assertThrows(VersionActionException::class.java) { write(uri) }
    assertNull(tree.node(id))
  }
}
