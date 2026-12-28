package io.savehub.android

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.FileNotFoundException
import java.io.IOException

class DiagnosticsTest {
  private val game = Game(
    id = "private-game", name = "private-name", configVersion = 3, conflicts = 1, latestId = "private-v2",
    latestDevice = "private-device", latestAt = "private-time", fileCount = 5, hasMissingBlobs = true
  )

  // JSONArray.toList 不在 Android 的 org.json 內，逐項讀取。
  private fun attention(text: String): List<String> =
    backgroundDiagnostics(BackgroundState(enabled = true, attention = text)).getJSONArray("attention")
      .let { items -> List(items.length()) { items.getString(it) } }

  @Test
  fun failuresKeepCodesButNeverMessages() {
    assertEquals("HTTP 409 conflict_open", failureCode(ApiError(409, "conflict_open", "private")))
    // 代理可以回傳任意代碼，清單外的一律捨棄。
    assertEquals("HTTP 502", failureCode(ApiError(502, "private", "private")))
    assertEquals("HTTP 502", failureCode(ApiError(502, "", "private")))

    val failure = failureCode(FileNotFoundException("/storage/private/a.sav"))
    assertTrue(failure, failure.matches(Regex("""FileNotFoundException@DiagnosticsTest\.kt:\d+""")))
    // 不在本 app 內的呼叫位置不輸出。
    val outside = IOException("https://private").apply {
      stackTrace = arrayOf(StackTraceElement("java.net.Socket", "connect", "Socket.java", 1))
    }
    assertEquals("IOException", failureCode(outside))
  }

  @Test
  fun gamesOnlyExposeListedFields() {
    val upload = UploadState(
      gameId = "private-game", base = "private-v1", operation = "private-op", digest = "private-digest",
      linkingIds = "private-target", pendingPublishSource = "private-v0"
    )
    val data = gameDiagnostics(2, game, targets = 4, boundTargets = 3, upload = upload, backups = 5, lastError = null)
    assertEquals(
      setOf(
        "number", "configVersion", "hasRemoteVersion", "baseIsLatest", "openConflictCount", "hasMissingBlobs",
        "pendingUpload", "pendingPublish", "quotaPaused", "targets", "boundTargets", "backups", "lastError"
      ),
      data.keys().asSequence().toSet()
    )
    assertFalse(data.toString().contains("private"))
    assertTrue(data.getBoolean("hasRemoteVersion"))
    assertFalse(data.getBoolean("baseIsLatest"))
    assertTrue(data.getBoolean("pendingUpload"))
    assertTrue(data.getBoolean("pendingPublish"))
    assertFalse(data.getBoolean("quotaPaused"))
    assertTrue(data.isNull("lastError"))
  }

  @Test
  fun baseIsLatestNeedsAnActualVersion() {
    fun baseIsLatest(latest: String?, base: String?): Boolean {
      val state = UploadState("private-game", base = base)
      val data: JSONObject = gameDiagnostics(1, game.copy(latestId = latest), 0, 0, state, 0, null)
      return data.getBoolean("baseIsLatest")
    }
    assertTrue(baseIsLatest("v1", "v1"))
    assertFalse(baseIsLatest("v2", "v1"))
    assertFalse(baseIsLatest(null, null))
  }

  @Test
  fun backgroundAttentionDropsGameNames() {
    assertEquals(emptyList<String>(), attention(""))
    assertEquals(
      listOf("ARCHIVED", "CONFLICT"),
      attention("private：${Attention.CONFLICT.text}\nprivate：${Attention.ARCHIVED.text}")
    )
    assertEquals(listOf("OTHER"), attention("private：無法讀取 private/a.sav"))
  }
}
