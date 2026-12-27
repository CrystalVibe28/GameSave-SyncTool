# 端對端加密（E2EE）評估

> 對應 Roadmap Phase 6「E2EE 評估」（`plan/06-delivery/roadmap.md`）。
>
> **範圍聲明**：本文件僅做防禦性架構評估，不包含密碼分析、攻擊研究或加密程式實作；也不變更任何已確認決策（包含 `plan/README.md` 與 `plan/07-decisions/confirmed-decisions.md` 的「MVP 不做端對端加密；Production 仍必須 HTTPS」、「帳密登入，不做 pairing code / QR code」、NAS 本機磁碟儲存、雙版本衝突、保留與還原策略）。若未來要採用任何方案，仍須經使用者確認並更新 ADR 與 OpenAPI 契約。

## 1. 評估結論摘要

- **現階段建議維持現行明文 manifest / blob 架構**，繼續以 HTTPS（Caddy / Cloudflare）保護傳輸，不以 E2EE 取代 TLS。E2EE 屬於 Phase 6 後期強化項目，尚未確認實作需求。
- 若未來使用者真正想解決的是「NAS 磁碟或離線備份外洩時的資料外洩」，**優先評估 NAS／檔案系統層靜態加密**（例如 LUKS 或 ZFS native encryption），而非直接導入 E2EE。該層加密不影響現行 hash 去重、分段續傳、`verify`、server 端 `publish`／衝突解決與跨裝置登入流程；其金鑰必須與 `deploy/backup.sh` 產出的備份分開保管。參照 OWASP 對加密層級的區分，磁碟／檔案系統加密只保護靜態資料，不保護已遭未授權存取的運行中伺服器。
- 若未來威脅模型明確升級為「連伺服器與資料庫本身也不可讀取內容」，再依隱私範圍選擇：
  - 可接受檔名、路徑、大小、修改時間仍由 server 可見：評估**方案 B（僅加密 blob）**。
  - 連檔案清單、路徑與修改時間也必須保密：評估**方案 C（含 manifest 加密）**，但需大幅改動 server 端比對、摘要統計與分區合併邏輯，且須同步盤點 `games.name`、`local_path_hint` 等仍存於 DB 的明文中繼資料。
- 若未來採用任一加密方案，金鑰架構應採**信封加密（DEK／KEK）且帳號主金鑰與登入密碼解耦**：以高熵隨機主金鑰配合獨立的高熵復原金鑰保管，並用各平台原生安全儲存保存本機副本。不要將原始主金鑰放進 server 環境變數、`.env` 或 NAS 備份包；否則只是 server-side 加密，不是 E2EE，且會破壞現行備份分離原則。

## 2. 現行架構與實作盤點

以下依目前 `master` 的計劃書、OpenAPI 契約與程式碼整理 server 實際可見或依賴的資訊。

### 2.1 明文 manifest 與中繼資料

- PostgreSQL `snapshot_files` 表直接保存每個檔案的 `target_key`、`path`、`hash`（明文 SHA-256 hex）、`size`、`modified_at`（見 `server/internal/server/migrations/0001_init.sql`、`server/internal/server/snapshots.go`）。
- `GET /snapshots/{id}` 與 `GET /games/{id}/latest` 由 server 直接組出完整 `manifest.entries` 回傳，client 不需解密即可 diff、比對與套用（`crates/savehub-core/src/manifest.rs`）。
- Snapshot 摘要（`fileCount`、`totalBytes`、`latestFileModifiedAt`）由 `summaries` SQL 即時對 `snapshot_files` 做 `count(*)`、`sum(size)`、`max(modified_at)` 聚合。
- `games.name`、`sync_targets`（`key`、`kind`、`include_patterns`、`exclude_patterns`）、`target_bindings.local_path_hint`（裝置本地路徑提示，DB 明文）、`devices.name`／`platform`、`last_seen_at`、snapshot 的 `status`、`seq`、`created_at`／`completed_at`、pin／衝突／淘汰時間等，全部對 server 可見。`local_path_hint` 雖不用於組 storage key，但仍會把使用者的本機目錄命名結構留存在 DB。
- `target_key` 還有語意角色：`kind = 'file'` 的目標以特殊路徑 `path = '.'` 表示（見 `checkTargets`、`makeLatest` 的 SQL 條件 `(t.kind = 'file') = (f.path = '.')`），且 `snapshots.target_keys` 陣列用於記錄本次提交的目標分區。

### 2.2 NAS 儲存、hash 驗證與去重

- Go API 直接把 blob 寫到 NAS 磁碟 `$BLOB_DIR/<user_id>/ab/<hash>`（ADR-008），依使用者分目錄，`blobs` 表主鍵為 `(user_id, hash)`。
- 上傳 `PUT /blobs/{hash}` 時，server 在 `Append` 過程中累積密文／原始位元流的 SHA-256，必須與 URL 上的 `{hash}`（64 字元小寫 hex，`hashRE` 驗證）相符才原子改名並寫入 `blobs`；不符回 `400 blob_hash_mismatch`。因此 **server 目前把「儲存位址的 hash」等同於「檔案明文的 hash」**。
- 去重與秒傳發生在多個環節：
  - `missingBlobs` 以 `hash` 查詢使用者既有的 `blobs`（且 `NOT missing`），已存在的 hash 不重傳。
  - `checkTargets` 以 `path` 與 `hash` 比對本次提交與 latest 的目標內容；若相同且無 missing blob，直接回傳 `completed` 不建立新版本，並標記綁定 `linked`。
  - 不同裝置只要上傳相同 SHA-256 的檔案，就共用同一個 blob 實體；引用計數（`blobReferenced` SQL）與無引用 blob 清理（`unreferenced_since` + `PURGE_GRACE_DAYS` 預設 7 天）也都以 `(hash, snapshot_files)` 關聯運作。
- 冪等性：`createSnapshot` 對 canonical JSON request 算 SHA-256 存為 `snapshots.request_hash`。同一裝置重送相同 `operationId` 時，若 `request_hash` 不同會回 `409 operation_id_reused`。

### 2.3 分段續傳與下載

- 上傳支援 `Content-Range: bytes start-end/total`，每次請求受 `MAX_UPLOAD_BYTES`（預設 64 MiB）與單檔 `MAX_BLOB_BYTES`（預設 10 GiB）限制；server 以密碼學雜湊累積器保存中間狀態，最後一段驗證整檔 SHA-256，回應 `202` + `Upload-Offset` 或 `409 upload_offset_mismatch` 供 client 從正確位移續傳（ADR-015，`blobs.go`）。外網經 Cloudflare 代理／Tunnel 時，這套機制避免 100 MB 單次請求上限與 125 秒逾時。
- 下載 `GET /blobs/{hash}` 使用 `http.ServeContent` 原生支援 `Range` 續傳，ETag 即為 blob hash；client 下載到暫存目錄後自行驗證明文 SHA-256 才套用（`plan/02-communication/sync-flows.md`）。

### 2.4 `verify`、修復與歷史遷移

- `savehub-api verify [--checksum]`（`server/internal/server/maintenance.go`、`main.go`）比對 DB 的 `blobs` 與 NAS 磁碟檔案：快速檢查確認存在與大小，加 `--checksum` 時重算檔案 SHA-256 並與檔名 hash 比對。損壞或遺失的 blob 會被標記 `missing = true`（快速檢查不會清除既有的 missing 標記）。
- 修復路徑完全依賴「hash 可重現」：標記 missing 後，任何仍持有相同明文（因此 SHA-256 相同）的 client 下次同步時會重新上傳相同 `{hash}` 的內容，使 `blobs` 回到非 missing。CLI 輸出也明確寫著「仍持有相同檔案的裝置下次同步時會補傳」。
- DB schema migration 由 `Migrate` 依檔名順序在 transaction 內套用，不支援降版；這與「使用者資料格式遷移」是不同層次。
- 歷史 snapshot 不可變。分區提交後的補齊（`makeLatest`）與發布歷史版本／解決衝突（`publish`）都是在 server 的單一 transaction 內直接對 `snapshot_files` 做 `DELETE`／`INSERT ... SELECT` 複製引用（ADR-012、ADR-013），不需要 client 重新下載或重傳 blob。`completeSnapshot` 會檢查 `blobs.size` 必須等於 `snapshot_files.size`（`b.size <> f.size` 時拒絕完成）。

### 2.5 備份與還原

- **NAS 備份**：`deploy/backup.sh` 先 `pg_dump` 再 `rsync` blob 目錄（排除 `.tmp`、不帶 `--delete`）並複製 `.env` 到目的地。其一致性依賴 7 天寬限期內 dump 引用的 blob 不會被清理。
- **Restore Drill**（`plan/05-production/deployment.md`）：還原 blob 與 `.env` → 還原 DB dump → `savehub-api verify --checksum` → 啟動 API/Caddy → client 登入下載。整個流程 server 端即可獨立驗證資料完整性，不需任何外部金鑰。
- **本地備份**：還原遠端 snapshot 前會先備份本機同步目標（預設每款遊戲保留 5 份）。無論是 Rust 核心（`crates/savehub-core/src/backup_restore.rs`）或 Android（`client-android/.../Backups.kt`），本地備份目錄與本機 manifest（如明文 `manifest.json`、journal）目前都以明文保存在本機磁碟，只靠 SHA-256 檢查檔案未損壞，並以本機 SQLite／Room 記錄路徑與雜湊。

### 2.6 多端登入、裝置撤銷與密碼重設

- 登入採帳密驗證，密碼以 Argon2id（`golang.org/x/crypto/argon2`）雜湊存於 `users.password_hash`；device 以 `(user_id, installation_id)` 識別，每個 device 一個 session。Access／refresh token 都是隨機字串，DB 只存 SHA-256 hash，refresh 原地換新（ADR-011）。
- 裝置撤銷（`revokeDevice`）會標記 `revoked_at` 並刪除該裝置 session，立即阻斷後續 API 存取；不會、也無法抹除該裝置本機已下載的檔案。
- 密碼變更與重設：
  - 已登入使用者改密碼（`changePassword`）：驗證目前密碼後更新 `password_hash`，並登出除目前裝置外的所有 session（`dropSessions`）。
  - NAS 本機指令重設密碼（`savehub-api user reset-password` → `ResetPassword`）：不需舊密碼即可產生隨機新密碼、更新 hash 並登出所有裝置（含原裝置）。
- 本機登入 token 的保管已使用平台安全機制：Windows 桌面端存於 Windows 認證管理員（`client-desktop/src-tauri/src/secrets.rs` 的 `keyring`）；Android 端以 `AndroidKeyStore` 產生不可匯出的 AES-GCM key 加密 session 後存入 `SharedPreferences`（`client-android/.../SessionStore.kt`）。這套「OS keystore 保管本機秘密」的既有做法可直接作為未來本機金鑰保管的參考，但目前金鑰／token 並不跨裝置同步。

## 3. 隱私需求與保護邊界

### 3.1 先釐清想防的是哪一層風險

個人自架且部署於家用 NAS 時，NAS 擁有者與 SaveHub 帳號擁有者通常是同一人。不同加密層級解決的問題截然不同（參照 OWASP Cryptographic Storage Cheat Sheet 的「Where to Perform Encryption」與「Key Storage: Separation of Keys and Data」）：

| 風險情境 | 現行 HTTPS + NAS 明文 | NAS／磁碟層靜態加密 | E2EE（blob 或 manifest） |
| --- | --- | --- | --- |
| 網路傳輸被竊聽 | 已由 TLS 保護 | 與網路無關，仍需 TLS | 額外多一層加密，但 TLS 仍不可移除 |
| NAS 硬碟報廢／外流、未加密離線備份外洩 | 內容與檔名可讀 | **可有效保護**（前提是開機掛載金鑰不與備份一起外流） | **可有效保護**（前提是金鑰不在 NAS／備份包內） |
| 已登入帳號的 session 被盜、API 遭未授權呼叫 | server 可讀出全部內容 | server 運行時已掛載解密磁碟，仍可讀出 | server 若只存密文則讀不到明文（前提是 server 不持有金鑰） |
| NAS 系統被入侵、惡意或遭操控的 server 即時記錄請求 | 明文外洩 | server 在記憶體／磁碟層可取得明文 | server 若只收發密文則收不到明文；但若金鑰由登入密碼衍生且 server 能攔截密碼，保護會打折（見 §6） |
| 個人裝置（Windows／Android）本機檔案或本地備份外洩 | 本機明文外洩 | 與本機無關 | 已還原到本機的存檔與本地備份仍是明文，不由此保護 |

### 3.2 E2EE 能做與不能做的事

- **能做**：在 client 上傳前完成加密，使 NAS 上的 blob 檔案與 PostgreSQL 內的加密欄位在「server 不持有解密金鑰」的前提下只剩密文；`backup.sh` 產出的 DB dump 與 blob 複本同樣只剩密文。
- **不能自動做到**：
  - 不能保護已下載／已還原到裝置上的明文存檔，也不能自動加密現有的本地備份與本機同步狀態庫。
  - 不能防止已撤銷裝置在撤銷前已下載到本地的資料或已複製出去的金鑰繼續被使用。
  - 不能消除流量與使用模式中繼資料（連線時間、來源 IP、請求頻率、傳輸位元組數、Cloudflare／Caddy 層的存取記錄）。
  - 不能取代伺服器的存取控制、配額與防濫用機制：server 仍需驗 token、限制 request body size、限制單檔與單次上傳大小、檢查使用者隔離與 rate limit。
  - 在沒有金鑰的情況下，server 也無法替使用者「救援」資料；金鑰遺失等同資料永久無法解密，這與目前「只要 NAS 與 DB 備份在就能完整還原」的營運假設根本衝突，必須由使用者明確接受。

### 3.3 隱私收益折扣點

即使採用方案 C，若以下欄位仍保持明文，server 端依然能拼出部分輪廓：

- `games.name`（遊戲名稱本身可能指向特定作品或私人分類）、`devices.name`（如「家中桌機」「公司筆電」）。
- `target_bindings.local_path_hint`（可能含使用者帳號名、自訂目錄名；現行 DB 直接明文保存，只在日誌中禁止記錄完整本機絕對路徑）。
- `sync_targets` 的 `key`、`kind` 與 `include_patterns`／`exclude_patterns`（可能含特定副檔名或目錄命名規則）。
- Snapshot 的時間戳、`pinned`、`size` 聚合、裝置上傳頻率與衝突關係。

因此任何 E2EE 宣稱都應明確列出「已加密欄位清單」與「仍為明文的欄位清單」，避免把「部分加密」誤稱為全面隱私保護。
