package io.savehub.android

import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.DocumentsContract
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File

@RunWith(AndroidJUnit4::class)
class SafProviderTest {
  private val instrumentation = InstrumentationRegistry.getInstrumentation()
  private val app = instrumentation.targetContext
  private val treeUri: Uri =
    DocumentsContract.buildTreeDocumentUri(FakeDocumentsProvider.AUTHORITY, FakeDocumentsProvider.ROOT_ID)

  @Before
  fun setUp() {
    FakeDocumentsProvider.tree.attach(app.cacheDir)
    FakeDocumentsProvider.tree.seedLibrary()
    grant(write = true)
  }

  @Test
  fun scanReadsBoundDirectoryAndSkipsHiddenAndExcludedFiles() {
    val documents = Documents(app.contentResolver, treeUri)
    documents.verifyAccess()
    val scanned = Scanner(documents).scan(listOf(directoryTarget()), listOf(directoryBinding()))
    val paths = scanned.single().entries.map { it.path }
    assertEquals(listOf("keep.sav", "slot1.sav"), paths)
    assertEquals(".", Scanner(documents).scan(listOf(fileTarget()), listOf(fileBinding())).single().entries.single().path)
  }

  @Test
  fun missingPersistedPermissionStopsAccess() {
    app.contentResolver.releasePersistableUriPermission(
      treeUri,
      Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
    )
    try {
      Documents(app.contentResolver, treeUri).verifyAccess()
      fail("失效授權應中止")
    } catch (e: IllegalStateException) {
      assertTrue(e.message!!.contains("讀取權限已失效"))
    }
  }

  @Test
  fun incompleteOrFailedListingStopsScan() {
    FakeDocumentsProvider.tree.loading = true
    assertScanStops("尚未完整")
    FakeDocumentsProvider.tree.loading = false
    FakeDocumentsProvider.tree.error = "provider interrupted"
    assertScanStops("尚未完整")
  }

  @Test
  fun queryFailureAndOpenFailureStopScan() {
    FakeDocumentsProvider.tree.failQuery = true
    try {
      Scanner(Documents(app.contentResolver, treeUri)).scan(listOf(directoryTarget()), listOf(directoryBinding()))
      fail("查詢失敗應中止掃描")
    } catch (_: Exception) {
    }
    FakeDocumentsProvider.tree.failQuery = false
    FakeDocumentsProvider.tree.failOpen = true
    try {
      Scanner(Documents(app.contentResolver, treeUri)).scan(listOf(directoryTarget()), listOf(directoryBinding()))
      fail("讀取中斷應中止掃描")
    } catch (_: Exception) {
    }
  }

  @Test
  fun partialFileStopsScanOnSupportedApi() {
    if (Build.VERSION.SDK_INT < 29) return
    FakeDocumentsProvider.tree.node("root/saves/slot1.sav")!!.partial = true
    assertScanStops("尚未完整")
  }

  @Test
  fun caseCollisionStopsScan() {
    FakeDocumentsProvider.tree.add("root/saves", "Slot1.sav", false, bytes = "dup".toByteArray())
    assertScanStops("大小寫")
  }

  @Test
  fun sameSizeSameTimeWriteStopsReplacement() = changedAfterCheck("2222")

  @Test
  fun sameSizeSameTimeWriteStopsDeletion() = changedAfterCheck(null)

  private fun changedAfterCheck(replacement: String?) {
    val tree = FakeDocumentsProvider.tree
    val documents = Documents(app.contentResolver, treeUri)
    val location = Location("saves", "root/saves", "slot1.sav")
    val id = "root/saves/slot1.sav"
    tree.write(id, "1111".toByteArray())
    val original = checkNotNull(documents.locate(location))
    val old = checkNotNull(documents.content(original))
    val stage = File(app.cacheDir, "saf-replace-test")
    check(stage.mkdirs() || stage.isDirectory)
    try {
      val new = replacement?.let {
        val blob = Blob(it.sha256(), it.toByteArray().size.toLong())
        File(stage, blob.hash).writeText(it)
        blob
      }
      tree.write(id, "3333".toByteArray())
      assertEquals(original, documents.locate(location))
      try {
        documents.replace(Change(location, old, new, original.id), stage) {
          fail("檢查失敗的檔案不應登記為寫入中")
        }
        fail("同大小、同修改時間的新進度不可被取代或刪除")
      } catch (e: IllegalStateException) {
        assertTrue(e.message.orEmpty().contains("已變更"))
      }
      assertEquals("3333", tree.read(id).toString(Charsets.UTF_8))
    } finally {
      stage.deleteRecursively()
    }
  }

  @Test
  fun providerRenameOnCreateIsRejected() {
    FakeDocumentsProvider.tree.renameOnCreate = true
    val documents = Documents(app.contentResolver, treeUri)
    documents.verifyWrite()
    val location = Location("saves", "root/saves", "fresh.sav")
    try {
      documents.locate(location, createMissing = true)
      fail("供應者改名應拒絕建立")
    } catch (e: IllegalStateException) {
      assertTrue(e.message!!.contains("無法建立可安全復原") || e.message!!.contains("fresh.sav"))
    }
  }

  @Test
  fun engineSuggesterReadsAuthorizedSafReadOnlyWithoutWriting() {
    app.contentResolver.releasePersistableUriPermission(treeUri, Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
    grant(write = false)
    val documents = Documents(app.contentResolver, treeUri)
    assertEquals(RootAccess.READ_ONLY, documents.accessState())
    val tree = FakeDocumentsProvider.tree
    val mvDir = tree.add(FakeDocumentsProvider.ROOT_ID, "MyMV", true)
    val wwwDir = tree.add(mvDir.id, "www", true)
    val jsDir = tree.add(wwwDir.id, "js", true)
    tree.add(jsDir.id, "rpg_core.js", false, bytes = "// mv".toByteArray())
    val saveDir = tree.add(wwwDir.id, "save", true)
    tree.add(saveDir.id, "file1.rpgsave", false, bytes = "save-data".toByteArray())
    val beforeChildren = tree.children(saveDir.id).map { it.name }

    val builtin = loadBuiltinCatalog(app)
    val reader = DocumentsSafDirectoryReader(documents)
    val report = suggestEnginePaths(reader, builtin.games, CatalogOrigin.BUILTIN, builtin.revision)

    val mv = report.suggestions.single { it.game.id == "rpg-maker-mv" }
    assertEquals(SuggestionConfidence.HIGH, mv.confidence)
    assertEquals("MyMV/www/save", mv.targets.single().fullSafPath)
    assertEquals(1, mv.targets.single().matchedFiles)
    assertEquals("唯讀建議掃描不可建立或修改任何檔案", beforeChildren, tree.children(saveDir.id).map { it.name })
  }

  @Test
  fun engineSuggesterRefusesRevokedSafPermission() {
    app.contentResolver.releasePersistableUriPermission(
      treeUri,
      Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
    )
    try {
      DocumentsSafDirectoryReader(Documents(app.contentResolver, treeUri))
      fail("授權失效時不得探查目錄")
    } catch (e: IllegalStateException) {
      assertTrue(e.message!!.contains("讀取權限已失效"))
    }
  }

  @Test
  fun engineSuggesterDetectsGameRootInsideAuthorizedWinlatorDriveC() {
    val tree = FakeDocumentsProvider.tree
    val winlator = tree.add(FakeDocumentsProvider.ROOT_ID, "Winlator", true)
    val driveC = tree.add(winlator.id, "drive_c", true)
    val games = tree.add(driveC.id, "Games", true)
    val mvDir = tree.add(games.id, "MyMV", true)
    val wwwDir = tree.add(mvDir.id, "www", true)
    val jsDir = tree.add(wwwDir.id, "js", true)
    tree.add(jsDir.id, "rpg_core.js", false, bytes = "// mv".toByteArray())
    val saveDir = tree.add(wwwDir.id, "save", true)
    tree.add(saveDir.id, "file1.rpgsave", false, bytes = "save-data".toByteArray())

    val builtin = loadBuiltinCatalog(app)
    val reader = DocumentsSafDirectoryReader(Documents(app.contentResolver, treeUri))
    val report = suggestEnginePaths(reader, builtin.games, CatalogOrigin.BUILTIN, builtin.revision)

    val mv = report.suggestions.single { it.game.id == "rpg-maker-mv" }
    assertEquals(SuggestionLayoutKind.WINLATOR_GAME_ROOT, mv.layoutKind)
    assertEquals("Winlator/drive_c/Games/MyMV/www/save", mv.targets.single().fullSafPath)
    assertEquals(SuggestionConfidence.HIGH, mv.confidence)
  }

  @Test
  fun engineSuggesterDetectsDirectMappedDriveCRootViaSaf() {
    val tree = FakeDocumentsProvider.tree
    tree.add(FakeDocumentsProvider.ROOT_ID, "windows", true)
    val users = tree.add(FakeDocumentsProvider.ROOT_ID, "users", true)
    val xuser = tree.add(users.id, "xuser", true)
    val games = tree.add(xuser.id, "Games", true)
    val mzDir = tree.add(games.id, "MyMZ", true)
    val jsDir = tree.add(mzDir.id, "js", true)
    tree.add(jsDir.id, "rmmz_core.js", false, bytes = "// mz".toByteArray())
    val saveDir = tree.add(mzDir.id, "save", true)
    tree.add(saveDir.id, "file1.rmmzsave", false, bytes = "mz-save".toByteArray())
    val docs = tree.add(xuser.id, "Documents", true)
    val w3 = tree.add(docs.id, "The Witcher 3", true)
    val w3Saves = tree.add(w3.id, "gamesaves", true)
    tree.add(w3Saves.id, "AutoSave.sav", false, bytes = "w3".toByteArray())

    val builtin = loadBuiltinCatalog(app)
    val reader = DocumentsSafDirectoryReader(Documents(app.contentResolver, treeUri))
    val report = suggestEnginePaths(reader, builtin.games, CatalogOrigin.BUILTIN, builtin.revision)

    val mz = report.suggestions.single { it.game.id == "rpg-maker-mz" }
    assertEquals(SuggestionLayoutKind.WINLATOR_GAME_ROOT, mz.layoutKind)
    assertEquals("users/xuser/Games/MyMZ/save", mz.targets.single().fullSafPath)

    val witcher = report.suggestions.single { it.game.id == "the-witcher-3" }
    assertEquals(SuggestionLayoutKind.WINLATOR_SHARED_WINDOWS_BASE, witcher.layoutKind)
    assertEquals("users/xuser/Documents/The Witcher 3/gamesaves", witcher.targets.single().fullSafPath)
  }

  private fun assertScanStops(fragment: String) {
    try {
      Scanner(Documents(app.contentResolver, treeUri)).scan(listOf(directoryTarget()), listOf(directoryBinding()))
      fail("掃描應中止")
    } catch (e: Exception) {
      assertTrue(e.message.orEmpty().contains(fragment) || e.cause?.message.orEmpty().contains(fragment))
    }
  }

  private fun grant(write: Boolean) {
    val flags = if (write) TREE_FLAGS else {
      Intent.FLAG_GRANT_READ_URI_PERMISSION or
        Intent.FLAG_GRANT_PREFIX_URI_PERMISSION or
        Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
    }
    app.grantUriPermission(app.packageName, treeUri, flags)
    val persist = Intent.FLAG_GRANT_READ_URI_PERMISSION or
      if (write) Intent.FLAG_GRANT_WRITE_URI_PERMISSION else 0
    app.contentResolver.takePersistableUriPermission(treeUri, persist)
  }

  private fun directoryTarget() =
    Target("t-dir", "game-1", "saves", true, """["**/*.sav"]""", """["cache/**"]""", "SAF/saves")

  private fun fileTarget() =
    Target("t-file", "game-1", "slot", false, "[]", "[]", "SAF/slot1.sav")

  private fun directoryBinding() =
    Binding("t-dir", treeUri.toString(), "saves", "root/saves", "SAF/saves")

  private fun fileBinding() =
    Binding("t-file", treeUri.toString(), "slot1.sav", "root/slot1.sav", "SAF/slot1.sav")
}
