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

> 註：NAS 備份與還原演練的完整步驟以現行 `deploy/backup.sh`、`plan/05-production/deployment.md` 與 `docs/nas-operator-guide.md` 為準；以下僅列出與 E2EE 評估相關的核心不變量。

- **NAS 備份**：`deploy/backup.sh` 會保存 PostgreSQL 資料庫匯出（`savehub.dump`）、NAS blob 目錄副本（`blobs/`，含 `.savehub-storage`）與部署環境設定（`env`，含 `POSTGRES_PASSWORD`、使用 Tunnel 時的 `TUNNEL_TOKEN` 等設定值）。備份一致性仰賴「資料庫匯出所引用的 blob 在複製完成前不會被清理」，即受 blob 寬限期（`PURGE_GRACE_DAYS`，預設 7 天）保護；新備份完整落盤後才原子置換舊項目。
- **Restore Drill**（詳見 `plan/05-production/deployment.md`）：核心不變量是「在隔離環境還原環境設定、blob 目錄（含儲存區識別標記 `.savehub-storage`）與資料庫匯出，完成必要的 schema migration 與 `savehub-api verify --checksum` 完整性檢查後，再以真實 client 登入並下載 snapshot 驗證可用性」。在現行明文架構下，這整段驗證都由 server 與一般帳密登入 client 獨立完成，不需任何外部加密金鑰。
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
| NAS 硬碟報廢／外流、未加密離線備份外洩 | 內容、檔名與環境設定機密可讀 | 儲存於該加密媒體上的資料可受保護（前提是開機掛載金鑰與環境設定機密不與離線備份一起外流） | 已加密的 blob（與方案 C 的 manifest）內容可受保護（前提是金鑰不在 NAS／備份包內）；但方案 B 的檔名路徑、未加密的其他 DB 欄位與明文環境設定機密仍可能外流（見 §6.5） |
| 已登入帳號的 session 被盜、API 遭未授權呼叫 | server 可讀出全部內容 | server 運行時已掛載解密磁碟，仍可讀出 | server 若只存密文則讀不到明文（前提是 server 不持有金鑰） |
| NAS 系統被入侵、惡意或遭操控的 server 即時記錄請求 | 明文外洩 | server 在記憶體／磁碟層可取得明文 | server 若只收發密文則收不到明文；但若金鑰由登入密碼衍生且 server 能攔截密碼，保護會打折（見 §6） |
| 個人裝置（Windows／Android）本機檔案或本地備份外洩 | 本機明文外洩 | 與本機無關 | 已還原到本機的存檔與本地備份仍是明文，不由此保護 |

### 3.2 E2EE 能做與不能做的事

- **能做**：在 client 上傳前完成加密，使 NAS 上的 blob 檔案與 PostgreSQL 內的加密欄位在「server 不持有解密金鑰」的前提下只剩密文；NAS 備份中的這些加密 blob 與加密欄位在資料庫匯出與目錄副本裡同樣只剩密文。但備份中未被加密的其他欄位、（方案 B 下的）檔名路徑以及隨備份保存的部署環境設定機密並不因此變成密文（見 §6.5）。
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

## 4. 三種架構方案比較

以下三種方案皆以「HTTPS 照常啟用、token 驗證與權限隔離照常執行」為前提。加密與 TLS 是互補而非替代關係（HTTPS 也保護帳密登入、refresh token 與 API 回應）。

### 4.1 方案 A：保持現況（明文 manifest + 明文 blob over HTTPS，可搭配 NAS 靜態加密）

- **架構內容**：維持現行 `snapshot_files` 結構、`PUT /blobs/{hash}` 與 SHA-256 定址不變；若需加強靜態保護，在 NAS 作業系統層（磁碟加密或加密共享資料夾）處理。
- **對現行功能的影響**：無。跨裝置／跨版本 hash 去重、秒傳、`Content-Range` 續傳、server 端 SHA-256 上傳驗證、`verify --checksum`、missing 補傳、分區補齊、`publish`、衝突雙版本比較、摘要統計、備份與 Restore Drill 全部維持原樣。
- **優點**：零協議與 schema 變更、無金鑰遺失導致資料永久損毀的新風險、跨裝置與帳密登入／重設密碼體驗完全不變。
- **限制**：server、DB dump 與（若未做 NAS 層加密）NAS 磁碟／blob 備份仍保存明文內容、hash、檔名路徑與時間戳。若搭配 NAS 層加密，金鑰若設為自動掛載且存於 NAS，則對「已登入 NAS 作業系統的遠端入侵者」保護有限，主要防護對象是離線硬碟與離線備份。

### 4.2 方案 B：僅加密 blob（manifest 與目標結構維持明文）

- **架構內容**：client 在上傳前加密檔案內容，server 只收發與保存密文 blob；`path`、`target_key`、`modified_at` 與檔案清單結構仍以明文存於 `snapshot_files`。blob 在 URL／DB 中使用的識別 hash 與 `snapshot_files.hash` 必須重新定義（見下）。
- **server 仍能看到**：完整檔案路徑與副檔名、遊戲名稱、`local_path_hint`、每個版本的檔案數、大小（或密文大小）、最新存檔修改時間（衝突 UI 可直接沿用現行摘要與時間顯示）、裝置名稱與上傳時間，以及「哪個 snapshot 引用了哪個 blob」的關聯圖譜。
- **對現行機制的具體影響與成本**：

  1. **Blob 定址與 `hash` 欄位語意**：現行 `PUT /blobs/{hash}` 強制「URL 的 hash == 上傳位元組的 SHA-256」，且 `completeSnapshot` 檢查 `blobs.size == snapshot_files.size`。加密後有兩種基本設計方向：
     - **B-1：URL／`blobs.hash` 直接採用密文的 SHA-256**（明文 hash 若要保留在 manifest 供下載後二次核對，可留在 `snapshot_files`，或只靠 AEAD tag 驗證內容完整性）。
       - 優點：server 的上傳 hash 驗證（`putBlob`／`Append`）、`blobs` 主鍵、`hashRE`（64 hex）、`GET`／`HEAD` ETag、`verify --checksum` 幾乎原封不動沿用。
       - 代價一（大小語意）：`snapshot_files.size` 必須改存**密文大小**才能通過 `b.size <> f.size` 檢查（或 DB 拆成 `plaintext_size` 與 `size` 兩個欄位並調整 `completeSnapshot`）。若 manifest 記密文大小，UI 的 `totalBytes` 會是含加密 overhead 的密文總大小。
       - 代價二（missing 補傳斷裂）：現行補傳靠「重算明文得到相同 hash」。若加密使用每次隨機產生的 nonce，同一個明文檔重加密會產生**不同**密文，也就得到**不同**密文 SHA-256；client 在本地只存明文的情況下，重加密後上傳到舊的 `/blobs/{舊密文hash}` 會因 hash 不符收到 `blob_hash_mismatch`，導致 `verify` 標記 missing 的 blob 無法由 client 自動補回原 hash！
       - 對應選項：(a) client 本機額外快取「已上傳密文」以原樣補傳（增加本機磁碟占用，且本機已淘汰舊快取時仍會補傳失敗）；(b) 在 manifest 中保存每次加密的隨機 nonce 等封裝參數，補傳時以相同參數對同一明文重做封裝以重現相同密文（需嚴格規範只在「同一 key、同一明文」下為重現而重用 nonce，且格式設計須交由正式設計審查，不能自行拼湊）；(c) 放寬「URL hash 必須等於本次上傳密文 SHA-256」的限制，改用不可預測的邏輯 blob ID 或 client 宣告的 hash 作為定址，並將實際收到的密文 hash 記入 `blobs` 或新欄位，讓 manifest 指向實際密文 hash。其中 (c) 改動 server 的 hash 驗證信任模型最大，需連帶審查存取控制與完整性保證。
     - **B-2：邏輯識別（如 client 以密鑰計算的 keyed-hash / HMAC）與密文完整性 hash 分開**。例如 manifest 記錄 `blob_id`（或沿用 `hash` 欄位但語意改變）加上 `ciphertext_sha256`。Server 以 `blob_id` 定址，下載後由 client 驗證密文 hash 與 AEAD tag。
       - 優點：client 重新加密後仍可用原 `blob_id` 補傳（只要 server 允許同 ID 重新寫入非 missing 版本或解除 missing 標記），不必快取原始密文。
       - 代價：URL 上的 `{hash}` 不再是傳輸位元組的 SHA-256，`putBlob` 不能以 URL 參數驗證內容；必須改由 client 在上傳協議中另帶密文 hash 或在下載端驗證，且 keyed-hash 若未妥善設計可能洩漏內容等價性。另外 `verify` 只能核對 `blobs` 記錄的密文 hash，邏輯對應正確性仍須靠 client 解密驗證。
  2. **跨版本／跨裝置去重與儲存量**：
     - 若每次上傳都用全新隨機 nonce 加密，同一份未變的存檔在不同裝置（或重新掃描後）產生的密文不同 → 無法透過 `missingBlobs` 秒傳，NAS 上會累積多份內容相同但密文不同的 blob，直到舊引用全部進入寬限期後才回收。
     - 緩解方式：**client 端只對「內容變更的檔案」做加密與上傳**，並在本機同步狀態庫（SQLite／Room）維護 `plaintext_sha256 + key_version → 已上傳的密文 blob hash／ID` 快取表。`checkTargets` 目前本來就比對 `hash` 來判斷檔案是否改變；若 `snapshot_files.hash` 存的是密文 blob hash，client 掃描到明文未變的檔案時查本機對照表即可回填同一個密文 hash，使 server 的 `unchanged` 判斷與跨 snapshot 去重繼續運作。
     - 但這張本機對照表會暴露「本機檔案 hash ↔ 遠端密文 ID」的關聯，屬敏感 metadata，應與本機 session 同級保護；且換新裝置時本地沒有這張表，首次同步需先下載遠端 manifest（manifest 是明文，直接拿 `hash` 建表即可，前提是 `hash` 欄位就是密文定址 hash）→ 若只靠 `hash` 是密文 hash 而沒有明文 hash 對照，新裝置第一次掃描本機檔案時無法預先知曉哪個明文對應哪個密文 hash，除非 manifest 明確多帶一個（可加密的或 keyed 的）明文指紋欄位供 client 對照。若明文 hash 明文放在 manifest，server 又可拿已知存檔的 hash 做比對關聯，削弱部分隱私。
  3. **分段上傳、Range 下載與加密格式**：
     - 不能對整個（可能高達數 GiB 的）檔案使用單一 AES-GCM 訊息後假裝能任意 `Content-Range` 解碼：GCM 有訊息長度與單一 key 使用次數的安全上限（NIST SP 800-38D），且非串流解密的話，client 必須先下載完整密文才能驗 tag，失去「邊下載邊驗證並續傳」的部分彈性。
     - 建議方向是定義**分塊 AEAD 容器格式**（例如固定大小明文 chunk 各自獨立加密，每塊附獨立 96-bit 隨機 nonce 與 16-byte tag，並用 AAD 綁定 chunk 序號、總塊數或結束標記與格式版本，防止區塊被重排、置換或截斷）。
     - 只要採分塊格式，傳輸層仍是一條連續的密文位元組串流：`Content-Range` 與 `Upload-Offset` 完全針對「密文 byte offset」運作，server 的 `Append` 累積密文 SHA-256 不需讀懂 chunk 結構；client 下載 Range 時只要將 byte offset 對齊 chunk 邊界（或從前一個完整 chunk 起解）就能邊收邊解邊驗 tag。未對齊 chunk 的尾段補傳由 server 既有的位元組層續傳處理即可，因為 server 根本不碰解密。
  4. **Server 端歷史操作與衝突處理（方案 B 最大優勢）**：
     - 因為 `target_key`、`path`、`modified_at` 與（密文 blob）`hash` 都在 `snapshot_files` 明文中，server 的 `checkTargets`（`unchanged` 判斷、`target_link_required`、`empty_target_unconfirmed`）、`makeLatest`（分區補齊）、`publish`（發布歷史與衝突解決直接複製 `snapshot_files`）全部可以原樣運作，不需 client 重新加密或重傳。
     - `verify`（針對密文大小與密文 SHA-256）在 B-1 下幾乎可直接沿用；Restore Drill 則須在其「client 登入並下載 snapshot」的端到端驗證環節中，確認 client 能用正確金鑰實際解密並通過 AEAD tag／明文 hash 驗證（不依賴 Drill 的特定步驟編號）。
- **適用條件**：重視「存檔內容本身不外流」，且能接受檔名路徑、大小、修改時間與關聯 metadata 仍對 server 可見；願意承擔金鑰跨裝置分發與遺失風險。

### 4.3 方案 C：含檔案清單（manifest）加密

- **架構內容**：在方案 B 之上，把 `path`（與必要的明文大小、明文 hash、修改時間等清單欄位）加密。有兩種粒度：
  - **C-1：仍逐列存 `snapshot_files`（`path`、hash 或輔助欄位改存密文／代碼）**：難以對 `path` 做 SQL 比對，且等值加密會暴露相同路徑，實務上不建議。
  - **C-2：整份（或每個 target 的）檔案清單封裝成加密 manifest envelope**（存於 `snapshots` 新的 bytea 欄位或作為特殊加密 manifest blob 存放，manifest 本身也走版本化與金鑰 ID 標示）。下述以 C-2 為主要評估對象。
- **server 仍能看到**：遊戲名稱、`local_path_hint`、裝置名稱、`target_key`（若未一起加密）、snapshot 時間、上傳次數與流量大小（blob 密文大小仍會暴露每個檔案的近似大小分布，特別是小存檔的大小與 tag overhead 幾乎固定，僅用「單檔大小」就能被 server 觀察）。若希望連單檔大小都更難辨識，需填充（padding）到固定區塊級距，會增加儲存與傳輸開銷，預設不建議為個人存檔場景引入此複雜度。
- **對現行機制的具體影響與成本**：

  1. **`target_key` 是否加密是分水嶺**：
     - **保留 `target_key` 明文**：可保留現行「依目標分區」的骨架，但 `makeLatest` 的 `path = '.'` 哨兵值判斷失效（因為 `path` 已加密在 manifest 裡）。必須停止用 `path = '.'` 表示 `file` kind，改由 `target_key` 對應的 `sync_targets.kind` 或加密 manifest 內的明確欄位表達。
     - **連 `target_key` 也加密**：`snapshots.target_keys`、`makeLatest` 的 `target_key <> ALL(...)` 分區補齊 SQL、`sync_targets` 的 `key` 對照將全部失效。server 將無法知道一個 snapshot 涵蓋哪些目標，也無法把 client 未綁定的其他 target 補進去（ADR-012 的核心保證），必須改由 client 在 complete／publish 前自行下載並解密 latest manifest、合併雙方目標後重新加密上傳。
  2. **分區提交與 `ADR-013` 原子性**：若保留 `target_key` 明文、只加密每個 target 內部的 `entries`，則 `makeLatest` 的「刪除非本次 target、補齊 latest 其他 target」仍可作用於「每個 target 一份加密 manifest blob／欄位」的層級；但若 `entries` 合併需要跨 target 修改或 target 設定版本變更，仍需 client 參與。若 manifest 是整包一個密文（無法按 target 拆分），`publish` 單純發布同一版本還能複製密文，但「合併未提交目標的 latest 版本」就無法由 server 單方在 transaction 內完成，必須改成 client 協助產生合併後密文，重新設計 `ADR-013` 的原子提交邊界（例如 client 上傳預先合併好的加密 manifest，server 在鎖定遊戲與檢查 `expectedLatestSnapshotId` 後原子切換引用）。
  3. **衝突判斷、清空保護與首次連結**：`completeSnapshot` 的 base／latest 比對目前靠 snapshot ID 指標即可完成，這部分不受加密影響。但 `checkTargets` 中的 `unchanged` 比對（決定是否直接回 `completed` 不建立版本）、`target_link_required`（比對遠端與本機內容是否相同）、`empty_target_unconfirmed`（判斷「遠端有檔案、這次提交空清單」）目前都在 server SQL 內完成。
     - 在方案 C 下 server 無法直接驗證 client 上報的「是否為空清單」「是否與 latest 相同」的真偽（server 只看到密文），必須改為：由 client 下載並解密 latest manifest 自行比對後，在 create request 中傳入結構化的明文控制旗標（例如 `confirmEmpty: true` 仍由 client 產生，但 server 只能信 client 宣告、無法獨立核對 remote 是否真的非空），或完全交給 client 端在連結／同步前做完確認再送 server 執行。這會降低 server 作為「防止 client bug 誤清空存檔」最後一道防線的獨立性（過去 ADR-012 正是為了不把安全寄託在兩套 client 實作都沒有 bug 而設計的，導入方案 C 會在部分保護上與 ADR-012 的設計哲學產生張力，必須由使用者知情接受）。
  4. **摘要與衝突 UI 資訊**：`fileCount`、`totalBytes`、`latestFileModifiedAt` 無法再由 server 從明文 `size` 與 `modified_at` 聚合，必須由 client 在 create 時上報明文數字供 server 儲存（等同把摘要資訊重新暴露給 server；若連摘要也不給 server，則 `GET /games` 與 snapshot 列表無法直接顯示這些數值），或由 client 在列表頁逐筆下載並解密 manifest 後本地計算（對 20+7 版歷史列表會產生大量解密與網路請求）。衝突列表目前依賴「manifest 中最新 `modifiedAt`」（`plan/04-domain/conflict-recovery.md`），在 client 解密對應衝突版本的 manifest 前，UI 只能先顯示 server 上傳時間與裝置名稱。
  5. **冪等重送（`operationId` 與 `request_hash`）**：`createSnapshot` 目前對 request JSON 算 SHA-256 並與 `operationId` 綁定。若 manifest 每次都用新 nonce 加密成新密文，client 網路重試時如果重新加密得到不同密文、又沿用相同 `operationId`，會直接觸發 `409 operation_id_reused`！因此 client 必須把「本次 pending 上傳產生的加密 manifest 密文（含 nonce）」與 `operationId` 一起持久化到本機 job store（現行 pending upload job 只保存掃描後的明文 manifest 與 hash），網路恢復重送時重用同一份密文 bytes，或在 server 端放寬加密 manifest 欄位的 `request_hash` 比對方式。這是跨 Rust／Kotlin 兩套 client 都必須同步改對的細節。
  6. **Path Safety 責任邊界**：現行 server 拒絕 `..`、絕對路徑、null byte 等（`paths.go`／`check_entries`）。manifest 加密後，server 無法檢查加密檔名路徑的合法性，路徑安全完全落在 Rust（`check_paths`）與 Kotlin 兩套 client 實作的正確性上。因為路徑是在各自 client 本機解開後才寫入本機磁碟，server 端少這層檢查不會直接讓遠端攻擊者寫進 server 的 NAS 路徑（server 的 blob 路徑本來就只由 `user_id` 與 hash 組成），但 client 必須確保「解密後驗證不過關的路徑一律拒絕套用」，且不能因為是「server 傳來的加密 manifest」就放寬檢查。
  7. **加密 manifest 的儲存位置**：若放 PostgreSQL 新欄位（如 `manifest_ciphertext bytea`），需注意現行 `maxBody`／snapshot request body size 上限與大存檔清單（單 snapshot 檔案數上限）造成的 DB row 膨脹與 WAL／dump 體積增長；若作為特殊 manifest blob 存 NAS，則要把它納入 `blobs` 引用與 retention 清理範圍，且不能依賴 `path` 欄位引用。兩種方式都需要明確的格式版本欄位（如 `manifest_format`、`key_id`），讓舊 client 能明確拒絕或提示升級，而不是把密文當成 JSON 解析失敗。
- **適用條件**：檔名、路徑結構與檔案修改時間本身被認定為高度敏感；且使用者接受 server 端失去 `unchanged` 自動比對、獨立清空保護與免下載的摘要計算，並接受三端（server、Rust core、Android Kotlin）協議與狀態機的重大改寫成本。

### 4.4 橫向比較總表

| 比較項目 | 方案 A：保持現況（可配 NAS 靜態加密） | 方案 B：僅加密 blob | 方案 C：含 manifest 加密 |
| --- | --- | --- | --- |
| 檔案內容對 server 保密 | 否 | 是 | 是 |
| 檔名／相對路徑對 server 保密 | 否 | 否 | 是（但 `local_path_hint`、`game.name` 等預設仍明文） |
| 檔案大小／修改時間對 server 保密 | 否 | 否（或為密文大小） | 部分（若摘要不上報則較少，但 UI 與衝突時間顯示受影響；網路層大小仍可觀察） |
| Hash 去重／跨裝置秒傳 | 完全保留 | 受限，需靠 client 明文→密文 ID 快取或犧牲去重 | 受限（同方案 B，且 manifest 內容比對也需 client 參與） |
| `Content-Range` 上傳續傳／Range 下載 | 不變 | 可分塊 AEAD 保留（針對密文 byte offset） | 可分塊 AEAD 保留（針對密文 byte offset） |
| Server 上傳 SHA-256 驗證 | 不變 | 可保留（驗密文 hash），但 URL hash 與大小欄位語意需調整 | 同方案 B |
| `verify --checksum` 與 missing 自動補傳 | 不變 | **補傳機制受影響**，需解決重加密密文 hash 改變問題 | 同方案 B，且 server 不知道哪些明文檔對應哪個 blob |
| `publish`／衝突解決 server 原子複製 | 不變 | 幾乎不變（`target_key`／`path` 明文） | 視 manifest 封裝粒度而定；整包加密時分區合併需改由 client 參與 |
| 分區補齊（ADR-012）／清空保護 | 不變 | 可保留（需調整 `size` 語意，處理好 `path = '.'` 不受影響） | 大幅削弱或需改由 client 解密合併／判斷 |
| 冪等重送（`operationId`） | 不變 | 若不重複改變已建立的 manifest 則影響小 | client 必須持久化已加密的 request payload 以重用 |
| 歷史資料遷移 | 不需要 | 新舊格式並存或 client 重發新版本 | 同左，且新舊 manifest 結構差異更大 |
| NAS 備份／Restore Drill | 不變 | 備份中的 blob 變密文，但 DB 內檔名路徑與環境機密仍可能明文；drill 需增加「持金鑰 client 實測解密」驗證 | 備份中的 blob 與加密 manifest 變密文，但環境機密等未加密欄位仍需另保護；drill 同需實測解密 |
| 跨裝置金鑰分發／遺失風險 | 無 | **有（核心新增負擔）** | **有（核心新增負擔）** |
| 相對實作與維運成本 | 最低 | 中～高（主要在 hash／補傳／金鑰管理與本機對照表） | 高（協議、schema、server 交易邏輯與三端 client 全面改動） |

## 5. 成熟標準函式庫與密碼格式設計原則（僅評估，不實作）

若未來決定實作方案 B 或 C，應遵守以下防禦性原則，依據來自公開標準與函式庫官方文件：

1. **只用成熟的 AEAD 模式，禁止自創演算法與組合方式**
   - 首選 **AES-256-GCM**（OWASP 首選推薦的已驗證模式，key 至少 128 bits、建議 256 bits）或 **XChaCha20-Poly1305／ChaCha20-Poly1305**（如目標裝置 AES 硬體加速不一致時可評估，但全系統應統一單一演算法與格式版本，避免多演算法分支）。OWASP 明確建議不要自創演算法、有 AEAD 可用時優先使用已驗證模式。
   - 遵循 NIST SP 800-38D 對 GCM 的規範：使用 96-bit（12-byte）nonce；同一金鑰下絕不重用 nonce 加密不同明文；在本專案跨裝置離線場景下，每次加密以 CSPRNG 產生隨機 96-bit nonce，並注意單一金鑰累積加密的資料量與訊息次數上限。至於子金鑰的共用粒度（用途級共用子金鑰搭配隨機 nonce，或每個 blob／manifest 使用獨立子金鑰）兩者皆可滿足 nonce 唯一性要求，本文件不預設結論，統一列為待決策（見 §5 第 2 點與 §9）。
   - **AAD（Additional Authenticated Data）必須綁定上下文**：至少包含格式版本、演算法識別碼、`key_id`、用途（blob chunk 或 manifest）以及所屬識別（例如 chunk index 與總 chunk 數、或 manifest 的版本識別），防止有人把 A blob 的密文區塊複製貼到 B 位置或跨 snapshot 置換後仍通過 tag 驗證。AAD 本身不需保密，會與密文一起傳輸／儲存（或作為公開 header 傳輸並列入 AAD）。

2. **金鑰階層與金鑰分離（Envelope Encryption + HKDF）**
   - 帳號主金鑰 **ARK（Account Root Key，256-bit CSPRNG 隨機產生）**：只在 client 端產生與持有明文。
   - 由 ARK 透過 **HKDF-SHA-256（RFC 5869）** 配合明確的 salt 與 `info` context 字串導出子金鑰，且 blob 與 manifest 的加密金鑰用途必須分開，避免同一把 key 同時加密 blob 與 manifest。子金鑰的粒度有兩種未定的候選方向，優缺點如下（兩者皆未選定，列於 §9 待決策）：
     - **用途級共用子金鑰**：以不同 `info`（例如 `savehub:v1:blob` 與 `savehub:v1:manifest`）各導出一把子金鑰，再靠每次獨立的 CSPRNG 隨機 nonce 區分每一次加密。優點是格式與本機 metadata 最簡單，不需要為每個物件保存金鑰識別或額外包裝 DEK；代價是同一子金鑰累積加密的次數與位元組量較高，必須依金鑰版本定期輪換並監控單鍵用量（NIST SP 800-38D 對單一金鑰使用次數與資料量的限制）。
     - **每個 blob／manifest 獨立子金鑰（或獨立 DEK 加信封包裝）**：每個物件使用從 ARK 以獨特 per-object salt／`info` 經 HKDF 導出的獨立金鑰，或隨機產生獨立 DEK 後以 KEK 包裝並把包裝後的 DEK 與 key ID 存入加密信封 header。優點是單一加密金鑰只處理單一物件（或單一物件的有限區塊），大幅降低單鍵累積用量與 nonce 碰撞面；代價是信封 header 與本機對照表必須額外保存每物件金鑰識別或包裝後的 DEK（增加格式版本與 key ID 解析複雜度；若採 HKDF 導出且鹽值隨機產生後存於 header，補傳或重加密若要重現密文，必須重用原信封記錄的同一組 KDF 參數與 nonce 處理方式，需與 §4.2 的補傳設計一併審查）。
   - **KEK 與 DEK 分開**：本機以 KEK（由 OS keystore 保護的隨機金鑰或復原金鑰）包裝（wrap）ARK 後才落盤，不把裸 ARK 寫入設定檔、SQLite／Room、SharedPreferences 明文或環境變數。變更 KEK（例如換復原 passphrase）只需重新 wrap ARK，不需要重加密所有 blob（OWASP Cryptographic Storage Cheat Sheet 明確支持此設計）。

3. **跨語言一致的位元組級信封格式**
   - Rust、Kotlin、（若需解析 header 的）Go 三端對「加密檔」必須使用同一份二進位信封定義：固定的 magic bytes、格式版本、演算法 ID、`key_id`、nonce 長度與編碼、header 長度、chunk 長度欄位（使用明確寬度的整數，如 uint32/uint64 little-endian 或大端序擇一并寫死）、tag 長度（AES-GCM 128-bit）。
   - **避免以各自語言的 JSON 序列化結果直接作為被加密內容或 AAD 的 canonical bytes**：Go `encoding/json`、Rust `serde_json`、Kotlin `JSONObject` 在 key 排序、跳脫與數字格式上的預設行為不同。若 manifest 明文結構採 JSON，建議先定義嚴格的欄位格式與排序（或參考 RFC 8785 JCS 的 canonicalization 原則），再將序列化後的 UTF-8 bytes 交給 AEAD；更簡單的做法是解密後不驗證「密文與 JSON 字串 byte-for-byte 對應」，而是只把解密出來的 `entries` 正規化後使用，並以 AEAD tag 保護密文不被竄改即可（server 本來就不驗內部結構）。

4. **各平台可直接使用的官方／成熟函式庫**（評估名單，非現在新增依賴）：
   - **Rust Client Core（Windows／Linux 共用 `savehub-core`）**：
     - AES-GCM：`aes-gcm`（RustCrypto AEADs 系列，官方文件標示曾通過 NCC Group 安全稽核，並在支援的 CPU 使用 AES-NI／CLMUL 硬體指令）。目前 `savehub-core` 已有 `sha2` 依賴，可再搭配 RustCrypto 的 `hkdf` 與 `argon2`（若採 passphrase 衍生 KEK），金鑰與 nonce 隨機來源使用作業系統 CSPRNG（`getrandom`）。
     - 官方文件：<https://docs.rs/aes-gcm/latest/aes_gcm/>、<https://docs.rs/hkdf/latest/hkdf/>、<https://docs.rs/argon2/latest/argon2/>。
   - **Android（Kotlin，`client-android`）**：
     - AES-GCM：Java／Android 標準 JCA API `javax.crypto.Cipher`（`AES/GCM/NoPadding`）搭配 `javax.crypto.spec.GCMParameterSpec(128, nonce)` 與 `java.security.SecureRandom`。專案內 `SessionStore.kt` 已採用完全相同組合，代表目前 minSdk 26 環境與既有程式風格可直接沿用，不需要導入 UniFFI 或額外 native crypto 庫。
     - 本機包裝金鑰（KEK）：使用 `AndroidKeyStore` 產生的非匯出 AES key 來加解密本機保存的 ARK（同 `SessionStore.kt` 模式）。依 Android 官方文件，Keystore key material 不進入 app 行程；若開啟 `setUserAuthenticationParameters`（要求鎖屏／生物辨識後才能用 key）雖可提升本機保護，但會讓背景自動同步或無人值守還原需要互動驗證，是否啟用需列入待決策。
     - 官方文件：<https://developer.android.com/privacy-and-security/keystore>、<https://developer.android.com/privacy-and-security/cryptography>。
   - **Go Server（`server/`）**：
     - 在真正的 E2EE 架構下，**server 不應持有明文資料金鑰，因此 server 通常完全不需要呼叫解密函式庫**！這是最小化信任面（TCB）與依賴面的好處：server 只需繼續用標準庫 `crypto/sha256` 驗證密文 SHA-256 與處理不透明位元組。
     - 若未來某些管理功能（例如 server 代存 `wrapped_ark` 時需要產生 nonce 或測試 wrap 格式）需要加密原語，Go 1.27 標準庫已內建 `crypto/aes`、`crypto/cipher`（`NewGCM`）、`crypto/rand` 與 **`crypto/hkdf`**（實作 RFC 5869，無需新增第三方套件）；密碼雜湊則繼續使用專案已依賴的 `golang.org/x/crypto/argon2`（且衍生加密 KEK 的 Argon2id 必須使用獨立於登入密碼 hash 的 salt 與參數紀錄，絕不可直接拿 `users.password_hash` 或登入 hash 的輸出當加密金鑰——因為 server 持有 `password_hash`，若 KEK 可由 `password_hash` 推出，拿到 DB dump 的人就能離線解出 `wrapped_ark`）。
     - 官方文件：<https://pkg.go.dev/crypto/aes>、<https://pkg.go.dev/crypto/cipher#NewGCM>、<https://pkg.go.dev/crypto/hkdf>、<https://pkg.go.dev/golang.org/x/crypto/argon2>。

## 6. 使用者金鑰保管、跨裝置還原與復原策略

金鑰管理是 E2EE 在 SaveHub 最大的實作與產品成本，遠超過呼叫加密函式庫本身。以下策略皆以「不改變帳密登入、不強制導入 QR code／pairing code 登入」為前提設計（若未來要引入已登入裝置核准機制，列於 §9 待決策）。

### 6.1 核心矛盾：帳密登入不等於金鑰分享

現行決策是「裝置加入採帳密登入，不做 pairing code / QR code」。但帳密登入只解決「server 承認這台裝置屬於這個帳號」的授權問題；E2EE 還需要「把能解密歷史資料的秘密安全地送到這台新裝置」。這個秘密不能由 server 主動提供，否則 server 就具備解密能力，不再是 E2EE。

因此無論方案 B 或 C，新裝置登入後必然面臨二選一：
1. 使用者多提供一個與登入密碼無關的**復原秘密**（復原金鑰字串或獨立的加密 passphrase）；或
2. 由**另一台已解鎖金鑰的在線裝置**把金鑰加密轉傳過來；或
3. 金鑰直接由帳號密碼衍生（新裝置輸入帳密就自動還原，但對 server 的保密性大幅妥協，見 §6.3）。

產品設計不能假裝「只輸入帳密」同時達到「完整 E2EE」與「免保管額外秘密」，兩者在數學與信任邊界上無法兼得（若 server 能單憑帳密把金鑰還給使用者，任何能取得帳密或控制 server 驗證流程的一方也能取得）。

### 6.2 金鑰分層與各平台本機保管落點

建議採三層結構：

- **根金鑰 ARK（256-bit 隨機值，帳號級唯一）**：所有資料加密子金鑰的來源。明文只存在 client 記憶體與（加密後的）本機保存檔中，永不以明文上傳 server。
- **本機 KEK（OS 原生安全儲存）**：每個已解鎖的裝置在本地產生一把隨機 KEK，用 KEK wrap ARK 後把 wrapped blob 存在本機設定或 DB，KEK 本身交給 OS 保管：
  - **Windows（桌面 GUI 與未來 CLI）**：桌面端已有 `keyring` crate 寫入 Windows 認證管理員的機制（`client-desktop/src-tauri/src/secrets.rs`），可把本機 KEK 的 base64 字串存入同類條目（或改用 DPAPI `CryptProtectData` 綁定 Windows 使用者帳號後加密本機檔案）。需注意 `keyring` 現行存的是單一字串 entry，不同步到別台電腦（Windows 認證管理員預設不漫遊自訂密碼條目），因此不能把它當跨裝置同步管道。
  - **Android**：沿用 `SessionStore.kt` 的 `AndroidKeyStore` 非匯出 AES-256-GCM key wrap ARK。依 Android 官方 Keystore 文件，key material 在系統行程處理、不進入 app 行程，且可選擇綁定 TEE／StrongBox 硬體。但 Keystore key 會因裝置重設、部分鎖屏安全設定變更或特定生物特徵重新註冊（若啟用 `setInvalidatedByBiometricEnrollment` 預設值）而失效或無法使用——**所以 Android Keystore 只能當本機便利副本，絕對不能當 ARK 的唯一備份**。
  - **Linux CLI**：現行已確認決策「Linux 第一版只做 CLI」，Linux 桌面環境的 D-Bus Secret Service 在無桌面／伺服器環境未必存在或解鎖。若純以檔案（`0600`）存放 KEK，磁碟映像被複製時 KEK 與 wrapped ARK 會一起外流。較穩妥的折衷是：Linux CLI 允許以「使用者互動輸入的 passphrase／復原金鑰解鎖本機加密的 key file」或設定 OS keyring／secret service 為選配；若無 keyring 可用，明確提示本機金鑰檔案的保護邊界，不要假裝它等同硬體保護。
- **跨裝置／災難復原層**：讓新裝置（或重灌系統後失去 OS keystore 的舊裝置）重新取得 ARK 的管道，見 §6.3。

### 6.3 跨裝置分發與災難還原方案比較

以下比較中，若採「把 wrapped ARK 存到 server DB」的做法，server 端只是多存一個不透明的加密封裝欄位（例如 `user_keys.wrapped_ark bytea`、`wrap_method`、KDF salt 與參數版本），PostgreSQL 的資料庫匯出通常會自然把該欄位一起保存，不需額外儲存機制（實際備份組成以當時生效的備份機制為準）。

| 策略 | 新裝置體驗 | 對 server 的保密性 | 密碼重設相容性 | 主要風險／代價 | 評估 |
| --- | --- | --- | --- | --- | --- |
| **S1：獨立高熵復原金鑰**（256-bit 隨機金鑰以 Base32／Base64url 顯示成可抄寫字串，或直接作為 wrap ARK 的 KEK；wrapped 後的 ARK 存 server） | 帳密登入後，輸入（或貼上）一次復原金鑰即可解鎖並存入本機 OS keystore | **高**：server 從未接觸復原金鑰或裸 ARK；DB 裡只有密文 wrapped ARK | **完全相容** `changePassword` 與 NAS `reset-password`（金鑰與帳密無關） | 使用者若未妥善抄寫保存，且所有本機 keystore 裝置同時遺失／損毀 → **所有加密歷史永久無法解密** | **首選推薦**；最能符合「個人自架但保有真正 E2EE 邊界」的需求，也保留 NAS 本機重設密碼的救援能力 |
| **S2：獨立高熵復原 passphrase 衍生 KEK wrap ARK**（用 Argon2id + 隨機 salt 從 passphrase 導出 KEK） | 輸入自訂的長 passphrase | 中高（取決於 passphrase 強度；server／DB 持有 wrapped ARK 後，弱 passphrase 有離線被猜測的風險） | 完全相容 | 人類自選密碼強度難以保證；KDF 參數要記錄版本以便日後調高 | 可作為 S1 的替代包裝方式，但應提供強度門檻並與 S1 並存為「顯示一次的高熵隨機金鑰」最單純 |
| **S3：在線已授權裝置端對端轉傳 ARK**（新裝置登入後產生一次性加密金鑰對並上傳公鑰；舊裝置上由使用者確認「核准新裝置取得金鑰」後，用新裝置公鑰加密 ARK 上傳，新裝置拉取） | 不需手抄長字串，但**需要另一台舊裝置開機在線並操作確認** | 高（若轉傳信封正確設計並與使用者裝置 ID／一次性請求綁定，server 僅中繼密文） | 完全相容 | 所有舊裝置同時故障時仍需 S1／S2 的離線復原管道作後援；「按核准新裝置」的流程與現行決策「不做 pairing code / QR code」的界線需由使用者確認（它不是用來登入的配對碼，而是登入後的金鑰核准，但仍應先問過使用者） | 可作為 S1 的**附加便利選項**，不宜取代離線復原金鑰 |
| **S4：以帳號密碼在 client 端衍生 KEK wrap ARK 存 server**（新裝置只需帳密即可自動還原） | **最好**：完全無感，與現行帳密登入一模一樣 | **低～中**：TLS 終結在 server／Caddy 這側，server 在每次登入時本來就會收到明文密碼以驗 Argon2id；惡意或被入侵的 server 只需在登入時順手用該密碼解 `wrapped_ark` 即可拿到 ARK。因此它主要只防「純粹的離線 DB／磁碟／備份外洩」，不防運行中的 server 被入侵 | 改密碼時 client 需用新密碼重新 wrap ARK 並上傳更新；但 NAS `reset-password` 是在無舊密碼下重設密碼，重設後新密碼**解不開**舊的 `wrapped_ark`，所有裝置都會被迫重新登入且無人持有新 KEK，仍需額外復原管道！ | 使用者以為有完整 E2EE，實際對 server 不具零知識保護；且與 `reset-password` 流程嚴重衝突 | **不建議作為 E2EE 主方案**。若目標只是「防靜態備份外流」，直接用 NAS 靜態加密更簡單，不必承擔 S4 的假安全與重設密碼死結 |

**結論**：若未來要實作真正的 E2EE，金鑰保管應以 **S1（高熵隨機復原金鑰）為必要基礎**，並把 `wrapped_ark`（由 S1 的復原金鑰 wrap）存放在 server DB 供隨時拉取；使用者輸入復原金鑰後在本地 unwrap 出 ARK。S3 可作為日後經使用者同意後的便利性增強，但 S1 仍是所有裝置遺失時的最後保障。

UI 必須在啟用加密時要求使用者明確確認「已保存復原金鑰」，並在設定頁提供「更換復原金鑰」與「重設加密金鑰（放棄舊資料解密能力）」的明示選項。注意**不能提供「再次顯示／匯出原復原金鑰」**：
- 依上述架構，本機只以 OS 保護的本機 KEK 保存包裝後的 ARK，**不保存復原金鑰本身**；server 也只存 `wrapped_ark`（密文）。兩邊都沒有原復原金鑰可供讀回，因此在已解鎖本機 ARK 的前提下也無法把原復原金鑰還原出來給使用者看。
- 正確的「更換復原金鑰」流程是**重新產生一把新的高熵復原金鑰，並以它重新包裝（re-wrap）同一把已解鎖的 ARK**：在本機產生新的隨機復原金鑰 → 用新復原金鑰 wrap 現有 ARK 成新的 `wrapped_ark` → 將新 `wrapped_ark` 上傳並確認 server 已原子替換成功（替換前舊 `wrapped_ark` 仍可用舊復原金鑰解開，避免上傳中斷造成新舊金鑰都無法還原的窗口期）→ 向使用者顯示一次新金鑰並要求其確認保存，提示舊復原金鑰自此不再適用於 server 上的最新 `wrapped_ark`。
- 這個操作只更換保護 ARK 的封裝 KEK，ARK 本身與既有 blob／manifest 密文都不變，因此所有裝置本機已保存的 ARK 副本不受影響（OWASP 的 DEK／KEK 分離原則）。若產品未來希望「輸入原復原金鑰字串即可隨時查看」，唯一做法是額外在本機安全儲存保存一份復原金鑰本體，但那會增加本機被入侵時同時流失 ARK 與復原金鑰的面，預設不建議。

### 6.4 密碼重設、Session 撤銷與金鑰輪換的邊界

- **改密碼與 `reset-password`**：在 S1 架構下，帳號密碼只用於登入 session 與 `users.password_hash`，與 ARK 完全解耦。因此：
  - `changePassword` 登出其他裝置 session 後，那些裝置只是需要重新登入拿 token，本機 OS keystore 內的 ARK 副本仍在（重新登入同一帳號即可繼續使用）。
  - NAS 本機 `savehub-api user reset-password` 重設密碼並登出所有 session 後，使用者用新密碼登入任一仍保有本機 ARK 的裝置，或在新裝置登入後輸入復原金鑰，即可無縫恢復同步與解密。**這避免了 S4 在 `reset-password` 後新密碼解不開 DB 內 `wrapped_ark`、導致新裝置與重登入後需要重新封裝金鑰的問題（在 S1 下舊有裝置解鎖後本機已保存的 ARK 副本也完全不受帳密變更影響）。**
  - 若選擇「已登入裝置的本機金鑰是否跟著 session 一起失效」則是另一個產品選擇：為安全起見，本機保存的 wrapped ARK 不必隨 access token 過期而刪除，否則每次 refresh token rotation 異常（ADR-011 指出 refresh 回應遺失就需重新登入）都會要求使用者重輸復原金鑰，體驗過於脆弱。只要 server 拒絕其 API 存取，該裝置就拿不到新的遠端密文。
- **裝置撤銷（`revokeDevice`）的限制與金鑰輪換**：
  - 現行撤銷只撤 session。撤銷後的裝置仍保有：(1) 本機已下載的明文存檔與本地備份；(2) 若曾解鎖過，其本機 OS keystore 裡的 ARK 副本。如果該裝置的儲存隨後被第三方取得，且該第三方手上另有先前抓下來的遠端密文備份，仍可能解開那些舊密文。
  - 要阻斷「被撤銷裝置未來再解密新上傳內容」，必須**輪換 ARK**：產生新 ARK（`key_version + 1`），以新金鑰加密後續新上傳的 blob／manifest，並將以新 KEK／新復原金鑰包裝的新 `wrapped_ark` 分發給剩餘授權裝置。舊版本資料由於標記了 `key_id`／`key_version`，擁有舊 ARK 的既有裝置仍能讀取舊歷史，新撤銷裝置則拿不到新 ARK 而無法讀取新上傳資料（前提是新 `wrapped_ark` 不以舊 ARK 加密後留在 server 上讓舊裝置可讀！必須為每台剩餘裝置分別封裝，或提供新復原金鑰給使用者）。
  - **輪換後新裝置如何讀到舊歷史（舊 ARK 由新 ARK 包裝保存）**：輪換後才登入的新裝置（或重灌後失去本機金鑰環的裝置）若只從 server 解出最新 ARK，會發現輪換前的舊歷史是用舊 ARK 加密而無法解密。因此輪換時必須同時產生並保存**由新 ARK 包裝的舊 ARK 封裝**（例如在金鑰封裝資料中保存 `wrapped_previous_ark`：以新 ARK 經 HKDF 導出的專用 key-wrap 子金鑰封裝舊 ARK，並在 AEAD 的 AAD 綁定 `old_key_version` 與 `new_key_version`；有多代歷史時形成金鑰版本鏈或金鑰環）。這樣新裝置只要持有新復原金鑰解出最新 ARK，就能依序解開歷代舊 ARK，組出完整的本機金鑰環來讀取所有歷史版本；既有裝置同步最新金鑰封裝時也可用舊 ARK 驗證後補入本機金鑰環。依 OWASP 金鑰輪換指引，舊 key 不能因輪換立即銷毀，需以受新 key 保護的形式封存並標示版本狀態。
  - **上述金鑰鏈的安全邊界**：把舊 ARK 用新 ARK 包裝保存，是為了讓「合法持有新 ARK 的裝置能讀舊歷史」，不代表撤銷裝置會失去它先前已經持有的舊 ARK（撤銷裝置在撤銷前就能解開所有舊版本，那部分舊內容對它本來就不是機密）；同時這也表示「取得最新 ARK 的人等同取得歷代所有舊 ARK」。若威脅情境是「舊 ARK 已外洩，且攻擊者手上已有輪換前加密資料的密文副本」，把舊 ARK 包裝保存並不能讓那些舊密文重新變機密。
  - 若擔心的是「舊資料本身已因金鑰外洩而不安全」，僅輪換新上傳的 key 不夠，必須由持有新舊金鑰的 client 把舊 snapshot 解密後以新 key 重新加密上傳（server 無法代勞）。這對 20+7 版歷史、10 GiB 上限大檔與多裝置同時離線的情境成本極高，還會與 `baseSnapshotId` 衝突偵測、retention 與 pinned 版本保留互相影響。
  - **建議**：預設撤銷維持現行「只撤 session」，但在文件與 UI 明示其邊界；「金鑰輪換」作為未來選配功能，並提供「僅未來版本用新 key（舊 ARK 由新 ARK 包裝保存，不重加密舊歷史）」與「完整歷史重加密（昂貴，需 client 在線執行）」兩種明確模式供未來決策。

### 6.5 金鑰與備份分離、Restore Drill 改變

> 以下針對 E2EE 的備份要求以「概念性備份組成」表達；`deploy/backup.sh` 的具體暫存、置換與環境檔命名方式可能因正在進行的備份修正而改變，不在此假設特定實作版本。

- **禁止把解鎖金鑰放進 server 環境或環境設定檔（`.env`）**：OWASP 強調金鑰應與加密資料分開儲存。NAS 備份流程的產物包含資料庫匯出與 blob 目錄副本，並可能依版本一併收錄環境設定副本。若為了方便 server 自動掛載而把 ARK／主金鑰寫進 `.env` 或環境變數，會產生兩個後果：
  1. server 本身持有金鑰 → 本質退化成 server-side 加密（類似磁碟加密的應用層版本），防不了已登入的 server／API 被未授權存取。
  2. 若環境設定又被納入備份產物，備份目的地就同時擁有「所有密文」與「解密密鑰」→ 一旦備份外接硬碟或備份目錄外流，E2EE 形同虛設。
- **備份外流時仍會外洩的項目（不能樂觀宣稱「備份本身外放也不洩密」）**：
  - **未加密的資料庫欄位**：資料庫匯出包含整個 DB，而不只是加密欄位。`users.username`、`devices.name`、`games.name`、`sync_targets` 設定與 `target_bindings.local_path_hint` 無論方案 B 或 C 都是明文；方案 B 的 `snapshot_files` 還包含明文 `path`（檔名與相對路徑）、`target_key`、`size` 與 `modified_at`。此外 `wrapped_ark` 雖是密文，仍會隨匯出保存，強度取決於復原金鑰熵值。
  - **部署環境設定副本中的機密（如 `env`）**：依部署規劃，環境設定含必填的 `POSTGRES_PASSWORD`（資料庫密碼）以及使用 Cloudflare Tunnel 時的 `TUNNEL_TOKEN` 等敏感值。這些機密是 server／PostgreSQL／Tunnel 運作所需，**E2EE 完全不會加密它們**。如果環境設定以明文形式隨備份一起保存到同一目的地，備份一旦外流，對方取得的不只是部分明文中繼資料，還有資料庫連線密碼與 Tunnel 存取憑證——即使 blob 全是密文也一樣有嚴重的基礎設施安全後果。因此環境設定副本**必須另外加密或分開保管**（見下），不能只靠同機上的檔案權限（例如 `0600`）保護。
- **E2EE 下正確的備份姿勢**：
  - **環境設定副本二擇一妥善處理**：(a) 在寫入備份目的地前，先以獨立的備份加密金鑰加密環境設定副本——該金鑰不可存放在 NAS 常駐位置或同一備份媒體上（例如由執行備份的操作者當場提供 passphrase 加密，或使用僅離線保管私鑰的公鑰加密）；或 (b) 環境設定不隨一般備份產物一起保存，改由獨立的密碼管理器或秘密管理管道保管，災難復原時從該管道取回。若環境設定經加密後放入備份，Restore Drill 必須把「用獨立管道／金鑰解開環境設定」納入還原前置條件。
  - **資料與金鑰不混放**：資料庫匯出（含密文 `wrapped_ark`）與加密 blob 副本中不包含裸 ARK 或本機 KEK。使用者的復原金鑰（S1）與環境設定的備份加密金鑰都必須離線、異地保存（例如紙本、密碼管理器獨立條目或離線硬體媒介），絕對不要放進 NAS 上的備份資料夾或備份目的地媒體。
  - 若採 NAS／檔案系統層加密而非 E2EE，LUKS／ZFS 的掛載金鑰或復原金鑰同樣要與備份產物分開保存，且要考慮 NAS 重開機時誰負責輸入 passphrase 解鎖（若自動解鎖金鑰放在系統碟且系統碟不在備份範圍內，災難復原程序必須另外處理系統碟金鑰的還原）。
- **Restore Drill 必須調整**（以下以功能階段描述，不引用任何特定版本的步驟編號，實際流程以當時生效的 `plan/05-production/deployment.md` 為準）：
  - Drill 中的 `savehub-api verify --checksum`（或當時文件指定的等價完整性檢查）在 E2EE 下仍然有用，但語意降為「確認 NAS 上的**密文 blob** 與 DB 記錄的密文 hash／大小一致」。
  - `verify --checksum` **無法證明使用者手邊還有正確的金鑰**。因此除了該完整性檢查外，Drill 還必須在其端到端 client 驗證環節（例如最終以 client 登入下載確認的階段）明確包含：在一台乾淨的 client 環境登入帳號 → 輸入離線保存的復原金鑰（S1）解鎖 ARK → 實際下載並解密至少一個重要遊戲的最新與歷史 snapshot，確認 AEAD 驗證通過、還原後檔案可正常開啟，才算災難復原演練成功。同時若環境設定副本已加密，也必須演練從獨立保管管道取回並正確套用它的過程。若缺少解密與環境設定的實測，NAS 管理員可能在金鑰或環境機密早已遺失的情況下，看著 `verify` 全綠卻永遠救不回存檔。

## 7. 歷史遷移與新舊格式共存策略

若未來使用者決定在既有部署上啟用方案 B 或 C，不應嘗試原地修改既有歷史資料，建議採以下低風險路徑（僅策略評估，不實作）：

1. **以格式標記讓新舊 snapshot 共存，不強制遷移舊資料**
   - DB 與 manifest 增加明確格式／加密版本標記（例如 `encryption_mode: 'none' | 'blob' | 'manifest'` 與 `key_id`），舊版既有 snapshot 保持 `'none'`。Server 讀取時依標記決定回傳明文 manifest 或加密 manifest 欄位。
   - Client 內部統一把任何 snapshot 解析為明文的 `Vec<FileEntry>`／`Files` 資料結構再進行 diff 與比對，讓「舊版是明文 snapshot、新版是加密 snapshot」的跨版本 base 比對、下載還原與衝突顯示正常運作。
   - 方案 B 因 `path` 與 `target_key` 本來就明文，跨格式歷史相容性最好；方案 C 的 client 則必須確保舊明文 `snapshot_files` 查詢與新加密 manifest 下載走同一套轉換介面。
2. **新啟用加密只影響之後的新版本，不做 server 端批次轉檔**
   - Server 沒有金鑰、也沒有本機原始檔，不可能在 server 端自行把舊明文 blob 轉成加密 blob。若採 client 端遷移，正確做法是讓 client 將本機（或已下載驗證過）的內容走**標準新建 snapshot 流程**產生一個新的加密版本，舊的明文版本則繼續依現行 retention（20 版 + 每日一版 + 7 天寬限期）自然淘汰。
   - 切記：在舊明文 snapshot 與其引用的明文 blob 完全淘汰並超過寬限期刪除之前，NAS 現役儲存上仍然留有明文資料；而且**啟用加密前已經產出、且尚未被重新製作的新備份取代或銷毀的既有備份集（例如已輪替到外接硬碟、異地位置或其他備份目錄的副本）仍然保存製作當時的明文內容與明文中繼資料**——無論當時或未來的備份實作如何處理單一目的地的舊檔置換，已離開 NAS 的舊備份副本都不會自動變成密文。因此對外溝通不能宣稱「開啟加密後所有 NAS 資料與備份就不再有明文」，必須另外處理舊備份集的汰換／銷毀與寬限期資料（此屬操作程序與使用者確認範圍）。
3. **Blob 引用計數與清理安全性不可妥協**
   - 現行 `blobReferenced` SQL 以 `snapshot_files.hash = blobs.hash` 判斷引用，且無引用 blob 有 `unreferenced_since` 兩階段寬限期保護。加密遷移期間，無論新 manifest 欄位放在哪裡，都必須確保「加密 blob 的引用關聯」與現有清理鎖定機制（先寫引用再鎖 blob、清理時重新確認引用）完全一致，避免新版剛上傳的加密 blob 被當成無引用垃圾提前清掉。
   - 同一個明文檔在明文歷史與加密歷史中會佔用兩份儲存（一份明文 SHA-256 blob、一份密文 blob）直到舊版本淘汰；容量規劃（`MIN_FREE_BYTES` 與 NAS 剩餘空間監控）需把這段過渡期重複占用算進去。
4. **混合版本 client 的向下相容與阻擋**
   - 加密啟用後，未支援加密格式的舊版 client（例如還沒升級的 Android 手機或 Linux CLI）不能繼續上傳明文 snapshot 覆蓋加密遊戲，也不能把加密 manifest 當空清單或亂碼處理。Server 應在 create／complete／target binding 時依遊戲或帳號的加密設定檢查 client 宣告的版本能力，不符就明確回 `409` 或版本不相容錯誤碼要求升級，而不是沿用現行的解析錯誤。
   - 這會影響 `config_version`（`sync_targets` 變更才遞增）與 client version 協商機制：加密模式屬於帳號／遊戲的儲存格式狀態，建議獨立於 `config_version` 欄位表達，避免混淆目標設定變更與加密設定變更。

## 8. 整體建議

1. **維持已確認決策不變**：MVP 與近期 Phase 0–5 不導入 E2EE，繼續要求 Production 使用 HTTPS，並維持帳密登入、NAS 直接儲存 blob、server 端原子 `publish`／衝突解決與 `verify --checksum` 等既有架構。本文件不修改 `plan/` 或 `api/` 任何契約。
2. **先確認真正的威脅模型再選加密層級**：
   - 若主要擔憂是「NAS 硬碟外流、備份硬碟遺失、離線備份被翻閱」→ 優先選 **NAS／檔案系統層靜態加密**（方案 A 的強化版），而非 E2EE。這樣幾乎零協議成本、不損失去重／續傳／自動補傳，也沒有跨裝置金鑰分發與遺失即全毀的問題；只要落實「NAS 掛載金鑰與 `backup.sh` 輸出分開保管」。
   - 若未來確實需要「連 server 與 DB 管理端都不能看內容」→ 才進入 E2EE 設計。
3. **若做 E2EE，優先順序建議為「方案 B（僅加密 blob）」先於「方案 C（含 manifest 加密）」**：
   - 理由：方案 B 能保住絕大多數 server 端核心能力（`target_key`／`path` 明文使 `makeLatest` 分區補齊、`publish` 原子複製、衝突列表資訊與路徑檢查都不用重寫），加密邊界清楚（只加密 blob 位元組流）。
   - 選方案 B 時必須在正式設計階段先解決三件事（本文件僅指出方向，不定案）：
     - (a) 密文定址、大小欄位（`b.size <> f.size`）與 missing 補傳在重加密下的可重現／對應機制；
     - (b) 分塊 AEAD 信封格式與本機「明文 hash → 密文 blob ID」對照快取，以兼顧跨版本去重與非單一巨塊 GCM；
     - (c) 採 S1 獨立高熵復原金鑰的 ARK 信封金鑰架構，並將 wrapped ARK 與本機 OS keystore 落實分離。
   - 只有在使用者明確認定「存檔相對路徑與檔名本身就需要對 server 隱藏」時，才值得升級到方案 C；升級前須先接受 `checkTargets`／清空保護／分區合併／摘要統計改由 client 參與而導致的 server 保護力下降與三端改寫成本，並一併決定 `local_path_hint`、`games.name`、`include_patterns` 等 metadata 要如何最小化，否則會花大成本加密檔名卻在別欄位留下路徑線索。

## 9. 待決策事項（供未來使用者確認，本文件不做決定）

1. **是否需要在 Roadmap Phase 6 實際啟動 E2EE？** 還是以 NAS／檔案系統層加密加上現行 HTTPS 就已足夠？
2. **威脅模型與機密範圍**：要防的是離線磁碟／備份外流，還是包含已登入 server／DB 被入侵？若選 E2EE，是否接受檔名路徑、檔案大小、修改時間、`games.name` 與 `local_path_hint` 仍為 server 可見的明文？
3. **是否願意接受「金鑰遺失即資料永久無法解密」？** 是否接受在 UI 強制引導保存高熵復原金鑰，並提供「放棄舊資料解密的金鑰重設」逃生門？Server 與開發團隊都不提供後門復原。
4. **金鑰復原方式選擇**：是否採 S1 獨立高熵隨機復原金鑰（搭配 DB 存 wrapped ARK）？是否允許 S3「由另一台在線已授權裝置核准轉傳金鑰」作為額外選項（是否與「不做 pairing code / QR code」決策衝突需使用者裁定）？還是接受 S4 帳密衍生 KEK 換取無感登入、但放棄對即時 server 的金鑰保密？
5. **裝置撤銷後的金鑰政策與輪換細節**：撤銷裝置維持只撤 session（不輪換 ARK），還是要求撤銷時自動／手動輪換 ARK？輪換時是否採「舊 ARK 由新 ARK 包裝保存（形成金鑰版本鏈供新裝置讀取舊歷史）」而不重加密舊歷史，還是需要把歷史版本（含 pinned 與衝突中版本）一併以新 key 重加密？舊金鑰包裝要保留多少代、何時清理？
6. **子金鑰粒度與單鍵用量控制**：採用途級共用子金鑰（blob／manifest 各一把，搭配隨機 96-bit nonce 與定期版本輪換），還是每個 blob／manifest 使用獨立子金鑰或獨立 DEK（信封 header 記錄 key ID 或包裝後的 DEK／KDF salt）？若選後者，重加密補傳時的 KDF 參數與 nonce 重現規則為何？
7. **Blob 定址與補傳語意（若選方案 B）**：是否願意放寬「URL `{hash}` 必須等於上傳位元組 SHA-256」與 `snapshot_files.size` 等於檔案大小的現行約定？或者接受 client 本機保存密文／封裝參數以確保重現相同密文 hash？`snapshot_files.hash` 是否允許改為存放非「明文 SHA-256」的識別值？
8. **本機 metadata 與本地備份加密範圍**：啟用 E2EE 後，本機 SQLite／Room 對照表與本地備份（預設保留 5 份明文存檔與明文 `manifest.json`）是否也要加密？還是界定「本機已還原與備份資料由 OS 帳號與磁碟加密保護」即可？
9. **Linux CLI 金鑰解鎖方式**：在無桌面環境的 Linux CLI 上，使用者能接受每次解鎖輸入 passphrase／復原金鑰，還是需要常駐的 OS keyring／明文權限檔案（`0600`）來維持背景／非互動同步體驗？（與未來 Linux 自動同步決策相關）
10. **Android Keystore 是否綁定使用者驗證**：本機 KEK 是否需要使用者解鎖裝置／生物辨識後才能使用？若啟用，手動同步體驗與 Keystore 金鑰失效時的回退流程為何？
11. **NAS 自動掛載與備份環境設定保護**：若走 NAS 靜態加密，NAS 重開機是否要求人工輸入加密 passphrase？備份產物中的部署環境設定（含 `POSTGRES_PASSWORD`、`TUNNEL_TOKEN` 等機密）要另外加密還是與資料庫／blob 備份分開存放？其保管與分離稽核由誰負責？

## 參考官方公開文件

- 本專案文件與程式碼：
  - `plan/README.md`、`plan/07-decisions/confirmed-decisions.md`、`plan/07-decisions/adr-index.md`（ADR-008 至 ADR-017）
  - `plan/01-architecture/data-and-storage.md`、`plan/02-communication/sync-flows.md`、`plan/04-domain/conflict-recovery.md`、`plan/05-production/security.md`、`plan/05-production/deployment.md`、`plan/05-production/observability-operations.md`、`plan/06-delivery/roadmap.md`
  - `server/internal/server/snapshots.go`、`blobs.go`、`maintenance.go`、`auth.go`、`migrations/0001_init.sql`、`server/cmd/savehub-api/main.go`、`deploy/backup.sh`
  - `crates/savehub-core/src/manifest.rs`、`backup_restore.rs`、`client-desktop/src-tauri/src/secrets.rs`、`client-android/app/src/main/java/io/savehub/android/SessionStore.kt`、`Backups.kt`
- NIST SP 800-38D — Recommendation for Block Cipher Modes of Operation: Galois/Counter Mode (GCM) and GMAC：<https://csrc.nist.gov/pubs/sp/800/38/d/final>（PDF：<https://nvlpubs.nist.gov/nistpubs/Legacy/SP/nistspecialpublication800-38d.pdf>）
- RFC 5869 — HMAC-based Extract-and-Expand Key Derivation Function (HKDF)：<https://www.rfc-editor.org/rfc/rfc5869>
- RFC 8785 — JSON Canonicalization Scheme (JCS)：<https://www.rfc-editor.org/rfc/rfc8785>
- OWASP Cheat Sheet Series — Cryptographic Storage Cheat Sheet（加密層級、AEAD 模式選擇、CSPRNG、金鑰輪換、KEK／DEK 分離與金鑰儲存原則）：<https://cheatsheetseries.owasp.org/cheatsheets/Cryptographic_Storage_Cheat_Sheet.html>
- OWASP Cheat Sheet Series — Key Management Cheat Sheet：<https://cheatsheetseries.owasp.org/cheatsheets/Key_Management_Cheat_Sheet.html>
- Go 標準庫與官方套件文件：
  - `crypto/aes`：<https://pkg.go.dev/crypto/aes>
  - `crypto/cipher`（`NewGCM`）：<https://pkg.go.dev/crypto/cipher#NewGCM>
  - `crypto/hkdf`（Go 標準庫實作 RFC 5869）：<https://pkg.go.dev/crypto/hkdf>
  - `golang.org/x/crypto/argon2`：<https://pkg.go.dev/golang.org/x/crypto/argon2>
- Rust 函式庫官方文件（docs.rs）：
  - RustCrypto `aes-gcm`：<https://docs.rs/aes-gcm/latest/aes_gcm/>
  - RustCrypto `hkdf`：<https://docs.rs/hkdf/latest/hkdf/>
  - RustCrypto `argon2`：<https://docs.rs/argon2/latest/argon2/>
- Android 官方開發者文件：
  - Android Keystore 系統（金鑰不可匯出、TEE／StrongBox、key invalidation 與使用者驗證授權）：<https://developer.android.com/privacy-and-security/keystore>
  - Cryptography 總覽：<https://developer.android.com/privacy-and-security/cryptography>
