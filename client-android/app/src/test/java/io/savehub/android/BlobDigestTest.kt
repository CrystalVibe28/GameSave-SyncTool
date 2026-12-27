package io.savehub.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File

class BlobDigestTest {
  @Test
  fun blobRejectsInvalidHashOrNegativeSize() {
    try {
      Blob("ABC", 1)
      fail("無效摘要應被拒絕")
    } catch (_: IllegalArgumentException) {
    }
    try {
      Blob("a".repeat(64), -1)
      fail("負數大小應被拒絕")
    } catch (_: IllegalArgumentException) {
    }
  }

  @Test
  fun digestAndMatchesUseSmallFakeBytes() {
    val payload = "hp=1".toByteArray()
    val blob = ByteArrayInputStream(payload).digest()
    assertEquals(payload.size.toLong(), blob.size)
    assertEquals("hp=1".sha256(), blob.hash)

    val file = File.createTempFile("savehub-blob", ".sav")
    try {
      file.writeBytes(payload)
      assertTrue(blob.matches(file))
      file.writeBytes("hp=2".toByteArray())
      assertFalse(blob.matches(file))
    } finally {
      file.delete()
    }
  }

  @Test
  fun copyExactlyRejectsTruncatedOrOversizedStreams() {
    val output = ByteArrayOutputStream()
    try {
      ByteArrayInputStream("ab".toByteArray()).copyExactly(output, 3)
      fail("不足的資料應中止")
    } catch (e: IllegalStateException) {
      assertTrue(e.message!!.contains("不完整"))
    }

    try {
      ByteArrayInputStream("abcd".toByteArray()).copyExactly(ByteArrayOutputStream(), 3)
      fail("超出預期大小應中止")
    } catch (e: IllegalStateException) {
      assertTrue(e.message!!.contains("超過預期大小"))
    }

    val copied = ByteArrayOutputStream()
    ByteArrayInputStream("abc".toByteArray()).copyExactly(copied, 3)
    assertEquals("abc", copied.toString(Charsets.UTF_8.name()))
  }
}
