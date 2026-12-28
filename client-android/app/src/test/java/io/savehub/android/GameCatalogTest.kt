package io.savehub.android

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/**
 * 自架遊戲清單的純 JVM 回歸測試原始碼。
 * 依任務限制本次未執行編譯或測試；可在可建置環境以 ./gradlew testDebugUnitTest 執行。
 */
class GameCatalogTest {

  private fun seedBundle(): CatalogBundle {
    val file = File("src/main/assets/game-catalog.json")
    assertTrue("找不到內建清單種子：${file.absolutePath}", file.isFile)
    return CatalogBundle.fromJson(file.readText(Charsets.UTF_8))
  }

  private fun sampleGame(): CatalogGame = CatalogGame(
    id = "sample-game",
    name = "Sample Game",
    aliases = listOf("SG", "Sample Alias"),
    engine = "Custom Engine",
    kind = "game",
    steamAppId = 12345L,
    sources = listOf(CatalogSource("https://example.com/docs/save", "官方說明", "official_wiki", "2026-12-27")),
    profiles = listOf(
      CatalogProfile(
        id = "local-game-dir",
        platforms = listOf("windows"),
        runtime = "native",
        base = "game_root",
        anchorPath = "",
        markers = listOf("Data/System.dat"),
        installDirNames = emptyList(),
        targets = listOf(
          CatalogTarget("save", "directory", "www/save", listOf("*.sav"), listOf("*.bak")),
          CatalogTarget("config", "file", "config.cfg", listOf("**/*"), emptyList())
        ),
        note = "注意說明"
      )
    )
  )

  private fun sampleTarget(key: String = "save", relativePath: String = "save") = CatalogTarget(
    key = key, kind = "directory", relativePath = relativePath,
    includePatterns = listOf("*.sav"), excludePatterns = emptyList()
  )

  @Test
  fun builtinSeedMatchesExpectedCountAndCoreRules() {
    val bundle = seedBundle()
    assertEquals(1, bundle.schemaVersion)
    assertTrue(bundle.revision >= 1)
    assertEquals(7, bundle.games.size)
    assertEquals(emptyList<String>(), validateCatalogBundle(bundle))

    assertEquals("rpg-maker-mz", searchCatalogGames(bundle.games, "RPGMZ").first().id)
    assertEquals("the-witcher-3", searchCatalogGames(bundle.games, "witcher").first().id)
    assertTrue(searchCatalogGames(bundle.games, "no-such-game-xyz").isEmpty())
    assertEquals(7, searchCatalogGames(bundle.games, "").size)

    val mz = bundle.games.first { it.id == "rpg-maker-mz" }
    assertEquals("save", mz.profiles.first().targets.first().relativePath)
    assertEquals(listOf("*.rmmzsave"), mz.profiles.first().targets.first().includePatterns)
    assertFalse("MZ 不可把舊的 www/save 寫進目標", mz.profiles.first().targets.first().relativePath.startsWith("www/"))

    val mv = bundle.games.first { it.id == "rpg-maker-mv" }
    assertTrue(mv.profiles.any { p -> p.base == "game_root" })
  }

  @Test
  fun searchMatchesAliasesCaseInsensitivelyAndRanksExactBeforeSubstring() {
    val games = listOf(
      sampleGame().copy(id = "a-sub", name = "My Sample Game"),
      sampleGame().copy(id = "exact", name = "RPG Maker MV"),
      sampleGame().copy(id = "alias-hit", name = "Other", aliases = listOf("MV Helper"))
    )
    assertEquals("exact", searchCatalogGames(games, "rpg maker mv").first().id)
    assertEquals("alias-hit", searchCatalogGames(games, "mv helper").first().id)
    assertEquals("a-sub", searchCatalogGames(games, "my sample").first().id)
  }

  @Test
  fun rejectsUnknownFieldsAtEveryLevel() {
    val base = sampleGame().toJson()
    base.put("unexpected", true)
    val e1 = mutableListOf<String>()
    CatalogGame.fromJson(base, "game", e1)
    assertTrue(e1.isNotEmpty())
    assertTrue(e1.joinToString("\n").contains("unexpected"))

    val e2 = mutableListOf<String>()
    val profileInjected = sampleGame().toJson()
    profileInjected.getJSONArray("profiles").getJSONObject(0).put("status", "approved")
    CatalogGame.fromJson(profileInjected, "game", e2)
    assertTrue(e2.any { it.contains("status") })

    val e3 = mutableListOf<String>()
    val targetInjected = sampleGame().toJson()
    targetInjected.getJSONArray("profiles").getJSONObject(0).getJSONArray("targets").getJSONObject(0).put("extra", 1)
    CatalogGame.fromJson(targetInjected, "game", e3)
    assertTrue(e3.any { it.contains("extra") })
  }

  @Test
  fun rejectsAndroidPlatformAndCrossFieldMismatches() {
    val androidGame = sampleGame().let { g ->
      g.copy(profiles = listOf(g.profiles.first().copy(platforms = listOf("android"))))
    }
    assertTrue(validateCatalogGame(androidGame).joinToString("\n").contains("android"))

    val protonNoSteam = sampleGame().let { g ->
      g.copy(steamAppId = null, profiles = listOf(g.profiles.first().copy(runtime = "proton", base = "proton_user", platforms = listOf("linux"))))
    }
    assertTrue(validateCatalogGame(protonNoSteam).isNotEmpty())

    val windowsBaseOnLinux = sampleGame().let { g ->
      g.copy(profiles = listOf(g.profiles.first().copy(base = "documents", platforms = listOf("linux"))))
    }
    assertTrue(validateCatalogGame(windowsBaseOnLinux).isNotEmpty())
  }

  @Test
  fun rejectsAbsoluteTraversalHomeEnvAndScriptPaths() {
    val badPaths = listOf(
      "/sdcard/Games/save", "C:/Games/save", "..\\save", "../outside", "a/./b", "./save",
      "save/", "~/.save", '$' + "HOME/save", "%APPDATA%/save", "www/.savehub/x",
      "folder./save", "folder /save", "https://example.com/a"
    )
    for (path in badPaths) {
      assertNotNull("應拒絕危險路徑：$path", checkCatalogRelativePath(path, allowEmpty = false))
    }
    assertNull(checkCatalogRelativePath("", allowEmpty = true))
    assertNotNull(checkCatalogRelativePath("", allowEmpty = false))
    assertNull(checkCatalogRelativePath("www/save", allowEmpty = false))

    val exeFile = sampleGame().let { g ->
      g.copy(profiles = listOf(g.profiles.first().copy(targets = listOf(
        CatalogTarget("run", "file", "game.exe", listOf("**/*"), emptyList())
      ))))
    }
    assertTrue(validateCatalogGame(exeFile).isNotEmpty())

    val emptyFilePath = sampleGame().let { g ->
      g.copy(profiles = listOf(g.profiles.first().copy(targets = listOf(
        CatalogTarget("f", "file", "", listOf("**/*"), emptyList())
      ))))
    }
    assertTrue(validateCatalogGame(emptyFilePath).isNotEmpty())
  }

  @Test
  fun rejectsNonPortableGlobsAndEmptyIncludes() {
    val badGlobs = listOf("*.{sav,dat}", "a/**/b", "**/", "*/*.sav*", "?file", "[a].sav", "a\\b")
    assertTrue(isPortableCatalogGlob("a/**"))
    assertTrue(isPortableCatalogGlob("**/*"))
    assertTrue(isPortableCatalogGlob("Save*.rvdata2"))
    for (p in badGlobs) {
      assertFalse("應拒絕 glob：$p", isPortableCatalogGlob(p))
    }

    val traversalPatternGame = sampleGame().let { g ->
      g.copy(profiles = listOf(g.profiles.first().copy(targets = listOf(
        sampleTarget().copy(includePatterns = listOf("./*.sav", "../*.sav"))
      ))))
    }
    assertTrue(validateCatalogGame(traversalPatternGame).size >= 2)

    val emptyInclude = sampleGame().let { g ->
      g.copy(profiles = listOf(g.profiles.first().copy(targets = listOf(
        sampleTarget().copy(includePatterns = emptyList())
      ))))
    }
    assertTrue(validateCatalogGame(emptyInclude).isNotEmpty())
  }

  @Test
  fun rejectsDuplicateAliasesUrlsSecretsAndOverlaps() {
    val dupAlias = sampleGame().copy(aliases = listOf("sample game", "OTHER"))
    assertTrue(validateCatalogGame(dupAlias).isNotEmpty())

    val httpSource = sampleGame().copy(sources = listOf(CatalogSource("http://example.com", "標題", "official_wiki", "2026-12-27")))
    assertTrue(validateCatalogGame(httpSource).isNotEmpty())

    val userinfoSource = sampleGame().copy(sources = listOf(CatalogSource("https://user:pass@example.com/x", "標題", "official_wiki", "2026-12-27")))
    assertTrue(validateCatalogGame(userinfoSource).isNotEmpty())

    val secretNote = sampleGame().let { g ->
      g.copy(profiles = listOf(g.profiles.first().copy(note = "password=123456")))
    }
    assertTrue(validateCatalogGame(secretNote).isNotEmpty())

    val driveNote = sampleGame().let { g ->
      g.copy(profiles = listOf(g.profiles.first().copy(note = "C:/Users/me/save")))
    }
    assertTrue(validateCatalogGame(driveNote).isNotEmpty())

    val emptyNote = sampleGame().let { g -> g.copy(profiles = listOf(g.profiles.first().copy(note = ""))) }
    assertTrue(validateCatalogGame(emptyNote).isNotEmpty())

    val overlapTargets = sampleGame().let { g ->
      g.copy(profiles = listOf(g.profiles.first().copy(targets = listOf(
        sampleTarget("a", "Save"), sampleTarget("b", "save/sub")
      ))))
    }
    assertTrue(validateCatalogGame(overlapTargets).isNotEmpty())

    val badDate = sampleGame().copy(sources = listOf(CatalogSource("https://example.com", "標題", "official_wiki", "2026-13-01")))
    assertTrue(validateCatalogGame(badDate).isNotEmpty())
  }

  @Test
  fun appliesServerDefaultsAndRoundTripsWithoutStatusOrAndroidFields() {
    val json = JSONObject(sampleGame().toJson().toString())
    val profile = json.getJSONArray("profiles").getJSONObject(0)
    profile.remove("runtime")
    profile.getJSONArray("targets").getJSONObject(0).remove("includePatterns")
    profile.getJSONArray("targets").getJSONObject(0).put("includePatterns", JSONArray().put("*.sav"))
    // 明確測試完全省略 includePatterns 時預設 **/*
    profile.getJSONArray("targets").getJSONObject(0).remove("includePatterns")

    val errors = mutableListOf<String>()
    val parsed = CatalogGame.fromJson(json, "game", errors).normalized()
    assertTrue(errors.toString(), errors.isEmpty())
    assertEquals("native", parsed.profiles.first().runtime)
    assertEquals(listOf("**/*"), parsed.profiles.first().targets.first().includePatterns)
    assertTrue(validateCatalogGame(parsed).isEmpty())

    val gameObj = parsed.toJson()
    assertFalse(gameObj.has("status"))
    val minimal = parsed.copy(engine = null, steamAppId = null, profiles = listOf(parsed.profiles.first().copy(note = null))).toJson()
    assertFalse(minimal.has("engine"))
    assertFalse(minimal.has("steamAppId"))
    assertFalse(minimal.getJSONArray("profiles").getJSONObject(0).has("note"))

    val bundle = CatalogBundle(1, 3, listOf(parsed))
    val reparsed = CatalogBundle.fromJson(bundle.toJson().toString())
    assertEquals(3L, reparsed.revision)
    assertEquals(parsed.id, reparsed.games.first().id)
  }

  private fun sampleBundleJson() = CatalogBundle(1, 1, listOf(sampleGame())).toJson()

  @Test
  fun invalidBundleValuesThrowOnLoad() {
    val wrongVersion = sampleBundleJson().apply { put("schemaVersion", 2) }
    assertThrows(IllegalArgumentException::class.java) { CatalogBundle.fromJson(wrongVersion.toString()) }

    val dupGames = sampleBundleJson().apply {
      val arr = getJSONArray("games")
      arr.put(arr.getJSONObject(0))
    }
    assertThrows(IllegalArgumentException::class.java) { CatalogBundle.fromJson(dupGames.toString()) }

    val zeroRevision = sampleBundleJson().apply { put("revision", 0) }
    assertThrows(IllegalArgumentException::class.java) { CatalogBundle.fromJson(zeroRevision.toString()) }
  }

  @Test
  fun submissionDraftValidatesTrimsAndOmitsAbsolutePathsAndStatus() {
    val draft = CatalogGameDraft(
      id = "my-winlator-game",
      name = "  My Game  ",
      aliasesText = "MG, MyGame",
      kind = "game",
      sources = listOf(
        CatalogSourceDraft(
          url = "https://example.com/docs/save",
          title = "官方說明",
          kind = "official_wiki",
          verifiedAt = "2026-12-27"
        )
      ),
      profiles = listOf(
        CatalogProfileDraft(
          platforms = listOf("windows"),
          targets = listOf(CatalogTargetDraft(key = "save", relativePath = "save", includeText = ""))
        )
      )
    )
    val built = draft.build()
    assertTrue(built.errors.joinToString("\n"), built.valid)
    assertEquals("My Game", built.game.name)
    assertEquals(listOf("**/*"), built.game.profiles.first().targets.first().includePatterns)
    assertFalse(built.game.toJson().has("status"))
    assertTrue(built.sizeBytes <= MAX_CATALOG_SUBMISSION_BYTES)

    val pendingSub = CatalogSubmission.fromJson(
      JSONObject()
        .put("id", "sub-1")
        .put("game", built.game.toJson())
        .put("status", "pending")
        .put("reviewNote", "")
        .put("catalogEntryId", JSONObject.NULL)
        .put("createdAt", "2026-12-27T00:00:00Z")
        .put("reviewedAt", JSONObject.NULL)
    )
    assertNull(pendingSub.catalogEntryId)
    assertNull(pendingSub.reviewedAt)

    val absoluteDraft = draft.copy(profiles = listOf(draft.profiles.first().copy(
      targets = listOf(CatalogTargetDraft(key = "save", relativePath = "/storage/emulated/0/Games/save"))
    )))
    assertFalse(absoluteDraft.build().valid)

    val androidDraft = draft.copy(profiles = listOf(draft.profiles.first().copy(platforms = listOf("android"))))
    assertFalse(androidDraft.build().valid)

    val prefilled = CatalogGameDraft.fromCatalogGame(sampleGame()).build()
    assertTrue(prefilled.errors.joinToString("\n"), prefilled.valid)
    assertEquals("sample-game", prefilled.game.id)
  }

  @Test
  fun plannerNeverOverwritesDuplicatesOrOverlapsAndReportsSkippedSeparately() {
    val targets = listOf(sampleTarget("save", "save"), sampleTarget("cfg", "cfg"))
    val remoteExisting = listOf(CatalogExistingTarget("t-existing", "save", true))
    val plan = planCatalogTargets(
      anchorSafPath = "GameA",
      targets = targets,
      selectedKeys = setOf("save", "cfg"),
      existingRemoteTargets = remoteExisting
    )
    val dup = plan.items.first { it.key == "save" }
    assertTrue(dup.duplicate)
    assertFalse(dup.selected)
    assertTrue(plan.duplicateItems.any { it.key == "save" })
    assertEquals(listOf("cfg"), plan.applicableItems.map { it.key })
    assertTrue(plan.canConfirm)

    // 與其他已綁定位置重疊的勾選目標會阻擋確認；取消勾選後其餘可用項目仍可確認。
    val overlapping = planCatalogTargets(
      anchorSafPath = "GameA",
      targets = targets,
      selectedKeys = setOf("save", "cfg"),
      existingBindings = listOf(CatalogExistingBinding("other-target", "GameA/save", "doc-1"))
    )
    assertFalse(overlapping.canConfirm)
    assertTrue(overlapping.items.first { it.key == "save" }.blockingIssues.isNotEmpty())

    val unselectedProblem = planCatalogTargets(
      anchorSafPath = "GameA",
      targets = targets,
      selectedKeys = setOf("cfg"),
      existingBindings = listOf(CatalogExistingBinding("other-target", "GameA/save", "doc-1"))
    )
    assertTrue(unselectedProblem.canConfirm)

    // 不可直接綁定遊戲庫根目錄（fullSafPath 為空）。
    val rootTarget = planCatalogTargets(
      anchorSafPath = "",
      targets = listOf(sampleTarget("root", "")),
      selectedKeys = setOf("root")
    )
    assertFalse(rootTarget.canConfirm)
  }

  @Test
  fun inspectionMissingMarkersWarnsWithoutBlockingButMissingPathBlocksSelection() {
    val targets = listOf(sampleTarget("save", "save"))
    val choice = CatalogGameChoice.NewGame("Same Name")
    val existingGames = listOf(CatalogExistingGame("g1", "same name"))

    val missingPath = planCatalogTargets("GameA", targets, setOf("save"))
      .withInspection(
        mapOf("save" to CatalogSafInspection("GameA/save", false, false, 0, 0L, emptyList(), false)),
        choice, existingGames
      )
    assertFalse(missingPath.canConfirm)

    val okPathMissingMarker = planCatalogTargets("GameA", targets, setOf("save"))
      .withInspection(
        mapOf("save" to CatalogSafInspection("GameA/save", true, true, 3, 1024L, listOf("Data/System.dat"), false)),
        choice, existingGames
      )
    assertTrue(okPathMissingMarker.canConfirm)
    assertTrue(okPathMissingMarker.items.first().warnings.isNotEmpty())
    // 同名既有遊戲只提示，不自動合併也不改變使用者的 NewGame 選擇。
    assertTrue(okPathMissingMarker.gameWarnings.isNotEmpty())
    assertTrue(okPathMissingMarker.gameNameError == null)

    // 選單濾掉封存的遊戲後，仍要提醒同名並說明須先解封。
    val archivedSameName = planCatalogTargets("GameA", targets, setOf("save"))
      .withInspection(emptyMap(), choice, listOf(CatalogExistingGame("g1", "same name", archived = true)))
    assertEquals(2, archivedSameName.gameWarnings.size)
    assertTrue("解封" in archivedSameName.gameWarnings.last())

    val blankName = planCatalogTargets("GameA", targets, setOf("save"))
      .withInspection(emptyMap(), CatalogGameChoice.NewGame("   "), existingGames)
    assertFalse(blankName.canConfirm)
  }

  @Test
  fun applyResultSeparatesAppliedDuplicatesFailuresAndNotRun() {
    val result = CatalogApplyResult(
      gameId = "g1", gameName = "Game", createdGame = false,
      outcomes = listOf(
        CatalogApplyOutcome.Applied("a", "t1", "Game/a"),
        CatalogApplyOutcome.DuplicateSkipped("b", "已存在"),
        CatalogApplyOutcome.Failed("c", "update_rules", "網路中斷", targetId = "t3"),
        CatalogApplyOutcome.NotRun("d", "未執行")
      )
    )
    assertEquals(1, result.applied.size)
    assertEquals(1, result.duplicates.size)
    assertEquals(1, result.failed.size)
    assertEquals(1, result.notRun.size)
    assertTrue(result.hasPartialFailure)
    assertTrue(result.requiresFirstLinkConfirmation)
    assertEquals("指定本機 SAF 位置", catalogStageLabel("bind_target"))
  }

  @Test
  fun savehubExcludeIsAppendedOnlyWhenMissingWithAsciiCaseInsensitiveMatch() {
    assertEquals(listOf(".savehub/**"), withSavehubExclude(emptyList()))
    assertEquals(listOf(".savehub/**"), withSavehubExclude(listOf(".savehub/**")))
    assertEquals(listOf("*.bak", ".savehub/**"), withSavehubExclude(listOf("*.bak")))
    // 已有不分 ASCII 大小寫的同值規則時保留原值與原順序，不重複附加。
    assertEquals(
      listOf("*.tmp", ".SAVEHUB/**", "*.bak"),
      withSavehubExclude(listOf("*.tmp", ".SAVEHUB/**", "*.bak"))
    )
    // 對齊 Rust eq_ignore_ascii_case：非 ASCII 的長 s（\u017F）不視為 ASCII s。
    assertEquals(listOf(".\u017favehub/**", ".savehub/**"), withSavehubExclude(listOf(".\u017favehub/**")))
  }

  @Test
  fun plannerAndPreviewSummaryIncludeDefaultSavehubExclude() {
    val seed = seedBundle()
    val mv = seed.games.first { it.id == "rpg-maker-mv" }
    val mvTarget = mv.profiles.first { it.base == "game_root" }.targets.first()
    assertEquals(emptyList<String>(), mvTarget.excludePatterns)

    val plan = planCatalogTargets("MyMVGame", listOf(mvTarget), setOf(mvTarget.key))
    assertEquals(listOf(".savehub/**"), plan.items.first().excludePatterns)
    assertTrue(catalogPatternSummary(mvTarget.copy(excludePatterns = plan.items.first().excludePatterns)).contains(".savehub/**"))

    val withCustom = planCatalogTargets(
      "MyGame",
      listOf(sampleTarget().copy(excludePatterns = listOf("*.tmp"))),
      setOf("save")
    )
    assertEquals(listOf("*.tmp", ".savehub/**"), withCustom.items.first().excludePatterns)
  }
}
