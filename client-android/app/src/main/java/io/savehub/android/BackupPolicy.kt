package io.savehub.android

const val DEFAULT_BACKUP_LIMIT = 5
val BACKUP_LIMITS = 1..50

// 傳入順序須為新到舊。釘選的備份永不清理，也不佔用保留份數。
internal fun backupsToPrune(backups: List<Backup>, limit: Int): List<Backup> =
  backups.filterNot { it.pinned }.drop(limit.coerceIn(BACKUP_LIMITS))

// 保留設定適用所有遊戲，但每款遊戲分別計數。只是列出超額項目，清理時仍須驗證完整副本。
internal fun retentionCandidates(rows: List<Backup>, limit: Int) =
  rows.groupBy { it.gameId }.values.flatMap { backupsToPrune(it, limit) }

internal fun checkRetentionPreview(rows: List<Backup>, limit: Int, shown: List<Backup>, pins: Set<String>) {
  check(retentionCandidates(rows, limit) == shown) { "備份清單已變更，請重新開啟本機備份並確認保留份數" }
  require(shown.map { it.id }.toSet().containsAll(pins)) { "只能釘選預覽內的備份" }
}
