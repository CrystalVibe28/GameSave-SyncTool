# 架構決策紀錄索引

## ADR-001：採中心伺服器式同步

決策：MVP 不做 P2P。

理由：個人自架 + 外網 HTTPS 已能覆蓋目標場景，P2P 會增加 NAT traversal 與衝突處理成本。

## ADR-002：Server 使用 Go，Windows/Linux Client Core 使用 Rust

理由：Go 適合 API server 與 Docker 部署；Rust 適合 Windows / Linux 的檔案掃描、hash、manifest 與 sync planner。Android MVP 先用 Kotlin 實作同一協議，不導入 UniFFI。

## ADR-003：MVP 使用 S3-compatible Storage

狀態：2026-12-24 由 ADR-008 取代。

決策：MVP 直接使用 MinIO / S3-compatible，不以 LocalStorage 作正式 MVP。

理由：目標是 NAS + Docker + 大檔案 + 外網 HTTPS，S3-compatible 更接近生產部署。

## ADR-004：REST + JSON + Presigned URL

狀態：2026-12-24 blob 傳輸部分由 ADR-008 取代；metadata 仍走 REST + JSON。

決策：metadata 走 REST + JSON，blob 傳輸走 presigned URL。

理由：易 debug，且大檔案不壓 API server。

## ADR-005：第一版使用者自選同步目標

決策：MVP 不以遊戲自動偵測為核心。

理由：自選檔案與目錄覆蓋面最大，公共遊戲清單庫後期再做。

## ADR-006：Android 不支援一般原生遊戲

決策：Android 只針對 Winlator / mtool 可存取的本地遊戲庫。

理由：Android 原生遊戲資料權限與目標場景不一致。

## ADR-007：衝突保留雙版本

決策：不自動用時間覆蓋，只高亮最新版本供使用者選擇。

理由：遊戲存檔不可安全自動 merge。

## ADR-008：Go API 直接把 blob 存到 NAS 磁碟

決策：取消 MinIO / S3 與 presigned URL，blob 由 Go API 串流收發並存放於 NAS 磁碟。

理由：MinIO 社群版已封存且映像無法取得；API 與儲存在同一台 NAS，presigned URL 省不了流量，卻需要額外的對外網址。改由 API 收發可少一個服務，並在上傳時直接驗證 hash 與存取權限。

代價：大檔流量經過 API server；日後若要使用雲端 S3 需另外實作。

## ADR-009：Blob hash 使用 SHA-256

決策：以 SHA-256 取代 BLAKE3。

理由：Go 與 Android 標準庫皆內建，不需額外依賴。

## ADR-010：衝突在 complete 時判斷

決策：建立 snapshot 時不判斷衝突，只在 complete 的 transaction 內比對 base 與 latest。

理由：建立時檢查無法防止兩台裝置同時上傳而互相覆蓋；延後判斷也保證衝突的本地版本已完整保存於 server。
