package io.savehub.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.ByteArrayInputStream
import java.io.IOException

class StableUploadTest {
  @get:Rule
  val temp = TemporaryFolder()

  private val entry = Entry("slot.sav", "1111".sha256(), 4, "2026-01-01T00:00:00Z", "saf-id")

  @Test
  fun resumeReadsTheSameCopyEvenAfterTheGameWritesAgain() {
    val source = temp.newFile("slot.sav").apply { writeText("1111") }
    var opens = 0
    withStableUpload(temp.root, entry, null, { id ->
      assertEquals(entry.documentId, id)
      opens++
      source.inputStream()
    }) { copy ->
      val first = copy.inputStream().use { it.read() }
      source.writeText("3333")
      val rest = copy.inputStream().use {
        assertEquals(1L, it.skip(1))
        it.readBytes()
      }
      assertEquals("1111", first.toChar().toString() + rest.toString(Charsets.UTF_8))
    }
    assertEquals(1, opens)
    assertEquals("3333", source.readText())
    assertEquals(listOf(source), temp.root.listFiles()!!.toList())
  }

  @Test
  fun mismatchedSourceStopsBeforeAnyUploadAndRemovesTheCopy() {
    for (source in listOf("3333", "111", "11111")) {
      assertThrows(IllegalStateException::class.java) {
        withStableUpload(temp.root, entry, null, { source.byteInputStream() }) {
          fail("異動、截斷或增長的來源不得上傳")
        }
      }
      assertTrue(temp.root.listFiles()!!.isEmpty())
    }
  }

  @Test
  fun damagedCopyIsRejectedEvenWhenTheSourceMatches() {
    val source = object : ByteArrayInputStream("1111".toByteArray()) {
      override fun close() {
        super.close()
        temp.root.listFiles()!!.single().writeText("3333")
      }
    }
    assertThrows(IllegalStateException::class.java) {
      withStableUpload(temp.root, entry, null, { source }) { fail("損毀的副本不得上傳") }
    }
    assertTrue(temp.root.listFiles()!!.isEmpty())
  }

  @Test
  fun cancellationAndNetworkFailureLeaveNoCopy() {
    val transfer = Transfer("上傳")
    val source = object : ByteArrayInputStream("1111".toByteArray()) {
      override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        transfer.cancel()
        return super.read(buffer, offset, length)
      }
    }
    assertThrows(TransferCancelled::class.java) {
      withStableUpload(temp.root, entry, transfer, { source }) { fail("已取消的副本不得上傳") }
    }
    assertTrue(temp.root.listFiles()!!.isEmpty())
    assertThrows(IOException::class.java) {
      withStableUpload(temp.root, entry, null, { "1111".byteInputStream() }) {
        throw IOException("斷線")
      }
    }
    assertTrue(temp.root.listFiles()!!.isEmpty())
  }

  @Test
  fun insufficientSpaceStopsBeforeReadingTheSource() {
    assertThrows(IllegalStateException::class.java) {
      withStableUpload(temp.root, entry.copy(size = Long.MAX_VALUE), null, {
        error("不應開啟來源")
      }) { fail("空間不足不得上傳") }
    }.also { assertTrue(it.message.orEmpty().contains("空間")) }
    assertTrue(temp.root.listFiles()!!.isEmpty())
  }
}
