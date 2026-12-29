package io.savehub.android

import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.security.MessageDigest
import java.util.zip.GZIPInputStream
import java.util.zip.ZipException
import javax.net.ssl.HttpsURLConnection

data class Blob(val hash: String, val size: Long) {
  init {
    require(hash.matches(Regex("[a-f0-9]{64}")) && size >= 0) { "存檔摘要或大小無效" }
  }

  fun matches(file: File, hashed: (Int) -> Unit = {}) =
    file.isFile && file.length() == size && file.inputStream().use { it.digest(hashed) } == this
}

fun InputStream.digest(hashed: (Int) -> Unit = {}): Blob {
  val digest = MessageDigest.getInstance("SHA-256")
  val buffer = ByteArray(64 * 1024)
  var size = 0L
  while (true) {
    val read = read(buffer)
    if (read == -1) break
    check(read > 0) { "讀取存檔失敗" }
    size += read
    digest.update(buffer, 0, read)
    hashed(read)
  }
  return Blob(digest.digest().hex(), size)
}

fun InputStream.copyExactly(output: OutputStream, bytes: Long, copied: (Int) -> Unit = {}) =
  copyExactly(output, bytes, 64 * 1024, copied)

private fun InputStream.copyExactly(output: OutputStream, bytes: Long, blockSize: Int, copied: (Int) -> Unit) {
  val buffer = ByteArray(blockSize)
  var left = bytes
  while (left > 0) {
    val count = read(buffer, 0, minOf(left, buffer.size.toLong()).toInt())
    check(count > 0) { "存檔資料不完整" }
    output.write(buffer, 0, count)
    left -= count
    copied(count)
  }
  check(read() == -1) { "存檔超過預期大小" }
}

internal fun parseContentEncodings(headers: Map<String?, List<String>?>): List<String> =
  headers.entries
    .filter { it.key.equals("Content-Encoding", ignoreCase = true) }
    .flatMap { it.value.orEmpty() }
    .flatMap { it.split(',') }
    .map { it.trim().lowercase() }
    .filter { it.isNotEmpty() && it != "identity" }

internal class Download(
  val blob: Blob, val file: File, resume: Boolean = true, private val transfer: Transfer? = null
) {
  val offset = if (resume && file.isFile && file.length() in 1 until blob.size) file.length() else 0L

  fun configure(connection: HttpsURLConnection) {
    connection.setRequestProperty("Accept-Encoding", "identity")
    if (offset > 0) connection.setRequestProperty("Range", "bytes=$offset-")
  }

  fun receive(connection: HttpsURLConnection, status: Int) {
    val append = status == 206
    val encodings = parseContentEncodings(connection.headerFields)
    val expected = if (append) blob.size - offset else blob.size
    val contentLength = connection.contentLengthLong
    if (append) {
      val range = "bytes $offset-${blob.size - 1}/${blob.size}"
      if (encodings.isNotEmpty() || offset == 0L || connection.getHeaderField("Content-Range") != range ||
        (contentLength >= 0 && contentLength != expected)) {
        // 保留暫存檔會讓每次重試都送出同一個續傳區間而失敗。
        file.delete()
        error("伺服器的續傳回應無效，請重試以重新下載完整檔案")
      }
    } else {
      check(status == 200) { "下載回應異常" }
      check(encodings.isEmpty() || encodings == listOf("gzip")) {
        "伺服器回傳不支援的內容編碼（${encodings.joinToString(", ")}），已停止下載"
      }
      if (encodings.isEmpty()) {
        check(contentLength < 0 || contentLength == expected) { "伺服器檔案長度與預期不符" }
      }
    }
    val gzip = encodings == listOf("gzip")
    // 伺服器可能忽略 Range 而傳回 200，此時必須截斷暫存檔。
    try {
      connection.inputStream.use { raw ->
        (if (gzip) GZIPInputStream(raw) else raw).use { input ->
          FileOutputStream(file, append).use { output ->
            if (append) transfer?.advance(offset)
            input.copyExactly(output, expected, transfer?.blockSize(65536) ?: 65536) {
              transfer?.consume(it)
              transfer?.advance(it.toLong())
            }
            output.fd.sync()
          }
        }
      }
    } catch (e: ZipException) {
      file.delete()
      throw IllegalStateException("下載的壓縮內容損毀，請重試", e)
    } catch (e: IOException) {
      if (gzip) file.delete()
      throw e
    } catch (e: IllegalStateException) {
      if (gzip || e.message == "存檔超過預期大小") file.delete()
      throw e
    }
    if (!blob.matches(file)) {
      file.delete()
      error("下載的檔案未通過 SHA-256 驗證，已停止套用")
    }
  }
}
