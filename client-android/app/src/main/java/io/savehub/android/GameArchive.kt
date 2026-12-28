package io.savehub.android

val Game.isArchived: Boolean get() = archivedAt != null

// 比對、上傳與補傳前以剛讀到的伺服器狀態檢查。下載與還原到本機不受封存限制，不在此列。
internal fun Game.requireActive() {
  if (isArchived) throw ApiError(409, "game_archived", "遊戲已封存，同步已暫停。請先解封再操作。")
}

// 已知仍在續傳的作業可丟棄。結果不明的 create 必須連同原始請求留到解封後確認。
internal fun UploadState.abandoned() =
  if (pendingCreateDigest != null) this else settled(linkingIds = linkingIds).copy(pendingSnapshot = pendingSnapshot)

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
