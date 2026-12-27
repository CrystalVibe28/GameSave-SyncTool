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

## ADR-011：Access token 使用查資料庫的隨機 token

決策：access / refresh token 都是隨機字串，資料庫只存 SHA-256；不使用 JWT，也不需要 `JWT_SECRET`。每台裝置一個 session，refresh 時原地換新。

理由：撤銷裝置必須立即生效，用 JWT 仍得每次查資料庫，無狀態的好處不存在。

代價：每個請求多一次資料庫查詢。refresh 的回應若遺失，該裝置需重新登入，不做舊 token 寬限期。

## ADR-012：同步目標屬於遊戲，裝置只綁定路徑；分區提交

決策：`key`、`kind`、include / exclude 規則屬於遊戲層級，裝置只保存本地路徑綁定。Client 只提交自己綁定的目標，其餘目標由 server 從目前最新版補齊。

理由：規則放在裝置上時，A 裝置的排除規則會讓 B 裝置的檔案被當成已刪除；要求 client 自行保留其他裝置的目標，等於把資料安全寄託在 Rust 與 Kotlin 兩套實作都沒有 bug。

## ADR-013：解決衝突與發布歷史版本由 server 原子完成

決策：兩者共用同一個操作：在鎖定遊戲的 transaction 內，把指定 snapshot 的內容複製成新的最新版。請求必須帶 `expectedLatestSnapshotId`，不符就拒絕。

理由：由 client 分步進行時，中途可能有其他裝置上傳，使用者會選到過期的版本，或在新版建立前就把衝突標記為已解決。

## ADR-014：保留 20 版 + 每日一版 + 7 天寬限期

決策：保留最近 20 版，加上近 7 天每天的最後一版（以 UTC 分日）。被淘汰的 snapshot、已解決衝突的落選版本、已刪除的遊戲，以及無引用的 blob，都經過同一個寬限期（預設 7 天）才真正刪除。

理由：自動同步頻繁，20 版可能在一次遊玩內用完。寬限期同時解決誤操作、備份期間的一致性，以及清理與上傳的競態。

## ADR-015：以 `Content-Range` 分段續傳上傳

決策：`PUT /blobs/{hash}` 可帶 `Content-Range` 依序分段上傳，每段預設上限 64 MiB。Server 保存已收到的位移與雜湊中間狀態，收到最後一段時不需重讀整個檔案。

理由：外網經過 Cloudflare。Free / Pro 方案單次請求上限 100 MB，且 origin 125 秒內沒有回應就會中斷。

## ADR-016：WebSocket 延後

> 後期已由 ADR-019 補上 WebSocket 提示；「輪詢是唯一的正確性來源」仍然有效。

決策：MVP 只用 polling，契約先移除 WebSocket 與相關事件。`GET /games` 一次回傳所有遊戲的最新版與衝突數。

代價：其他裝置的更新會晚一個 polling 週期才出現。

## ADR-017：第一個帳號由 NAS 本機指令建立

決策：以 `savehub-api user create <名稱>` 建立帳號。HTTP 註冊預設關閉，沒有「第一個帳號例外」。

理由：服務直接公開外網，部署後、擁有者註冊前，任何人都能搶先註冊。

## ADR-018：遊戲清單採自架伺服器內建清單、匯入更新與 NAS 管理員審核

決策：Phase 5 遊戲規則清單內建於 NAS 的 Go API server 與 PostgreSQL（migration `0012_game_catalog.sql`），不另建公有多租戶服務，也不由 server 對外連線抓取清單。資料格式與 Rust `savehub-core` 的 `Catalog` / `CatalogGame` 對齊；NAS 管理者以本機指令 `savehub-api catalog` 審核、駁回、匯入更新與匯出已核准清單（匯入與匯出格式即 Rust `Catalog` JSON）。投稿一律預設 `pending`，只有本機管理指令能改變審核狀態。能在 NAS 執行指令的人即為管理員，不新增 `is_admin` 欄位。匯入由管理員執行，執行即代表已審核；核准投稿若會覆寫內容不同的既有規則，須另加 `--on-conflict update`。初始清單隨 server 內建，升級時只補入缺少的規則，不覆寫已核准內容。

理由：自架 NAS 必須在離線環境可用，不引入外連依賴或公有多租戶營運成本；審核入口留在 NAS 本機可避免外網 HTTPS 暴露審核端點，並確保未審投稿不會進入一般搜尋。

代價：外部清單更新需由管理者下載檔案後手動匯入（或匯入其他 NAS 匯出的清單），server 不會自動從網路更新。

## ADR-019：WebSocket 只作重讀提示，來源是 PostgreSQL 觸發器

決策：後期新增 `GET /api/v1/events`（WebSocket）。訊息只有事件類型與遊戲 ID，client 收到後照常以 REST 重讀；ADR-016 的輪詢保留，未使用 WebSocket 的 client 不受影響。

- 事件由資料表的觸發器以 `NOTIFY` 送出，API 以一條獨立的資料庫連線 `LISTEN`，不在各 handler 發送。
- 連線與握手時的 access token 同壽命；session 換新、登出、撤銷或到期都會關閉連線。
- 每條連線的第一則訊息是 `resync`，通知來源中斷時關閉所有連線，因此不需要事件編號、保存或補送。
- 慢速 client 的提示會去重，超過 64 則就合併成一次 `resync`；寫入停滯 10 秒即斷線。
- 使用 `github.com/coder/websocket`，不自行實作協議。

理由：`NOTIFY` 只在 commit 後送達、同一 transaction 內自動去重，並涵蓋清理程序與 `savehub-api user reset-password` 等其他程序的寫入；日後新增的 handler 不會漏發。

代價：多佔一條資料庫連線；新增會影響 client 畫面的資料表時，要在 migration 加上觸發器；`LISTEN` 不能經過 transaction pooling 的連線池。
