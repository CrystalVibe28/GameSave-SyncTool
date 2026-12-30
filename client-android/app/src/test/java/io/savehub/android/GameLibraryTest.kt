package io.savehub.android

import org.junit.Assert.assertEquals
import org.junit.Test

class GameLibraryTest {
  private val a = Game("a", "A", 1, 0, null, null, null, 0)
  private val b = a.copy(id = "b", name = "B")
  private val c = a.copy(id = "c", name = "C")
  private val now = 100_000_000L

  @Test fun filterUsesLocalPlayOrderAndOnlyWarnsOfStaleAutomaticComparisons() {
    val ready = GameActivity(bound = 1, total = 1, compared = now)
    val screen = Screen(games = listOf(a, b, c), rootAccess = RootAccess.READ_WRITE, activity = mapOf(
      a.id to ready.copy(played = 100, compared = now - 86_400_001),
      b.id to ready.copy(played = 200, compared = now - 86_400_000),
      c.id to ready.copy(bound = 0)
    ))
    val auto = BackgroundState(enabled = true)
    assertEquals(listOf(b, a), screen.filteredGames("最近遊玩", auto, now))
    assertEquals(listOf(a, c), screen.filteredGames("需要處理", auto, now))
    assertEquals(listOf(c), screen.filteredGames("需要處理", BackgroundState(), now))
    assertEquals(listOf(a, b, c), screen.copy(rootAccess = RootAccess.REVOKED).filteredGames("需要處理", auto, now))
    assertEquals(listOf(b, c), screen.filteredGames("需要處理", BackgroundState(attention = "B：等待選版"), now))
  }

  @Test fun aFreshManualComparisonSupersedesAnOldOverdueNotice() {
    val current = Screen(games = listOf(a), rootAccess = RootAccess.READ_WRITE,
      activity = mapOf(a.id to GameActivity(bound = 1, total = 1, compared = now)))
    val old = BackgroundState(enabled = true, attention = "A：超過 24 小時未成功比對")
    assertEquals(emptyList<Game>(), current.filteredGames("需要處理", old, now))
  }

  @Test fun anOldRootDoesNotCountAsABindingWhenSettingUpAnotherDevice() {
    val bound = Target("target", a.id, "slot", true, "", "", "slot")
    val other = bound.copy(id = "other")
    val current = Binding(bound.id, "current", "slot", "doc", "slot")
    val screen = Screen(root = "current", targets = listOf(bound, other),
      bindings = listOf(current, current.copy(targetId = other.id, root = "old")))
    assertEquals(listOf(other, bound), screen.setupTargets())
  }
}
