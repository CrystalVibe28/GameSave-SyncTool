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
     - `verify`（針對密文大小與密文 SHA-256）在 B-1 下幾乎可直接沿用；Restore Drill 只需把最後一步「client 登入並下載」加強為「client 用正確金鑰實際解密並比對明文具體 hash／tag 成功」。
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
| NAS 備份／Restore Drill | 不變 | 備份檔變密文；drill 需增加「持金鑰 client 實測解密」步驟 | 同方案 B |
| 跨裝置金鑰分發／遺失風險 | 無 | **有（核心新增負擔）** | **有（核心新增負擔）** |
| 相對實作與維運成本 | 最低 | 中～高（主要在 hash／補傳／金鑰管理與本機對照表） | 高（協議、schema、server 交易邏輯與三端 client 全面改動） |

## 5. 成熟標準函式庫與密碼格式設計原則（僅評估，不實作）

若未來決定實作方案 B 或 C，應遵守以下防禦性原則，依據來自公開標準與函式庫官方文件：

1. **只用成熟的 AEAD 模式，禁止自創演算法與組合方式**
   - 首選 **AES-256-GCM**（OWASP 首選推薦的已驗證模式，key 至少 128 bits、建議 256 bits）或 **XChaCha20-Poly1305／ChaCha20-Poly1305**（如目標裝置 AES 硬體加速不一致時可評估，但全系統應統一單一演算法與格式版本，避免多演算法分支）。OWASP 明確建議不要自創演算法、有 AEAD 可用時優先使用已驗證模式。
   - 遵循 NIST SP 800-38D 對 GCM 的規範：使用 96-bit（12-byte）nonce；同一金鑰下絕不重用 nonce 加密不同明文；由 CSPRNG 產生 nonce（或採用有明確唯一性保證的計數器機制，但以本專案跨裝置離線場景而言，每次加密用 CSPRNG 產生隨機 96-bit nonce 並讓每個 blob／manifest 使用獨立子金鑰最簡單安全），並注意單一 key 加密資料量與次數的統計邊界。
   - **AAD（Additional Authenticated Data）必須綁定上下文**：至少包含格式版本、演算法識別碼、`key_id`、用途（blob chunk 或 manifest）以及所屬識別（例如 chunk index 與總 chunk 數、或 manifest 的版本識別），防止有人把 A blob 的密文區塊複製貼到 B 位置或跨 snapshot 置換後仍通過 tag 驗證。AAD 本身不需保密，會與密文一起傳輸／儲存（或作為公開 header 傳輸並列入 AAD）。

2. **金鑰階層與金鑰分離（Envelope Encryption + HKDF）**
   - 帳號主金鑰 **ARK（Account Root Key，256-bit CSPRNG 隨機產生）**：只在 client 端產生與持有明文。
   - 由 ARK 透過 **HKDF-SHA-256（RFC 5869）** 配合獨立的 salt 與明確的 `info` context 字串（例如 `savehub:v1:blob` 與 `savehub:v1:manifest`）導出用途分離的子金鑰，避免同一把 key 同時加密 blob 與 manifest。若要進一步降低單一 GCM key 的加密量，可為每個檔案／每個 blob 從 HKDF 導出或隨機產生獨立 DEK，再把該 DEK 用 KEK wrap 後連同密文保存（需評估每檔 DEK 管理的 metadata 成本；對個人存檔場景，按「帳號 → 用途子金鑰 → 隨機 nonce」並控制版本輪換已足夠直觀，子金鑰細粒度列為待決策）。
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
