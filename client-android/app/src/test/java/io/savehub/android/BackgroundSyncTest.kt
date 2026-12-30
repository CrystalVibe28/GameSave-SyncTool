package io.savehub.android

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.FileNotFoundException
import java.net.SocketTimeoutException

class BackgroundSyncTest {
  private val game = Game(
    id = "g", name = "遊戲", configVersion = 1, conflicts = 0, latestId = "v1",
    latestDevice = null, latestAt = null, fileCount = 1
  )

  // 預設為已連結、基準是最新版、本機有一個新變更的一般情況。
  private val normal = Review(
    scan = Scan(game, emptyList()), removed = emptyList(), changed = 1, emptied = emptySet(), latest = null,
    previousBase = "v1", unlinked = emptySet(), first = emptySet(), remoteChanges = emptySet(), downloadOnly = false
  )

  private fun needs(expected: Attention, review: Review) {
    assertEquals(expected, assertThrows(NeedsUser::class.java) { autoStep(review) }.attention)
  }

  @Test
  fun plainLocalChangesAreUploaded() {
    assertEquals(AutoStep.UPLOAD, autoStep(normal))
  }

  @Test
  fun nothingIsSentWhenBothSidesMatchTheBase() {
    assertEquals(AutoStep.NOTHING, autoStep(normal.copy(changed = 0)))
  }

  @Test
  fun sameContentOnANewerVersionStillAdvancesTheBase() {
    assertEquals(AutoStep.UPLOAD, autoStep(normal.copy(changed = 0, previousBase = "v0")))
  }

  @Test
  fun remoteChangesAreOnlyStagedEvenWhenAddingTheFirstLocalFile() {
    val review = normal.copy(previousBase = "v0", remoteChanges = setOf("save"), downloadOnly = true)
    assertEquals(AutoStep.STAGE, autoStep(review))
    // 本機原本就沒有檔案時不算清空遠端，仍可下載新增的檔案。
    assertEquals(AutoStep.STAGE, autoStep(review.copy(changed = 0, emptied = setOf("save"), removed = listOf("save/a"))))
  }

  @Test
  fun choicesAreLeftToTheUser() {
    needs(Attention.CONFLICT, normal.copy(scan = Scan(game.copy(conflicts = 1), emptyList())))
    needs(Attention.CONFLICT, normal.copy(remoteChanges = setOf("save")))
    needs(Attention.FIRST_LINK, normal.copy(previousBase = null))
    needs(Attention.FIRST_LINK, normal.copy(unlinked = setOf("save")))
    needs(Attention.FIRST_LINK, normal.copy(first = setOf("save"), emptied = setOf("save"), downloadOnly = true))
    needs(Attention.EMPTIES, normal.copy(emptied = setOf("save"), removed = listOf("save/a")))
    needs(Attention.REMOVES, normal.copy(removed = listOf("save/a")))
    needs(Attention.MISSING_BLOBS, normal.copy(scan = Scan(game.copy(hasMissingBlobs = true), emptyList())))
  }

  @Test
  fun configChangeWithDifferencesMustWaitForTheUser() {
    needs(Attention.CONFIG, normal.copy(configChanged = true, changed = 1, changedPaths = listOf("save/a")))
    needs(Attention.CONFIG, normal.copy(configChanged = true, changed = 0, removed = listOf("save/a")))
    needs(Attention.CONFIG, normal.copy(configChanged = true, emptied = setOf("save"), removed = listOf("save/a")))
    needs(
      Attention.CONFIG,
      normal.copy(configChanged = true, previousBase = "v0", remoteChanges = setOf("save"), downloadOnly = true)
    )
    assertEquals(AutoStep.NOTHING, autoStep(normal.copy(configChanged = true, changed = 0)))
  }

  @Test
  fun onlyTemporaryFailuresAreRetried() {
    for (status in listOf(408, 429, 500, 503)) assertTrue(isTransient(ApiError(status, "", "")))
    assertTrue(isTransient(SocketTimeoutException()))
    for (status in listOf(400, 401, 403, 404, 409, 507)) assertFalse(isTransient(ApiError(status, "", "")))
    assertFalse(isTransient(FileNotFoundException()))
    assertFalse(isTransient(NeedsUser(Attention.LARGE)))
  }

  @Test
  fun serverRefusalsExplainWhatTheUserHasToDo() {
    assertEquals(Attention.ARCHIVED.text, attentionText(ApiError(409, "game_archived", "archived")))
    assertEquals(Attention.CONFLICT.text, attentionText(ApiError(409, "snapshot_conflict", "conflict")))
    assertEquals(Attention.ACCESS.text, attentionText(SecurityException()))
    assertTrue(attentionText(NeedsUser(Attention.STAGED)).contains("關閉遊戲"))
    assertEquals(Attention.QUOTA.text, attentionText(ApiError(403, "quota_exceeded", "超過配額")))
  }

  @Test
  fun quotaFingerprintChangesOnlyWithSavesRemoteMarkerOrConfig() {
    val scan = Scan(
      game,
      listOf(
        ScannedTarget(
          Target("t1", "g", "save", true, "", "", "hint"),
          Binding("t1", "root", "save", "doc", "hint"),
          listOf(Entry("a.sav", "hash-a", 4, "2026-01-01T00:00:00Z", "doc-a"))
        )
      )
    )
    val original = quotaFingerprint(scan, "v1")
    assertEquals(original, quotaFingerprint(scan, "v1"))
    assertNotEquals(original, quotaFingerprint(scan.copy(game = game.copy(latestId = "v2")), "v1"))
    assertNotEquals(original, quotaFingerprint(scan.copy(game = game.copy(configVersion = 2)), "v1"))
    assertNotEquals(original, quotaFingerprint(scan, "v0"))
    val changed = scan.copy(
      targets = listOf(scan.targets.first().copy(entries = listOf(scan.targets.first().entries.first().copy(hash = "hash-b"))))
    )
    assertNotEquals(original, quotaFingerprint(changed, "v1"))
    assertTrue(isQuotaExceeded(ApiError(403, "quota_exceeded", "超過配額")))
    assertFalse(isQuotaExceeded(ApiError(507, "storage_full", "滿了")))
  }

  @Test
  fun archivedGamesAreRecognisedAndOldServersAreNot() {
    assertTrue(JSONObject("""{"archivedAt":"2026-12-01T00:00:00Z"}""").archived())
    assertFalse(JSONObject("""{"archivedAt":null}""").archived())
    assertFalse(JSONObject("{}").archived())
  }

  @Test
  fun eachAccountHasItsOwnSchedule() {
    val account = Account("https://save.example.com", "user", "u1", "d1")
    assertEquals(account.scope, account.copy(user = "renamed").scope)
    assertNotEquals(account.scope, account.copy(userId = "u2").scope)
    assertNotEquals(account.scope, account.copy(server = "https://other.example.com").scope)
  }
}
