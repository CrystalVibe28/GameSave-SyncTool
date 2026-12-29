package io.savehub.android

import android.Manifest
import android.app.Application
import android.content.Intent
import android.content.pm.ProviderInfo
import android.net.Uri
import android.provider.DocumentsContract
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File

// 以記憶體內的檔案供應者走完 SAF 寫入、讀回與撤銷後復原，不代表實機供應者的行為。
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], shadows = [ShadowDocumentsProvider::class])
class OfflineBackupSafTest {
  private val app: Application = RuntimeEnvironment.getApplication()
  private val tree = FakeDocumentsProvider.tree
  private val root: Uri = DocumentsContract.buildTreeDocumentUri(FakeDocumentsProvider.AUTHORITY, FakeDocumentsProvider.ROOT_ID)
  private val account = Account("https://save.example.com", "tester", "u1", "d1")
  private val api = Api(SessionStore(app))

  @Before
  fun setUp() {
    Robolectric.buildContentProvider(FakeDocumentsProvider::class.java).create(ProviderInfo().apply {
      authority = FakeDocumentsProvider.AUTHORITY
      exported = true
      grantUriPermissions = true
      readPermission = Manifest.permission.MANAGE_DOCUMENTS
      writePermission = Manifest.permission.MANAGE_DOCUMENTS
    })
    tree.attach(app.cacheDir)
    tree.seedLibrary()
    app.contentResolver.takePersistableUriPermission(
      root, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
    )
  }

  private fun document(parent: String = FakeDocumentsProvider.ROOT_ID, bytes: ByteArray = ByteArray(0)): Pair<String, Uri> {
    val id = tree.add(parent, "backup.zip", false, bytes = bytes).id
    return id to DocumentsContract.buildDocumentUriUsingTree(root, id)
  }

  private fun <T> library(work: (Library, List<Backup>) -> T): T = onLibrary(app, account, api) {
    it.dao.saveGames(listOf(OFFLINE_GAME))
    work(it, listOf(seedBackup(it, mapOf("a.sav" to "one"))))
  }

  @Test
  fun writesAndReadsBackAnImportableArchive() {
    val (id, uri) = document()
    library { library, rows ->
      val offline = OfflineBackups(library)
      offline.exportTo(app, api, uri, offline.load(rows))
      val staged = offline.stage(ByteArrayInputStream(tree.read(id)), File(app.cacheDir, "saf-test"))
      assertEquals(ImportStatus.DUPLICATE, staged.items.single().status)
      staged.file.delete()
    }
  }

  @Test
  fun neverOverwritesExistingFilesOrWritesIntoSaveFolders() {
    val existing = "既有內容".toByteArray()
    val (id, uri) = document(bytes = existing)
    val (inside, insideUri) = document(parent = "root/saves")
    library { library, rows ->
      val offline = OfflineBackups(library)
      assertThrows(RejectedDestinationException::class.java) { offline.exportTo(app, api, uri, offline.load(rows)) }
      library.dao.saveTargets(listOf(Target("t1", "g1", "save", true, "[]", "[]", "SAF/saves")))
      library.dao.bind(Binding("t1", root.toString(), "saves", "root/saves", "SAF/saves"))
      assertThrows(RejectedDestinationException::class.java) { offline.exportTo(app, api, insideUri, offline.load(rows)) }
    }
    assertTrue(existing.contentEquals(tree.read(id)))
    assertEquals(0, tree.read(inside).size)
  }

  @Test
  fun cancelledExportRemovesThePartialArchive() {
    val (id, uri) = document()
    library { library, rows ->
      var checks = 0
      val offline = OfflineBackups(library, Transfer("匯出", stopped = { ++checks > 2 }))
      val error = assertThrows(IllegalStateException::class.java) { offline.exportTo(app, api, uri, offline.load(rows)) }
      assertTrue(error.message.orEmpty().contains("已取消"))
      assertEquals(rows, library.dao.allBackups())
    }
    assertEquals(null, tree.node(id))
  }

  @Test
  fun importedBackupCanBePreviewedOnceTheFolderIsBoundAgain() {
    val archive = library { library, _ ->
      val offline = OfflineBackups(library)
      val row = seedBackup(library, mapOf("slot1.sav" to "restored"))
      ByteArrayOutputStream().also { offline.export(offline.load(listOf(row)), it) }.toByteArray()
    }
    onLibrary(app, account.copy(deviceId = "clean"), api) { library ->
      library.dao.saveGames(listOf(OFFLINE_GAME))
      val offline = OfflineBackups(library)
      assertEquals(1, offline.import(offline.stage(ByteArrayInputStream(archive), File(app.cacheDir, "saf-test"))))
      val restore = Restore(library, api, Documents(app.contentResolver, root))
      val row = library.dao.allBackups().single()
      assertThrows(Exception::class.java) { restore.preview(OFFLINE_GAME, Source.BACKUP, row.id) }
      library.dao.saveTargets(listOf(Target("t1", "g1", "save", true, "[]", "[]", "SAF/saves")))
      library.dao.bind(Binding("t1", root.toString(), "saves", "root/saves", "SAF/saves"))
      val plan = restore.preview(OFFLINE_GAME, Source.BACKUP, row.id)
      assertEquals("restored".sha256(), plan.changes.single { it.location.path == "slot1.sav" }.new?.hash)
      assertEquals(false, plan.advanceBase)
    }
    assertEquals("old", tree.read("root/saves/slot1.sav").toString(Charsets.UTF_8))
  }

  @Test
  fun claimedRecoveryNeedsTheFolderAgainThenRestoresThePartialFile() {
    fun blob(text: String) = JSONObject().put("hash", text.sha256()).put("size", text.length)
    val change = JSONObject().put("rootPath", "saves").put("rootId", "root/saves").put("path", "slot1.sav")
      .put("old", blob("old")).put("new", blob("new"))
    onLibrary(app, account.copy(deviceId = "old"), api) { old ->
      val row = seedBackup(old, mapOf("slot1.sav" to "old"), register = false, change = change)
      File(old.gameDirectory("g1"), "stage").mkdirs()
      File(old.gameDirectory("g1"), "stage/${"new".sha256()}").writeText("new")
      old.dao.begin(RestoreJob(gameId = "g1", backupId = row.id, root = root.toString(), digest = row.digest, started = 1, writing = 1))
    }
    tree.write("root/saves/slot1.sav", "ne".toByteArray())
    val server = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?) = JSONObject(
        """{"devices":[{"id":"d1","name":"p","platform":"android","lastSeenAt":"","createdAt":""}]}"""
      )
    }
    onLibrary(app, account, server) { library ->
      val revoked = RevokedDevices(app, library, server)
      assertEquals(ClaimResult(0, 0, true), revoked.claim(revoked.find().single()))
      val job = checkNotNull(library.dao.pending())
      val documents = Documents(app.contentResolver, root)
      assertThrows(IllegalStateException::class.java) {
        Backups(library, documents, "g1").recover(job, keepUnknown = true)
      }
      assertEquals("ne", tree.read("root/saves/slot1.sav").toString(Charsets.UTF_8))
      documents.authorize(requireWrite = true)
      assertEquals(0, Backups(library, documents, "g1").recover(job, keepUnknown = true))
      assertEquals(listOf(job.backupId), library.dao.allBackups().map { it.id })
    }
    assertEquals("old", tree.read("root/saves/slot1.sav").toString(Charsets.UTF_8))
  }
}
