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
}
