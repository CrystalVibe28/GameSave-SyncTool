package io.savehub.android

import java.io.File
import java.io.InputStream
import java.security.DigestInputStream
import java.security.MessageDigest

// 每個缺少的 blob 只開啟一次 SAF 來源。整個續傳迴圈都在 upload 內，重試時只重開已驗證的副本。
internal inline fun <T> withStableUpload(
  directory: File,
  entry: Entry,
  transfer: Transfer?,
  open: (String) -> InputStream,
  upload: (File) -> T
): T {
  transfer?.check()
  val expected = Blob(entry.hash, entry.size)
  check(directory.isDirectory || directory.mkdirs()) { "無法建立上傳暫存目錄" }
  check(directory.usableSpace >= expected.size.coerceAtLeast(1L)) { "本機空間不足，無法建立上傳副本" }
  val copy = File.createTempFile("upload-", ".tmp", directory)
  try {
    val digest = MessageDigest.getInstance("SHA-256")
    DigestInputStream(open(entry.documentId), digest).use { input ->
      copy.outputStream().use { output ->
        input.copyExactly(output, expected.size) { transfer?.check() }
        output.fd.sync()
      }
    }
    check(digest.digest().hex() == expected.hash) { "存檔已變更，請關閉遊戲後重新掃描" }
    check(expected.matches(copy) { transfer?.check() }) { "上傳副本驗證失敗，已停止上傳" }
    transfer?.check()
    return upload(copy)
  } finally {
    copy.delete()
  }
}
