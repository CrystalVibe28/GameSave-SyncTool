package io.savehub.android

import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File

@RunWith(AndroidJUnit4::class)
class BackupRestoreProtectionTest {
  private val instrumentation = InstrumentationRegistry.getInstrumentation()
  private val app = instrumentation.targetContext
  private val treeUri: Uri =
    DocumentsContract.buildTreeDocumentUri(FakeDocumentsProvider.AUTHORITY, FakeDocumentsProvider.ROOT_ID)
  private lateinit var library: Library
  private lateinit var documents: Documents
  private val game = Game("game-1", "Fake RPG", 1, 0, "snap-2", "desktop", "2026-01-02T00:00:00Z", 1)

  @Before
  fun setUp() {
    FakeDocumentsProvider.tree.attach(app.cacheDir)
    FakeDocumentsProvider.tree.seedLibrary()
    grant()
    documents = Documents(app.contentResolver, treeUri)
    documents.authorize()
    val account = Account(
      "https://save.example.com",
      "tester",
      "user-${System.nanoTime()}",
      "device-1"
    )
    library = Library(app, account, Api(SessionStore(app)))
    library.dao.saveGames(listOf(game))
    library.dao.saveTargets(listOf(directoryTarget()))
    library.dao.bind(directoryBinding())
    library.setRoot(treeUri.toString())
  }

  @After
  fun tearDown() {
    library.close()
    runCatching {
      app.contentResolver.releasePersistableUriPermission(
        treeUri,
        Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
      )
    }
  }

  @Test
  fun applyBacksUpLocalFilesBeforeOverwrite() {
    val backups = Backups(library, documents, game.id)
    val plan = overwritePlan()
    stage(backups, "new")
    backups.apply(plan, latest = null) { }
    val backup = library.dao.backups(game.id).single()
    val saved = File(File(library.gameDirectory(game.id), "backups/${backup.id}"), hashOf("old"))
    assertTrue(saved.isFile)
    assertEquals("old", saved.readText())
    assertEquals("new", FakeDocumentsProvider.tree.read("root/saves/slot1.sav").toString(Charsets.UTF_8))
    backups.manifest(backup)
  }

  @Test
  fun backgroundStagingNeverCreatesFilesOrAdvancesTheBase() {
    val backups = Backups(library, documents, game.id)
    val plan = overwritePlan().copy(
      source = Source.LATEST,
      changes = listOf(Change(Location("saves", "root/saves", "fresh.sav"), null, blob("new"), null)),
      advanceBase = true
    )
    library.dao.saveUpload(UploadState(game.id, base = "snap-1"))
    // 使用已下載的副本，不需連線。即使只新增一檔，也必須等使用者確認。
    stage(backups, "new")
    Restore(library, Api(SessionStore(app)), documents).prefetch(plan)
    assertEquals(null, FakeDocumentsProvider.tree.node("root/saves/fresh.sav"))
    assertEquals("snap-1", library.dao.upload(game.id)?.base)
    assertTrue(library.dao.backups(game.id).isEmpty())
    assertTrue(blob("new").matches(File(backups.stage, hashOf("new"))))
    assertEquals(null, library.dao.pending())
  }

  @Test
  fun rollbackSkipsUnstartedChangeEvenIfGameWroteThePlannedContent() {
    val tree = FakeDocumentsProvider.tree
    val backups = Backups(library, documents, game.id)
    val first = overwritePlan()
    val second = Change(Location("saves", "root/saves", "fresh.sav"), null, blob("new"), null)
    val plan = first.copy(changes = first.changes + second)
    stage(backups, "new")
    try {
      backups.apply(plan, latest = "snap-2") {
        tree.add("root/saves", "fresh.sav", false, bytes = "new".toByteArray())
      }
      fail("備份後新增的存檔應中止整批套用")
    } catch (e: IllegalStateException) {
      assertTrue(e.message.orEmpty().contains("已變更"))
    }
    // 已換檔的第一個位置要復原，第二個檔案即使剛好和下載內容相同也不能刪除。
    assertEquals("old", tree.read("root/saves/slot1.sav").toString(Charsets.UTF_8))
    assertEquals("new", tree.read("root/saves/fresh.sav").toString(Charsets.UTF_8))
    assertEquals(null, library.dao.pending())
    assertEquals(null, library.dao.upload(game.id)?.base)
  }

  @Test
  fun pendingRestoreBlocksNewPreviewUntilRecovered() {
    val backups = Backups(library, documents, game.id)
    val plan = overwritePlan()
    stage(backups, "new")
    backups.apply(plan, latest = null) { }
    val backup = library.dao.backups(game.id).single()
    // 真實套用中斷時 journal 仍在，Backup 列尚未寫入。
    library.dao.forgetBackup(backup.id)
    library.dao.begin(
      RestoreJob(gameId = game.id, backupId = backup.id, root = treeUri.toString(), digest = backup.digest, started = 1, writing = 1)
    )
    FakeDocumentsProvider.tree.write("root/saves/slot1.sav", "new".toByteArray())
    try {
      Restore(library, Api(SessionStore(app)), documents).preview(game, Source.BACKUP, backup.id)
      fail("未復原的中斷操作應暫停還原")
    } catch (e: IllegalStateException) {
      assertTrue(e.message!!.contains("復原"))
    }
    val preserved = backups.recover(library.dao.pending()!!, keepUnknown = false)
    assertEquals(0, preserved)
    assertEquals("old", FakeDocumentsProvider.tree.read("root/saves/slot1.sav").toString(Charsets.UTF_8))
    assertEquals(null, library.dao.pending())
  }

  @Test
  fun recoverKeepsUnknownExternalChangeWhenAsked() {
    val backups = Backups(library, documents, game.id)
    val plan = overwritePlan()
    stage(backups, "new")
    backups.apply(plan, latest = null) { }
    val backup = library.dao.backups(game.id).single()
    // keepUnknown 復原結束時會再寫入同一 Backup.id，須先回到套用中斷、尚未入庫的狀態。
    library.dao.forgetBackup(backup.id)
    library.dao.begin(
      RestoreJob(gameId = game.id, backupId = backup.id, root = treeUri.toString(), digest = backup.digest, started = 1, writing = 0)
    )
    FakeDocumentsProvider.tree.write("root/saves/slot1.sav", "other".toByteArray())
    val preserved = backups.recover(library.dao.pending()!!, keepUnknown = true)
    assertEquals(1, preserved)
    assertEquals("other", FakeDocumentsProvider.tree.read("root/saves/slot1.sav").toString(Charsets.UTF_8))
  }

  @Test
  fun backupPreviewRejectsRebuiltTarget() {
    val backups = Backups(library, documents, game.id)
    val plan = overwritePlan()
    stage(backups, "new")
    backups.apply(plan, latest = null) { }
    val backup = library.dao.backups(game.id).single()
    library.dao.clearTargets(game.id)
    library.dao.saveTargets(listOf(directoryTarget().copy(id = "t-rebuilt")))
    library.dao.bind(directoryBinding().copy(targetId = "t-rebuilt"))
    try {
      Restore(library, Api(SessionStore(app)), documents).preview(game, Source.BACKUP, backup.id)
      fail("重建目標後不可套用舊備份")
    } catch (e: Exception) {
      assertTrue(e.message!!.contains("同步目標已重建"))
    }
  }

  @Test
  fun cleanupKeepsFiveRecentBackups() {
    val backups = Backups(library, documents, game.id)
    repeat(6) { index ->
      val content = if (index % 2 == 0) "new" else "old"
      FakeDocumentsProvider.tree.write("root/saves/slot1.sav", if (content == "new") "old".toByteArray() else "new".toByteArray())
      val plan = overwritePlan(from = if (content == "new") "old" else "new", to = content)
      stage(backups, content)
      backups.apply(plan, latest = null) { }
    }
    assertEquals(5, library.dao.backups(game.id).size)
    assertNotNull(library.dao.backups(game.id).firstOrNull())
  }

  @Test
  fun cleanupKeepsPinnedBackupsBeyondTheChosenLimit() {
    val backups = Backups(library, documents, game.id)
    library.setBackupLimit(2)
    var pinned = ""
    repeat(5) { index ->
      val (from, to) = if (index % 2 == 0) "old" to "new" else "new" to "old"
      FakeDocumentsProvider.tree.write("root/saves/slot1.sav", from.toByteArray())
      val plan = overwritePlan(from, to)
      stage(backups, to)
      backups.apply(plan, latest = null) { }
      if (index == 0) {
        pinned = library.dao.backups(game.id).single().id
        assertEquals(1, library.dao.pinBackup(pinned, true))
      }
    }
    val kept = library.dao.backups(game.id)
    assertEquals(3, kept.size)
    backups.manifest(kept.single { it.id == pinned })
  }

  private fun overwritePlan(from: String = "old", to: String = "new"): RestorePlan {
    val scan = Scan(game, Scanner(documents).scan(library.dao.targets(game.id), library.dao.bindings()))
    val oldBlob = blob(from)
    val newBlob = blob(to)
    val change = Change(Location("saves", "root/saves", "slot1.sav"), oldBlob, newBlob, "root/saves/slot1.sav")
    val version = Version("snap-2", "desktop", "2026-01-02T00:00:00Z", null, 1)
    return RestorePlan(scan, Source.HISTORY, version, scan.targets, listOf(change), advanceBase = false)
  }

  private fun stage(backups: Backups, text: String) {
    val blob = blob(text)
    backups.prepareStage(setOf(blob))
    File(backups.stage, blob.hash).writeBytes(text.toByteArray())
  }

  private fun grant() {
    app.grantUriPermission(app.packageName, treeUri, TREE_FLAGS)
    app.contentResolver.takePersistableUriPermission(
      treeUri,
      Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
    )
  }

  private fun directoryTarget() =
    Target("t-dir", game.id, "saves", true, """["**/*.sav"]""", """["cache/**"]""", "SAF/saves")

  private fun directoryBinding() =
    Binding("t-dir", treeUri.toString(), "saves", "root/saves", "SAF/saves")

  private fun blob(text: String) = Blob(hashOf(text), text.toByteArray().size.toLong())

  private fun hashOf(text: String) = text.sha256()
}
