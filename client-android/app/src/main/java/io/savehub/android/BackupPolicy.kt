package io.savehub.android

const val DEFAULT_BACKUP_LIMIT = 5
val BACKUP_LIMITS = 1..50

// 傳入順序須為新到舊。釘選的備份永不清理，也不佔用保留份數。
internal fun backupsToPrune(backups: List<Backup>, limit: Int): List<Backup> =
  backups.filterNot { it.pinned }.drop(limit.coerceIn(BACKUP_LIMITS))
