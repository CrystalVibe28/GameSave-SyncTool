package io.savehub.android

import android.content.Context
import androidx.room.ColumnInfo
import androidx.room.Dao
import androidx.room.Database
import androidx.room.Entity
import androidx.room.Insert
import androidx.room.OnConflictStrategy.Companion.REPLACE
import androidx.room.PrimaryKey
import androidx.room.Query
import androidx.room.Room
import androidx.room.RoomDatabase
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
  val fileCount: Int,
  // 舊版伺服器未回傳此欄位時維持 false，不影響原本手動同步。
  @ColumnInfo(defaultValue = "0") val hasMissingBlobs: Boolean = false,
  // 有值代表已封存。舊版伺服器沒有此欄位，視為未封存。
  val archivedAt: String? = null,
  // 遊玩期間從遠端消失。只留在這台裝置顯示、備份與結束遊玩，不進入同步排程。
  @ColumnInfo(defaultValue = "0") val remoteMissing: Boolean = false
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
) {
  // 上傳已有結果時清除作業記錄。發布是另一項操作，尚未確認的請求必須保留。
  fun settled(base: String? = this.base, linkingIds: String? = null) = UploadState(
    gameId, base, linkingIds = linkingIds,
    pendingPublishSource = pendingPublishSource, pendingPublishExpected = pendingPublishExpected
  )
}

@Entity
data class Backup(
  @PrimaryKey val id: String,
  val gameId: String,
  val created: Long,
  val files: Int,
  val digest: String,
  // 釘選的備份不會自動清理，也不佔用保留份數。
  @ColumnInfo(defaultValue = "0") val pinned: Boolean = false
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
  // 所有同步與排程都從這裡取得遊戲，因此不含遠端已找不到的項目。
  @Query("SELECT * FROM Game WHERE remoteMissing = 0 ORDER BY name COLLATE NOCASE, id")
  fun games(): List<Game>

  @Query("SELECT * FROM Game ORDER BY name COLLATE NOCASE, id")
  fun allGames(): List<Game>

  @Query("SELECT * FROM Game WHERE id = :id")
  fun game(id: String): Game?

  @Query("UPDATE Game SET remoteMissing = 1 WHERE id = :id")
  fun markMissing(id: String)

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

  // 同一筆交易寫入，整批成功才算登記。
  @Insert
  fun saveBackups(backups: List<Backup>)

  @Query("SELECT * FROM Backup ORDER BY gameId, created DESC, id DESC")
  fun allBackups(): List<Backup>

  @Query("SELECT * FROM Backup WHERE gameId = :gameId ORDER BY created DESC, id DESC")
  fun backups(gameId: String): List<Backup>

  @Query("UPDATE Backup SET pinned = :pinned WHERE id = :id")
  fun pinBackup(id: String, pinned: Boolean): Int

  @Query("DELETE FROM Backup WHERE id = :id")
  fun forgetBackup(id: String)
}

@Database(
  entities = [
    Game::class, Target::class, Binding::class, UploadState::class, Backup::class, RestoreJob::class,
    CachedSnapshot::class, HistoryCacheMeta::class
  ],
  version = LIBRARY_DB_VERSION, exportSchema = false
)
abstract class LibraryDatabase : RoomDatabase() {
  abstract fun dao(): LibraryDao
  abstract fun historyCacheDao(): HistoryCacheDao
}

fun ByteArray.hex() = joinToString("") { (it.toInt() and 255).toString(16).padStart(2, '0') }

fun String.sha256() = MessageDigest.getInstance("SHA-256").digest(toByteArray()).hex()

fun JSONArray.objects() = List(length()) { getJSONObject(it) }

internal fun parseGame(data: JSONObject): Game {
  val latest = data.optJSONObject("latest")
  return Game(
    data.getString("id"), data.getString("name"), data.getInt("configVersion"), data.getInt("openConflictCount"),
    latest?.getString("id"), latest?.getString("deviceName"), latest?.getString("completedAt"),
    latest?.getInt("fileCount") ?: 0, data.optBoolean("hasMissingBlobs", false), data.optNullableString("archivedAt")
  )
}

enum class HistoryFilter(val wire: String, val label: String) {
  COMPLETED("completed", "已完成"),
  CONFLICTED("conflicted", "衝突保留"),
  TRASHED("trashed", "待清理")
}

data class SyncConfig(val game: Game, val unlinked: Set<String>)

internal const val LIBRARY_DEVICES = "library-devices"

val Account.scope: String get() = "$server/$userId/$deviceId".sha256()

class Library(context: Context, val account: Account, private val api: Api) {
  private val scope = account.scope
  private val db = Room.databaseBuilder(context, LibraryDatabase::class.java, "library-$scope.db")
    .addMigrations(*ALL_LIBRARY_MIGRATIONS).build()
  private val storage = File(context.noBackupFilesDir, scope)
  internal val settings = context.getSharedPreferences("library-$scope", Context.MODE_PRIVATE)
  val dao = db.dao()
  internal val earlierDevices = RevokedDevices(context, this, api)

  internal fun requireEarlierRecoveryDone(gameId: String) {
    check(!earlierDevices.hasRecovery(gameId)) { "這款遊戲有舊裝置中斷的還原。請先從「離線備份」找回並完成復原。" }
  }
  private val historyCache = HistoryCache(db, account)
  val root: String? get() = settings.getString("root", null)
  val backupLimit: Int get() = settings.getInt("backupLimit", DEFAULT_BACKUP_LIMIT)

  // 確認過的設定版本放在既有 SharedPreferences，避免與 Room 快取代理搶 schema。
  fun confirmedConfigVersion(gameId: String): Int? =
    if (settings.contains(configKey(gameId))) settings.getInt(configKey(gameId), 0) else null

  fun confirmConfig(gameId: String, version: Int) {
    check(settings.edit().putInt(configKey(gameId), version).commit()) { "無法保存已確認的同步設定" }
  }

  private fun configKey(gameId: String) = "config:$gameId"

  // 記下使用者手動提交的版本與當時的設定。版本 id 由伺服器產生，因此不會和其他提交混淆。
  fun rememberSubmission(gameId: String, snapshotId: String, version: Int) {
    check(settings.edit().putString("submitted:$gameId", "$version:$snapshotId").commit()) { "無法保存上傳時的同步設定" }
  }

  // 只有這個版本是手動提交時才確認設定，而且只確認提交當時的設定版本。
  fun confirmSubmission(gameId: String, snapshotId: String) {
    val saved = settings.getString("submitted:$gameId", null) ?: return
    if (saved.substringAfter(':') == snapshotId) confirmConfig(gameId, saved.substringBefore(':').toInt())
  }

  init {
    // 裝置撤銷後會換發識別碼與資料位置。先記下目前的識別碼，同伺服器同帳號日後才能找回這裡的備份。
    context.getSharedPreferences(LIBRARY_DEVICES, Context.MODE_PRIVATE).edit().putString(scope, account.deviceId).apply()
  }

  fun close() = db.close()

  fun gameDirectory(gameId: String) = File(storage, gameId.sha256())

  // 同一筆交易提交版本與備份索引。若當機後 journal 還在，就一定要復原。
  fun finishRestore(gameId: String, latest: String?, backup: Backup?) {
    db.runInTransaction {
      if (backup != null) {
        check(dao.end(backup.id) == 1)
        dao.saveBackup(backup)
      }
      if (latest != null) dao.saveUpload((dao.upload(gameId) ?: UploadState(gameId)).settled(latest))
    }
    if (latest != null) {
      dao.games().find { it.id == gameId }?.let { confirmConfig(gameId, it.configVersion) }
      if (deferred(gameId)) setDeferred(gameId, false)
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

  // 只有伺服器明確拒絕才代表請求未生效；代理或驗證錯誤時原請求可能已成功。
  // quota_exceeded 可能發生在首次建立或重送：前者伺服器未建版本，後者原請求仍可能已成功，一律保留待確認紀錄。
  private fun isFinal(e: ApiError) = e.status == 413 ||
    (e.status in 400..499 && e.status !in setOf(401, 408, 429) && e.code.isNotEmpty() && e.code != "quota_exceeded")

  // 封存期間伺服器一律先回 game_archived，連已有結果的請求也不例外，因此不能當成原請求未生效。
  // 配額超額同樣不可當成 complete 已失敗，否則會誤棄結果不明的版本。
  private fun outcomeKnown(e: ApiError) = isFinal(e) && e.code != "game_archived"

  // 回應遺失時，在下次比對、下載或改綁前重送同一請求以取得原結果，避免和自己的版本衝突。
  // 封存期間不重送也不報錯，讓詳細頁、下載與還原照常；待確認的結果留到解封後。
  // 請求可能以舊設定建立，而快取的遊戲已是新設定，因此重送成功只更新基準，不確認設定版本。
  fun reconcilePendingUpload(gameId: String) {
    if (playing(gameId) != null || fixed(gameId) || deferred(gameId)) return
    if (dao.games().any { it.id == gameId && it.isArchived }) return
    val state = dao.upload(gameId) ?: return
    if (state.pendingCreateDigest == null && state.pendingSnapshot == null) return
    if (earlierDevices.hasRecovery(gameId)) return
    val fresh = api.json("GET", "/games/$gameId")
    if (!checkRescue(gameId, fresh) || !checkHistory(gameId, fresh, api) || fresh.archived()) return
    try {
      when {
        state.pendingCreateDigest != null -> {
          val body = pendingCreateFile(gameId).takeIf { it.isFile }?.readText()
            ?.takeIf { it.sha256() == state.pendingCreateDigest }
          // 請求檔損毀就無法原樣重送。保留舊基準，最壞只會成為衝突，不會覆寫其他裝置的進度。
          if (body == null) {
            dao.saveUpload(state.settled(linkingIds = state.linkingIds))
            pendingCreateFile(gameId).delete()
          } else create(state, JSONObject(body), replay = true)
        }
        state.pendingSnapshot != null -> complete(state)
      }
    } catch (e: ApiError) {
      // 明確拒絕時作業記錄已清除，後續依伺服器現況重新比對。
      // 剛被其他裝置封存時記錄仍在，但不可擋住後續重新整理。
      // 遊戲軟刪除造成的 404 會保留 pending，必須把錯誤交回呼叫端。
      if (!isFinal(e)) throw e
      if (e.code == "game_archived") return
      val leftover = dao.upload(gameId)
      if (leftover?.pendingSnapshot != null || leftover?.pendingCreateDigest != null) throw e
    }
  }

  // 404 時先確認遊戲仍在、未封存且仍是同一個 NAS 世代，才可把 pending 當成已失效。
  // 還原過的 NAS 也會回報找不到版本，此時原請求與基準都要保留。
  private fun confirmLiveGameOrKeepPending(gameId: String, error: ApiError) {
    if (error.status != 404) return
    val game = try {
      api.json("GET", "/games/$gameId")
    } catch (lookup: ApiError) {
      if (lookup.status == 404) throw error
      throw lookup
    }
    if (!liveGameAllowsClearingPending(game, gameId) || !checkRescue(gameId, game) || !checkHistory(gameId, game, api) || game.archived()) throw error
  }

  // state 必須已記下 body 的摘要。伺服器會先依 operationId 回傳原結果，因此首次送出與重送走同一流程。
  fun create(state: UploadState, body: JSONObject, replay: Boolean = false): JSONObject {
    val gameId = state.gameId
    val created = try {
      api.json("POST", "/games/$gameId/snapshots", body)
    } catch (e: ApiError) {
      // 首次送出被封存拒絕可放棄。重送時被拒，無法證明第一次是否已成功。
      if (isFinal(e) && !(replay && e.code == "game_archived")) {
        confirmLiveGameOrKeepPending(gameId, e)
        dao.saveUpload(state.settled(linkingIds = state.linkingIds))
        pendingCreateFile(gameId).delete()
      }
      throw e
    }
    dao.saveUpload(when (created.getString("status")) {
      "completed" -> state.settled(created.getString("snapshotId"))
      "pending" -> if (replay) {
        // 只確認先前結果，不沿用過期的連結或清空同意。即使 fail 回應遺失也不會送出 complete。
        val id = created.getString("snapshotId")
        runCatching { api.json("POST", "/snapshots/$id/fail") }
        state.settled(linkingIds = state.linkingIds)
      } else state.copy(pendingCreateDigest = null)
      "conflicted" -> state.settled()
      "failed" -> state.settled(linkingIds = state.linkingIds)
      else -> error("無法辨識上傳狀態")
    })
    // 必須先更新資料庫再刪檔，中斷時才不會只剩摘要。
    pendingCreateFile(gameId).delete()
    return created
  }

  // 只能重送 complete 來確認結果：衝突落選後被釘選的版本，查詢時會回報為 completed。
  fun complete(state: UploadState) {
    val snapshot = checkNotNull(state.pendingSnapshot)
    val completed = try {
      api.json("POST", "/snapshots/$snapshot/complete")
    } catch (e: ApiError) {
      if (outcomeKnown(e)) {
        confirmLiveGameOrKeepPending(state.gameId, e)
        dao.saveUpload(state.settled(linkingIds = state.linkingIds.takeIf { e.code != "snapshot_conflict" }))
      }
      throw e
    }
    check(completed.getString("status") == "completed" && completed.getString("id") == snapshot) {
      "無法確認上傳結果，請重新整理"
    }
    dao.saveUpload(state.settled(snapshot))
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
    // 全部分頁都讀到才更新快取，離線時不會看到不完整的清單。
    return versions.distinctBy { it.id }.also { historyCache.save(gameId, filter, it) }
  }

  fun cachedHistory(gameId: String, filter: HistoryFilter) = historyCache.load(gameId, filter)

  fun clearHistoryCache() = historyCache.clear()

  fun pin(snapshotId: String, pinned: Boolean): Version {
    val result = api.json("PUT", "/snapshots/$snapshotId/pin", JSONObject().put("pinned", pinned))
    check(result.getString("id") == snapshotId && result.getBoolean("pinned") == pinned) {
      "無法確認釘選狀態，請重新整理"
    }
    return versionOf(result)
  }

  // 回應遺失後再次發布同一版本時沿用原本的 expectedLatest：已生效就取得原結果，未生效且最新版已變則拒絕，
  // 不會覆寫其他裝置的新進度。回傳的版本不一定仍是最新版。發布不改變本機存檔與同步基準。
  fun publish(game: Game, source: Version): String {
    requireWritable(game.id)
    requireActiveHistory(game.id, api)
    val state = dao.upload(game.id) ?: UploadState(game.id)
    val expected = state.pendingPublishExpected?.takeIf { state.pendingPublishSource == source.id }
      ?: checkNotNull(game.latestId) { "尚無可取代的最新版" }
    require(source.id != expected) { "此版本已是最新版" }
    val settled = state.copy(pendingPublishSource = null, pendingPublishExpected = null)
    dao.saveUpload(state.copy(pendingPublishSource = source.id, pendingPublishExpected = expected))
    val body = JSONObject().put("expectedLatestSnapshotId", expected)
    val result = try {
      api.json("POST", "/snapshots/${source.id}/publish", body)
    } catch (e: ApiError) {
      if (outcomeKnown(e)) {
        confirmLiveGameOrKeepPending(game.id, e)
        dao.saveUpload(settled)
      }
      throw e
    }
    check(result.getString("status") == "completed" && result.getString("gameId") == game.id &&
      result.getString("sourceSnapshotId") == source.id && result.getString("baseSnapshotId") == expected) {
      "發布結果與所選版本不符，請重新整理"
    }
    dao.saveUpload(settled)
    return result.getString("id")
  }

  fun setRoot(uri: String) {
    if (uri != root) dao.allGames().forEach { requireStopped(it.id) }
    check(settings.edit().putString("root", uri).commit()) { "無法保存遊戲庫位置" }
  }

  fun confirmBackupLimit(limit: Int, shown: List<Backup>, pins: Set<String>) {
    require(limit in BACKUP_LIMITS)
    if (limit < backupLimit) {
      db.runInTransaction {
        check(dao.pending() == null) { "請先完成中斷復原" }
        checkRetentionPreview(dao.allBackups(), limit, shown, pins)
        for (id in pins) check(dao.pinBackup(id, true) == 1) { "找不到要釘選的備份" }
      }
    }
    // 先完成釘選。設定寫入失敗時仍保有舊份數和釘選。
    setBackupLimit(limit)
  }

  // 只記下設定，下次建立備份才會清理，不會立即刪除既有備份。
  fun setBackupLimit(limit: Int) {
    require(limit in BACKUP_LIMITS) { "保留份數必須為 ${BACKUP_LIMITS.first} 到 ${BACKUP_LIMITS.last}" }
    check(settings.edit().putInt("backupLimit", limit).commit()) { "無法保存備份保留份數" }
  }

  fun refreshGames() {
    val games = mutableListOf<Game>()
    var page = 1
    do {
      val data = api.json("GET", "/games?page=$page&perPage=100")
      for (item in data.getJSONArray("games").objects()) {
        val game = parseGame(item)
        observeHistory(game.id, item, api, fromList = true)
        games += game
      }
      page++
    } while (page <= data.getJSONObject("meta").getInt("totalPages"))
    val listed = games.map { it.id }.toSet()
    val missing = dao.allGames().filter { it.id !in listed && playing(it.id) != null }
    missing.forEach { markRemoteMissing(it.id) }
    db.runInTransaction {
      dao.clearGames()
      saveGames(games)
      dao.saveGames(missing.map { it.copy(remoteMissing = true) })
      historyCache.prune()
    }
  }

  // 封存時停止既有續傳，保留尚待查證的請求。
  internal fun saveGames(games: List<Game>) {
    dao.saveGames(games)
    for (game in games) if (game.isArchived) abandonUpload(game.id)
  }

  private fun abandonUpload(gameId: String) {
    val state = dao.upload(gameId) ?: return
    val next = state.abandoned()
    if (next == state) return
    dao.saveUpload(next)
    pendingCreateFile(gameId).delete()
  }

  fun setArchived(gameId: String, archived: Boolean): Game {
    // 先取得待確認上傳的結果，才不會把已完成的版本當成未送出。
    if (archived) reconcilePendingUpload(gameId)
    val response = try {
      api.json("POST", "/games/$gameId/${if (archived) "archive" else "unarchive"}")
    } catch (e: ApiError) {
      // 遊戲不存在會回報 game_not_found，一般的 not_found 代表舊版伺服器沒有這個端點。
      if (e.code == "not_found") error("伺服器版本尚未支援遊戲封存，請先更新伺服器")
      throw e
    }
    val game = parseGame(response)
    observeHistory(gameId, response, api)
    check(game.id == gameId && game.isArchived == archived) { "無法確認封存狀態，請重新整理" }
    db.runInTransaction {
      saveGames(listOf(game))
      abandonUpload(gameId)
    }
    return game
  }

  fun createGame(name: String): Game {
    val data = api.json("POST", "/games", JSONObject().put("name", name.trim()))
    val game = parseGame(data)
    checkRescue(game.id, data)
    dao.saveGames(listOf(game))
    return game
  }

  fun refreshGame(id: String): Game {
    // 重新開啟遊戲詳情時仍要保留開始遊玩時的位置，直到最後一次本機備份完成。
    if (playing(id) != null) return checkNotNull(dao.game(id)) { "找不到遊玩中的本機遊戲" }
    return refreshConfig(id).game
  }

  fun refreshConfig(id: String): SyncConfig {
    requireStopped(id)
    val current = api.json("GET", "/games/$id")
    val game = parseGame(current)
    check(game.id == id)
    requireNotRescued(id, current)
    checkHistory(id, current, api)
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
      saveGames(listOf(game))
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
    requireEarlierRecoveryDone(target.gameId)
    requireStopped(target.gameId)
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
    // 重送的舊請求會標記目前綁定為已連結，必須在改綁前完成。
    reconcilePendingUpload(target.gameId)
    check(!deferred(target.gameId) || dao.upload(target.gameId)?.awaitingConfirm() != true) {
      "請先恢復同步，以確認先前的上傳結果"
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
    requireEarlierRecoveryDone(target.gameId)
    requireStopped(target.gameId)
    api.json("DELETE", "/sync-targets/${target.id}/binding")
    db.runInTransaction {
      dao.unbind(target.id)
      dao.saveTargets(listOf(target.copy(hint = null)))
    }
  }
}

internal fun liveGameAllowsClearingPending(game: JSONObject, gameId: String) =
  game.optString("id") == gameId && game.optNullableString("deletedAt") == null
