package io.savehub.android

import kotlinx.coroutines.CancellationException
import org.json.JSONArray
import org.json.JSONObject
import java.util.Locale

internal fun JSONObject.optNullableString(key: String): String? =
  if (!has(key) || isNull(key)) null else getString(key)

internal fun JSONObject.optNullableLong(key: String): Long? =
  if (!has(key) || isNull(key)) null else getLong(key)

internal fun List<String>.toJsonArray(): JSONArray = JSONArray().apply { forEach(::put) }

fun parseStoredPatterns(json: String): List<String> {
  if (json.isBlank()) return emptyList()
  val array = JSONArray(json)
  return List(array.length()) { array.getString(it) }
}

/**
 * 解析多行篩選規則輸入；若某行與既有的舊規則完全相符則原樣保留，否則去除首尾空白。
 */
fun parsePatternLines(raw: String, preserveVerbatim: Set<String> = emptySet()): List<String> =
  raw.split('\n').mapNotNull { line ->
    val stripped = line.removeSuffix("\r")
    when {
      stripped.isBlank() -> null
      stripped in preserveVerbatim -> stripped
      else -> stripped.trim()
    }
  }

/**
 * 檢查是否屬於跨平台解讀一致的 GlobPattern 子集（須與 server portableGlob 及 Scanner.kt 一致）。
 */
fun isPortableGlob(pattern: String): Boolean {
  if (pattern.isEmpty() || pattern.isBlank()) return false
  if (pattern.codePointCount(0, pattern.length) > 256 || '\u0000' in pattern) return false
  val body = pattern.removePrefix("**/").removeSuffix("/**")
  if (body.isEmpty() || body.any { it in "?[]{}\\" }) return false
  return body.split('/').all { segment ->
    segment.isNotEmpty() && segment.count { it == '*' } <= 1
  }
}

fun legacyPatterns(patterns: List<String>): List<String> = patterns.filterNot(::isPortableGlob)

data class PatternValidationResult(
  val valid: Boolean,
  val error: String? = null,
  val keptLegacy: List<String> = emptyList()
)

/**
 * 驗證同步目標單一欄位（includePatterns 或 excludePatterns）的篩選規則。
 * 依 OpenAPI 契約：新規則須符合 GlobPattern；該欄位原本就有的舊規則可原樣送回以利逐步替換。
 */
fun validateTargetPatterns(
  fieldLabel: String,
  patterns: List<String>,
  originalPatterns: List<String>
): PatternValidationResult {
  if (patterns.size > 100) {
    return PatternValidationResult(false, "$fieldLabel 最多 100 筆規則")
  }
  val stored = originalPatterns.toSet()
  val kept = mutableListOf<String>()
  for (pattern in patterns) {
    if (pattern.isBlank() || pattern.codePointCount(0, pattern.length) > 256 || '\u0000' in pattern) {
      return PatternValidationResult(false, "$fieldLabel 的規則長度須為 1 到 256 個字元，且不可含無效字元")
    }
    if (isPortableGlob(pattern)) continue
    if (pattern in stored) {
      kept += pattern
    } else {
      return PatternValidationResult(
        false,
        "$fieldLabel 的規則「$pattern」不符合跨平台語法：只支援一般名稱與 /、每段最多一個 *、開頭 **/ 與結尾 /**，不支援 ?、[]、{} 與 \\（例如 *.{sav,dat} 請拆成 *.sav 與 *.dat）"
      )
    }
  }
  return PatternValidationResult(true, keptLegacy = kept)
}

data class StorageInfo(
  val status: String,
  val usedBytes: Long,
  val freeBytes: Long,
  val totalBytes: Long,
  val quotaBytes: Long? = null,
  val quotaUsedBytes: Long? = null,
  val hasQuotaInfo: Boolean = false
) {
  val quotaRatio: Double?
    get() {
      val limit = quotaBytes ?: return null
      val used = quotaUsedBytes ?: return null
      if (limit <= 0L) return 1.0
      return used.toDouble() / limit.toDouble()
    }

  val isQuotaExceeded: Boolean
    get() {
      val limit = quotaBytes ?: return false
      val used = quotaUsedBytes ?: return false
      return used >= limit
    }

  val isQuotaNearLimit: Boolean
    get() {
      val ratio = quotaRatio ?: return false
      return ratio >= 0.8 && !isQuotaExceeded
    }

  val statusLabel: String
    get() = when (status) {
      "ok" -> "正常"
      "low_space" -> "空間不足（暫停上傳）"
      "unavailable" -> "儲存區無法使用"
      else -> status
    }

  val uploadBlockedReason: String?
    get() = when {
      status == "unavailable" -> "伺服器儲存區無法使用，目前無法上傳或下載"
      status == "low_space" -> "伺服器 NAS 剩餘空間不足，目前無法上傳"
      isQuotaExceeded -> "已達使用者儲存配額上限，上傳將會因超過配額而被拒絕"
      else -> null
    }
}

fun parseStorageStatus(data: JSONObject): StorageInfo {
  val status = data.getString("status")
  require(status.isNotBlank()) { "伺服器儲存狀態無效" }
  val usedBytes = data.getLong("usedBytes")
  val freeBytes = data.getLong("freeBytes")
  val totalBytes = data.getLong("totalBytes")
  require(usedBytes >= 0L && freeBytes >= 0L && totalBytes >= 0L) { "伺服器儲存容量數值無效" }
  val hasQuotaInfo = data.has("quotaBytes") || data.has("quotaUsedBytes")
  val quotaBytes = data.optNullableLong("quotaBytes")
  val quotaUsedBytes = data.optNullableLong("quotaUsedBytes")
  require((quotaBytes == null || quotaBytes >= 0L) && (quotaUsedBytes == null || quotaUsedBytes >= 0L)) {
    "伺服器儲存配額數值無效"
  }
  return StorageInfo(
    status = status,
    usedBytes = usedBytes,
    freeBytes = freeBytes,
    totalBytes = totalBytes,
    quotaBytes = quotaBytes,
    quotaUsedBytes = quotaUsedBytes,
    hasQuotaInfo = hasQuotaInfo
  )
}

fun formatByteCount(bytes: Long): String {
  val safe = bytes.coerceAtLeast(0L)
  val kb = 1024.0
  val mb = kb * 1024.0
  val gb = mb * 1024.0
  val tb = gb * 1024.0
  return when {
    safe < 1024L -> "$safe B"
    safe < 1024L * 1024L -> String.format(Locale.US, "%.1f KB", safe / kb)
    safe < 1024L * 1024L * 1024L -> String.format(Locale.US, "%.2f MB", safe / mb)
    safe < 1024L * 1024L * 1024L * 1024L -> String.format(Locale.US, "%.2f GB", safe / gb)
    else -> String.format(Locale.US, "%.2f TB", safe / tb)
  }
}

data class DeviceInfo(
  val id: String,
  val name: String,
  val platform: String,
  val lastSeenAt: String,
  val createdAt: String,
  val isCurrent: Boolean
) {
  val platformLabel: String
    get() = when (platform) {
      "windows" -> "Windows"
      "linux" -> "Linux"
      "android" -> "Android"
      else -> platform
    }
}

fun parseDeviceList(data: JSONObject, currentDeviceId: String): List<DeviceInfo> =
  data.getJSONArray("devices").objects().map { item ->
    val id = item.getString("id")
    DeviceInfo(
      id = id,
      name = item.getString("name"),
      platform = item.getString("platform"),
      lastSeenAt = item.getString("lastSeenAt"),
      createdAt = item.getString("createdAt"),
      isCurrent = id == currentDeviceId
    )
  }.sortedByDescending { it.isCurrent }

data class DeletedGame(
  val id: String,
  val name: String,
  val deletedAt: String?,
  val latestDevice: String?,
  val latestAt: String?,
  val fileCount: Int
)

fun parseDeletedGame(data: JSONObject): DeletedGame {
  val latest = data.optJSONObject("latest")
  return DeletedGame(
    id = data.getString("id"),
    name = data.getString("name"),
    deletedAt = data.optNullableString("deletedAt"),
    latestDevice = latest?.optNullableString("deviceName"),
    latestAt = latest?.optNullableString("completedAt"),
    fileCount = latest?.optInt("fileCount", 0) ?: 0
  )
}

// 舊伺服器若忽略 deleted=true，會把現存遊戲一併列出；只有帶刪除時間的項目才可救回。
internal fun recoverableDeletedGames(games: List<JSONObject>) =
  games.map(::parseDeletedGame).filter { !it.deletedAt.isNullOrBlank() }

data class RetentionInfo(
  val gameId: String,
  val maxSnapshots: Int,
  val keepDailyDays: Int
)

fun parseRetention(data: JSONObject): RetentionInfo {
  val maxSnapshots = data.getInt("maxSnapshots")
  val keepDailyDays = data.getInt("keepDailyDays")
  require(maxSnapshots in 1..1000 && keepDailyDays in 0..365) { "伺服器回傳的保留策略超出預期範圍" }
  return RetentionInfo(data.getString("gameId"), maxSnapshots, keepDailyDays)
}

data class RetentionValidation(
  val maxSnapshots: Int? = null,
  val keepDailyDays: Int? = null,
  val error: String? = null,
  val lowersRetention: Boolean = false
)

fun validateRetention(
  maxSnapshotsText: String,
  keepDailyDaysText: String,
  current: RetentionInfo? = null
): RetentionValidation {
  val maxSnapshots = maxSnapshotsText.trim().toIntOrNull()
  if (maxSnapshots == null || maxSnapshots !in 1..1000) {
    return RetentionValidation(error = "最大保留版數必須為 1 到 1000 的整數")
  }
  val keepDailyDays = keepDailyDaysText.trim().toIntOrNull()
  if (keepDailyDays == null || keepDailyDays !in 0..365) {
    return RetentionValidation(error = "每日保留天數必須為 0 到 365 的整數（0 為關閉）")
  }
  val lowers = current != null && (maxSnapshots < current.maxSnapshots || keepDailyDays < current.keepDailyDays)
  return RetentionValidation(
    maxSnapshots = maxSnapshots,
    keepDailyDays = keepDailyDays,
    lowersRetention = lowers
  )
}

fun validateGameName(raw: String): String? {
  val trimmed = raw.trim()
  if (trimmed.isEmpty()) return "請輸入遊戲名稱"
  if (trimmed.codePointCount(0, trimmed.length) > 128) return "遊戲名稱最多 128 個字元"
  if ('\u0000' in trimmed) return "遊戲名稱含有無效字元"
  return null
}

fun validatePasswordChange(currentPassword: String, newPassword: String, confirmPassword: String): String? {
  if (currentPassword.isEmpty()) return "請輸入目前密碼"
  if (newPassword.codePointCount(0, newPassword.length) !in 8..128) return "新密碼長度必須為 8 到 128 個字元"
  if ('\u0000' in newPassword) return "新密碼含有無效字元"
  if (newPassword != confirmPassword) return "兩次輸入的新密碼不一致"
  return null
}

fun isSessionExpiredError(error: Throwable): Boolean =
  error is ApiError && (error.code == "token_invalid" || error.code == "token_expired")

/**
 * 將伺服器管理與儲存配額相關的 API 錯誤轉換為人可讀提示；非此範圍的錯誤回傳 null 交由既有邏輯處理。
 */
fun explainServerSettingsError(error: Throwable): String? {
  if (error !is ApiError) return null
  return when (error.code) {
    "token_invalid", "token_expired" -> "登入已失效，請登出並重新登入。本機存檔與備份不受影響。"
    "quota_exceeded" -> "已超過使用者儲存配額，已停止上傳。請在「伺服器與帳號管理」檢視配額用量、調整保留策略，或等待寬限期清理後再試。"
    "invalid_credentials" -> error.message?.takeIf { it.isNotBlank() } ?: "帳號或密碼錯誤"
    "rate_limited" -> "操作過於頻繁，請稍候再試"
    "game_not_found" -> "找不到指定遊戲，可能已被刪除或已過救回寬限期"
    "sync_target_not_found" -> "找不到指定同步目標，可能已被其他裝置移除"
    "duplicate_sync_target" -> "此遊戲已有相同代號的同步目標"
    "device_not_found" -> "找不到指定裝置，可能已被撤銷"
    "storage_full" -> "伺服器 NAS 剩餘空間不足，請先清理空間後再上傳"
    "storage_unavailable" -> "伺服器儲存區無法使用，請檢查 NAS 狀態"
    "server_busy" -> "伺服器忙碌中，請稍後重試"
    "validation_error" -> error.message?.takeIf { it.isNotBlank() } ?: "輸入內容不符合伺服器規則"
    else -> null
  }
}

data class ServerSettingsState(
  val storage: StorageInfo? = null,
  val storageError: String? = null,
  val devices: List<DeviceInfo> = emptyList(),
  val devicesError: String? = null,
  val deletedGames: List<DeletedGame> = emptyList(),
  val deletedGamesError: String? = null,
  val pendingUploadGames: List<String> = emptyList(),
  val sessionExpired: Boolean = false
)

data class GameSettingsState(
  val gameId: String,
  val retention: RetentionInfo? = null,
  val retentionError: String? = null,
  val hasPendingUpload: Boolean = false,
  val sessionExpired: Boolean = false
)

class ServerSettingsClient(private val api: Api, private val account: Account) {
  fun fetchStorage(): StorageInfo = parseStorageStatus(api.json("GET", "/storage"))

  fun fetchDevices(): List<DeviceInfo> = parseDeviceList(api.json("GET", "/devices"), account.deviceId)

  fun revokeDevice(deviceId: String) {
    api.json("DELETE", "/devices/$deviceId")
  }

  fun changePassword(currentPassword: String, newPassword: String) {
    val error = validatePasswordChange(currentPassword, newPassword, newPassword)
    require(error == null) { error ?: "密碼格式錯誤" }
    val body = JSONObject()
      .put("currentPassword", currentPassword)
      .put("newPassword", newPassword)
    api.json("POST", "/auth/password", body)
  }

  fun fetchDeletedGames(): List<DeletedGame> {
    val deleted = mutableListOf<DeletedGame>()
    var page = 1
    do {
      val data = api.json("GET", "/games?deleted=true&page=$page&perPage=100")
      deleted += recoverableDeletedGames(data.getJSONArray("games").objects())
      page++
    } while (page <= data.getJSONObject("meta").getInt("totalPages"))
    return deleted.distinctBy { it.id }
  }

  fun restoreGame(gameId: String): String {
    val data = api.json("POST", "/games/$gameId/restore")
    check(data.getString("id") == gameId) { "伺服器回傳的遊戲資料不符，請重新整理" }
    return data.getString("name")
  }

  fun renameGame(gameId: String, name: String) {
    val error = validateGameName(name)
    require(error == null) { error ?: "遊戲名稱格式錯誤" }
    val data = api.json("PUT", "/games/$gameId", JSONObject().put("name", name.trim()))
    check(data.getString("id") == gameId) { "伺服器回傳的遊戲資料不符，請重新整理" }
  }

  fun deleteGame(gameId: String) {
    api.json("DELETE", "/games/$gameId")
  }

  fun fetchRetention(gameId: String): RetentionInfo {
    val info = parseRetention(api.json("GET", "/games/$gameId/retention"))
    check(info.gameId == gameId) { "伺服器回傳的保留策略與目前遊戲不符" }
    return info
  }

  fun updateRetention(gameId: String, maxSnapshots: Int, keepDailyDays: Int): RetentionInfo {
    require(maxSnapshots in 1..1000) { "最大保留版數必須為 1 到 1000 的整數" }
    require(keepDailyDays in 0..365) { "每日保留天數必須為 0 到 365 的整數（0 為關閉）" }
    val body = JSONObject()
      .put("maxSnapshots", maxSnapshots)
      .put("keepDailyDays", keepDailyDays)
    val info = parseRetention(api.json("PUT", "/games/$gameId/retention", body))
    check(info.gameId == gameId) { "伺服器回傳的保留策略與目前遊戲不符" }
    return info
  }

  fun updateTargetPatterns(
    target: Target,
    includePatterns: List<String>,
    excludePatterns: List<String>
  ) {
    require(target.directory) { "單一檔案目標不套用篩選規則" }
    val originalIncludes = parseStoredPatterns(target.includes)
    val originalExcludes = parseStoredPatterns(target.excludes)
    val includeCheck = validateTargetPatterns("包含規則", includePatterns, originalIncludes)
    require(includeCheck.valid) { includeCheck.error ?: "包含規則格式錯誤" }
    val excludeCheck = validateTargetPatterns("排除規則", excludePatterns, originalExcludes)
    require(excludeCheck.valid) { excludeCheck.error ?: "排除規則格式錯誤" }
    val body = JSONObject()
      .put("includePatterns", includePatterns.toJsonArray())
      .put("excludePatterns", excludePatterns.toJsonArray())
    val updated = api.json("PUT", "/sync-targets/${target.id}", body)
    check(updated.getString("id") == target.id) { "伺服器回傳的同步目標不符，請重新整理" }
  }

  fun deleteTarget(targetId: String) {
    api.json("DELETE", "/sync-targets/$targetId")
  }

  fun loadOverview(
    pendingUploadGames: List<String>,
    previous: ServerSettingsState? = null,
    explainError: (Exception) -> String
  ): ServerSettingsState {
    var storage = previous?.storage
    var storageError: String? = null
    try {
      storage = fetchStorage()
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      if (isSessionExpiredError(e)) {
        return ServerSettingsState(
          storage = previous?.storage,
          storageError = explainError(e),
          devices = previous?.devices.orEmpty(),
          deletedGames = previous?.deletedGames.orEmpty(),
          pendingUploadGames = pendingUploadGames,
          sessionExpired = true
        )
      }
      storageError = explainError(e)
    }

    var devices = previous?.devices.orEmpty()
    var devicesError: String? = null
    try {
      devices = fetchDevices()
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      if (isSessionExpiredError(e)) {
        return ServerSettingsState(
          storage = storage,
          storageError = storageError,
          devices = previous?.devices.orEmpty(),
          devicesError = explainError(e),
          deletedGames = previous?.deletedGames.orEmpty(),
          pendingUploadGames = pendingUploadGames,
          sessionExpired = true
        )
      }
      devicesError = explainError(e)
    }

    var deletedGames = previous?.deletedGames.orEmpty()
    var deletedGamesError: String? = null
    try {
      deletedGames = fetchDeletedGames()
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      if (isSessionExpiredError(e)) {
        return ServerSettingsState(
          storage = storage,
          storageError = storageError,
          devices = devices,
          devicesError = devicesError,
          deletedGames = previous?.deletedGames.orEmpty(),
          deletedGamesError = explainError(e),
          pendingUploadGames = pendingUploadGames,
          sessionExpired = true
        )
      }
      deletedGamesError = explainError(e)
    }

    return ServerSettingsState(
      storage = storage,
      storageError = storageError,
      devices = devices,
      devicesError = devicesError,
      deletedGames = deletedGames,
      deletedGamesError = deletedGamesError,
      pendingUploadGames = pendingUploadGames,
      sessionExpired = false
    )
  }

  fun loadGameSettings(
    gameId: String,
    hasPendingUpload: Boolean,
    previous: GameSettingsState? = null,
    explainError: (Exception) -> String
  ): GameSettingsState {
    val previousRetention = previous?.takeIf { it.gameId == gameId }?.retention
    return try {
      GameSettingsState(
        gameId = gameId,
        retention = fetchRetention(gameId),
        hasPendingUpload = hasPendingUpload,
        sessionExpired = false
      )
    } catch (e: CancellationException) {
      throw e
    } catch (e: Exception) {
      GameSettingsState(
        gameId = gameId,
        retention = previousRetention,
        retentionError = explainError(e),
        hasPendingUpload = hasPendingUpload,
        sessionExpired = isSessionExpiredError(e)
      )
    }
  }
}
