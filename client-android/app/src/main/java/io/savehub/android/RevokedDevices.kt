package io.savehub.android

import android.content.Context
import android.net.Uri
import java.io.File

data class RevokedDevice(val account: Account, val backups: Int, val pending: Boolean, val mixed: Boolean = false)

data class ClaimResult(val claimed: Int, val damaged: Int, val recovery: Boolean)

/**
 * 裝置撤銷後重新登入會換發識別碼，本機資料的位置也跟著改變。這裡把同伺服器同帳號的舊備份與中斷復原搬到目前的位置；
 * 綁定、同步基準與待確認上傳都不繼承。呼叫者必須持有 SyncRuntime.operations。
 */
class RevokedDevices(
  private val context: Context,
  private val library: Library,
  private val api: Api,
  private val space: (File) -> Long = File::getUsableSpace,
  private val release: (String) -> Unit = { releaseTreePermission(context.contentResolver, Uri.parse(it)) }
) {
  private val dao = library.dao
  private val transfer get() = api.transfer.value

  private fun <T> open(account: Account, work: (Library) -> T): T {
    val old = Library(context, account, api)
    try {
      return work(old)
    } finally {
      old.close()
    }
  }

  // 資料位置是伺服器、使用者與裝置的雜湊。以目前登入的帳號重算不符，就是其他帳號的資料，不會開啟。
  private fun earlierAccounts(): List<Account> =
    context.getSharedPreferences(LIBRARY_DEVICES, Context.MODE_PRIVATE).all.mapNotNull { (scope, id) ->
      val account = library.account.copy(deviceId = id as? String ?: return@mapNotNull null)
      if (account.scope != scope || account == library.account ||
        !context.getDatabasePath("library-$scope.db").exists()) return@mapNotNull null
      account
    }

  private fun Library.mixedKeys() = settings.all.filter { (key, value) ->
    key.startsWith("mixed:") && value == true
  }.keys

  fun find(): List<RevokedDevice> = earlierAccounts().mapNotNull { account ->
    open(account) { RevokedDevice(account, it.dao.allBackups().size, it.dao.pending() != null, it.mixedKeys().isNotEmpty()) }
      .takeIf { it.backups > 0 || it.pending || it.mixed }
  }

  internal fun recoveryGames(): Set<String> = buildSet {
    for (account in earlierAccounts()) open(account) { old ->
      old.dao.pending()?.let { add(it.gameId) }
      old.mixedKeys().forEach { add(it.removePrefix("mixed:")) }
    }
  }

  internal fun hasRecovery(gameId: String): Boolean =
    earlierAccounts().any { account -> open(account) { it.dao.pending()?.gameId == gameId || it.needsRecoveryChoice(gameId) } }

  /** 需要連線，由伺服器確認目前登入有效且舊裝置已撤銷。可重複執行以接續中斷的認領。 */
  fun claim(device: RevokedDevice): ClaimResult {
    check(find().any { it.account == device.account }) { "這些備份不屬於目前登入的帳號" }
    check(dao.pending() == null) { "請先復原目前中斷的操作，再找回舊備份" }
    val active = parseDeviceList(api.json("GET", "/devices"), library.account.deviceId).map { it.id }
    check(library.account.deviceId in active && device.account.deviceId !in active) {
      "伺服器尚未確認舊裝置已撤銷，未搬移任何備份"
    }
    return open(device.account, ::move)
  }

  private fun move(old: Library): ClaimResult {
    // 復原進度可能已推進到略過不明檔案，甚至已結束 journal。先把選版要求寫到新裝置。
    val mixed = old.mixedKeys()
    if (mixed.isNotEmpty()) {
      val edit = library.settings.edit()
      mixed.forEach { edit.putBoolean(it, true) }
      check(edit.commit()) { "無法保留中斷復原的選版要求" }
      val clear = old.settings.edit()
      mixed.forEach { clear.remove(it) }
      check(clear.commit()) { "舊裝置仍有選版紀錄，請重新找回" }
    }
    val rows = old.dao.allBackups()
    val job = old.dao.pending()
    val source = OfflineBackups(old)
    var claimed = 0
    var damaged = 0
    var recovery = false
    transfer?.begin(rows.sumOf { row -> source.directory(row.gameId, row.id).size() })
    if (job != null) {
      val row = Backup(job.backupId, job.gameId, 0, 0, job.digest)
      // 已有同一份備份代表上次認領後已完成復原，只差刪除舊紀錄，不可再復原一次。
      val existing = dao.allBackups().find { it.id == job.backupId }
      val done = existing != null && verified(existing, row)
      if (done || (existing == null && copy(source, row))) {
        if (!done) {
          // 復原需要暫存的新內容，才能辨認只寫到一半的檔案。
          val stage = File(old.gameDirectory(job.gameId), "stage")
          if (stage.isDirectory) stage.copyRecursively(File(library.gameDirectory(job.gameId), "stage"), overwrite = true)
          // 使用者必須重新選取原資料夾，才能寫入舊裝置綁定的位置。
          if (library.root != job.root) release(job.root)
          dao.begin(job)
          recovery = true
        }
        old.dao.end(job.backupId)
        source.directory(job.gameId, job.backupId).deleteRecursively()
        File(old.gameDirectory(job.gameId), "stage").deleteRecursively()
      } else damaged++
    }
    for (row in rows) {
      transfer?.check()
      val existing = dao.allBackups().find { it.id == row.id }
      if (existing != null && !verified(existing, row) || existing == null && !copy(source, row)) {
        damaged++
        continue
      }
      if (existing == null) {
        dao.saveBackup(row)
        claimed++
      }
      // 新位置登記後才移除舊副本，中斷時兩邊至少有一份完整備份。
      old.dao.forgetBackup(row.id)
      source.directory(row.gameId, row.id).deleteRecursively()
    }
    return ClaimResult(claimed, damaged, recovery)
  }

  // 上次中斷後，索引仍在不代表新副本完整。刪來源前須重新讀取目的地清單與內容。
  private fun verified(existing: Backup, source: Backup): Boolean {
    if (existing.gameId != source.gameId || existing.digest != source.digest) return false
    val target = OfflineBackups(library)
    val dir = target.directory(existing.gameId, existing.id)
    return try {
      target.read(existing).files.map { it.blob }.toSet().all { blob ->
        blob.matches(File(dir, blob.hash)) { transfer?.check() }
      }
    } catch (e: TransferCancelled) {
      throw e
    } catch (_: Exception) {
      false
    }
  }

  private fun File.size() = walkTopDown().filter { it.isFile }.sumOf { it.length() }

  // 逐檔核對雜湊後複製。false 代表來源損毀，原樣留在舊位置。
  private fun copy(source: OfflineBackups, row: Backup): Boolean {
    val from = source.directory(row.gameId, row.id)
    val to = OfflineBackups(library).directory(row.gameId, row.id)
    // 可能在複製完成、登記之前中斷。只接續內容完全符合的副本，不覆寫來歷不明的目錄。
    if (to.exists()) return verified(row, row)
    val temp = File(to.parentFile, ".claim-${java.util.UUID.randomUUID()}")
    check(temp.mkdirs()) { "無法建立認領暫存目錄" }
    try {
      val blobs = source.read(row).files.map { it.blob }.toSet()
      check(diskBytes(blobs) < space(context.noBackupFilesDir)) { "手機空間不足，請釋出空間後再繼續找回" }
      for (blob in blobs) {
        val file = File(from, blob.hash)
        // 遺失的檔案也會回報長度 0，不能當成有效的空存檔。
        if (!file.isFile || file.length() != blob.size) throw DamagedBackup("備份缺少檔案")
        file.inputStream().use { input ->
          File(temp, blob.hash).outputStream().use {
            input.copyVerified(it, blob, transfer)
            it.fd.sync()
          }
        }
      }
      File(temp, "manifest.json").outputStream().use {
        it.write(File(from, "manifest.json").readBytes())
        it.fd.sync()
      }
      check(!to.exists() && temp.renameTo(to)) { "無法保存認領的備份" }
      if (!verified(row, row)) throw DamagedBackup("新位置的備份驗證失敗")
      return true
    } catch (_: DamagedBackup) {
      return false
    } finally {
      temp.deleteRecursively()
    }
  }
}
