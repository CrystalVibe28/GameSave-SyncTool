package io.savehub.android

// 僅供恢復排程的確認畫面使用，不可將此預覽送去上傳。
data class ResumePreview(
  val review: Review,
  val history: String,
  val rescueId: String,
  val pending: UploadState?
)

internal fun Library.previewResume(game: Game, upload: Upload): ResumePreview {
  val id = game.id
  requireEarlierRecoveryDone(id)
  requireStopped(id)
  check(deferred(id) && !fixed(id) && !remoteMissing(id) && dao.pending() == null) {
    "同步保護狀態已變更，請重新整理"
  }
  // 暫停中不會重送待確認的上傳，也不確認新的篩選規則。
  val review = upload.review(upload.scan(game), settleConfig = false)
  check(review.historyWarning == null) { "無法核對 NAS 歷史，請先比對並選版" }
  check(review.scan.targets.isNotEmpty()) { "請先指定存檔位置" }
  // 排除項目不參與同步比對，原始 JSON 也不能用物件身分判斷內容。
  return ResumePreview(review.copy(excluded = emptyMap()), checkNotNull(settings.getString("history:$id", null)),
    knownRescue(id), dao.upload(id))
}

internal fun Library.confirmResume(preview: ResumePreview, upload: Upload) {
  val game = preview.review.scan.game
  check(previewResume(game, upload) == preview) { "比對結果已變更，仍暫停同步。請重新比對。" }
  setDeferred(game.id, false)
}
