package io.savehub.android

import android.content.Context
import android.net.Uri
import android.provider.DocumentsContract
import android.util.JsonReader
import android.util.JsonToken
import android.util.JsonWriter
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.io.RandomAccessFile
import java.io.SyncFailedException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.channels.Channels
import java.security.DigestInputStream
import java.security.DigestOutputStream
import java.security.MessageDigest
import java.time.DateTimeException
import java.time.Instant
import java.util.UUID
import java.util.zip.Deflater
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream

private const val FORMAT = "savehub-offline-backup"
private const val MANIFEST = "manifest.json"
private const val MAX_MANIFEST_BYTES = 128L shl 20

private val BACKUP_ID = Regex("[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}")
private val GAME_ID = Regex("[A-Za-z0-9_-]{1,64}")
private val TARGET_KEY = Regex("[a-z0-9][a-z0-9_-]{0,63}")

data class OfflineLimits(
  val maxFiles: Int = 100_000,
  val maxTotalBytes: Long = 32L shl 30,
  val maxFileBytes: Long = 8L shl 30,
  val maxRatio: Int = 200
) {
  val hint: String get() =
    "超過單一 ZIP 的上限（$maxFiles 個檔案、總計 ${maxTotalBytes shr 30} GiB、單檔 ${maxFileBytes shr 30} GiB）。" +
      "請改以單款遊戲或單份備份分批匯出"
}

data class OfflineFile(val targetKey: String, val path: String, val blob: Blob, val modifiedAt: String)

data class OfflineBackup(
  val id: String,
  val gameId: String,
  val gameName: String,
  val created: Long,
  val pinned: Boolean,
  val note: String,
  // 目標代號對應伺服器的目標識別碼，還原前用來確認目標沒有重建。
  val targets: Map<String, String>,
  val files: List<OfflineFile>
) {
  val bytes: Long get() = files.sumOf { it.blob.size }

  // 遊戲名稱、釘選與備註可以在本機變動，不影響是否為同一份備份。
  fun sameContent(other: OfflineBackup) = id == other.id && gameId == other.gameId && created == other.created &&
    targets == other.targets && files.toSet() == other.files.toSet()

  fun entryName(file: OfflineFile) = "games/$gameId/$id/${relativeName(file)}"
}

private fun relativeName(file: OfflineFile) =
  if (file.path == ".") "file-${file.targetKey}" else "dir-${file.targetKey}/${file.path}"

enum class ImportStatus(val label: String) {
  NEW("可匯入"),
  DUPLICATE("已有相同備份，略過"),
  BLOCKED("本機同一份備份內容不同或已損毀，不覆寫"),
  UNKNOWN_GAME("遊戲不在目前帳號的清單，略過")
}

data class ImportItem(val backup: OfflineBackup, val status: ImportStatus)

class StagedImport(val scope: String, val file: File, val items: List<ImportItem>)

/** 本機備份的內容與清單不符。和讀寫失敗分開，讓其他完好的備份仍可處理。 */
class DamagedBackup(message: String) : IllegalStateException(message)

internal fun InputStream.copyVerified(output: OutputStream, blob: Blob, transfer: Transfer?) {
  val input = DigestInputStream(this, MessageDigest.getInstance("SHA-256"))
  input.copyExactly(output, blob.size) { transfer?.advance(it.toLong()) }
  if (input.messageDigest.digest().hex() != blob.hash) throw DamagedBackup("備份檔案未通過 SHA-256 驗證")
}

private object Discard : OutputStream() {
  override fun write(b: Int) = Unit
  override fun write(b: ByteArray, off: Int, len: Int) = Unit
}

// 小檔也會占用整個磁碟區塊。
internal fun diskBytes(blobs: Collection<Blob>) = blobs.toSet().sumOf { (it.size + 4095) / 4096 * 4096 }

/** 呼叫者必須持有 SyncRuntime.operations。所有操作都不連線，也不讀寫遊戲存檔、綁定或同步基準。 */
class OfflineBackups(
  private val library: Library,
  private val transfer: Transfer? = null,
  private val limits: OfflineLimits = OfflineLimits(),
  private val space: (File) -> Long = File::getUsableSpace
) {
  private val dao = library.dao

  internal fun directory(gameId: String, id: String) = File(File(library.gameDirectory(gameId), "backups"), id)

  private fun checkedManifest(row: Backup, gameName: String): JSONObject {
    val file = File(directory(row.gameId, row.id), MANIFEST)
    val text = if (file.isFile) file.readText() else ""
    if (text.sha256() != row.digest) throw DamagedBackup("「$gameName」的本機備份清單已損毀")
    val data = JSONObject(text)
    check(data.getString("id") == row.id && data.getString("gameId") == row.gameId) { "本機備份清單與紀錄不符" }
    return data
  }

  // 核對只讀取清單和本機備份，不重送上傳、不變動同步基準，也不用於清理。
  fun compareLatest(gameId: String, api: Api): Map<String, Boolean?> {
    library.requireStopped(gameId)
    val latest = api.json("GET", "/games/$gameId/latest")
    val remote = comparisonFiles(gameId, latest)
    val bytes = remote.values.fold(0L) { sum, files ->
      files.values.fold(sum) { total, blob -> Math.addExact(total, blob.size) }
    }
    require(bytes == latest.exactCount("totalBytes")) { "伺服器最新版清單的容量不符" }
    return dao.backups(gameId).associate { row ->
      val match = try {
        val data = checkedManifest(row, "")
        val local = comparisonFiles(gameId, data)
        val ids = data.getJSONObject("targetIds")
        check(local.keys.all { ids.getString(it).isNotBlank() } && row.files == data.getInt("fileCount"))
        val dir = directory(gameId, row.id)
        val intact = local.values.flatMap { it.values }.toSet().all { it.matches(File(dir, it.hash)) }
        if (intact) local == remote else null
      } catch (_: Exception) {
        // 一份損毀不應掩蓋其他備份的結果。
        null
      }
      row.id to match
    }
  }

  // JSONObject.getLong 會截掉小數，不能用來判斷清單是否完整。
  private fun JSONObject.exactCount(key: String): Long {
    val value = opt(key)
    require(value is Int || value is Long) { "清單中的數量或容量無效" }
    return (value as Number).toLong().also { require(it >= 0) }
  }

  private fun comparisonFiles(gameId: String, data: JSONObject): Map<String, Map<String, Blob>> {
    val groups = data.manifestFor(gameId)
    val keys = data.getJSONArray("targetKeys")
    require((0 until keys.length()).all { keys.get(it) is String })
    require(data.exactCount("fileCount") == groups.values.sumOf { it.size.toLong() })
    require(data.get("id") is String && data.getString("id").isNotBlank() && data.isNull("purgeAt") &&
      groups.isNotEmpty() && groups.size == keys.length()) { "版本清單不完整" }
    return groups.mapValues { (key, entries) ->
      require(TARGET_KEY.matches(key)) { "同步目標代號無效" }
      for (entry in entries) {
        entry.exactCount("size")
        require(entry.get("path") is String && entry.get("targetKey") is String && entry.get("hash") is String)
        // 修改時間是清單必填欄位，核對內容時不比較時間。
        val modifiedAt = entry.opt("modifiedAt")
        require(modifiedAt is String) { "版本清單缺少修改時間" }
        try {
          instantOf(modifiedAt)
        } catch (e: DateTimeException) {
          throw IllegalArgumentException("版本清單中的修改時間無效", e)
        }
      }
      require(entries.none { it.getString("path").substringBefore('/').equals(".savehub", true) }) { "含有保留路徑" }
      manifestFiles(key, entries.none { it.getString("path") == "." }, entries)
    }
  }

  internal fun read(row: Backup, gameName: String = ""): OfflineBackup {
    val data = checkedManifest(row, gameName)
    val ids = data.getJSONObject("targetIds")
    val keys = data.getJSONArray("targetKeys")
    return OfflineBackup(
      row.id, row.gameId, gameName, row.created, row.pinned, data.optString("note"),
      List(keys.length()) { keys.getString(it) }.associateWith(ids::getString),
      data.getJSONObject("manifest").getJSONArray("entries").objects().map {
        OfflineFile(
          it.getString("targetKey"), it.getString("path"), Blob(it.getString("hash"), it.getLong("size")),
          it.getString("modifiedAt")
        )
      }
    )
  }

  /** 讀取並檢查要匯出的備份。超過上限時在選擇儲存位置之前就停止。 */
  fun load(rows: List<Backup>): List<OfflineBackup> {
    val names = dao.allGames().associate { it.id to it.name }
    return rows.map { read(it, names[it.gameId].orEmpty()) }.also(::validate)
  }

  // 匯出與匯入使用同一套檢查，匯出的檔案才一定能匯入。
  private fun validate(backups: List<OfflineBackup>) {
    require(backups.isNotEmpty()) { "沒有可處理的備份" }
    val ids = mutableSetOf<String>()
    var count = 0
    var remaining = limits.maxTotalBytes
    var manifest = 0L
    for (backup in backups) {
      require(BACKUP_ID.matches(backup.id) && GAME_ID.matches(backup.gameId)) { "備份含有無效的識別碼" }
      require(ids.add(backup.id)) { "清單含有重複的備份" }
      require(backup.targets.all { (key, id) -> TARGET_KEY.matches(key) && id.length in 1..64 } &&
        backup.note.length <= 4_000 && backup.gameName.length <= 1_000) { "備份的目標或說明無效" }
      val names = HashMap<String, Pair<String, Boolean>>()
      val single = HashMap<String, Boolean>()
      for (file in backup.files) {
        require(file.targetKey in backup.targets) { "備份檔案沒有對應的同步目標" }
        val root = file.path == "."
        val previous = single.put(file.targetKey, root)
        require(previous == null || (!previous && !root)) { "單檔目標「${file.targetKey}」含有多個檔案" }
        val parts = relativeName(file).split('/')
        var prefix = ""
        for ((index, name) in parts.withIndex()) {
          if (index > 0) {
            portable(name, file.path)
            require(!name.equals(".savehub", true)) { "不可使用保留的路徑「${file.path}」" }
          }
          prefix = childPath(prefix, name)
          val folder = index != parts.lastIndex
          val other = names.put(fold(prefix), prefix to folder)
          require(other == null || (folder && other.second && other.first == prefix)) {
            "含有重複、僅大小寫不同或類型衝突的檔名「${file.path}」"
          }
        }
        // 逐筆扣除，避免惡意清單加總溢位。
        manifest += file.path.length * 6L + 300
        require(++count <= limits.maxFiles && file.blob.size <= limits.maxFileBytes &&
          file.blob.size <= remaining && manifest <= MAX_MANIFEST_BYTES) { limits.hint }
        remaining -= file.blob.size
      }
    }
  }

  /** backups 必須來自 load。內容不壓縮，避免高度重複的存檔超過匯入時的壓縮比上限。 */
  fun export(backups: List<OfflineBackup>, output: OutputStream) {
    val zip = ZipOutputStream(output)
    zip.setLevel(Deflater.NO_COMPRESSION)
    zip.putNextEntry(ZipEntry(MANIFEST))
    writeManifest(backups, zip)
    zip.closeEntry()
    for (backup in backups) for (file in backup.files) {
      transfer?.check()
      val source = File(directory(backup.gameId, backup.id), file.blob.hash)
      if (source.length() != file.blob.size) throw DamagedBackup("「${backup.gameName}」有一份本機備份缺少檔案")
      zip.putNextEntry(ZipEntry(backup.entryName(file)))
      source.inputStream().use { it.copyVerified(zip, file.blob, transfer) }
      zip.closeEntry()
    }
    zip.finish()
  }

  // 只寫出列在這裡的欄位。本機清單另含資料夾識別碼與復原資訊，不可匯出。
  private fun writeManifest(backups: List<OfflineBackup>, output: OutputStream) {
    val json = JsonWriter(output.writer())
    json.beginObject()
    json.name("format").value(FORMAT).name("formatVersion").value(1).name("exportedAt").value(Instant.now().toString())
    json.name("backups").beginArray()
    for (backup in backups) {
      json.beginObject()
      json.name("id").value(backup.id).name("gameId").value(backup.gameId).name("gameName").value(backup.gameName)
      json.name("createdAt").value(Instant.ofEpochMilli(backup.created).toString())
      json.name("pinned").value(backup.pinned).name("note").value(backup.note)
      json.name("targets").beginObject()
      for ((key, id) in backup.targets) json.name(key).value(id)
      json.endObject()
      json.name("files").beginArray()
      for (file in backup.files) {
        json.beginObject()
        json.name("targetKey").value(file.targetKey).name("path").value(file.path)
        json.name("hash").value(file.blob.hash).name("size").value(file.blob.size)
        json.name("modifiedAt").value(file.modifiedAt)
        json.endObject()
      }
      json.endArray()
      json.endObject()
    }
    json.endArray()
    json.endObject()
    json.flush()
  }

  /** 直接串流到所選的新檔並讀回比對。開始寫入後失敗或取消會刪除未完成的檔案。 */
  fun exportTo(context: Context, api: Api, uri: Uri, backups: List<OfflineBackup>) {
    val resolver = context.contentResolver
    val saf = SnapshotExporter(context, api)
    val (name, size) = saf.querySafMeta(resolver, uri)
    val label = name ?: "備份 ZIP"
    if (saf.insideBinding(resolver, uri, dao.bindings())) {
      throw RejectedDestinationException("所選位置在存檔資料夾內，ZIP 可能被當成存檔同步。請改選其他位置，並自行刪除可能留下的空檔「$label」")
    }
    if (saf.isEmpty(resolver, uri, size) != true) {
      throw RejectedDestinationException("「$label」已有內容或無法確認為空，為避免覆寫已停止。請使用新檔名")
    }
    var opened = false
    try {
      transfer?.begin(backups.sumOf { it.bytes } * 2)
      val digest = MessageDigest.getInstance("SHA-256")
      checkNotNull(resolver.openOutputStream(uri, "wt")) { "無法開啟「$label」" }.use { raw ->
        opened = true
        val output = DigestOutputStream(BufferedOutputStream(raw, 64 * 1024), digest)
        export(backups, output)
        output.flush()
        try {
          (raw as? FileOutputStream)?.fd?.sync()
        } catch (_: SyncFailedException) {
          // 部分 SAF 供應者不支援 fsync，由下方讀回比對確認。
        }
      }
      val expected = digest.digest().hex()
      val actual = checkNotNull(resolver.openInputStream(uri)) { "無法讀回「$label」" }
        .use { input -> input.digest { transfer?.advance(it.toLong()) } }
      check(actual.hash == expected) { "「$label」讀回的內容與寫入時不同" }
    } catch (e: Exception) {
      val deleted = opened && runCatching { DocumentsContract.deleteDocument(resolver, uri) }.getOrDefault(false)
      val reason = when (e) {
        is TransferCancelled -> "已取消匯出"
        is IOException -> "寫入失敗，請檢查目的地的剩餘空間與權限"
        else -> e.message ?: "匯出失敗"
      }
      throw IllegalStateException(
        "$reason。${if (deleted) "未完成的檔案已刪除" else "請刪除所選位置可能留下的不完整檔案「$label」"}。本機備份未變更。", e
      )
    }
  }

  /** 先複製到私有暫存再檢查，預覽後的內容才不會被其他程式更換。逐檔雜湊在匯入時核對。 */
  fun stage(input: InputStream, directory: File, size: Long? = null): StagedImport {
    check(directory.isDirectory || directory.mkdirs()) { "無法建立匯入暫存目錄" }
    check((size ?: 0L) < space(directory)) { "手機空間不足，無法讀入備份檔" }
    val file = File(directory, "import-${UUID.randomUUID()}.zip.tmp")
    try {
      transfer?.begin(size ?: 0L)
      file.outputStream().use { output ->
        val buffer = ByteArray(64 * 1024)
        // 除了內容，再為清單與目錄保留 1 GiB。
        var left = limits.maxTotalBytes + (1L shl 30)
        while (true) {
          val count = input.read(buffer)
          if (count == -1) break
          left -= count
          require(left >= 0) { limits.hint }
          output.write(buffer, 0, count)
          transfer?.advance(count.toLong())
        }
      }
      val backups = inspect(file)
      return StagedImport(library.account.scope, file, statuses(backups))
    } catch (e: Exception) {
      file.delete()
      throw e
    }
  }

  private fun inspect(file: File): List<OfflineBackup> {
    val names = zipNames(file, limits)
    try {
      ZipFile(file).use { zip ->
        // 計算最少所需的壓縮位元組數，避免整除捨去餘數或乘法溢位。
        fun withinRatio(size: Long, compressed: Long): Boolean =
          size >= 0 && compressed >= 0 && (size == 0L || (size - 1) / limits.maxRatio < compressed)
        fun checkRatio(entry: ZipEntry) = require(withinRatio(entry.size, entry.compressedSize)) {
          "「${entry.name}」的壓縮比超過 ${limits.maxRatio} 倍，已停止匯入"
        }
        val entry = requireNotNull(zip.getEntry(MANIFEST)) { "ZIP 缺少 manifest.json，不是 SaveHub 離線備份" }
        checkRatio(entry)
        require(entry.size in 1..MAX_MANIFEST_BYTES) { "manifest.json 大小無效" }
        val backups = zip.getInputStream(entry).use(::parseManifest)
        validate(backups)
        require(names.size == backups.sumOf { it.files.size } + 1) { "ZIP 項目與清單不符，檔案不完整" }
        for (backup in backups) for (item in backup.files) {
          val name = backup.entryName(item)
          val data = requireNotNull(zip.getEntry(name).takeIf { name in names }) { "ZIP 項目與清單不符，缺少「$name」" }
          require(data.size == item.blob.size) { "「$name」的大小與清單不符" }
          checkRatio(data)
        }
        require(withinRatio(backups.sumOf { it.bytes }, file.length())) { "ZIP 整體壓縮比異常，已停止匯入" }
        return backups
      }
    } catch (e: IOException) {
      throw IllegalStateException("備份 ZIP 不完整或已損毀", e)
    }
  }

  private fun parseManifest(input: InputStream): List<OfflineBackup> {
    val backups = mutableListOf<OfflineBackup>()
    var format: String? = null
    var version: Int? = null
    var left = limits.maxFiles
    try {
      val json = JsonReader(BufferedInputStream(input).reader())
      json.members { name ->
        when (name) {
          "format" -> format = json.nextString()
          "formatVersion" -> version = json.nextInt()
          "backups" -> json.items { backups += parseBackup(json) { require(--left >= 0) { limits.hint } } }
          else -> json.skipValue()
        }
      }
      check(json.peek() == JsonToken.END_DOCUMENT)
    } catch (e: Exception) {
      // 其他版本的欄位可能不同，優先說明版本不支援。
      if (version == null || version == 1) {
        if (e is IllegalArgumentException && e !is NumberFormatException) throw e
        if (e is IOException || e is IllegalStateException || e is NumberFormatException ||
          e is DateTimeException || e is ArithmeticException) {
          throw IllegalArgumentException("manifest.json 格式無效或缺少欄位", e)
        }
        throw e
      }
    }
    require(format == FORMAT) { "manifest.json 不是 SaveHub 離線備份的格式" }
    require(version == 1) { "不支援的備份格式版本，請更新 app 後再匯入" }
    return backups
  }

  private fun parseBackup(json: JsonReader, countFile: () -> Unit): OfflineBackup {
    var id: String? = null
    var gameId: String? = null
    var gameName: String? = null
    var created: Long? = null
    var pinned: Boolean? = null
    var note = ""
    val targets = linkedMapOf<String, String>()
    val files = mutableListOf<OfflineFile>()
    json.members { name ->
      when (name) {
        "id" -> id = json.nextString()
        "gameId" -> gameId = json.nextString()
        "gameName" -> gameName = json.nextString()
        "createdAt" -> created = instantOf(json.nextString()).toEpochMilli()
        "pinned" -> pinned = json.nextBoolean()
        "note" -> note = json.nextString()
        "targets" -> json.members { targets[it] = json.nextString() }
        "files" -> json.items {
          countFile()
          files += parseFile(json)
        }
        else -> json.skipValue()
      }
    }
    return OfflineBackup(
      checkNotNull(id), checkNotNull(gameId), checkNotNull(gameName), checkNotNull(created), checkNotNull(pinned),
      note, targets, files
    )
  }

  private fun parseFile(json: JsonReader): OfflineFile {
    var key: String? = null
    var path: String? = null
    var hash: String? = null
    var size: Long? = null
    var modified: String? = null
    json.members { name ->
      when (name) {
        "targetKey" -> key = json.nextString()
        "path" -> path = json.nextString()
        "hash" -> hash = json.nextString()
        "size" -> size = json.nextLong()
        // 還原流程以 Instant.parse 讀取，一律存成 UTC。
        "modifiedAt" -> modified = instantOf(json.nextString()).toString()
        else -> json.skipValue()
      }
    }
    return OfflineFile(checkNotNull(key), checkNotNull(path), Blob(checkNotNull(hash), checkNotNull(size)), checkNotNull(modified))
  }

  private fun statuses(backups: List<OfflineBackup>): List<ImportItem> {
    val rows = dao.allBackups().associateBy { it.id }
    val games = dao.games().map { it.id }.toSet()
    return backups.map { backup ->
      val row = rows[backup.id]
      ImportItem(backup, when {
        row != null -> if (intact(row, backup)) ImportStatus.DUPLICATE else ImportStatus.BLOCKED
        directory(backup.gameId, backup.id).exists() -> ImportStatus.BLOCKED
        backup.gameId in games -> ImportStatus.NEW
        else -> ImportStatus.UNKNOWN_GAME
      })
    }
  }

  private fun intact(row: Backup, backup: OfflineBackup): Boolean {
    val local = try {
      read(row)
    } catch (_: IllegalStateException) {
      return false
    }
    val dir = directory(row.gameId, row.id)
    return local.sameContent(backup) && local.files.map { it.blob }.toSet().all { blob ->
      blob.matches(File(dir, blob.hash)) { transfer?.check() }
    }
  }

  /** 只新增備份。全部檔案通過驗證後才一次登記，失敗或取消時移除這次寫入的內容。 */
  fun import(staged: StagedImport): Int {
    check(staged.scope == library.account.scope) { "登入帳號已變更，請重新選擇備份檔" }
    check(dao.pending() == null) { "請先復原上次中斷的操作" }
    val fresh = statuses(staged.items.map { it.backup }).filter { it.status == ImportStatus.NEW }.map { it.backup }
    // 快取與備份都在 app 的私有儲存區，使用同一份剩餘空間。
    val needed = fresh.sumOf { backup -> diskBytes(backup.files.map { it.blob }) }
    check(needed < space(checkNotNull(staged.file.parentFile))) { "手機空間不足，無法解壓備份。請釋出空間後再試" }
    transfer?.begin(fresh.sumOf { it.bytes })
    val written = mutableListOf<File>()
    try {
      val rows = ZipFile(staged.file).use { zip ->
        fresh.map { backup ->
          val dir = directory(backup.gameId, backup.id)
          // 僅將本次排他建立的目錄加入失敗清理清單。
          check(dir.mkdirs()) { "無法建立新的備份目錄，已保留原有檔案" }
          written += dir
          extract(zip, backup, dir)
        }
      }
      transfer?.check()
      dao.saveBackups(rows)
      return rows.size
    } catch (e: Exception) {
      written.forEach { it.deleteRecursively() }
      throw e
    } finally {
      staged.file.delete()
    }
  }

  // 檔案以雜湊命名，不使用 ZIP 內的路徑，因此無法寫到備份目錄之外。
  private fun extract(zip: ZipFile, backup: OfflineBackup, dir: File): Backup {
    for (file in backup.files) {
      transfer?.check()
      val target = File(dir, file.blob.hash)
      zip.getInputStream(zip.getEntry(backup.entryName(file))).use { input ->
        if (target.exists()) input.copyVerified(Discard, file.blob, transfer)
        else target.outputStream().use {
          input.copyVerified(it, file.blob, transfer)
          it.fd.sync()
        }
      }
    }
    val entries = JSONArray(backup.files.map {
      JSONObject().put("hash", it.blob.hash).put("size", it.blob.size).put("path", it.path)
        .put("targetKey", it.targetKey).put("modifiedAt", it.modifiedAt)
    })
    // 欄位與 Backups.save 相同。changes 只供中斷復原使用，匯入的備份沒有。
    val text = JSONObject().put("id", backup.id).put("gameId", backup.gameId).put("deviceName", "本機備份")
      .put("completedAt", Instant.ofEpochMilli(backup.created).toString())
      .put("latestFileModifiedAt", backup.files.maxOfOrNull { Instant.parse(it.modifiedAt) }?.toString())
      .put("status", "completed").put("fileCount", backup.files.size).put("note", backup.note)
      .put("targetKeys", JSONArray(backup.targets.keys)).put("targetIds", JSONObject(backup.targets as Map<*, *>))
      .put("manifest", JSONObject().put("entries", entries)).put("changes", JSONArray()).toString()
    File(dir, MANIFEST).outputStream().use {
      it.write(text.toByteArray())
      it.fd.sync()
    }
    val row = Backup(backup.id, backup.gameId, backup.created, backup.files.size, text.sha256(), backup.pinned)
    check(read(row).sameContent(backup)) { "匯入的備份清單驗證失敗" }
    return row
  }
}

private inline fun JsonReader.members(read: (String) -> Unit) {
  beginObject()
  while (hasNext()) read(nextName())
  endObject()
}

private inline fun JsonReader.items(read: () -> Unit) {
  beginArray()
  while (hasNext()) read()
  endArray()
}

// ZipFile 不提供外部屬性，也可能把同名項目合併。先逐筆讀中央目錄，才能認出連結、加密與重複項目。
internal fun zipNames(file: File, limits: OfflineLimits): Set<String> = RandomAccessFile(file, "r").use { raf ->
  fun damaged(): Nothing = error("備份 ZIP 不完整或已損毀")
  fun bytes(at: Long, size: Int): ByteBuffer {
    if (at < 0 || at + size > raf.length()) damaged()
    raf.seek(at)
    return ByteBuffer.wrap(ByteArray(size).also(raf::readFully)).order(ByteOrder.LITTLE_ENDIAN)
  }
  fun ByteBuffer.u16(at: Int) = getShort(at).toInt() and 0xFFFF
  fun ByteBuffer.u32(at: Int) = getInt(at).toLong() and 0xFFFF_FFFFL

  // 結尾紀錄後面最多有 65,535 位元組的註解。
  val tail = bytes(maxOf(0, raf.length() - 65_557), minOf(raf.length(), 65_557).toInt())
  val record = (tail.capacity() - 22 downTo 0).firstOrNull {
    tail.getInt(it) == 0x06054b50 && it + 22 + tail.u16(it + 20) == tail.capacity()
  } ?: damaged()
  var end = raf.length() - tail.capacity() + record
  var count = tail.u16(record + 10).toLong()
  var size = tail.u32(record + 12)
  var start = tail.u32(record + 16)
  val locator = if (end >= 20) bytes(end - 20, 20) else null
  if (locator?.getInt(0) == 0x07064b50) {
    end = locator.getLong(8)
    val zip64 = bytes(end, 56)
    if (zip64.getInt(0) != 0x06064b50) damaged()
    count = zip64.getLong(32)
    size = zip64.getLong(40)
    start = zip64.getLong(48)
  }
  require(count in 0..limits.maxFiles + 1L) { limits.hint }
  if (start < 0 || size < 0 || start > end || size != end - start) damaged()

  raf.seek(start)
  val input = DataInputStream(BufferedInputStream(Channels.newInputStream(raf.channel), 64 * 1024))
  val names = HashSet<String>()
  val header = ByteArray(46)
  val fields = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
  var left = size
  repeat(count.toInt()) {
    if (left < 46) damaged()
    input.readFully(header)
    val length = fields.u16(28)
    val rest = length + fields.u16(30) + fields.u16(32)
    left -= 46 + rest
    if (fields.getInt(0) != 0x02014b50 || left < 0) damaged()
    val name = String(ByteArray(rest).also(input::readFully), 0, length, Charsets.UTF_8)
    require(fields.u16(8) and 1 == 0) { "不支援加密的 ZIP" }
    // 高 16 位元是 Unix 檔案類型，低位元的 0x400 是 Windows 重新解析點、0x10 是目錄。
    val attributes = fields.u32(38)
    val system = fields.u16(4) shr 8
    val type = (attributes shr 28).toInt()
    require(attributes and 0x410 == 0L && (system != 3 && system != 19 || type == 0 || type == 8)) {
      "ZIP 含有連結、目錄或特殊檔案「$name」，已停止匯入"
    }
    require(names.add(name)) { "ZIP 含有重複的項目「$name」" }
  }
  if (left != 0L) damaged()
  names
}
