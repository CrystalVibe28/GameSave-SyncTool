package io.savehub.android

val Game.isArchived: Boolean get() = archivedAt != null

// 比對、上傳與補傳前以剛讀到的伺服器狀態檢查。下載與還原到本機不受封存限制，不在此列。
internal fun Game.requireActive() {
  if (isArchived) throw ApiError(409, "game_archived", "遊戲已封存，同步已暫停。請先解封再操作。")
}

// 封存時伺服器會讓未完成的上傳失敗，並在一段時間後忘記它，之後重送舊請求可能送出過時的內容。
// 因此不可沿用舊的 operationId。同步基準與尚未確認的首次連結必須保留，解封後重新比對才不會覆寫遠端進度；
// 發布是另一項操作，尚未確認時也要保留原本的 expectedLatest。
internal fun UploadState.abandoned() = settled(linkingIds = linkingIds)
