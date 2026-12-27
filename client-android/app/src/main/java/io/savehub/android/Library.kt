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
import androidx.room.migration.Migration
import androidx.sqlite.db.SupportSQLiteDatabase
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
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
  val digest: String? = null,
  val linkingIds: String? = null,
  val pendingSnapshot: String? = null,
  val pendingCreateDigest: String? = null,
  val pendingPublishSource: String? = null,
  val pendingPublishExpected: String? = null
)

@Entity
data class Backup(
  @PrimaryKey val id: String,
  val gameId: String,
  val created: Long,
  val files: Int,
  val digest: String
)

@Entity
data class RestoreJob(
  @PrimaryKey val slot: Int = 1,
  val gameId: String,
  val backupId: String,
  val root: String,
  val digest: String,
  val started: Int = 0,
  val writing: Int = 0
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

  @Query("SELECT * FROM RestoreJob WHERE slot = 1")
  fun pending(): RestoreJob?

  @Insert
  fun begin(job: RestoreJob)

  @Query("UPDATE RestoreJob SET started = :count, writing = :writing WHERE backupId = :id")
  fun progress(id: String, count: Int, writing: Int): Int

  @Query("DELETE FROM RestoreJob WHERE backupId = :id")
  fun end(id: String): Int

  @Insert
  fun saveBackup(backup: Backup)

  @Query("SELECT * FROM Backup WHERE gameId = :gameId ORDER BY created DESC, id DESC")
  fun backups(gameId: String): List<Backup>

  @Query("DELETE FROM Backup WHERE id = :id")
  fun forgetBackup(id: String)
}

private val restoreMigration = object : Migration(1, 2) {
  override fun migrate(db: SupportSQLiteDatabase) {
    db.execSQL("""
      CREATE TABLE Backup (id TEXT NOT NULL PRIMARY KEY, gameId TEXT NOT NULL,
        created INTEGER NOT NULL, files INTEGER NOT NULL, digest TEXT NOT NULL)
    """)
    db.execSQL("""
      CREATE TABLE RestoreJob (slot INTEGER NOT NULL PRIMARY KEY, gameId TEXT NOT NULL,
        backupId TEXT NOT NULL, root TEXT NOT NULL, digest TEXT NOT NULL, started INTEGER NOT NULL,
        writing INTEGER NOT NULL)
    """)
  }
}

private val linkMigration = object : Migration(2, 3) {
  override fun migrate(db: SupportSQLiteDatabase) {
    db.execSQL("ALTER TABLE UploadState ADD COLUMN linkingIds TEXT")
  }
}

private val pendingOperationsMigration = object : Migration(3, 4) {
  override fun migrate(db: SupportSQLiteDatabase) {
    db.execSQL("ALTER TABLE UploadState ADD COLUMN pendingSnapshot TEXT")
    db.execSQL("ALTER TABLE UploadState ADD COLUMN pendingCreateDigest TEXT")
    db.execSQL("ALTER TABLE UploadState ADD COLUMN pendingPublishSource TEXT")
    db.execSQL("ALTER TABLE UploadState ADD COLUMN pendingPublishExpected TEXT")
  }
}

@Database(
  entities = [Game::class, Target::class, Binding::class, UploadState::class, Backup::class, RestoreJob::class],
  version = 4, exportSchema = false
)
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

enum class HistoryFilter(val wire: String, val label: String) {
  COMPLETED("completed", "已完成"),
  CONFLICTED("conflicted", "衝突保留"),
  TRASHED("trashed", "待清理")
}

data class SyncConfig(val game: Game, val unlinked: Set<String>)

class Library(context: Context, val account: Account, private val api: Api) {
  private val scope = "${account.server}/${account.userId}/${account.deviceId}".sha256()
  private val db = Room.databaseBuilder(context, LibraryDatabase::class.java, "library-$scope.db")
    .addMigrations(restoreMigration, linkMigration, pendingOperationsMigration).build()
  private val storage = File(context.noBackupFilesDir, scope)
  private val settings = context.getSharedPreferences("library-$scope", Context.MODE_PRIVATE)
  val dao = db.dao()
  val root: String? get() = settings.getString("root", null)

  fun close() = db.close()

  fun gameDirectory(gameId: String) = File(storage, gameId.sha256())

  // 同一筆交易提交版本與備份索引。若當機後 journal 還在，就一定要復原。
  fun finishRestore(gameId: String, latest: String?, backup: Backup?) {
    db.runInTransaction {
      if (backup != null) {
        check(dao.end(backup.id) == 1)
        dao.saveBackup(backup)
      }
      if (latest != null) {
        val existing = dao.upload(gameId)
        dao.saveUpload(UploadState(
          gameId = gameId,
          base = latest,
          pendingPublishSource = existing?.pendingPublishSource,
          pendingPublishExpected = existing?.pendingPublishExpected
        ))
        clearPendingCreateFile(gameId)
      }
    }
  }

  private fun pendingCreateFile(gameId: String) = File(gameDirectory(gameId), "pending-create.json")

  fun savePendingCreate(gameId: String, payload: String): String {
    val dir = gameDirectory(gameId)
    check(dir.isDirectory || dir.mkdirs()) { "無法建立暫存目錄" }
    val temp = File(dir, "pending-create.json.tmp")
    temp.outputStream().use {
      it.write(payload.toByteArray())
      it.fd.sync()
    }
    check(temp.renameTo(pendingCreateFile(gameId))) { "無法保存待確認上傳請求" }
    return payload.sha256()
  }

  fun clearPendingCreateFile(gameId: String) {
    pendingCreateFile(gameId).delete()
    File(gameDirectory(gameId), "pending-create.json.tmp").delete()
  }

  private fun loadPendingCreate(gameId: String, expectedDigest: String): JSONObject {
    val file = pendingCreateFile(gameId)
    check(file.isFile) { "遺失待確認上傳請求，請先確認遠端版本與衝突清單" }
    val text = file.readText()
    check(text.sha256() == expectedDigest) { "待確認上傳請求已損毀，請先確認遠端版本與衝突清單" }
    return JSONObject(text)
  }

  internal fun isTerminalClientError(e: ApiError) =
    e.status in 400..499 && e.status !in setOf(401, 408, 429)

  // 建立快照或 complete 若回應遺失，在下次比對或下載前以原請求／原 ID 協調伺服器最終狀態，避免自我衝突或覆寫後續更新。
  fun reconcilePendingUpload(gameId: String) {
    reconcilePendingCreate(gameId)
    reconcilePendingSnapshot(gameId)
  }

  private fun reconcilePendingCreate(gameId: String) {
    val state = dao.upload(gameId) ?: return
    val createDigest = state.pendingCreateDigest ?: return
    val body = loadPendingCreate(gameId, createDigest)
    val created = try {
      api.json("POST", "/games/$gameId/snapshots", body)
    } catch (e: ApiError) {
      if (!isTerminalClientError(e)) throw e
      // 若原請求已生效（含無變更上傳），伺服器會優先依 operationId 回傳原結果；確定性 4xx 表示原請求未生效。
      if (e.status == 404) api.json("GET", "/games/$gameId")
      clearPendingCreateFile(gameId)
      dao.saveUpload(UploadState(
        gameId = gameId,
        base = state.base,
        linkingIds = state.linkingIds,
        pendingPublishSource = state.pendingPublishSource,
        pendingPublishExpected = state.pendingPublishExpected
      ))
      return
    }
    val snapshot = created.getString("snapshotId")
    clearPendingCreateFile(gameId)
    when (created.getString("status")) {
      "completed" -> dao.saveUpload(UploadState(
        gameId = gameId,
        base = snapshot,
        pendingPublishSource = state.pendingPublishSource,
        pendingPublishExpected = state.pendingPublishExpected
      ))
      "conflicted" -> dao.saveUpload(UploadState(
        gameId = gameId,
        base = state.base,
        pendingPublishSource = state.pendingPublishSource,
        pendingPublishExpected = state.pendingPublishExpected
      ))
      "failed" -> dao.saveUpload(UploadState(
        gameId = gameId,
        base = state.base,
        linkingIds = state.linkingIds,
        pendingPublishSource = state.pendingPublishSource,
        pendingPublishExpected = state.pendingPublishExpected
      ))
      "pending" -> {
        dao.saveUpload(state.copy(pendingCreateDigest = null, pendingSnapshot = snapshot))
        reconcilePendingSnapshot(gameId)
      }
      else -> error("無法辨識待確認建立狀態")
    }
  }

  private fun reconcilePendingSnapshot(gameId: String) {
    val state = dao.upload(gameId) ?: return
    val pending = state.pendingSnapshot ?: return
    val snapshot = try {
      api.json("GET", "/snapshots/$pending")
    } catch (e: ApiError) {
      if (e.code != "snapshot_not_found") throw e
      // 先確認遊戲未被刪除，避免誤清待確認紀錄。
      api.json("GET", "/games/$gameId")
      dao.saveUpload(UploadState(
        gameId = gameId,
        base = state.base,
        linkingIds = state.linkingIds,
        pendingPublishSource = state.pendingPublishSource,
        pendingPublishExpected = state.pendingPublishExpected
      ))
      return
    }
    check(snapshot.getString("id") == pending &&
      snapshot.getString("gameId") == gameId &&
      snapshot.getString("deviceId") == account.deviceId) {
      "待確認版本與目前裝置或遊戲不符"
    }
    when (snapshot.getString("status")) {
      "completed" -> dao.saveUpload(UploadState(
        gameId = gameId,
        base = pending,
        pendingPublishSource = state.pendingPublishSource,
        pendingPublishExpected = state.pendingPublishExpected
      ))
      "conflicted" -> dao.saveUpload(UploadState(
        gameId = gameId,
        base = state.base,
        pendingPublishSource = state.pendingPublishSource,
        pendingPublishExpected = state.pendingPublishExpected
      ))
      "failed" -> dao.saveUpload(UploadState(
        gameId = gameId,
        base = state.base,
        linkingIds = state.linkingIds,
        pendingPublishSource = state.pendingPublishSource,
        pendingPublishExpected = state.pendingPublishExpected
      ))
      "pending" -> {
        try {
          api.json("POST", "/snapshots/$pending/fail")
          dao.saveUpload(UploadState(
            gameId = gameId,
            base = state.base,
            linkingIds = state.linkingIds,
            pendingPublishSource = state.pendingPublishSource,
            pendingPublishExpected = state.pendingPublishExpected
          ))
        } catch (e: ApiError) {
          when (e.code) {
            "snapshot_already_completed" -> dao.saveUpload(UploadState(
              gameId = gameId,
              base = pending,
              pendingPublishSource = state.pendingPublishSource,
              pendingPublishExpected = state.pendingPublishExpected
            ))
            "snapshot_already_conflicted" -> dao.saveUpload(UploadState(
              gameId = gameId,
              base = state.base,
              pendingPublishSource = state.pendingPublishSource,
              pendingPublishExpected = state.pendingPublishExpected
            ))
            "snapshot_not_found" -> {
              api.json("GET", "/games/$gameId")
              dao.saveUpload(UploadState(
                gameId = gameId,
                base = state.base,
                linkingIds = state.linkingIds,
                pendingPublishSource = state.pendingPublishSource,
                pendingPublishExpected = state.pendingPublishExpected
              ))
            }
            else -> throw e
          }
        }
      }
      else -> error("無法辨識待確認版本狀態")
    }
  }

  fun link(parts: List<ScannedTarget>) {
    val targets = api.json("GET", "/games/${parts.first().target.gameId}/sync-targets")
      .getJSONArray("syncTargets").objects().associateBy { it.getString("id") }
    for (part in parts) {
      val target = checkNotNull(targets[part.target.id])
      val binding = target.getJSONArray("bindings").objects().single { it.getString("deviceId") == account.deviceId }
      check(binding.getString("localPathHint") == part.binding.hint)
      if (binding.getBoolean("linked")) continue
      val body = JSONObject().put("localPathHint", part.binding.hint).put("linked", true)
      api.json("PUT", "/sync-targets/${part.target.id}/binding", body)
    }
  }

  fun history(gameId: String, filter: HistoryFilter = HistoryFilter.COMPLETED): List<Version> {
    val versions = mutableListOf<Version>()
    var page = 1
    do {
      val data = api.json("GET", "/games/$gameId/snapshots?status=${filter.wire}&page=$page&perPage=100")
      versions += data.getJSONArray("snapshots").objects().map(::versionOf)
      page++
    } while (page <= data.getJSONObject("meta").getInt("totalPages"))
    return versions.distinctBy { it.id }
  }

  fun pin(snapshotId: String, pinned: Boolean): Version {
    val result = api.json("PUT", "/snapshots/$snapshotId/pin", JSONObject().put("pinned", pinned))
    check(result.getString("id") == snapshotId && result.getBoolean("pinned") == pinned) {
      "無法確認釘選狀態，請重新整理"
    }
    return versionOf(result)
  }

  fun publish(game: Game, source: Version) {
    val expected = checkNotNull(game.latestId) { "尚無可取代的最新版" }
    require(source.id != expected) { "此版本已是最新版" }
    val body = JSONObject().put("expectedLatestSnapshotId", expected)
    val result = api.json("POST", "/snapshots/${source.id}/publish", body)
    check(result.getString("status") == "completed" && result.getString("gameId") == game.id &&
      result.getString("sourceSnapshotId") == source.id && result.getString("baseSnapshotId") == expected) {
      "發布結果與所選版本不符，請重新整理"
    }
    // 發布只改變伺服器的最新版，本機尚未套用該版本。
  }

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

  fun refreshGame(id: String): Game = refreshConfig(id).game

  fun refreshConfig(id: String): SyncConfig {
    val game = parseGame(api.json("GET", "/games/$id"))
    check(game.id == id)
    val data = api.json("GET", "/games/$id/sync-targets")
    val unlinked = mutableSetOf<String>()
    val targets = data.getJSONArray("syncTargets").objects().map { item ->
      val binding = item.getJSONArray("bindings").objects().singleOrNull {
        it.getString("deviceId") == account.deviceId
      }
      check(item.getString("gameId") == id)
      if (binding != null && !binding.getBoolean("linked")) unlinked += item.getString("key")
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
    return SyncConfig(game, unlinked)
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
