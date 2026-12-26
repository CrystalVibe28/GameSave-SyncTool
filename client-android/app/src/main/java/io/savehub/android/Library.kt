package io.savehub.android

import android.content.Context
import androidx.room.Dao
import androidx.room.Database
import androidx.room.Entity
import androidx.room.Insert
import androidx.room.OnConflictStrategy.REPLACE
import androidx.room.PrimaryKey
import androidx.room.Query
import androidx.room.Room
import androidx.room.RoomDatabase
import org.json.JSONArray
import org.json.JSONObject
import java.security.MessageDigest

@Entity
data class Game(
  @PrimaryKey val id: String,
  val name: String,
  val configVersion: Int,
  val conflicts: Int,
  val latestId: String?,
  val latestDevice: String?,
  val latestAt: String?,
  val fileCount: Int
)

@Entity
data class Target(
  @PrimaryKey val id: String,
  val gameId: String,
  val key: String,
  val directory: Boolean,
  val includes: String,
  val excludes: String,
  val hint: String?
)

// 伺服器只保存顯示提示，不能用它反推本機檔案的讀取權限。
@Entity
data class Binding(
  @PrimaryKey val targetId: String,
  val root: String,
  val relativePath: String,
  val documentId: String,
  val hint: String
)

@Entity
data class UploadState(
  @PrimaryKey val gameId: String,
  val base: String? = null,
  val operation: String? = null,
  val digest: String? = null
)

@Dao
interface LibraryDao {
  @Query("SELECT * FROM Game ORDER BY name COLLATE NOCASE, id")
  fun games(): List<Game>

  @Query("DELETE FROM Game")
  fun clearGames()

  @Insert(onConflict = REPLACE)
  fun saveGames(games: List<Game>)

  @Query("SELECT * FROM Target WHERE gameId = :id ORDER BY `key`")
  fun targets(id: String): List<Target>

  @Query("DELETE FROM Target WHERE gameId = :id")
  fun clearTargets(id: String)

  @Insert(onConflict = REPLACE)
  fun saveTargets(targets: List<Target>)

  @Query("""
    SELECT b.* FROM Binding b
    JOIN Target t ON t.id = b.targetId
    JOIN Game g ON g.id = t.gameId
    WHERE b.hint = t.hint
  """)
  fun bindings(): List<Binding>

  @Insert(onConflict = REPLACE)
  fun bind(binding: Binding)

  @Query("DELETE FROM Binding WHERE targetId = :id")
  fun unbind(id: String)

  @Query("SELECT * FROM UploadState WHERE gameId = :id")
  fun upload(id: String): UploadState?

  @Insert(onConflict = REPLACE)
  fun saveUpload(state: UploadState)
}

@Database(entities = [Game::class, Target::class, Binding::class, UploadState::class], version = 1, exportSchema = false)
abstract class LibraryDatabase : RoomDatabase() {
  abstract fun dao(): LibraryDao
}

fun ByteArray.hex() = joinToString("") { (it.toInt() and 255).toString(16).padStart(2, '0') }

fun String.sha256() = MessageDigest.getInstance("SHA-256").digest(toByteArray()).hex()

fun JSONArray.objects() = List(length()) { getJSONObject(it) }

private fun parseGame(data: JSONObject): Game {
  val latest = data.optJSONObject("latest")
  return Game(
    data.getString("id"), data.getString("name"), data.getInt("configVersion"), data.getInt("openConflictCount"),
    latest?.getString("id"), latest?.getString("deviceName"), latest?.getString("completedAt"),
    latest?.getInt("fileCount") ?: 0
  )
}

class Library(context: Context, val account: Account, private val api: Api) {
  private val scope = "${account.server}/${account.userId}/${account.deviceId}".sha256()
  private val db = Room.databaseBuilder(context, LibraryDatabase::class.java, "library-$scope.db").build()
  private val settings = context.getSharedPreferences("library-$scope", Context.MODE_PRIVATE)
  val dao = db.dao()
  val root: String? get() = settings.getString("root", null)

  fun close() = db.close()

  fun setRoot(uri: String) {
    check(settings.edit().putString("root", uri).commit()) { "無法保存遊戲庫位置" }
  }

  fun refreshGames() {
    val games = mutableListOf<Game>()
    var page = 1
    do {
      val data = api.json("GET", "/games?page=$page&perPage=100")
      games += data.getJSONArray("games").objects().map(::parseGame)
      page++
    } while (page <= data.getJSONObject("meta").getInt("totalPages"))
    db.runInTransaction {
      dao.clearGames()
      dao.saveGames(games)
    }
  }

  fun createGame(name: String): Game {
    val game = parseGame(api.json("POST", "/games", JSONObject().put("name", name.trim())))
    dao.saveGames(listOf(game))
    return game
  }

  fun refreshGame(id: String): Game {
    val game = parseGame(api.json("GET", "/games/$id"))
    check(game.id == id)
    val data = api.json("GET", "/games/$id/sync-targets")
    val targets = data.getJSONArray("syncTargets").objects().map { item ->
      val binding = item.getJSONArray("bindings").objects().singleOrNull {
        it.getString("deviceId") == account.deviceId
      }
      check(item.getString("gameId") == id)
      val kind = item.getString("kind")
      check(kind == "directory" || kind == "file") { "無法辨識同步目標類型" }
      Target(
        item.getString("id"), id, item.getString("key"), kind == "directory",
        item.getJSONArray("includePatterns").toString(), item.getJSONArray("excludePatterns").toString(),
        binding?.getString("localPathHint")
      )
    }
    db.runInTransaction {
      val removed = dao.targets(id).map { it.id } - targets.map { it.id }.toSet()
      removed.forEach { dao.unbind(it) }
      dao.clearTargets(id)
      dao.saveTargets(targets)
      dao.saveGames(listOf(game))
    }
    return game
  }

  fun createTarget(gameId: String, key: String, directory: Boolean) {
    require(key.matches(Regex("[a-z0-9][a-z0-9_-]{0,63}"))) { "請使用小寫英數字開頭，僅可含小寫英數字、- 和 _" }
    val body = JSONObject().put("key", key).put("kind", if (directory) "directory" else "file")
    api.json("POST", "/games/$gameId/sync-targets", body)
    refreshGame(gameId)
  }

  fun bind(target: Target, binding: Binding) {
    val path = binding.relativePath
    val bindings = dao.bindings()
    for (other in bindings) {
      if (other.targetId == target.id || other.root != binding.root) continue
      val otherPath = other.relativePath
      require(binding.documentId != other.documentId && !path.equals(otherPath, true) &&
        !path.startsWith("$otherPath/", true) && !otherPath.startsWith("$path/", true)) {
        "這個位置和其他同步目標重疊，請改選其他位置"
      }
    }
    val body = JSONObject().put("localPathHint", binding.hint)
    if (binding !in bindings) body.put("linked", false)
    api.json("PUT", "/sync-targets/${target.id}/binding", body)
    db.runInTransaction {
      dao.bind(binding)
      dao.saveTargets(listOf(target.copy(hint = binding.hint)))
    }
  }

  fun unbind(target: Target) {
    api.json("DELETE", "/sync-targets/${target.id}/binding")
    db.runInTransaction {
      dao.unbind(target.id)
      dao.saveTargets(listOf(target.copy(hint = null)))
    }
  }
}
