package io.savehub.android

import org.junit.Assert.assertEquals
import org.junit.Test

class AlignDirectoriesTest {
  @Test
  fun directoriesFollowTheFirstSpelling() {
    assertEquals(
      listOf("Save/a", "Save/Sub/X.tmp", "Save/Sub/y.tmp", "b", "."),
      alignDirectories(listOf("Save/a", "save/Sub/X.tmp", "SAVE/sub/y.tmp", "b", "."))
    )
  }
}
