package io.savehub.android

val Game.isArchived: Boolean get() = archivedAt != null

// 比對、上傳與補傳前以剛讀到的伺服器狀態檢查。下載與還原到本機不受封存限制，不在此列。
internal fun Game.requireActive() {
  if (isArchived) throw ApiError(409, "game_archived", "遊戲已封存，同步已暫停。請先解封再操作。")
}

// 封存時伺服器會讓未完成的上傳失敗，並在一段時間後忘記它，之後重送建立請求會被當成新的上傳，因此不可沿用舊的 operationId。
// 已送出 complete 但結果不明的版本可能在封存前就已完成，必須留到解封後確認，否則會和自己的版本衝突；
// 若當時未完成，伺服器已標記失敗，重送 complete 不會讓它復活。
// 同步基準、尚未確認的首次連結，以及尚未確認的發布與其 expectedLatest 也都保留，解封後才不會覆寫遠端進度。
internal fun UploadState.abandoned() = settled(linkingIds = linkingIds).copy(pendingSnapshot = pendingSnapshot)

// 建立請求或 complete 結果尚未確認，必須先取得原結果，不可當成一般續傳。
internal fun UploadState.awaitingConfirm() = pendingSnapshot != null || pendingCreateDigest != null

// 版本已建立、只剩分段上傳尚未完成。
internal fun UploadState.resumableUpload() =
  operation != null && pendingSnapshot == null && pendingCreateDigest == null

internal fun pendingUploadWarning(awaitingConfirm: Boolean, resumable: Boolean): String? = when {
  awaitingConfirm && resumable ->
    "部分遊戲有待確認的上傳結果，部分只有未完成的分段續傳。變更設定或撤銷裝置前，請先回到遊戲頁確認結果或完成續傳。"
  awaitingConfirm ->
    "有待確認的上傳結果。請先回到遊戲頁確認原結果，不要把這次作業當成一般續傳。"
  resumable ->
    "有尚未完成的分段續傳。變更設定或撤銷裝置會中斷續傳進度，建議先回到遊戲頁完成同步。"
  else -> null
}
