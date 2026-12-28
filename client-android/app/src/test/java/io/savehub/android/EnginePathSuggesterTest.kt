package io.savehub.android

import kotlinx.coroutines.CancellationException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/**
 * 依引擎自動建議路徑的純 JVM 回歸測試；可在完整 Android 環境以 ./gradlew :app:testDebugUnitTest 執行。
 */
class EnginePathSuggesterTest {

  private class FakeSafTree : SafDirectoryReader {
    private val dirs = LinkedHashMap<String, MutableList<SafEntry>>()
    private val failingDirs = HashSet<String>()

    init {
      dirs[""] = mutableListOf()
    }

    fun addDir(path: String) {
      val parts = path.trim('/').split('/').filter { it.isNotEmpty() }
      var current = ""
      for (part in parts) {
        val list = dirs.getOrPut(current) { mutableListOf() }
        if (list.none { it.name == part }) {
          list.add(SafEntry(name = part, directory = true))
        }
        current = joinCatalogPath(current, part)
        dirs.getOrPut(current) { mutableListOf() }
      }
    }

    fun addFile(path: String, size: Long = 128L, partial: Boolean = false, virtual: Boolean = false) {
      val clean = path.trim('/')
      val parent = clean.substringBeforeLast('/', "")
      val name = clean.substringAfterLast('/')
      if (parent.isNotEmpty()) addDir(parent)
      val list = dirs.getOrPut(parent) { mutableListOf() }
      list.removeAll { it.name == name }
      list.add(SafEntry(name = name, directory = false, size = size, partial = partial, virtual = virtual))
    }

    fun failOn(path: String) {
      failingDirs.add(path.trim('/'))
    }

    override fun list(relativePath: String): List<SafEntry> {
      val clean = relativePath.trim('/')
      if (clean in failingDirs) throw IllegalStateException("模擬供應者讀取失敗")
      return dirs[clean]?.toList() ?: throw IllegalStateException("找不到目錄：$clean")
    }
  }

  private fun seedBundle(): CatalogBundle {
    val file = File("src/main/assets/game-catalog.json")
    assertTrue("找不到內建清單種子：${file.absolutePath}", file.isFile)
    return CatalogBundle.fromJson(file.readText(Charsets.UTF_8))
  }

  @Test
  fun detectsRpgMakerMvMzAndVxAceWithEvidenceAndSavehubExclude() {
    val tree = FakeSafTree().apply {
      addFile("MyMV/www/js/rpg_core.js", 500)
      addFile("MyMV/www/save/file1.rpgsave", 1024)
      addFile("MyMV/www/save/global.rpgsave", 256)
      addFile("MyMV/www/save/.savehub/meta.json", 64)

      addFile("MyMZ/js/rmmz_core.js", 500)
      addFile("MyMZ/save/file1.rmmzsave", 2048)
      addFile("MyMZ/save/file1.rmmzsave_", 2048)

      addFile("MyVXAce/Data/System.rvdata2", 400)
      addFile("MyVXAce/Save01.rvdata2", 512)
      addFile("MyVXAce/Audio/bgm.ogg", 9000)
    }

    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)

    assertEquals(3, report.suggestions.size)
    assertTrue(report.unmatchedFolders.isEmpty())

    val mv = report.suggestions.first { it.game.id == "rpg-maker-mv" }
    assertEquals(SuggestionConfidence.HIGH, mv.confidence)
    assertEquals("MyMV", mv.suggestedGameName)
    assertEquals("MyMV", mv.anchorSafPath)
    assertEquals(listOf("www/js/rpg_core.js"), mv.matchedMarkers)
    assertFalse(mv.isAmbiguous)
    val mvTarget = mv.targets.single()
    assertEquals("MyMV/www/save", mvTarget.fullSafPath)
    assertEquals(2, mvTarget.matchedFiles)
    assertEquals(listOf(".savehub/**"), mvTarget.excludePatterns)
    assertTrue(mvTarget.bindableNow)

    val mz = report.suggestions.first { it.game.id == "rpg-maker-mz" }
    assertEquals(SuggestionConfidence.HIGH, mz.confidence)
    assertEquals("MyMZ/save", mz.targets.single().fullSafPath)
    assertEquals(1, mz.targets.single().matchedFiles)
    assertTrue(mz.evidence.any { "js/rmmz_core.js" in it })

    val vx = report.suggestions.first { it.game.id == "rpg-maker-vx-ace" }
    assertEquals(SuggestionConfidence.HIGH, vx.confidence)
    assertEquals("MyVXAce", vx.targets.single().fullSafPath)
    assertEquals("", vx.targets.single().resolvedRelativePath)
    assertEquals(1, vx.targets.single().matchedFiles)
    assertEquals(512L, vx.targets.single().matchedBytes)
  }

  @Test
  fun detectsMtoolGamesLayoutAndPreservesActualCasingOverrides() {
    val tree = FakeSafTree().apply {
      addFile("Games/FantasyQuest/WWW/js/rpg_core.js", 300)
      addFile("Games/FantasyQuest/WWW/Save/file1.rpgsave", 777)
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.CACHE, 2L)

    val mv = report.suggestions.single()
    assertEquals("rpg-maker-mv", mv.game.id)
    assertEquals(SuggestionLayoutKind.MTOOL_LIBRARY, mv.layoutKind)
    assertEquals("Games/FantasyQuest", mv.anchorSafPath)
    assertEquals("FantasyQuest", mv.suggestedGameName)
    assertEquals("Games/FantasyQuest/WWW/Save", mv.targets.single().fullSafPath)
    assertEquals(mapOf("save" to "WWW/Save"), mv.relativePathOverrides)
    assertTrue(mv.targets.single().bindableNow)
  }

  @Test
  fun detectsMarkerWithoutSaveDirYetAndDoesNotFabricateBindablePath() {
    val tree = FakeSafTree().apply {
      addFile("FreshMV/www/js/rpg_core.js", 300)
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)

    val mv = report.suggestions.single()
    assertEquals(SuggestionConfidence.MEDIUM, mv.confidence)
    assertEquals(listOf("www/js/rpg_core.js"), mv.matchedMarkers)
    assertFalse(mv.targets.single().exists)
    assertFalse(mv.targets.single().bindableNow)
    assertFalse(mv.hasBindableTarget)
    assertTrue(mv.warnings.any { "尚未找到預設存檔目錄" in it })
  }

  @Test
  fun detectsPatternOnlySaveClueAsLowConfidenceWithAmbiguity() {
    val tree = FakeSafTree().apply {
      addFile("ModdedMV/www/save/file1.rpgsave", 512)
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)

    val mv = report.suggestions.single()
    assertEquals("rpg-maker-mv", mv.game.id)
    assertEquals(SuggestionConfidence.LOW, mv.confidence)
    assertEquals(listOf("www/js/rpg_core.js"), mv.missingMarkers)
    assertTrue(mv.isAmbiguous)
    assertTrue(mv.ambiguities.any { "缺少" in it })
  }

  @Test
  fun detectsWinlatorSharedWindowsBaseLayoutsOnlyWhenPresentInSaf() {
    val tree = FakeSafTree().apply {
      addFile("drive_c/users/xuser/Documents/My Games/Terraria/Players/Hero.plr", 1024)
      addFile("drive_c/users/xuser/Documents/My Games/Terraria/Worlds/World1.wld", 4096)
      addFile("Documents/The Witcher 3/gamesaves/AutoSave.sav", 2048)
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)

    val ids = report.suggestions.map { it.game.id }.toSet()
    assertEquals(setOf("terraria", "the-witcher-3"), ids)
    assertFalse("未存在於已授權目錄的遊戲絕不可虛構路徑", "cyberpunk-2077" in ids)
    assertFalse("未存在於已授權目錄的遊戲絕不可虛構路徑", "factorio" in ids)

    val terraria = report.suggestions.first { it.game.id == "terraria" }
    assertEquals(SuggestionLayoutKind.WINLATOR_SHARED_WINDOWS_BASE, terraria.layoutKind)
    assertEquals(SuggestionConfidence.MEDIUM, terraria.confidence)
    assertEquals("drive_c/users/xuser/Documents/My Games/Terraria", terraria.anchorSafPath)
    assertEquals(2, terraria.targets.count { it.bindableNow })
    assertTrue(terraria.warnings.any { "Winlator" in it })
  }

  @Test
  fun flagsAmbiguitiesForMultiEngineSameDirDuplicateFoldersAndCaseCollision() {
    val tree = FakeSafTree().apply {
      // 1. 同一資料夾同時含 MV 與 MZ 標記
      addFile("HybridGame/www/js/rpg_core.js", 100)
      addFile("HybridGame/www/save/file1.rpgsave", 100)
      addFile("HybridGame/js/rmmz_core.js", 100)
      addFile("HybridGame/save/file1.rmmzsave", 100)

      // 2. 遊戲庫內有兩個同名遊戲資料夾
      addFile("Games/SameName/www/js/rpg_core.js", 100)
      addFile("Games/SameName/www/save/file1.rpgsave", 100)
      addFile("Winlator/SameName/www/js/rpg_core.js", 100)
      addFile("Winlator/SameName/www/save/file1.rpgsave", 100)

      // 3. 目標資料夾大小寫衝突（save 與 Save 同時存在）
      addFile("CaseClash/www/js/rpg_core.js", 100)
      addFile("CaseClash/www/save/file1.rpgsave", 100)
      addFile("CaseClash/www/Save/file2.rpgsave", 100)
    }

    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)

    val hybrids = report.suggestions.filter { it.anchorSafPath == "HybridGame" }
    assertEquals(2, hybrids.size)
    assertTrue(hybrids.all { it.isAmbiguous && it.ambiguities.any { a -> "同時符合其他規則" in a } })

    val duplicates = report.suggestions.filter { it.suggestedGameName == "SameName" }
    assertEquals(2, duplicates.size)
    assertTrue(duplicates.all { it.isAmbiguous && it.ambiguities.any { a -> "同名資料夾" in a } })

    val clash = report.suggestions.single { it.anchorSafPath == "CaseClash" }
    assertTrue(clash.isAmbiguous)
    assertTrue(clash.ambiguities.any { "大小寫" in it })
    assertFalse(clash.targets.single().exists)
    assertFalse(clash.targets.single().bindableNow)
  }

  @Test
  fun blocksRootBindingForVxAceAtAuthorizedRootAndReportsUnmatchedFolders() {
    val rootVxTree = FakeSafTree().apply {
      addFile("Data/System.rvdata2", 200)
      addFile("Save01.rvdata2", 300)
    }
    val bundle = seedBundle()
    val rootReport = suggestEnginePaths(rootVxTree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)
    val vx = rootReport.suggestions.single { it.game.id == "rpg-maker-vx-ace" }
    assertEquals("", vx.anchorSafPath)
    assertEquals("", vx.targets.single().fullSafPath)
    assertFalse(vx.targets.single().bindableNow)
    assertTrue(vx.warnings.any { "禁止直接綁定整個遊戲庫" in it })

    val unknownTree = FakeSafTree().apply {
      addFile("UnknownUnityGame/UnityPlayer.dll", 1000)
      addFile("CustomGame/readme.txt", 100)
    }
    val unknownReport = suggestEnginePaths(
      unknownTree,
      bundle.games,
      CatalogOrigin.BUILTIN,
      bundle.revision,
      existingBindings = listOf(CatalogExistingBinding("t-1", "CustomGame/saves", "doc-1"))
    )
    assertTrue("未收錄引擎不應猜測路徑", unknownReport.suggestions.isEmpty())
    assertEquals(listOf("CustomGame", "UnknownUnityGame"), unknownReport.unmatchedFolders.map { it.relativePath })
    assertTrue(unknownReport.unmatchedFolders.first { it.name == "CustomGame" }.alreadyBound)
    assertFalse(unknownReport.unmatchedFolders.first { it.name == "UnknownUnityGame" }.alreadyBound)
  }

  @Test
  fun marksExistingBindingOverlapsSkipsSpecialEntriesAndSurfacesReadErrors() {
    val tree = FakeSafTree().apply {
      addFile("MyMV/www/js/rpg_core.js", 200)
      addFile("MyMV/www/save/file1.rpgsave", 300)
      addFile("MyMV/www/save/cloud.rpgsave", 300, virtual = true)
      addFile("MyMV/www/save/downloading.rpgsave", 300, partial = true)
      addDir("BrokenFolder")
      failOn("BrokenFolder")
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(
      tree,
      bundle.games,
      CatalogOrigin.BUILTIN,
      bundle.revision,
      existingBindings = listOf(CatalogExistingBinding("t-1", "MyMV/www/save", "doc-1"))
    )
    val mv = report.suggestions.single()
    assertEquals(1, mv.targets.single().matchedFiles)
    assertEquals(listOf("MyMV/www/save"), mv.targets.single().overlappingBindings)
    assertFalse(mv.targets.single().bindableNow)
    assertTrue(report.warnings.any { "虛擬" in it || "未完整" in it })
    assertTrue(report.warnings.any { "BrokenFolder" in it })
  }

  @Test
  fun ranksTargetPathCandidatesForBrowserAndPreservesPatternWarning() {
    val tree = FakeSafTree().apply {
      addFile("AlphaQuest/www/js/rpg_core.js", 100)
      addFile("AlphaQuest/www/save/file1.rpgsave", 200)
      addFile("BetaQuest/www/js/rpg_core.js", 100)
      addFile("BetaQuest/www/save/file1.rpgsave", 200)
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)
    val target = Target(
      id = "t-beta",
      gameId = "g-beta",
      key = "save",
      directory = true,
      includes = """["**/*"]""",
      excludes = """[".savehub/**"]""",
      hint = null
    )
    val bindings = listOf(
      Binding("t-other", "content://root", "AlphaQuest/www/save", "doc-a", "SAF/AlphaQuest/www/save"),
      Binding("t-beta", "content://root", "BetaQuest/www/save", "doc-b", "SAF/BetaQuest/www/save")
    )
    val ranked = rankSuggestionsForTarget(report, "BetaQuest", target, bindings, "content://root")
    assertEquals(2, ranked.size)
    assertEquals("BetaQuest/www/save", ranked.first().fullSafPath)
    assertTrue(ranked.first().currentBindingMatch)
    assertTrue(ranked.first().bindableNow)
    assertNotNull(ranked.first().patternNote)
    assertTrue(ranked.first().patternNote!!.contains("*.rpgsave"))
    assertFalse("已由其他目標綁定的候選不可直接綁定", ranked[1].bindableNow)
    assertEquals(listOf("AlphaQuest/www/save"), ranked[1].overlappingOtherBindings)

    // 若目標是單一檔案，不回傳資料夾候選。
    val fileTarget = target.copy(id = "t-file", directory = false)
    assertTrue(rankSuggestionsForTarget(report, "BetaQuest", fileTarget, emptyList(), "content://root").isEmpty())
  }

  @Test
  fun customNasApprovedGameRootRuleWorksWithoutCodeChanges() {
    val customGame = CatalogGame(
      id = "custom-rpg-engine",
      name = "Custom RPG Engine",
      aliases = listOf("CRE"),
      engine = "Custom RPG Engine",
      kind = "engine",
      steamAppId = null,
      sources = listOf(CatalogSource("https://example.com/docs", "官方文件", "official_wiki", "2026-12-28")),
      profiles = listOf(
        CatalogProfile(
          id = "local-game-dir",
          platforms = listOf("windows"),
          runtime = "native",
          base = "game_root",
          anchorPath = "",
          markers = listOf("engine/core.dat"),
          installDirNames = emptyList(),
          targets = listOf(
            CatalogTarget("save", "directory", "userdata/saves", listOf("*.csav"), emptyList())
          ),
          note = null
        )
      )
    )
    val tree = FakeSafTree().apply {
      addFile("MTool/Games/StarTale/engine/core.dat", 64)
      addFile("MTool/Games/StarTale/userdata/saves/slot1.csav", 512)
    }

    val report = suggestEnginePaths(tree, listOf(customGame), CatalogOrigin.NAS_APPROVED, 9L)
    val hit = report.suggestions.single()
    assertEquals("custom-rpg-engine", hit.game.id)
    assertEquals(SuggestionConfidence.HIGH, hit.confidence)
    assertEquals(SuggestionLayoutKind.MTOOL_LIBRARY, hit.layoutKind)
    assertEquals("StarTale", hit.suggestedGameName)
    assertEquals("MTool/Games/StarTale/userdata/saves", hit.targets.single().fullSafPath)
    assertEquals(1, hit.targets.single().matchedFiles)
    assertNull(report.warnings.firstOrNull())
  }

  @Test
  fun detectsGameRootEnginesInsideAuthorizedWinlatorDriveCAndUsers() {
    val tree = FakeSafTree().apply {
      addFile("Winlator/drive_c/Games/MyMV/www/js/rpg_core.js", 200)
      addFile("Winlator/drive_c/Games/MyMV/www/save/file1.rpgsave", 512)

      addFile("Winlator/drive_c/users/xuser/Games/MyMZ/js/rmmz_core.js", 200)
      addFile("Winlator/drive_c/users/xuser/Games/MyMZ/save/file1.rmmzsave", 512)

      addFile("Winlator/drive_c/Program Files (x86)/MyVXAce/Data/System.rvdata2", 200)
      addFile("Winlator/drive_c/Program Files (x86)/MyVXAce/Save01.rvdata2", 512)

      addFile("Winlator/drive_c/users/xuser/Documents/My Games/Terraria/Players/Hero.plr", 1024)
      addFile("Winlator/drive_c/windows/system32/kernel32.dll", 1024)
      addFile("Winlator/drive_c/Games/UnknownWinGame/game.exe", 2048)
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)

    val mv = report.suggestions.single { it.game.id == "rpg-maker-mv" }
    assertEquals(SuggestionLayoutKind.WINLATOR_GAME_ROOT, mv.layoutKind)
    assertEquals("Winlator/drive_c/Games/MyMV/www/save", mv.targets.single().fullSafPath)
    assertEquals(SuggestionConfidence.HIGH, mv.confidence)

    val mz = report.suggestions.single { it.game.id == "rpg-maker-mz" }
    assertEquals(SuggestionLayoutKind.WINLATOR_GAME_ROOT, mz.layoutKind)
    assertEquals("Winlator/drive_c/users/xuser/Games/MyMZ/save", mz.targets.single().fullSafPath)

    val vx = report.suggestions.single { it.game.id == "rpg-maker-vx-ace" }
    assertEquals(SuggestionLayoutKind.WINLATOR_GAME_ROOT, vx.layoutKind)
    assertEquals("Winlator/drive_c/Program Files (x86)/MyVXAce", vx.targets.single().fullSafPath)

    val terraria = report.suggestions.single { it.game.id == "terraria" }
    assertEquals(SuggestionLayoutKind.WINLATOR_SHARED_WINDOWS_BASE, terraria.layoutKind)
    assertEquals("Winlator/drive_c/users/xuser/Documents/My Games/Terraria/Players", terraria.targets.first { it.key == "players" }.fullSafPath)

    assertTrue(report.unmatchedFolders.any { it.relativePath == "Winlator/drive_c/Games/UnknownWinGame" })
    assertFalse(report.unmatchedFolders.any { "windows" in it.relativePath.lowercase() })
  }

  @Test
  fun suggestEnginePathsStopsPromptlyWhenCancelled() {
    val tree = FakeSafTree().apply {
      addFile("MyMV/www/js/rpg_core.js", 100)
      addFile("MyMV/www/save/file1.rpgsave", 100)
    }
    val bundle = seedBundle()
    assertThrows(CancellationException::class.java) {
      suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision, isCancelled = { true })
    }
  }

  @Test
  fun blocksGameRootVxAceBindingWhenTargetFilterMismatchesAndUnblocksWhenMatched() {
    val tree = FakeSafTree().apply {
      addFile("MyVXAce/Data/System.rvdata2", 200)
      addFile("MyVXAce/Save01.rvdata2", 512)
      addFile("MyMV/www/js/rpg_core.js", 200)
      addFile("MyMV/www/save/file1.rpgsave", 512)
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)

    // 1. 預設 **/* 不可直接綁定 VX Ace 遊戲根目錄（含「前往檢視資料夾 → 使用此資料夾」路徑防護）
    val defaultTarget = Target("t-1", "g-1", "save", true, """["**/*"]""", """[".savehub/**"]""", null)
    val rankedDefault = rankSuggestionsForTarget(report, "MyVXAce", defaultTarget, emptyList(), "content://root")
    val vxDefault = rankedDefault.first { it.fullSafPath == "MyVXAce" }
    assertTrue(vxDefault.isGameRootTarget)
    assertTrue(vxDefault.requiresFilterAdjustmentBeforeBind)
    assertFalse(vxDefault.bindableNow)
    assertNotNull(vxDefault.filterBlockReason)
    assertTrue(vxDefault.filterBlockReason!!.contains("Save*.rvdata2"))
    assertEquals(vxDefault.id, blockedGameRootCandidateForPath(rankedDefault, "MyVXAce")?.id)
    // 非遊戲根的子目錄（MV www/save）不應誤擋，仍可正常確認綁定
    val mvDefault = rankedDefault.first { it.fullSafPath == "MyMV/www/save" }
    assertFalse(mvDefault.isGameRootTarget)
    assertFalse(mvDefault.requiresFilterAdjustmentBeforeBind)
    assertTrue(mvDefault.bindableNow)
    assertNull(blockedGameRootCandidateForPath(rankedDefault, "MyMV/www/save"))

    // 2. 空陣列（代表全部檔案）與其他不相符 glob 同樣須阻擋
    val emptyIncludeTarget = defaultTarget.copy(includes = "[]")
    val vxEmpty = rankSuggestionsForTarget(report, "MyVXAce", emptyIncludeTarget, emptyList(), "content://root")
      .first { it.fullSafPath == "MyVXAce" }
    assertTrue(vxEmpty.requiresFilterAdjustmentBeforeBind)
    assertFalse(vxEmpty.bindableNow)

    val wrongGlobTarget = defaultTarget.copy(includes = """["*.sav"]""")
    val vxWrong = rankSuggestionsForTarget(report, "MyVXAce", wrongGlobTarget, emptyList(), "content://root")
      .first { it.fullSafPath == "MyVXAce" }
    assertTrue(vxWrong.requiresFilterAdjustmentBeforeBind)
    assertFalse(vxWrong.bindableNow)

    // 3. 使用者自行改好包含規則（不分大小寫）後即解除阻擋，可正常確認綁定
    val matchedTarget = defaultTarget.copy(includes = """["save*.rvdata2"]""")
    val rankedMatched = rankSuggestionsForTarget(report, "MyVXAce", matchedTarget, emptyList(), "content://root")
    val vxMatched = rankedMatched.first { it.fullSafPath == "MyVXAce" }
    assertFalse(vxMatched.requiresFilterAdjustmentBeforeBind)
    assertNull(vxMatched.filterBlockReason)
    assertTrue(vxMatched.bindableNow)
    assertNull(blockedGameRootCandidateForPath(rankedMatched, "MyVXAce"))
  }

  @Test
  fun detectsGamesAndDocumentsWhenAuthorizedRootItselfIsMappedDriveC() {
    val tree = FakeSafTree().apply {
      addFile("windows/system32/kernel32.dll", 1024)
      addFile("Program Files (x86)/MyVXAce/Data/System.rvdata2", 200)
      addFile("Program Files (x86)/MyVXAce/Save01.rvdata2", 512)
      addFile("Games/MyMV/www/js/rpg_core.js", 200)
      addFile("Games/MyMV/www/save/file1.rpgsave", 512)
      addFile("users/xuser/Games/MyMZ/js/rmmz_core.js", 200)
      addFile("users/xuser/Games/MyMZ/save/file1.rmmzsave", 512)
      addFile("users/xuser/Documents/My Games/Terraria/Players/Hero.plr", 1024)
      addFile("users/xuser/Documents/The Witcher 3/gamesaves/AutoSave.sav", 2048)
      addFile("users/xuser/Games/UnknownUserGame/game.exe", 2048)
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)

    assertEquals(5, report.suggestions.size)
    assertEquals(5, report.suggestions.map { it.id }.toSet().size)

    val mv = report.suggestions.single { it.game.id == "rpg-maker-mv" }
    assertEquals(SuggestionLayoutKind.WINLATOR_GAME_ROOT, mv.layoutKind)
    assertEquals("Games/MyMV/www/save", mv.targets.single().fullSafPath)

    val mz = report.suggestions.single { it.game.id == "rpg-maker-mz" }
    assertEquals(SuggestionLayoutKind.WINLATOR_GAME_ROOT, mz.layoutKind)
    assertEquals("users/xuser/Games/MyMZ/save", mz.targets.single().fullSafPath)

    val vx = report.suggestions.single { it.game.id == "rpg-maker-vx-ace" }
    assertEquals(SuggestionLayoutKind.WINLATOR_GAME_ROOT, vx.layoutKind)
    assertEquals("Program Files (x86)/MyVXAce", vx.targets.single().fullSafPath)

    val terraria = report.suggestions.single { it.game.id == "terraria" }
    assertEquals(SuggestionLayoutKind.WINLATOR_SHARED_WINDOWS_BASE, terraria.layoutKind)
    assertEquals(
      "users/xuser/Documents/My Games/Terraria/Players",
      terraria.targets.first { it.key == "players" }.fullSafPath
    )

    val witcher = report.suggestions.single { it.game.id == "the-witcher-3" }
    assertEquals(SuggestionLayoutKind.WINLATOR_SHARED_WINDOWS_BASE, witcher.layoutKind)
    assertEquals("users/xuser/Documents/The Witcher 3/gamesaves", witcher.targets.single().fullSafPath)

    assertTrue(report.unmatchedFolders.any { it.relativePath == "users/xuser/Games/UnknownUserGame" })
    assertFalse(report.unmatchedFolders.any { "windows" in it.relativePath.lowercase() })

    // 直接授權 drive_c 下的 VX Ace 遊戲根目錄同樣受預設 **/* 防誤綁保護
    val defaultTarget = Target("t-1", "g-1", "save", true, """["**/*"]""", """[".savehub/**"]""", null)
    val ranked = rankSuggestionsForTarget(report, "MyVXAce", defaultTarget, emptyList(), "content://root")
    val vxCand = ranked.first { it.fullSafPath == "Program Files (x86)/MyVXAce" }
    assertTrue(vxCand.requiresFilterAdjustmentBeforeBind)
    assertFalse(vxCand.bindableNow)
    assertEquals(vxCand.id, blockedGameRootCandidateForPath(ranked, "Program Files (x86)/MyVXAce")?.id)
  }

  @Test
  fun detectsMinimalMappedDriveCRootWithUsersProfileMarkers() {
    val tree = FakeSafTree().apply {
      addFile("users/xuser/Games/MyMV/www/js/rpg_core.js", 200)
      addFile("users/xuser/Games/MyMV/www/save/file1.rpgsave", 512)
      addFile("users/xuser/Documents/The Witcher 3/gamesaves/AutoSave.sav", 2048)
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)

    assertEquals(setOf("rpg-maker-mv", "the-witcher-3"), report.suggestions.map { it.game.id }.toSet())
    assertEquals("users/xuser/Games/MyMV/www/save", report.suggestions.single { it.game.id == "rpg-maker-mv" }.targets.single().fullSafPath)
    assertEquals("users/xuser/Documents/The Witcher 3/gamesaves", report.suggestions.single { it.game.id == "the-witcher-3" }.targets.single().fullSafPath)
  }

  @Test
  fun detectsMappedDriveCRootWithoutUsersWhenWindowsAndProgramFilesPresent() {
    val tree = FakeSafTree().apply {
      addFile("windows/system32/kernel32.dll", 1024)
      addFile("Program Files/MyMV/www/js/rpg_core.js", 200)
      addFile("Program Files/MyMV/www/save/file1.rpgsave", 512)
      addFile("Program Files/MyVXAce/Data/System.rvdata2", 200)
      addFile("Program Files/MyVXAce/Save01.rvdata2", 512)
      addFile("Program Files/UnknownWinGame/game.exe", 2048)
    }
    val bundle = seedBundle()
    val report = suggestEnginePaths(tree, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)

    assertEquals(2, report.suggestions.size)

    val mv = report.suggestions.single { it.game.id == "rpg-maker-mv" }
    assertEquals(SuggestionLayoutKind.WINLATOR_GAME_ROOT, mv.layoutKind)
    assertEquals(SuggestionConfidence.HIGH, mv.confidence)
    assertEquals("Program Files/MyMV/www/save", mv.targets.single().fullSafPath)

    val vx = report.suggestions.single { it.game.id == "rpg-maker-vx-ace" }
    assertEquals(SuggestionLayoutKind.WINLATOR_GAME_ROOT, vx.layoutKind)
    assertEquals("Program Files/MyVXAce", vx.targets.single().fullSafPath)

    assertTrue(report.unmatchedFolders.any { it.relativePath == "Program Files/UnknownWinGame" })
    assertFalse(report.unmatchedFolders.any { "windows" in it.relativePath.lowercase() })

    val defaultTarget = Target("t-1", "g-1", "save", true, """["**/*"]""", """[".savehub/**"]""", null)
    val ranked = rankSuggestionsForTarget(report, "MyVXAce", defaultTarget, emptyList(), "content://root")
    val vxCand = ranked.first { it.fullSafPath == "Program Files/MyVXAce" }
    assertTrue(vxCand.requiresFilterAdjustmentBeforeBind)
    assertFalse(vxCand.bindableNow)
    assertEquals(vxCand.id, blockedGameRootCandidateForPath(ranked, "Program Files/MyVXAce")?.id)
  }

  @Test
  fun doesNotTreatOrdinarySafRootAsDriveCEvenWithUsersSubdir() {
    val bundle = seedBundle()

    // 僅有非 Wine 的 users 子目錄（無 Windows 核心目錄或使用者設定檔結構），不可誤判為 drive_c
    val withUsersOnly = FakeSafTree().apply {
      addFile("MyMV/www/js/rpg_core.js", 200)
      addFile("MyMV/www/save/file1.rpgsave", 512)
      addFile("users/alice/notes/readme.txt", 64)
    }
    val reportUsers = suggestEnginePaths(withUsersOnly, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)
    val mv1 = reportUsers.suggestions.single()
    assertEquals("rpg-maker-mv", mv1.game.id)
    assertEquals(SuggestionLayoutKind.GAME_ROOT, mv1.layoutKind)
    assertEquals("MyMV/www/save", mv1.targets.single().fullSafPath)

    // 僅有名為 windows 的一般資料夾（無 users 或 Program Files），亦不可誤判為 drive_c
    val withWindowsOnly = FakeSafTree().apply {
      addFile("MyMV/www/js/rpg_core.js", 200)
      addFile("MyMV/www/save/file1.rpgsave", 512)
      addFile("windows/custom_note.txt", 64)
    }
    val reportWin = suggestEnginePaths(withWindowsOnly, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)
    val mv2 = reportWin.suggestions.single()
    assertEquals(SuggestionLayoutKind.GAME_ROOT, mv2.layoutKind)
    assertEquals("MyMV/www/save", mv2.targets.single().fullSafPath)

    // 僅有 Program Files（無 windows 或 users），亦不可誤判為 drive_c
    val withProgramFilesOnly = FakeSafTree().apply {
      addFile("MyMV/www/js/rpg_core.js", 200)
      addFile("MyMV/www/save/file1.rpgsave", 512)
      addFile("Program Files/readme.txt", 64)
    }
    val reportPf = suggestEnginePaths(withProgramFilesOnly, bundle.games, CatalogOrigin.BUILTIN, bundle.revision)
    val mv3 = reportPf.suggestions.single()
    assertEquals(SuggestionLayoutKind.GAME_ROOT, mv3.layoutKind)
    assertEquals("MyMV/www/save", mv3.targets.single().fullSafPath)
  }
}
