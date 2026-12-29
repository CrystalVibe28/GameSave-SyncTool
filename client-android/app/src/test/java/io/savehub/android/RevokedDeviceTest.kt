package io.savehub.android

import android.app.Application
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import java.io.File
import java.io.IOException

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class RevokedDeviceTest {
  private val app: Application = RuntimeEnvironment.getApplication()
  private val old = Account("https://save.example.com", "tester", "u1", "old")
  private val current = old.copy(deviceId = "new")
  private var active = listOf("new")

  private val server = object : Api(SessionStore(app)) {
    override fun json(method: String, path: String, body: JSONObject?): JSONObject {
      check(method == "GET" && path == "/devices")
      return JSONObject().put("devices", JSONArray(active.map {
        JSONObject().put("id", it).put("name", it).put("platform", "android")
          .put("lastSeenAt", "2026-01-01T00:00:00Z").put("createdAt", "2026-01-01T00:00:00Z")
      }))
    }
  }

  private fun <T> now(account: Account = current, api: Api = server, work: (Library, RevokedDevices) -> T): T =
    onLibrary(app, account, api) { work(it, RevokedDevices(app, it, api)) }

  private fun seedOld(pending: Boolean = false, original: String = "before"): List<Backup> = onLibrary(app, old) { library ->
    library.setRoot("content://root")
    library.dao.saveGames(listOf(OFFLINE_GAME))
    library.dao.saveTargets(listOf(Target("t1", "g1", "save", true, "[]", "[]", "SAF/save")))
    library.dao.bind(Binding("t1", "content://root", "save", "doc", "SAF/save"))
    library.dao.saveUpload(UploadState("g1", base = "v1", operation = "op"))
    if (pending) {
      val job = seedBackup(library, mapOf("a.sav" to original), register = false)
      File(library.gameDirectory("g1"), "stage").mkdirs()
      File(library.gameDirectory("g1"), "stage/${"after".sha256()}").writeText("after")
      library.dao.begin(RestoreJob(gameId = "g1", backupId = job.id, root = "content://root", digest = job.digest, started = 1, writing = 1))
    }
    listOf(
      seedBackup(library, mapOf("a.sav" to "one"), created = 1, pinned = true),
      seedBackup(library, mapOf("a.sav" to "two"), created = 2)
    )
  }

  @Test
  fun unresolvedMixedProgressSurvivesRevocationAndClaim() {
    seedOld()
    onLibrary(app, old) { check(it.settings.edit().putBoolean("mixed:g1", true).commit()) }
    now { library, revoked ->
      assertThrows(IllegalStateException::class.java) { library.requireWritable("g1") }
      revoked.claim(revoked.find().single())
      library.requireWritable("g1")
      assertTrue(library.needsRecoveryChoice("g1"))
    }
  }

  @Test
  fun earlierRecoveryBlocksOnlyItsGameAndAccount() {
    seedOld(pending = true)
    now { library, _ ->
      library.requireWritable("g2")
      assertThrows(IllegalStateException::class.java) { library.requireWritable("g1") }
    }
    now(current.copy(userId = "u2")) { library, _ -> library.requireWritable("g1") }
    now(current.copy(server = "https://another.example.com")) { library, _ -> library.requireWritable("g1") }
  }

  @Test
  fun untrackedDestinationIsNeverRemovedDuringClaim() {
    val rows = seedOld()
    now { library, revoked ->
      val dir = backupDirectory(library, "g1", rows[0].id)
      dir.mkdirs()
      val slot = File(dir, "slot")
      slot.writeText("only")
      assertEquals(ClaimResult(1, 1, false), revoked.claim(revoked.find().single()))
      assertEquals("only", slot.readText())
    }
    onLibrary(app, old) { assertEquals(listOf(rows[0]), it.dao.allBackups()) }
  }

  @Test
  fun sameServerAndUserCanClaimBackupsWithoutInheritingBindings() {
    val rows = seedOld()
    now { library, revoked ->
      val found = revoked.find().single()
      assertEquals(2, found.backups)
      assertFalse(found.pending)
      assertEquals(ClaimResult(2, 0, false), revoked.claim(found))
      assertEquals(rows.toSet(), library.dao.allBackups().toSet())
      assertEquals("one", File(backupDirectory(library, "g1", rows[0].id), "one".sha256()).readText())
      assertEquals(2, OfflineBackups(library).load(library.dao.allBackups()).size)
      assertTrue(library.dao.bindings().isEmpty())
      assertEquals(null, library.dao.upload("g1"))
      assertEquals(null, library.root)
      assertTrue(revoked.find().isEmpty())
    }
  }

  @Test
  fun otherAccountsAndServersNeverSeeTheBackups() {
    seedOld()
    for (other in listOf(current.copy(userId = "u2"), current.copy(server = "https://other.example.com"))) {
      now(other) { library, revoked ->
        assertTrue(revoked.find().isEmpty())
        val forged = RevokedDevice(old, 2, false)
        assertThrows(IllegalStateException::class.java) { revoked.claim(forged) }
        assertTrue(library.dao.allBackups().isEmpty())
      }
    }
    now { _, revoked -> assertEquals(1, revoked.find().size) }
  }

  @Test
  fun claimRequiresTheServerToConfirmTheRevocation() {
    val rows = seedOld()
    active = listOf("old", "new")
    now { library, revoked ->
      assertThrows(IllegalStateException::class.java) { revoked.claim(revoked.find().single()) }
      assertTrue(library.dao.allBackups().isEmpty())
    }
    val offline = object : Api(SessionStore(app)) {
      override fun json(method: String, path: String, body: JSONObject?): JSONObject = throw IOException("offline")
    }
    now(api = offline) { library, revoked ->
      assertThrows(IOException::class.java) { revoked.claim(revoked.find().single()) }
      assertTrue(library.dao.allBackups().isEmpty())
    }
    onLibrary(app, old) { assertEquals(rows.toSet(), it.dao.allBackups().toSet()) }
  }

  @Test
  fun interruptedRestoreMovesWithItsStageAndRequiresTheOriginalFolderAgain() {
    seedOld(pending = true)
    val released = mutableListOf<String>()
    now { library, _ ->
      val revoked = RevokedDevices(app, library, server, release = released::add)
      val found = revoked.find().single()
      assertTrue(found.pending)
      assertEquals(ClaimResult(2, 0, true), revoked.claim(found))
      val job = checkNotNull(library.dao.pending())
      assertEquals(listOf("content://root"), released)
      assertEquals(listOf(1, 1), listOf(job.started, job.writing))
      val dir = backupDirectory(library, "g1", job.backupId)
      assertEquals(job.digest, File(dir, "manifest.json").readText().sha256())
      assertEquals("before", File(dir, "before".sha256()).readText())
      assertEquals("after", File(library.gameDirectory("g1"), "stage/${"after".sha256()}").readText())
      // 進行中的復原不是可選備份。
      assertFalse(library.dao.allBackups().any { it.id == job.backupId })
      assertTrue(revoked.find().isEmpty())
    }
    onLibrary(app, old) { assertEquals(null, it.dao.pending()) }
  }

  @Test
  fun missingEmptyFileKeepsOldRecoveryBlockedButOtherBackupsCanBeClaimedAndExported() {
    val rows = seedOld(pending = true, original = "")
    val job = onLibrary(app, old) { library ->
      checkNotNull(library.dao.pending()).also {
        check(File(backupDirectory(library, "g1", it.backupId), "".sha256()).delete())
      }
    }
    now { library, revoked ->
      assertEquals(ClaimResult(2, 1, false), revoked.claim(revoked.find().single()))
      assertEquals(null, library.dao.pending())
      assertThrows(IllegalStateException::class.java) { library.requireWritable("g1") }
      library.requireWritable("g2")
      assertEquals(rows.toSet(), library.dao.allBackups().toSet())
      val offline = OfflineBackups(library)
      offline.export(offline.load(rows), java.io.ByteArrayOutputStream())
    }
    onLibrary(app, old) { assertEquals(job, it.dao.pending()) }
  }

  @Test
  fun intactEmptyFileIsMovedWithTheRecovery() {
    seedOld(pending = true, original = "")
    now { library, revoked ->
      assertEquals(ClaimResult(2, 0, true), revoked.claim(revoked.find().single()))
      val job = checkNotNull(library.dao.pending())
      val file = File(backupDirectory(library, "g1", job.backupId), "".sha256())
      assertTrue(Blob("".sha256(), 0).matches(file))
    }
  }

  @Test
  fun anotherPendingRecoveryIsNeverReplaced() {
    seedOld(pending = true)
    now { library, revoked ->
      val mine = RestoreJob(gameId = "g1", backupId = "mine", root = "content://mine", digest = "d")
      library.dao.begin(mine)
      assertThrows(IllegalStateException::class.java) { revoked.claim(revoked.find().single()) }
      assertEquals(mine, library.dao.pending())
      assertTrue(library.dao.allBackups().isEmpty())
    }
  }

  // 程序可能在新位置登記後、舊紀錄刪除前終止。
  @Test
  fun interruptedClaimContinuesWithoutReplayingAFinishedRecovery() {
    val rows = seedOld(pending = true)
    val (job, manifest) = onLibrary(app, old) {
      val job = checkNotNull(it.dao.pending())
      job to backupDirectory(it, "g1", job.backupId).readBytesOf("manifest.json")
    }
    now { library, revoked ->
      for (row in listOf(rows[0], Backup(job.backupId, "g1", 3, 1, job.digest))) {
        val source = File(app.noBackupFilesDir, "${old.scope}/${"g1".sha256()}/backups/${row.id}")
        source.copyRecursively(backupDirectory(library, "g1", row.id))
        library.dao.saveBackup(row)
      }
      assertEquals(ClaimResult(1, 0, false), revoked.claim(revoked.find().single()))
      assertEquals(null, library.dao.pending())
      assertEquals(rows.map { it.id }.toSet() + job.backupId, library.dao.allBackups().map { it.id }.toSet())
      assertTrue(manifest.contentEquals(backupDirectory(library, "g1", job.backupId).readBytesOf("manifest.json")))
      assertTrue(revoked.find().isEmpty())
    }
  }

  private fun File.readBytesOf(name: String) = File(this, name).readBytes()

  @Test
  fun corruptClaimDestinationDoesNotDestroyTheOnlyGoodSource() {
    val rows = seedOld(pending = true)
    val job = onLibrary(app, old) { checkNotNull(it.dao.pending()) }
    now { library, revoked ->
      for (row in listOf(rows[0], Backup(job.backupId, "g1", 3, 1, job.digest))) {
        val source = File(app.noBackupFilesDir, "${old.scope}/${"g1".sha256()}/backups/${row.id}")
        val target = backupDirectory(library, "g1", row.id)
        source.copyRecursively(target)
        target.listFiles()!!.first { it.name != "manifest.json" }.writeText("broken")
        library.dao.saveBackup(row)
      }
      val result = revoked.claim(revoked.find().single())
      assertEquals(2, result.damaged)
    }
    onLibrary(app, old) {
      assertEquals(job, it.dao.pending())
      assertTrue(rows[0] in it.dao.allBackups())
      assertEquals("one", File(backupDirectory(it, "g1", rows[0].id), "one".sha256()).readText())
    }
  }

  @Test
  fun damagedBackupStaysInTheOldLocation() {
    val rows = seedOld()
    val damaged = File(app.noBackupFilesDir, "${old.scope}/${"g1".sha256()}/backups/${rows[0].id}/${"one".sha256()}")
    damaged.writeText("0ne")
    now { library, revoked ->
      assertEquals(ClaimResult(1, 1, false), revoked.claim(revoked.find().single()))
      assertEquals(listOf(rows[1]), library.dao.allBackups())
      assertFalse(backupDirectory(library, "g1", rows[0].id).exists())
      assertEquals(1, revoked.find().single().backups)
    }
    assertEquals("0ne", damaged.readText())
  }
}
