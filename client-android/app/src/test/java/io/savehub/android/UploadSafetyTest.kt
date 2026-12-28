package io.savehub.android

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UploadSafetyTest {
  private fun entry(hash: String) = Entry("save.dat", hash, 4, "2026-12-27T00:00:00Z", "doc")

  @Test
  fun missingExcludedRemoteBlobWithoutLocalSourceIsDetected() {
    val local = mapOf("aaa" to entry("aaa"))
    assertNull(missingLocalUploads(listOf("aaa", "bbb"), local))
    assertEquals(listOf(entry("aaa")), missingLocalUploads(listOf("aaa"), local))
  }

  @Test
  fun uploadConflictRetriesResetAfterSuccessfulChunk() {
    assertEquals(0, uploadConflictRetriesAfterProgress(3, true))
    assertEquals(3, uploadConflictRetriesAfterProgress(3, false))
    assertEquals(1, nextUploadConflictRetry(5, true, true))
    assertEquals(4, nextUploadConflictRetry(3, false, true))
    assertNull(nextUploadConflictRetry(5, false, true))
    assertNull(nextUploadConflictRetry(1, false, false))
  }

  @Test
  fun configChangeWithoutLatestCannotPreviewRemote() {
    val game = Game("g", "遊戲", 2, 0, null, null, null, 0)
    val review = Review(
      scan = Scan(game, emptyList()), removed = emptyList(), changed = 1, emptied = emptySet(),
      latest = null, previousBase = "v1", unlinked = emptySet(), first = emptySet(),
      remoteChanges = setOf("save"), downloadOnly = false, configChanged = true
    )
    assertFalse(canPreviewRemote(review))
    assertTrue(review.downloadKeys.isNotEmpty())
  }

  @Test
  fun unsettledConfigIsConservativeAfterFirstSync() {
    assertTrue(isConfigSettled(3, 3, "base"))
    assertFalse(isConfigSettled(2, 3, "base"))
    assertFalse(isConfigSettled(null, 3, "base"))
    assertTrue(isConfigSettled(null, 3, null))
  }

  @Test
  fun pendingUploadClearsOnlyWhenGameIsStillLive() {
    val live = JSONObject("""{"id":"g1","deletedAt":null}""")
    val deleted = JSONObject("""{"id":"g1","deletedAt":"2026-12-27T09:00:00Z"}""")
    val other = JSONObject("""{"id":"g2"}""")
    assertTrue(liveGameAllowsClearingPending(live, "g1"))
    assertFalse(liveGameAllowsClearingPending(deleted, "g1"))
    assertFalse(liveGameAllowsClearingPending(other, "g1"))
  }

  @Test
  fun pendingConfirmAndPlainResumeAreDistinguished() {
    val confirm = UploadState("g1", operation = "op", pendingCreateDigest = "c")
    val complete = UploadState("g1", operation = "op", pendingSnapshot = "v2")
    val resume = UploadState("g1", operation = "op", digest = "d")
    assertTrue(confirm.awaitingConfirm())
    assertTrue(complete.awaitingConfirm())
    assertFalse(resume.awaitingConfirm())
    assertTrue(resume.resumableUpload())
    assertFalse(confirm.resumableUpload())
    assertTrue(pendingUploadWarning(true, false)!!.contains("待確認"))
    assertTrue(pendingUploadWarning(false, true)!!.contains("續傳"))
    assertNull(pendingUploadWarning(false, false))
  }
}
