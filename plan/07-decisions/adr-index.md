# 架構決策紀錄索引

## ADR-001：採中心伺服器式同步

決策：MVP 不做 P2P。

理由：個人自架 + 外網 HTTPS 已能覆蓋目標場景，P2P 會增加 NAT traversal 與衝突處理成本。

## ADR-002：Server 使用 Go，Windows/Linux Client Core 使用 Rust

理由：Go 適合 API server 與 Docker 部署；Rust 適合 Windows / Linux 的檔案掃描、hash、manifest 與 sync planner。Android MVP 先用 Kotlin 實作同一協議，不導入 UniFFI。

## ADR-003：MVP 使用 S3-compatible Storage

決策：MVP 直接使用 MinIO / S3-compatible，不以 LocalStorage 作正式 MVP。

理由：目標是 NAS + Docker + 大檔案 + 外網 HTTPS，S3-compatible 更接近生產部署。

## ADR-004：REST + JSON + Presigned URL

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
