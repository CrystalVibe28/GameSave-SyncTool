package io.savehub.android

import android.content.ContentResolver
import android.content.Context
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.EOFException
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.SyncFailedException
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.security.MessageDigest
import java.util.UUID
import java.util.zip.GZIPInputStream
import java.util.zip.ZipEntry
import java.util.zip.ZipException
import java.util.zip.ZipFile
import javax.net.ssl.HttpsURLConnection

internal interface StreamHandler {
  fun configure(connection: HttpsURLConnection)
  fun receive(connection: HttpsURLConnection, status: Int)
}

// 只用來擋住異常的伺服器回應。ZIP 與解壓總量上限和 Rust core 相同，不可低於伺服器允許的單檔大小（預設 10 GiB）；
// manifest 上限是 32 MiB，比 Rust core 的 16 MiB 寬，因為整份會讀入記憶體解析，不宜再放大。
data class ExportLimits(
  val maxArchiveBytes: Long = 1L shl 40,
  val maxEntries: Int = 20_000,
  val maxManifestBytes: Long = 32L * 1024L * 1024L,
  val maxEntryBytes: Long = 4L shl 40,
  val maxTotalUncompressedBytes: Long = 4L shl 40
)

data class VerifiedExportFile(
  val archivePath: String,
  val targetKey: String,
  val path: String,
  val hash: String,
  val size: Long,
  val modifiedAt: String
)

data class VerifiedExportManifest(
  val formatVersion: Int,
  val exportedAt: String,
  val gameId: String,
  val gameName: String,
  val snapshot: Version,
  val snapshotStatus: String,
  val targetKeys: List<String>,
  val files: List<VerifiedExportFile>,
  val totalUncompressedBytes: Long
)

data class ExportScopeSummary(
  val coveredTargetKeys: List<String>,
  val emptyTargetKeys: List<String>,
  val omittedTargetKeys: List<String>,
  val snapshotStatus: String,
  val partialWarning: String?
)

data class StagedExport(
  val tempFile: File,
  val archiveBlob: Blob,
  val suggestedFileName: String,
  val manifest: VerifiedExportManifest,
  val scope: ExportScopeSummary
)

data class ExportWriteResult(
  val displayName: String,
  val archiveSize: Long,
  val manifest: VerifiedExportManifest,
  val scope: ExportScopeSummary
)

// 只代表所選位置不可用；已驗證的下載仍保留，可改選其他位置。
class RejectedDestinationException(message: String) : IllegalStateException(message)

private val EXPORT_TARGET_KEY_REGEX = Regex("^[a-z0-9][a-z0-9_-]{0,63}$")
private val EXPORT_WINDOWS_RESERVED_STEM = Regex("(?i)^(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])$")

internal fun explainExportApiError(error: ApiError): String = when {
  isUnsupportedVersionEndpoint(error) ->
    "目前的伺服器版本尚未支援匯出版本 ZIP，請升級伺服器後再試"
  error.code == "snapshot_not_found" ->
    "這個版本已不存在或已被清理，無法匯出"
  error.code == "snapshot_blobs_missing" ->
    "伺服器上這個版本有存檔遺失或損毀，無法匯出；請先從仍持有存檔的裝置重新同步補傳"
  error.code == "snapshot_not_completed" ->
    "只能匯出已完成或保留中的衝突版本"
  error.code == "validation_error" ->
    error.message?.takeIf { it.isNotBlank() } ?: "這個版本含有無法安全匯出的檔案路徑，伺服器已拒絕匯出"
  error.code == "storage_unavailable" ->
    "伺服器儲存區目前無法使用，請確認 NAS 狀態後重試"
  error.code == "token_invalid" || error.code == "token_expired" ->
    "登入已失效，請回到遊戲庫登出並重新登入"
  else -> error.message?.takeIf { it.isNotBlank() } ?: "匯出版本失敗（HTTP ${error.status}）"
}

fun suggestedExportFileName(gameName: String, snapshotId: String): String {
  val rawSlug = buildString {
    var lastDash = false
    var codePoints = 0
    var i = 0
    while (i < gameName.length && codePoints < 40) {
      val cp = gameName.codePointAt(i)
      i += Character.charCount(cp)
      val invalid = Character.isISOControl(cp) || cp == '/'.code || cp == '\\'.code ||
        cp == ':'.code || cp == '*'.code || cp == '?'.code || cp == '"'.code ||
        cp == '<'.code || cp == '>'.code || cp == '|'.code ||
        Character.isWhitespace(cp) || Character.isSpaceChar(cp)
      if (invalid) {
        if (!lastDash && isNotEmpty()) {
          append('-')
          lastDash = true
          codePoints++
        }
      } else {
        appendCodePoint(cp)
        lastDash = false
        codePoints++
      }
    }
  }.trim('-', '.', ' ')
  val safeSlug = if (rawSlug.isEmpty() || EXPORT_WINDOWS_RESERVED_STEM.matches(rawSlug)) "" else rawSlug
  val cleanId = snapshotId.filter { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '-' }
  val shortId = cleanId.take(8).ifEmpty { "snapshot" }
  return if (safeSlug.isEmpty()) {
    "savehub-${cleanId.take(36).ifEmpty { "snapshot" }}.zip"
  } else {
    "savehub-$safeSlug-$shortId.zip"
  }
}

fun buildExportScopeSummary(
  manifest: VerifiedExportManifest,
  knownTargetKeys: Collection<String>
): ExportScopeSummary {
  val covered = manifest.targetKeys
  val coveredSet = covered.toSet()
  val fileTargets = manifest.files.map { it.targetKey }.toSet()
  val emptyTargets = covered.filter { it !in fileTargets }
  val omitted = knownTargetKeys.distinct().filter { it !in coveredSet }.sorted()
  val warning = when {
    manifest.snapshotStatus == "conflicted" -> buildString {
      append("此版本為衝突版本，僅包含當時提交的目標（")
      append(if (covered.isEmpty()) "無" else covered.joinToString("、"))
      append("）。")
      if (omitted.isNotEmpty()) {
        append("未包含目前遊戲的「${omitted.joinToString("、")}」。")
      }
      append("實際匯出內容以 manifest.json 的 targetKeys 與 files 為準。")
    }
    omitted.isNotEmpty() -> buildString {
      append("此版本雖顯示為已完成，但僅涵蓋部分同步目標（")
      append(if (covered.isEmpty()) "無" else covered.joinToString("、"))
      append("），未包含目前遊戲的「${omitted.joinToString("、")}」（例如救回的衝突版本或舊設定時期的版本）。")
      append("實際匯出內容以 manifest.json 的 targetKeys 與 files 為準。")
    }
    else -> null
  }
  return ExportScopeSummary(
    coveredTargetKeys = covered,
    emptyTargetKeys = emptyTargets,
    omittedTargetKeys = omitted,
    snapshotStatus = manifest.snapshotStatus,
    partialWarning = warning
  )
}

fun formatExportSuccessMessage(result: ExportWriteResult): String = buildString {
  append("已匯出並驗證「${result.displayName}」（${result.manifest.files.size} 個檔案，")
  append("涵蓋目標：")
  append(if (result.scope.coveredTargetKeys.isEmpty()) "無" else result.scope.coveredTargetKeys.joinToString("、"))
  append("）。未修改本機存檔與同步基準。")
  if (result.scope.emptyTargetKeys.isNotEmpty()) {
    append("\n無檔案的目標（僅列於 manifest.json）：${result.scope.emptyTargetKeys.joinToString("、")}。")
  }
  result.scope.partialWarning?.let {
    append("\n注意：$it")
  }
}

private fun requireStrictString(obj: JSONObject, key: String, errorMessage: String): String {
  if (!obj.has(key) || obj.isNull(key)) throw VersionActionException(errorMessage)
  val raw = obj.get(key)
  if (raw !is String) throw VersionActionException(errorMessage)
  return raw
}

private fun requireExactInt(obj: JSONObject, key: String, errorMessage: String): Int {
  val value = requireExactLong(obj, key, errorMessage)
  if (value !in Int.MIN_VALUE.toLong()..Int.MAX_VALUE.toLong()) throw VersionActionException(errorMessage)
  return value.toInt()
}

private fun requireExactLong(obj: JSONObject, key: String, errorMessage: String): Long {
  if (!obj.has(key) || obj.isNull(key)) throw VersionActionException(errorMessage)
  val raw = obj.get(key)
  if (raw !is Number) throw VersionActionException(errorMessage)
  return when (raw) {
    is Int -> raw.toLong()
    is Long -> raw
    is Short -> raw.toLong()
    is Byte -> raw.toLong()
    else -> {
      val asDouble = raw.toDouble()
      val asLong = raw.toLong()
      if (!asDouble.isFinite() || asDouble != asLong.toDouble()) throw VersionActionException(errorMessage)
      asLong
    }
  }
}

private fun requireStrictObject(obj: JSONObject, key: String, errorMessage: String): JSONObject {
  if (!obj.has(key) || obj.isNull(key)) throw VersionActionException(errorMessage)
  val raw = obj.get(key)
  if (raw !is JSONObject) throw VersionActionException(errorMessage)
  return raw
}

private fun requireStrictArray(obj: JSONObject, key: String, errorMessage: String): JSONArray {
  if (!obj.has(key) || obj.isNull(key)) throw VersionActionException(errorMessage)
  val raw = obj.get(key)
  if (raw !is JSONArray) throw VersionActionException(errorMessage)
  return raw
}

private fun readBoundedBytes(input: InputStream, declaredSize: Long, maxBytes: Long, label: String): ByteArray {
  if (declaredSize > maxBytes) {
    throw VersionActionException("$label 超過大小上限（$maxBytes 位元組），已中止匯出")
  }
  val output = ByteArrayOutputStream()
  val buffer = ByteArray(16 * 1024)
  var total = 0L
  input.use { stream ->
    while (true) {
      val read = stream.read(buffer)
      if (read == -1) break
      if (read <= 0) throw VersionActionException("讀取 $label 失敗")
      if (read.toLong() > maxBytes - total) {
        throw VersionActionException("$label 超過大小上限（$maxBytes 位元組），已中止匯出")
      }
      total += read
      output.write(buffer, 0, read)
    }
  }
  if (declaredSize >= 0L && total != declaredSize) {
    throw VersionActionException("$label 解壓大小與 ZIP 標頭不符")
  }
  return output.toByteArray()
}

private fun decodeStrictUtf8(bytes: ByteArray, label: String): String = try {
  Charsets.UTF_8.newDecoder()
    .onMalformedInput(CodingErrorAction.REPORT)
    .onUnmappableCharacter(CodingErrorAction.REPORT)
    .decode(ByteBuffer.wrap(bytes))
    .toString()
} catch (e: CharacterCodingException) {
  throw VersionActionException("$label 不是有效的 UTF-8 內容", e)
}

private fun validateArchivePathSafety(archivePath: String) {
  if (archivePath.isEmpty() || archivePath == "manifest.json" || '\u0000' in archivePath ||
    '\\' in archivePath || archivePath.startsWith('/') || archivePath.endsWith('/') || "//" in archivePath
  ) {
    throw VersionActionException("匯出清單含有不安全的壓縮路徑「$archivePath」")
  }
  for (segment in archivePath.split('/')) {
    if (segment.isEmpty() || segment == "." || segment == "..") {
      throw VersionActionException("匯出清單含有不安全的壓縮路徑「$archivePath」")
    }
  }
}

// 以 ZipFile 檢查中央目錄、manifest formatVersion、重複項、項目集合、大小與逐項 SHA-256；絕不解壓至任何使用者路徑。
fun verifyExportZip(
  file: File,
  expectedGameId: String,
  expectedSnapshotId: String,
  limits: ExportLimits = ExportLimits(),
  verified: (Int) -> Unit = {}
): VerifiedExportManifest {
  if (!file.isFile || file.length() <= 0L) {
    throw VersionActionException("匯出暫存檔不存在或為空，已中止匯出")
  }
  if (file.length() > limits.maxArchiveBytes) {
    throw VersionActionException("匯出 ZIP 超過大小上限，已中止匯出")
  }

  try {
    ZipFile(file).use { zip ->
      val entries = LinkedHashMap<String, ZipEntry>()
      var firstEntryName: String? = null
      var entryCount = 0
      val enumeration = zip.entries()
      while (enumeration.hasMoreElements()) {
        val entry = enumeration.nextElement()
        entryCount++
        if (entryCount > limits.maxEntries + 1) {
          throw VersionActionException("匯出 ZIP 項目數超過上限（${limits.maxEntries} 個檔案）")
        }
        val name = entry.name
        if (firstEntryName == null) firstEntryName = name
        if (entry.isDirectory || name.endsWith("/")) {
          throw VersionActionException("匯出 ZIP 包含不允許的目錄項目「$name」")
        }
        if (entries.put(name, entry) != null) {
          throw VersionActionException("匯出 ZIP 含有重複項目「$name」")
        }
      }

      val manifestEntry = entries["manifest.json"]
      if (manifestEntry == null || firstEntryName != "manifest.json") {
        throw VersionActionException("匯出 ZIP 缺少首位 manifest.json，檔案不完整")
      }

      val manifestBytes = readBoundedBytes(
        zip.getInputStream(manifestEntry),
        manifestEntry.size,
        limits.maxManifestBytes,
        "manifest.json"
      )
      val manifestText = decodeStrictUtf8(manifestBytes, "manifest.json")
      val root = try {
        JSONObject(manifestText)
      } catch (e: JSONException) {
        throw VersionActionException("manifest.json JSON 格式無效", e)
      }

      val formatVersion = requireExactInt(root, "formatVersion", "manifest.json 缺少有效的 formatVersion")
      if (formatVersion != 1) {
        throw VersionActionException("不支援的匯出格式版本（formatVersion=$formatVersion）")
      }
      val exportedAt = requireStrictString(root, "exportedAt", "manifest.json 缺少 exportedAt")
      try {
        instantOf(exportedAt)
      } catch (e: Exception) {
        throw VersionActionException("manifest.json 的 exportedAt 格式無效", e)
      }

      val gameObj = requireStrictObject(root, "game", "manifest.json 缺少 game 資訊")
      val gameId = requireStrictString(gameObj, "id", "manifest.json 缺少 game.id")
      val gameName = requireStrictString(gameObj, "name", "manifest.json 缺少 game.name")
      if (gameId != expectedGameId) {
        throw VersionActionException("匯出檔的遊戲識別碼與所選遊戲不符")
      }

      val snapshotObj = requireStrictObject(root, "snapshot", "manifest.json 缺少 snapshot 資訊")
      val snapshotId = requireStrictString(snapshotObj, "id", "manifest.json 缺少 snapshot.id")
      val snapshotGameId = requireStrictString(snapshotObj, "gameId", "manifest.json 缺少 snapshot.gameId")
      val snapshotStatus = requireStrictString(snapshotObj, "status", "manifest.json 缺少 snapshot.status")
      val snapshotFileCount = requireExactInt(snapshotObj, "fileCount", "manifest.json 缺少 snapshot.fileCount")
      if (snapshotId != expectedSnapshotId || snapshotGameId != expectedGameId) {
        throw VersionActionException("匯出檔的版本識別碼與所選版本不符")
      }
      if (snapshotStatus != "completed" && snapshotStatus != "conflicted") {
        throw VersionActionException("匯出檔的版本狀態無效（$snapshotStatus）")
      }
      val snapshotVersion = try {
        versionOf(snapshotObj)
      } catch (e: Exception) {
        throw VersionActionException("manifest.json 的 snapshot 摘要無效", e)
      }

      val targetKeysArr = requireStrictArray(root, "targetKeys", "manifest.json 缺少 targetKeys")
      val targetKeys = ArrayList<String>(targetKeysArr.length())
      val targetKeySet = HashSet<String>(targetKeysArr.length())
      for (i in 0 until targetKeysArr.length()) {
        val rawKey = targetKeysArr.opt(i)
        if (rawKey !is String || !EXPORT_TARGET_KEY_REGEX.matches(rawKey)) {
          throw VersionActionException("manifest.json 含有無效的同步目標代號")
        }
        if (!targetKeySet.add(rawKey)) {
          throw VersionActionException("manifest.json 含有重複的同步目標代號「$rawKey」")
        }
        targetKeys += rawKey
      }

      val filesArr = requireStrictArray(root, "files", "manifest.json 缺少 files")
      if (filesArr.length() > limits.maxEntries) {
        throw VersionActionException("匯出清單檔案數超過上限（${limits.maxEntries} 個）")
      }
      if (filesArr.length() != snapshotFileCount) {
        throw VersionActionException("manifest.json 檔案數與 snapshot.fileCount 不符")
      }

      val declaredFiles = ArrayList<VerifiedExportFile>(filesArr.length())
      val declaredArchivePaths = HashSet<String>(filesArr.length())
      val targetKinds = HashMap<String, Boolean>() // true = directory, false = file
      val targetFoldedPaths = HashMap<String, MutableMap<String, Pair<String, Boolean>>>()
      var declaredTotalBytes = 0L

      for (i in 0 until filesArr.length()) {
        val item = filesArr.opt(i) as? JSONObject
          ?: throw VersionActionException("manifest.json 的 files[$i] 格式無效")
        val archivePath = requireStrictString(item, "archivePath", "manifest.json 缺少 files[$i].archivePath")
        val targetKey = requireStrictString(item, "targetKey", "manifest.json 缺少 files[$i].targetKey")
        val path = requireStrictString(item, "path", "manifest.json 缺少 files[$i].path")
        val hash = requireStrictString(item, "hash", "manifest.json 缺少 files[$i].hash")
        val size = requireExactLong(item, "size", "manifest.json 缺少 files[$i].size")
        val modifiedAt = requireStrictString(item, "modifiedAt", "manifest.json 缺少 files[$i].modifiedAt")
        try {
          instantOf(modifiedAt)
        } catch (e: Exception) {
          throw VersionActionException("manifest.json 的 files[$i].modifiedAt 格式無效", e)
        }
        if (targetKey !in targetKeySet) {
          throw VersionActionException("匯出清單檔案「$archivePath」引用了未列入 targetKeys 的目標「$targetKey」")
        }
        validateArchivePathSafety(archivePath)
        if (!declaredArchivePaths.add(archivePath)) {
          throw VersionActionException("manifest.json 含有重複的 archivePath「$archivePath」")
        }

        if (path == ".") {
          if (archivePath != "file-$targetKey") {
            throw VersionActionException("單檔目標「$targetKey」的壓縮路徑不符：「$archivePath」")
          }
          val previousKind = targetKinds.put(targetKey, false)
          if (previousKind != null) {
            throw VersionActionException("同步目標「$targetKey」同時包含多個單檔或混合類型項目")
          }
        } else {
          if (archivePath != "dir-$targetKey/$path") {
            throw VersionActionException("目錄目標「$targetKey」的壓縮路徑不符：「$archivePath」")
          }
          val previousKind = targetKinds.put(targetKey, true)
          if (previousKind == false) {
            throw VersionActionException("同步目標「$targetKey」同時包含單檔與目錄項目")
          }
          if (path.codePointCount(0, path.length) !in 1..1024) {
            throw VersionActionException("匯出清單路徑長度無效：「$path」")
          }
          val names = targetFoldedPaths.getOrPut(targetKey) { HashMap() }
          val parts = path.split('/')
          var prefix = ""
          for ((index, segment) in parts.withIndex()) {
            prefix = childPath(prefix, segment)
            try {
              portable(segment, prefix)
            } catch (e: IllegalArgumentException) {
              throw VersionActionException("匯出清單含有不安全路徑「$path」", e)
            }
            val isDir = index != parts.lastIndex
            val prev = names.put(fold(prefix), prefix to isDir)
            if (prev != null && !(isDir && prev.first == prefix && prev.second)) {
              throw VersionActionException("匯出清單含有重複、僅大小寫不同或類型衝突的路徑「$prefix」")
            }
          }
        }

        try {
          Blob(hash, size)
        } catch (e: IllegalArgumentException) {
          throw VersionActionException("匯出清單檔案「$archivePath」的摘要或大小無效", e)
        }
        if (size > limits.maxEntryBytes) {
          throw VersionActionException("匯出檔案「$archivePath」超過單檔大小上限，已中止匯出")
        }
        if (size > limits.maxTotalUncompressedBytes - declaredTotalBytes) {
          throw VersionActionException("匯出檔解壓總大小超過上限，已中止匯出")
        }
        declaredTotalBytes += size
        declaredFiles += VerifiedExportFile(archivePath, targetKey, path, hash, size, modifiedAt)
      }

      if (snapshotObj.has("totalBytes") && !snapshotObj.isNull("totalBytes")) {
        val summaryBytes = requireExactLong(snapshotObj, "totalBytes", "manifest.json 的 snapshot.totalBytes 無效")
        if (summaryBytes != declaredTotalBytes) {
          throw VersionActionException("manifest.json 的總大小與檔案清單加總不符")
        }
      }

      val zipDataPaths = entries.keys - "manifest.json"
      val missing = declaredArchivePaths - zipDataPaths
      if (missing.isNotEmpty()) {
        throw VersionActionException("匯出 ZIP 缺少清單中的檔案（例如 ${missing.first()}）")
      }
      val extra = zipDataPaths - declaredArchivePaths
      if (extra.isNotEmpty()) {
        throw VersionActionException("匯出 ZIP 含有清單未列出的多餘檔案（例如 ${extra.first()}）")
      }

      // 逐項串流解壓計算實際大小與 SHA-256，不寫出任何解壓檔案。
      val buffer = ByteArray(64 * 1024)
      var totalVerifiedBytes = 0L
      for (declared in declaredFiles) {
        val entry = checkNotNull(entries[declared.archivePath])
        if (entry.size >= 0L && entry.size != declared.size) {
          throw VersionActionException("匯出項目「${declared.archivePath}」標頭大小與清單不符")
        }
        val digest = MessageDigest.getInstance("SHA-256")
        var actualSize = 0L
        zip.getInputStream(entry).use { input ->
          while (true) {
            val read = input.read(buffer)
            if (read == -1) break
            if (read <= 0) throw VersionActionException("讀取匯出項目「${declared.archivePath}」失敗")
            val chunk = read.toLong()
            if (chunk > declared.size - actualSize ||
              chunk > limits.maxEntryBytes - actualSize ||
              chunk > limits.maxTotalUncompressedBytes - totalVerifiedBytes - actualSize
            ) {
              throw VersionActionException("匯出項目「${declared.archivePath}」解壓大小超過預期或資源上限")
            }
            actualSize += chunk
            digest.update(buffer, 0, read)
            verified(read)
          }
        }
        if (actualSize != declared.size) {
          throw VersionActionException("匯出項目「${declared.archivePath}」解壓大小與清單不符")
        }
        val actualHash = digest.digest().hex()
        if (actualHash != declared.hash) {
          throw VersionActionException("匯出項目「${declared.archivePath}」未通過 SHA-256 驗證")
        }
        totalVerifiedBytes += actualSize
      }

      return VerifiedExportManifest(
        formatVersion = formatVersion,
        exportedAt = exportedAt,
        gameId = gameId,
        gameName = gameName,
        snapshot = snapshotVersion,
        snapshotStatus = snapshotStatus,
        targetKeys = targetKeys,
        files = declaredFiles,
        totalUncompressedBytes = totalVerifiedBytes
      )
    }
  } catch (e: VersionActionException) {
    throw e
  } catch (e: ZipException) {
    throw VersionActionException("匯出 ZIP 不完整或中央目錄損毀，已中止匯出", e)
  } catch (e: EOFException) {
    throw VersionActionException("匯出 ZIP 內容被截斷，已中止匯出", e)
  } catch (e: IOException) {
    throw VersionActionException("驗證匯出 ZIP 時讀取失敗，已中止匯出", e)
  }
}

private class ExportStreamHandler(
  private val destination: File,
  private val limits: ExportLimits,
  private val transfer: Transfer?
) : StreamHandler {
  var archiveBlob: Blob? = null
    private set

  override fun configure(connection: HttpsURLConnection) {
    connection.readTimeout = 120_000
    connection.setRequestProperty("Accept-Encoding", "identity")
  }

  override fun receive(connection: HttpsURLConnection, status: Int) {
    check(status == 200) { "伺服器回傳非預期的匯出狀態（HTTP $status）" }
    val contentType = connection.contentType?.substringBefore(';')?.trim()?.lowercase().orEmpty()
    check(contentType.isEmpty() || contentType == "application/zip" || contentType == "application/octet-stream") {
      "伺服器回傳非 ZIP 內容類型（$contentType），已中止匯出"
    }
    val encodings = parseContentEncodings(connection.headerFields)
    check(encodings.isEmpty() || encodings == listOf("gzip")) {
      "伺服器回傳不支援的內容編碼（${encodings.joinToString(", ")}），已中止匯出"
    }
    val gzip = encodings == listOf("gzip")
    val expectedLength = connection.contentLengthLong
    if (!gzip && expectedLength > limits.maxArchiveBytes) {
      throw VersionActionException("匯出 ZIP 超過大小上限，已中止下載")
    }
    val digest = MessageDigest.getInstance("SHA-256")
    val buffer = ByteArray(64 * 1024)
    var written = 0L
    try {
      connection.inputStream.use { raw ->
        (if (gzip) GZIPInputStream(raw) else raw).use { input ->
          FileOutputStream(destination, false).use { output ->
            while (true) {
              val read = input.read(buffer)
              if (read == -1) break
              if (read <= 0) throw IOException("匯出串流讀取失敗")
              val chunk = read.toLong()
              if (chunk > limits.maxArchiveBytes - written) {
                throw VersionActionException("匯出 ZIP 超過大小上限，已中止下載")
              }
              output.write(buffer, 0, read)
              digest.update(buffer, 0, read)
              written += chunk
              transfer?.advance(chunk)
            }
            output.flush()
            output.fd.sync()
          }
        }
      }
    } catch (e: ZipException) {
      throw VersionActionException("匯出傳輸中斷或壓縮串流損毀，已中止並清理暫存", e)
    } catch (e: EOFException) {
      throw VersionActionException("匯出傳輸中斷，檔案不完整，已中止並清理暫存", e)
    }
    if (written <= 0L) {
      throw VersionActionException("伺服器回傳空的匯出內容，已中止匯出")
    }
    if (!gzip && expectedLength >= 0L && written != expectedLength) {
      throw VersionActionException("匯出傳輸中斷，接收長度與回應不符，已中止並清理暫存")
    }
    archiveBlob = Blob(digest.digest().hex(), written)
  }
}

class SnapshotExporter(
  context: Context,
  private val api: Api,
  private val limits: ExportLimits = ExportLimits()
) {
  private val stagingDir = File(context.cacheDir, "savehub-exports")

  fun cleanupAll() {
    stagingDir.listFiles()?.forEach { runCatching { it.deleteRecursively() } }
  }

  fun cleanup(staged: StagedExport?) {
    if (staged != null) runCatching { staged.tempFile.delete() }
  }

  // 先串流至應用程式私有快取目錄並完成全部 ZipFile 校驗，驗證通過後才交由使用者透過 SAF 建立新檔寫出。
  fun downloadAndVerify(game: Game, version: Version, knownTargets: List<Target>): StagedExport {
    check(stagingDir.isDirectory || stagingDir.mkdirs()) { "無法建立私有匯出暫存目錄" }
    cleanupAll()
    val tempFile = File(stagingDir, "export-${UUID.randomUUID()}.zip.tmp")
    val transfer = api.transfer.value
    try {
      // ZIP 大小事先未知，以未壓縮大小估算；下載與驗證共用同一段進度。
      transfer?.begin(version.totalBytes)
      val handler = ExportStreamHandler(tempFile, limits, transfer)
      try {
        api.getStream("/snapshots/${version.id}/export", handler)
      } catch (e: ApiError) {
        if (isSessionExpiredError(e)) throw e
        throw VersionActionException(explainExportApiError(e), e)
      } catch (e: IOException) {
        throw VersionActionException("匯出下載中斷，已清除暫存檔；請檢查網路與手機剩餘空間後重試", e)
      }
      val archiveBlob = checkNotNull(handler.archiveBlob) { "匯出傳輸未完成，已中止匯出" }
      val manifest = verifyExportZip(tempFile, game.id, version.id, limits) { transfer?.advance(it.toLong()) }
      val scope = buildExportScopeSummary(manifest, knownTargets.map { it.key })
      return StagedExport(
        tempFile = tempFile,
        archiveBlob = archiveBlob,
        suggestedFileName = suggestedExportFileName(game.name, version.id),
        manifest = manifest,
        scope = scope
      )
    } catch (e: Exception) {
      runCatching { tempFile.delete() }
      if (e is TransferCancelled) throw VersionActionException("已取消匯出，暫存檔已清除", e)
      throw e
    }
  }

  private fun querySafMeta(resolver: ContentResolver, uri: Uri): Pair<String?, Long?> {
    val projection = arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
    return runCatching {
      resolver.query(uri, projection, null, null, null)?.use { cursor ->
        if (!cursor.moveToFirst()) return@use null to null
        val nameIndex = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
        val sizeIndex = cursor.getColumnIndex(OpenableColumns.SIZE)
        val name = if (nameIndex >= 0 && !cursor.isNull(nameIndex)) cursor.getString(nameIndex) else null
        val size = if (sizeIndex >= 0 && !cursor.isNull(sizeIndex)) cursor.getLong(sizeIndex) else null
        name to size
      } ?: (null to null)
    }.getOrDefault(null to null)
  }

  // null 代表無法讀取，不能確認是否為空。
  private fun isEmpty(resolver: ContentResolver, uri: Uri, size: Long?): Boolean? =
    if ((size ?: 0L) > 0L) false
    else runCatching { resolver.openInputStream(uri)?.use { it.read() == -1 } }.getOrNull()

  // SAF 不會告知檔案是新建還是既有。只清除確定為空、且沿用建議檔名格式的檔案，避免誤刪使用者的 0 位元組檔。
  fun deleteLeftover(resolver: ContentResolver, uri: Uri): Boolean {
    val (name, size) = querySafMeta(resolver, uri)
    return name != null && name.startsWith("savehub-") && ".zip" in name && isEmpty(resolver, uri, size) == true &&
      runCatching { DocumentsContract.deleteDocument(resolver, uri) }.getOrDefault(false)
  }

  // 不同供應者可能指向同一個實體資料夾，但無法可靠辨識；這種情況只靠匯出對話框提醒。
  private fun insideBinding(resolver: ContentResolver, uri: Uri, bindings: List<Binding>): Boolean {
    val id = runCatching { DocumentsContract.getDocumentId(uri) }.getOrNull() ?: return false
    return bindings.any { binding ->
      val root = Uri.parse(binding.root)
      root.authority == uri.authority && (id == binding.documentId ||
        runCatching { Documents(resolver, root).contains(binding.documentId, id) }.getOrDefault(false))
    }
  }

  // 寫入 SAF 新建檔案並讀回比對長度與 SHA-256；不動既有非空檔案，失敗時嘗試刪除新建檔並明確回報供應者限制。
  fun writeToSaf(
    resolver: ContentResolver, uri: Uri, staged: StagedExport, bindings: List<Binding>
  ): ExportWriteResult {
    val (queriedName, queriedSize) = querySafMeta(resolver, uri)
    val displayName = queriedName?.takeIf { it.isNotBlank() } ?: staged.suggestedFileName
    val leftoverHint = "若「$displayName」是剛建立的空檔，請確認後手動刪除。"
    if (insideBinding(resolver, uri, bindings)) {
      throw RejectedDestinationException(
        "所選位置在已綁定的存檔位置內，ZIP 可能被當成存檔同步，因此未寫入；請改選其他位置。" +
          if (deleteLeftover(resolver, uri)) "" else leftoverHint
      )
    }
    when (isEmpty(resolver, uri, queriedSize)) {
      true -> Unit
      false -> throw RejectedDestinationException(
        "「$displayName」已有內容，為避免覆寫已停止寫入；請改用新檔名或其他位置"
      )
      null -> throw RejectedDestinationException(
        "無法讀取「$displayName」以確認是否為空，為避免覆寫已停止寫入；請改用其他位置。該處可能殘留空檔，$leftoverHint"
      )
    }

    val transfer = api.transfer.value
    val advance: (Int) -> Unit = { transfer?.advance(it.toLong()) }
    var opened = false
    try {
      // 重算暫存檔雜湊、寫入、讀回驗證各處理一次完整的 ZIP，都可取消。
      transfer?.begin(staged.archiveBlob.size * 3)
      if (!staged.archiveBlob.matches(staged.tempFile, advance)) {
        throw VersionActionException("暫存的已驗證匯出檔已遺失或遭系統清除，請重新匯出")
      }
      staged.tempFile.inputStream().use { input ->
        val output = checkNotNull(resolver.openOutputStream(uri, "wt")) {
          "檔案供應者無法開啟「$displayName」進行寫入"
        }
        opened = true
        output.use { out ->
          input.copyExactly(out, staged.archiveBlob.size, advance)
          out.flush()
          if (out is FileOutputStream) {
            try {
              out.fd.sync()
            } catch (_: SyncFailedException) {
              // 部分 SAF 供應者不支援 fsync，改以下方讀回校驗確認完整性。
            }
          }
        }
      }
      val written = checkNotNull(resolver.openInputStream(uri)) {
        "寫入後無法讀回「$displayName」進行完整性驗證"
      }.use { it.digest(advance) }
      check(written == staged.archiveBlob) {
        "寫入「$displayName」後讀回的長度或 SHA-256 與驗證結果不符"
      }
    } catch (e: Exception) {
      // 開啟寫入後，檔案內只會有這次的內容；在那之前仍可能是使用者既有的空檔。
      val deleted = if (opened) runCatching { DocumentsContract.deleteDocument(resolver, uri) }.getOrDefault(false)
        else deleteLeftover(resolver, uri)
      val cleanupNote = when {
        deleted -> "已自動清除未完成的輸出檔，原本的遊戲存檔未受影響。"
        opened ->
          "此檔案供應者不支援自動清除或刪除失敗，請至所選位置手動刪除未完成的「$displayName」；原本的遊戲存檔未受影響。"
        else -> leftoverHint
      }
      val reason = when (e) {
        is TransferCancelled -> "已取消"
        is SecurityException -> "寫入或讀取權限不足"
        is IOException -> e.message?.takeIf { it.isNotBlank() }
          ?: "寫入裝置儲存空間失敗（請檢查剩餘空間與檔案供應者限制）"
        else -> e.message?.takeIf { it.isNotBlank() } ?: "匯出寫入失敗"
      }
      throw VersionActionException("匯出 ZIP 寫入失敗：$reason。$cleanupNote", e)
    }

    return ExportWriteResult(
      displayName = displayName,
      archiveSize = staged.archiveBlob.size,
      manifest = staged.manifest,
      scope = staged.scope
    )
  }
}
