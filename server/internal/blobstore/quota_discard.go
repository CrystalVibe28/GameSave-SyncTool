package blobstore

// Discard 移除尚未完成的上傳暫存檔（.part 與 .state）。呼叫端必須持有 TryLock。
func (s *Store) Discard(k Key) {
	s.discard(k)
}
