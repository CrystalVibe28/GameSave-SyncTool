package io.savehub.android

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ServerSettingsTest {
  @Test
  fun portableGlobAcceptsPortableSubset() {
    val valid = listOf(
      "**/*",
      "**/*.sav",
      "cache/**",
      "**/sub/**",
      "*.tmp",
      "Save Data/slot*.dat",
      "*/*",
      "www/save/file1.rpgsave",
      ".savehub/**"
    )
    for (pattern in valid) {
      assertTrue("預期為合法跨平台規則：$pattern", isPortableGlob(pattern))
    }
  }

  @Test
  fun portableGlobRejectsUnsupportedSyntax() {
    val invalid = listOf(
      "",
      "   ",
      "**/",
      "/**",
      "**/**",
      "**",
      "a/**/b",
      "**/a/**/**",
      "/save.dat",
      "save/",
      "a//b",
      "*.{sav,dat}",
      "slot?.sav",
      "slot[0-9].sav",
      "dir\\save.dat",
      "a*b*c.sav",
      "a".repeat(257),
      "a\u0000b"
    )
    for (pattern in invalid) {
      assertFalse("預期拒絕不支援的規則：$pattern", isPortableGlob(pattern))
    }
  }

  @Test
  fun validateTargetPatternsKeepsOriginalLegacyRulesPerField() {
    val originalIncludes = listOf("*.{sav,dat}", "**/*")
    val originalExcludes = listOf(".savehub/**")

    val kept = validateTargetPatterns("包含規則", listOf("*.{sav,dat}", "**/*.json"), originalIncludes)
    assertTrue(kept.valid)
    assertNull(kept.error)
    assertEquals(listOf("*.{sav,dat}"), kept.keptLegacy)

    val editedLegacy = validateTargetPatterns("包含規則", listOf("*.{sav,bak}"), originalIncludes)
    assertFalse(editedLegacy.valid)
    assertNotNull(editedLegacy.error)

    val movedAcrossField = validateTargetPatterns("排除規則", listOf(".savehub/**", "*.{sav,dat}"), originalExcludes)
    assertFalse(movedAcrossField.valid)
    assertNotNull(movedAcrossField.error)

    val tooMany = validateTargetPatterns("包含規則", List(101) { "slot$it.sav" }, originalIncludes)
    assertFalse(tooMany.valid)
    assertNotNull(tooMany.error)
  }

  @Test
  fun parsePatternLinesPreservesLegacyVerbatimAndTrimsNewLines() {
    val legacy = " legacy?.sav "
    val raw = "$legacy\r\n\n  **/*.sav  \n   \r\ncache/**\n"
    val parsed = parsePatternLines(raw, setOf(legacy))
    assertEquals(listOf(legacy, "**/*.sav", "cache/**"), parsed)
  }

  @Test
  fun parseStorageStatusSupportsNewServerFiniteQuota() {
    val near = parseStorageStatus(
      JSONObject(
        """
        {
          "status": "ok",
          "usedBytes": 800,
          "freeBytes": 10000,
          "totalBytes": 20000,
          "quotaBytes": 1000,
          "quotaUsedBytes": 850
        }
        """.trimIndent()
      )
    )
    assertTrue(near.hasQuotaInfo)
    assertEquals(1000L, near.quotaBytes)
    assertEquals(850L, near.quotaUsedBytes)
    assertTrue(near.isQuotaNearLimit)
    assertFalse(near.isQuotaExceeded)
    assertNull(near.uploadBlockedReason)

    val full = parseStorageStatus(
      JSONObject(
        """
        {
          "status": "ok",
          "usedBytes": 900,
          "freeBytes": 10000,
          "totalBytes": 20000,
          "quotaBytes": 1000,
          "quotaUsedBytes": 1000
        }
        """.trimIndent()
      )
    )
    assertTrue(full.isQuotaExceeded)
    assertFalse(full.isQuotaNearLimit)
    assertNotNull(full.uploadBlockedReason)
  }

  @Test
  fun parseStorageStatusSupportsNewServerUnlimitedQuota() {
    val unlimited = parseStorageStatus(
      JSONObject(
        """
        {
          "status": "ok",
          "usedBytes": 1024,
          "freeBytes": 50000,
          "totalBytes": 100000,
          "quotaBytes": null,
          "quotaUsedBytes": 2048
        }
        """.trimIndent()
      )
    )
    assertTrue(unlimited.hasQuotaInfo)
    assertNull(unlimited.quotaBytes)
    assertEquals(2048L, unlimited.quotaUsedBytes)
    assertNull(unlimited.quotaRatio)
    assertFalse(unlimited.isQuotaNearLimit)
    assertFalse(unlimited.isQuotaExceeded)
    assertNull(unlimited.uploadBlockedReason)
  }

  @Test
  fun parseStorageStatusIsBackwardCompatibleWithLegacyServer() {
    val legacy = parseStorageStatus(
      JSONObject(
        """
        {
          "status": "ok",
          "usedBytes": 4096,
          "freeBytes": 8192,
          "totalBytes": 16384
        }
        """.trimIndent()
      )
    )
    assertFalse(legacy.hasQuotaInfo)
    assertNull(legacy.quotaBytes)
    assertNull(legacy.quotaUsedBytes)
    assertEquals(4096L, legacy.usedBytes)
    assertEquals(8192L, legacy.freeBytes)
    assertEquals(16384L, legacy.totalBytes)
    assertFalse(legacy.isQuotaExceeded)
    assertNull(legacy.uploadBlockedReason)
  }

  @Test
  fun parseStorageStatusFlagsLowSpaceAndUnavailable() {
    val lowSpace = parseStorageStatus(
      JSONObject("""{"status":"low_space","usedBytes":100,"freeBytes":50,"totalBytes":1000}""")
    )
    assertNotNull(lowSpace.uploadBlockedReason)

    val unavailable = parseStorageStatus(
      JSONObject("""{"status":"unavailable","usedBytes":100,"freeBytes":0,"totalBytes":0}""")
    )
    assertNotNull(unavailable.uploadBlockedReason)
  }

  @Test
  fun parseDeviceListSortsCurrentDeviceFirstAndLabelsPlatforms() {
    val list = parseDeviceList(
      JSONObject(
        """
        {
          "devices": [
            {
              "id": "dev-win",
              "name": "Desktop",
              "platform": "windows",
              "lastSeenAt": "2026-12-27T10:00:00Z",
              "createdAt": "2026-12-01T08:00:00Z"
            },
            {
              "id": "dev-and",
              "name": "Phone",
              "platform": "android",
              "lastSeenAt": "2026-12-27T12:00:00Z",
              "createdAt": "2026-12-10T08:00:00Z"
            },
            {
              "id": "dev-lin",
              "name": "SteamDeck",
              "platform": "linux",
              "lastSeenAt": "2026-12-26T12:00:00Z",
              "createdAt": "2026-12-15T08:00:00Z"
            }
          ]
        }
        """.trimIndent()
      ),
      currentDeviceId = "dev-and"
    )
    assertEquals(listOf("dev-and", "dev-win", "dev-lin"), list.map { it.id })
    assertTrue(list[0].isCurrent)
    assertFalse(list[1].isCurrent)
    assertEquals("Android", list[0].platformLabel)
    assertEquals("Windows", list[1].platformLabel)
    assertEquals("Linux", list[2].platformLabel)
  }

  @Test
  fun parseDeletedGameHandlesNullableLatestAndDeletedAt() {
    val withoutLatest = parseDeletedGame(
      JSONObject(
        """
        {
          "id": "g1",
          "name": "Game One",
          "deletedAt": "2026-12-27T09:00:00Z",
          "latest": null
        }
        """.trimIndent()
      )
    )
    assertEquals("g1", withoutLatest.id)
    assertEquals("Game One", withoutLatest.name)
    assertEquals("2026-12-27T09:00:00Z", withoutLatest.deletedAt)
    assertNull(withoutLatest.latestAt)
    assertEquals(0, withoutLatest.fileCount)

    val withLatest = parseDeletedGame(
      JSONObject(
        """
        {
          "id": "g2",
          "name": "Game Two",
          "deletedAt": "2026-12-27T09:30:00Z",
          "latest": {
            "deviceName": "Desktop",
            "completedAt": "2026-12-26T18:00:00Z",
            "fileCount": 12
          }
        }
        """.trimIndent()
      )
    )
    assertEquals("Desktop", withLatest.latestDevice)
    assertEquals("2026-12-26T18:00:00Z", withLatest.latestAt)
    assertEquals(12, withLatest.fileCount)
  }

  @Test
  fun oldServerIgnoringDeletedQueryDoesNotTreatLiveGamesAsRecoverable() {
    val listed = recoverableDeletedGames(
      listOf(
        JSONObject("""{"id":"live","name":"Live","deletedAt":null}"""),
        JSONObject("""{"id":"gone","name":"Gone","deletedAt":"2026-12-27T09:00:00Z"}"""),
        JSONObject("""{"id":"legacy","name":"Legacy"}""")
      )
    )
    assertEquals(listOf("gone"), listed.map { it.id })
  }

  @Test
  fun validateRetentionEnforcesRangesAndDetectsLowering() {
    val current = RetentionInfo("game-1", maxSnapshots = 20, keepDailyDays = 7)

    assertNotNull(validateRetention("0", "7", current).error)
    assertNotNull(validateRetention("1001", "7", current).error)
    assertNotNull(validateRetention("20", "-1", current).error)
    assertNotNull(validateRetention("20", "366", current).error)
    assertNotNull(validateRetention("abc", "7", current).error)

    val loweredSnapshots = validateRetention("10", "7", current)
    assertNull(loweredSnapshots.error)
    assertEquals(10, loweredSnapshots.maxSnapshots)
    assertEquals(7, loweredSnapshots.keepDailyDays)
    assertTrue(loweredSnapshots.lowersRetention)

    val loweredDays = validateRetention("20", "0", current)
    assertNull(loweredDays.error)
    assertTrue(loweredDays.lowersRetention)

    val raised = validateRetention("30", "14", current)
    assertNull(raised.error)
    assertFalse(raised.lowersRetention)
  }

  @Test
  fun validateGameNameAndPasswordChange() {
    assertNotNull(validateGameName("   "))
    assertNotNull(validateGameName("a".repeat(129)))
    assertNotNull(validateGameName("bad\u0000name"))
    assertNull(validateGameName("  RPG Maker Demo  "))

    assertNotNull(validatePasswordChange("", "12345678", "12345678"))
    assertNotNull(validatePasswordChange("oldpass1", "1234567", "1234567"))
    assertNotNull(validatePasswordChange("oldpass1", "1".repeat(129), "1".repeat(129)))
    assertNotNull(validatePasswordChange("oldpass1", "newpass1", "newpass2"))
    assertNotNull(validatePasswordChange("oldpass1", "new\u0000pass1", "new\u0000pass1"))
    assertNull(validatePasswordChange("oldpass1", "newpass123", "newpass123"))

    // 確認以 Unicode 碼點計算長度，不誤把代理對當成 2 個字元
    val sevenEmoji = "\uD83D\uDD11".repeat(7)
    val eightEmoji = "\uD83D\uDD11".repeat(8)
    assertNotNull(validatePasswordChange("oldpass1", sevenEmoji, sevenEmoji))
    assertNull(validatePasswordChange("oldpass1", eightEmoji, eightEmoji))
  }

  @Test
  fun explainServerSettingsErrorCoversQuotaAndSessionAndManagementErrors() {
    val quota = ApiError(403, "quota_exceeded", "超過配額")
    val quotaMsg = explainServerSettingsError(quota)
    assertNotNull(quotaMsg)
    assertTrue(quotaMsg!!.contains("配額"))
    assertFalse(isSessionExpiredError(quota))

    val expired = ApiError(401, "token_expired", "access token 已過期")
    val invalid = ApiError(401, "token_invalid", "refresh token 無效")
    assertTrue(isSessionExpiredError(expired))
    assertTrue(isSessionExpiredError(invalid))
    assertNotNull(explainServerSettingsError(expired))

    val wrongPassword = ApiError(401, "invalid_credentials", "目前密碼錯誤")
    assertFalse(isSessionExpiredError(wrongPassword))
    assertEquals("目前密碼錯誤", explainServerSettingsError(wrongPassword))

    assertNotNull(explainServerSettingsError(ApiError(429, "rate_limited", "")))
    assertNotNull(explainServerSettingsError(ApiError(404, "game_not_found", "")))
    assertNotNull(explainServerSettingsError(ApiError(404, "sync_target_not_found", "")))
    assertNotNull(explainServerSettingsError(ApiError(404, "device_not_found", "")))
    assertNotNull(explainServerSettingsError(ApiError(507, "storage_full", "")))
    assertNotNull(explainServerSettingsError(ApiError(503, "storage_unavailable", "")))

    // 同步專屬錯誤交回 SaveHubModel 原有對應邏輯處理
    assertNull(explainServerSettingsError(ApiError(409, "target_link_required", "link required")))
  }

  @Test
  fun parseStoredPatternsAndRetention() {
    assertEquals(emptyList<String>(), parseStoredPatterns(""))
    assertEquals(listOf("**/*", "*.{sav,dat}"), parseStoredPatterns("""["**/*","*.{sav,dat}"]"""))

    val retention = parseRetention(
      JSONObject("""{"gameId":"game-1","maxSnapshots":20,"keepDailyDays":7}""")
    )
    assertEquals(RetentionInfo("game-1", 20, 7), retention)
  }

  @Test
  fun formatByteCountFormatsHumanReadableUnits() {
    assertEquals("0 B", formatByteCount(0L))
    assertEquals("512 B", formatByteCount(512L))
    assertEquals("1.0 KB", formatByteCount(1024L))
    assertEquals("1.00 MB", formatByteCount(1024L * 1024L))
    assertEquals("1.00 GB", formatByteCount(1024L * 1024L * 1024L))
  }
}
