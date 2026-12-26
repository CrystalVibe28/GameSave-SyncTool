package io.savehub.android

import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.security.MessageDigest
import javax.net.ssl.HttpsURLConnection

data class Blob(val hash: String, val size: Long) {
  init {
    require(hash.matches(Regex("[a-f0-9]{64}")) && size >= 0) { "存檔摘要或大小無效" }
  }

  fun matches(file: File) = file.isFile && file.length() == size && file.inputStream().use { it.digest() } == this
}

fun InputStream.digest(): Blob {
  val digest = MessageDigest.getInstance("SHA-256")
  val buffer = ByteArray(64 * 1024)
  var size = 0L
  while (true) {
    val read = read(buffer)
    if (read == -1) break
    check(read > 0) { "讀取存檔失敗" }
    size += read
    digest.update(buffer, 0, read)
  }
  return Blob(digest.digest().hex(), size)
}

fun InputStream.copyExactly(output: OutputStream, bytes: Long) {
  val buffer = ByteArray(64 * 1024)
  var left = bytes
  while (left > 0) {
    val count = read(buffer, 0, minOf(left, buffer.size.toLong()).toInt())
    check(count > 0) { "存檔資料不完整" }
    output.write(buffer, 0, count)
    left -= count
  }
  check(read() == -1) { "存檔超過預期大小" }
}

internal class Download(val blob: Blob, val file: File) {
  private val offset = file.length().takeIf { it < blob.size } ?: 0L

  fun configure(connection: HttpsURLConnection) {
    connection.setRequestProperty("Accept-Encoding", "identity")
    if (offset > 0) connection.setRequestProperty("Range", "bytes=$offset-")
  }

  fun receive(connection: HttpsURLConnection, status: Int) {
    val append = status == 206
    if (append) {
      val range = "bytes $offset-${blob.size - 1}/${blob.size}"
      check(offset > 0 && connection.getHeaderField("Content-Range") == range) { "伺服器回傳錯誤的續傳區間" }
    } else {
      check(status == 200) { "下載回應異常" }
    }
    // 伺服器可能忽略 Range 而傳回 200，此時必須截斷暫存檔。
    connection.inputStream.use { input ->
      FileOutputStream(file, append).use { output ->
        input.copyExactly(output, if (append) blob.size - offset else blob.size)
        output.fd.sync()
      }
    }
    if (!blob.matches(file)) {
      file.delete()
      error("下載的檔案未通過 SHA-256 驗證，已停止套用")
    }
  }
}
