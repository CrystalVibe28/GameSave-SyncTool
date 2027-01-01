# NAS 管理員操作指南

給在 NAS 上架設與維護 SaveHub 的人。本文件整理日常工作的順序、判斷與常見陷阱；細節只寫在各專題文件，這裡給入口，不重複。

> 本文件依原始碼與設定檔靜態整理，撰寫時沒有實際執行其中的指令。第一次操作前，請先在演練環境走一遍，並確認備份可用。

## 找到要做的事

| 工作 | 本文 | 詳細文件 |
| --- | --- | --- |
| 首次部署、建立帳號 | [部署](#部署) | [部署規劃](../plan/05-production/deployment.md) |
| 更新版本、確認 migration、回退 | [升級與 migration](#升級與-migration) | [升級與回退版本](../plan/05-production/deployment.md#升級與回退版本) |
| 每日備份、還原、演練 | [備份與還原](#備份與還原) | [Backup](../plan/05-production/deployment.md#backup線上備份)、[Restore Drill](../plan/05-production/deployment.md#restore-drill還原演練與災難復原) |
| 網域、Cloudflare、前置代理 | [HTTPS 與可信代理](#https-與可信代理) | [HTTPS 與代理](../plan/05-production/deployment.md#https-與-cloudflare--tunnel--前置代理) |
| 巡檢、告警、指標、稽核 | [巡檢與告警](#巡檢與告警) | [NAS 監控](nas-monitoring.md) |
| 限制每位使用者的容量 | [儲存配額](#儲存配額) | [使用者儲存配額](storage-quota.md) |
| 更新或搬移遊戲規則清單 | [離線更新清單](#離線更新遊戲規則清單) | [遊戲規則清單後端](game-catalog-server.md) |
| 審核使用者投稿 | [審核投稿](#審核使用者投稿) | 同上 |
| 出問題了 | [排障](#排障) | |

## 指令慣例

所有指令都在 **repo 根目錄**執行。為了縮短，本文件用 `dc` 代表 compose 指令，請先在 shell 定義：

```bash
dc() { docker compose -f deploy/compose.yaml "$@"; }
```

- **管理員就是能在 NAS 上執行 `savehub-api` 的人。** 沒有管理員帳號，也沒有任何 HTTP 管理端點。請管好 NAS 的 SSH 與 Docker 權限。
- **服務執行中用 `exec`**，會使用線上容器的同一個版本：`dc exec savehub-api savehub-api <子指令>`。第一個 `savehub-api` 是 compose 服務，第二個是執行檔，兩個都要寫。
- **服務停止時用一次性容器**：`dc run --rm savehub-api savehub-api <子指令>`。
- 用管道傳檔案時加 `-T`，例如 `dc exec -T savehub-api …`。
- **每個子指令都會先套用 migration。** 不要拿較新的 image 對還要給舊版使用的資料庫執行任何子指令，包含 `verify` 與 `user`。
- 改了 `deploy/.env` 之後要 `dc up -d`；`dc restart` 不會套用新的環境變數。
- 使用 Cloudflare Tunnel 時，在 `deploy/.env` 設 `COMPOSE_PROFILES=tunnel`，就不必每次加 `--profile tunnel`。
- 任何時候都不要用 `down -v`，它會刪除資料庫 volume。

### 子指令一覽

| 子指令 | 用途 |
| --- | --- |
| （無） | 啟動服務 |
| `migrate` | 只套用 migration |
| `verify [--checksum]` | 比對資料庫與磁碟上的 blob；`--checksum` 會重算 SHA-256 |
| `finish-restore` | 還原備份後、重新開放前執行：換發世代並重新起算寬限期，見[還原](#還原) |
| `user create <名稱>` | 建立帳號並印出隨機密碼 |
| `user reset-password <名稱>` | 重設密碼並登出該使用者的所有裝置 |
| `user quota <名稱>` | 查詢配額與已計入的用量 |
| `user set-quota <名稱> <大小>` | 設定配額 |
| `user clear-quota <名稱>` | 解除配額 |
| `catalog list\|show\|approve\|reject\|import\|export` | 遊戲規則清單，選項見[後文](#離線更新遊戲規則清單) |

沒有列出或刪除使用者的子指令。需要名單時可唯讀查詢：

```bash
dc exec postgres psql -U savehub -d savehub -c 'SELECT username, quota_bytes, created_at FROM users ORDER BY username'
```

## 部署

1. 確認 NAS 儲存池已掛載，建立專用的 blob 目錄，擁有者設為 `PUID:PGID`。見[儲存目錄與 PUID / PGID](../plan/05-production/deployment.md#nas-儲存目錄具名-volume-與-puid--pgid)。
2. 複製 `deploy/.env.example` 為 `deploy/.env`，權限設 `600`。至少填入 `POSTGRES_PASSWORD` 與 `BLOB_HOST_DIR`，並依[HTTPS 與可信代理](#https-與可信代理)選定網域設定。
3. 啟動並檢查：

   ```bash
   dc up -d --build
   dc ps
   curl -fsS https://<網域>/api/v1/health/ready
   ```

   `ready` 會檢查資料庫與 blob 目錄；`/api/v1/health` 只代表程式還活著。

4. 建立第一個帳號，把印出的密碼交給使用者，請對方登入後修改：

   ```bash
   dc exec savehub-api savehub-api user create <名稱>
   ```

   `ALLOW_REGISTRATION` 維持預設的 `false`，否則任何連得到網域的人都能註冊。

5. 對外開放前，先完成一次[備份](#備份與還原)與還原演練。

同一組資料庫與 blob 目錄只能有一個 `savehub-api` 實例，不要用 `--scale` 增加副本。

## 升級與 migration

照[升級步驟](../plan/05-production/deployment.md#升級步驟)進行：**備份 → 把現用 image 另存為 rollback tag → 切換版本 → build → `dc up -d` → 檢查**。從 v0.0.3 及更早版本升級時，`dc up -d` 之前要先做一次該步驟中的 `caddy_data` 擁有者調整。

migration 不需要手動執行，API 啟動時會先套用再開始服務。需要知道的是：

- 所有尚未套用的 migration 在**同一個交易**內執行。任何一個失敗就全部回滾，資料庫維持升級前的狀態，容器則會反覆重啟並在 log 印出 `migration <檔名>: …`。
- 檔名編號不連續是正常的（例如 `0004` 之後是 `0010`），不代表漏檔。
- 升級後確認已套用的清單：

  ```bash
  dc exec postgres psql -U savehub -d savehub -c 'SELECT name, applied_at FROM schema_migrations ORDER BY name'
  ls server/internal/server/migrations
  ```

  兩邊的檔名應完全一致。

- **能不能只換回舊 image，只看這份清單。** 資料庫有舊版不認識的檔名時，舊版會以「資料庫由較新的版本建立，不支援降版」拒絕啟動，只能連同升級前的備份一起還原。
- `0010`、`0012`、`0014`、`0016`、`0017`、`0018` 分別加入版本管理、遊戲規則清單、儲存配額、即時通知、遊玩租約與伺服器世代。升級過程套用了其中任何一個，就不能直接換回沒有它的 image。
- 升級也會補入新版的內建遊戲規則，但只新增缺少的規則，不覆寫 NAS 上已有的。要採用新版內容見[離線更新清單](#離線更新遊戲規則清單)。

PostgreSQL 大版本**不能**只改 `POSTGRES_IMAGE`，必須照[PostgreSQL 大版本升級](../plan/05-production/deployment.md#postgresql-大版本升級pg-18-起)搬移資料。

## 備份與還原

### 備份

```bash
sudo deploy/backup.sh "/volume1/savehub-backups/$(date +%Y%m%d-%H%M%S)"
```

線上執行，不需停機。每次用新的日期目錄；固定同一個目錄只會留下最新一代。內容是 `savehub.dump`、`blobs/` 與 `env`，帳號、版本歷史、配額與遊戲規則清單都包含在 dump 內。

- **排程**：放進 root 的 crontab。crontab 裡的 `%` 要寫成 `\%`：

  ```text
  30 3 * * * /<repo 絕對路徑>/deploy/backup.sh "/volume1/savehub-backups/$(date +\%Y\%m\%d-\%H\%M\%S)"
  ```

- **確認結果**：以結束代碼判斷，非零就是失敗。備份失敗不會觸發 SaveHub 的 Webhook 告警，要靠 NAS 排程本身的失敗通知。
- **輪替**：腳本不會刪除舊備份，請自行清理並留意空間。
- **異地**：至少留一份在另一台主機或外接碟。
- **保密**：`env` 含資料庫密碼、Tunnel 與 Webhook token，`savehub.dump` 含帳號資料，備份存放處的權限要與 NAS 本身同等看待。
- 備份成功不代表來源沒有損壞。請搭配[巡檢](#巡檢與告警)與還原演練。

### 還原

完整步驟見 [Restore Drill](../plan/05-production/deployment.md#restore-drill還原演練與災難復原)，建議至少每季在隔離環境演練一次。最容易出錯的地方：

- 備份中的檔名是 `env`，要還原成 `deploy/.env`，且執行 `docker compose` 的使用者必須讀得到。
- **演練時，還原出的 `.env` 仍指向正式環境。** 執行任何 `docker compose` 指令前，先換掉 `COMPOSE_PROJECT_NAME`、`POSTGRES_VOLUME`、`BLOB_HOST_DIR`、`CADDY_SITE_ADDRESS`、`HTTP_PORT` 與 `HTTPS_PORT`，並清空 `COMPOSE_PROFILES`、`TUNNEL_TOKEN` 與 `ALERT_WEBHOOK_URL`。否則可能停掉正式服務、覆寫正式資料，或把正式流量接到演練環境。
- `blobs/` 要連同隱藏檔 `.savehub-storage` 一起還原，它必須與資料庫的 `storage_id` 相符。不要自己新建或修改這個檔案。
- 資料庫還原到**全新的** `POSTGRES_VOLUME`，保留舊 volume 當退路。
- `SAVEHUB_API_IMAGE` 使用與備份相同的版本。**啟動 API 之前**先用一次性容器檢查：

  ```bash
  dc run --rm savehub-api savehub-api migrate
  dc run --rm savehub-api savehub-api verify --checksum
  dc run --rm savehub-api savehub-api finish-restore
  ```

  `verify` 要顯示 `0 個有問題`，`finish-restore` 要印出新的世代識別碼，且結束代碼都為 0，才執行 `dc up -d`。

#### 還原後防止舊版覆蓋新進度

備份比裝置上的進度舊時，用戶端可能把舊的最新版當成更新下載。因此每次把資料庫退回較早的時間點，包含[回退版本](../plan/05-production/deployment.md#回退版本)時還原升級前備份，都要依序進行：

1. **先停用用戶端**。請使用者關閉自動同步，再停止 API 與對外連線。只停 API 不夠，裝置會在恢復後立刻同步。
2. 還原資料庫與 blob，依序執行上面三個指令。API 一啟動就會清理過期項目，所以 `finish-restore` 必須在 `dc up -d` **之前**完成。
3. `finish-restore` 保留已完成的版本內容，並執行以下操作。
   - 將還原前尚未完成的快照標為失敗，防止延遲送達的完成請求發布舊進度。使用者核對版本後，可從本機重新掃描上傳。
   - 換發世代識別碼。支援的用戶端發現世代改變，會保留本機進度並停止自動覆寫，等使用者比較後選擇。
   - 重新起算已刪除遊戲、寬限期內版本與無引用 blob 的寬限期，保留完整的 `PURGE_GRACE_DAYS` 可以救回。
4. 啟動後，請使用者先在遊戲庫救回需要的已刪除遊戲，或釘選寬限期內的版本，再逐台恢復同步。
5. 備份之後的密碼變更與裝置撤銷也會退回。請重新撤銷遺失的裝置，必要時執行 `user reset-password`，它會登出該使用者的所有裝置。

注意：

- 較舊的用戶端不認得世代，仍可能自動下載舊版。恢復同步前先更新，或先在本機另外複製一份存檔。
- 忘記執行就已開放時，先停止 API 再補做。已經被清除的項目與已經覆寫的本機檔案不會因此復原。
- 重複執行是安全的，但會再換一次世代，用戶端需要重新確認。平常重啟、升級與 PostgreSQL 大版本搬移不需要執行。
- 還原到沒有 `finish-restore` 的舊版 image 時無法換發，只能靠暫停用戶端並逐台核對。

備份中斷而留下 `.backup.lock` 或 `.staging.*` 時，**先不要刪**，照[救援步驟](../plan/05-production/deployment.md#斷電強制終止後的救援步驟看到-backuplock-或-staging-時)處理。

## HTTPS 與可信代理

API 依 Caddy 寫入的來源 IP 限制登入次數。代理設定錯誤有兩種後果：所有人共用同一個 IP 而一起被擋，或有人能偽造 IP 繞過限制。

先確認自己是哪一種架構，只套用那一列：

| 架構 | `CADDY_SITE_ADDRESS` | `TRUSTED_PROXIES` | `CLIENT_IP_HEADERS` | 對外埠 |
| --- | --- | --- | --- | --- |
| 直連 | 網域 | 預設 `127.0.0.1/32` | 預設 | 轉發 80、443 |
| Cloudflare 橘雲 | 網域 | Cloudflare 官方全部 IPv4 / IPv6 網段 | `CF-Connecting-IP` | 防火牆只放行 Cloudflare 網段 |
| Cloudflare Tunnel | `:80` | `private_ranges` | `CF-Connecting-IP` | 不轉發，`HTTP_PORT` / `HTTPS_PORT` 只綁 `127.0.0.1` |
| NAS 內建代理或 Nginx 在前 | `:80` | 只填該代理的 IP | `X-Forwarded-For` | `HTTP_PORT` 只讓該代理連得到 |

不可違反的規則：

- 不要把 `TRUSTED_PROXIES` 設成 `0.0.0.0/0` 或整個內網。`private_ranges` 只用於 Tunnel，且必須同時把埠綁在本機。
- 不要發布 API 的 8080，也不要讓 Tunnel 或前置代理繞過 Caddy 直接指向它。
- `MAX_UPLOAD_BYTES` 不可超過任何一層代理的單次請求上限。Cloudflare Free / Pro 是 100 MB，Nginx 預設只有 1 MB。
- 不要在 Caddy 加總讀寫時限，會切斷大檔傳輸。
- 前置代理要為 `/api/v1/events` 轉送 WebSocket 的 `Upgrade` 與 `Connection` 標頭。沒設好時同步仍會靠輪詢進行，只是較慢。

改完後 `dc up -d`，並從外網登入一次。各架構的完整設定、Nginx 範例與多層代理，見[HTTPS 與代理](../plan/05-production/deployment.md#https-與-cloudflare--tunnel--前置代理)與[即時通知](../plan/05-production/deployment.md#即時通知websocket)。

## 巡檢與告警

變數、事件、指標與稽核欄位的完整定義見 [NAS 監控](nas-monitoring.md)。

### 建議設定

- **巡檢**：`INTEGRITY_CHECK_INTERVAL` 預設 `24h`，會讀完所有 blob 並重算 SHA-256。磁碟慢或資料量大時可調長，例如 `168h`。
- 第一次巡檢在啟動**滿一個週期後**才執行，重啟會重新計時。如果 NAS 每天重啟，24 小時的巡檢可能永遠不會跑，請改用 NAS 排程執行 `verify --checksum`。排程中沒有 `dc` 函式，要寫完整指令：

  ```bash
  docker compose -f /<repo 絕對路徑>/deploy/compose.yaml exec -T savehub-api savehub-api verify --checksum
  ```

  手動或排程執行的 `verify` 不會送出 Webhook 告警，要以結束代碼判斷，非零就是有問題。
- **線上執行 `verify`**：可在 API 執行中進行，不必停機。檢查某個 blob 期間若剛好有補傳、巡檢或清理更新它，`verify` 會捨棄舊結果並重新檢查，不會把剛補好的 blob 又標成遺失，也不會誤報已清理掉的 blob。除了上面的 `exec`，也可用一次性容器執行，image 版本必須與線上服務相同：

  ```bash
  dc run --rm savehub-api savehub-api verify --checksum
  ```

  `--checksum` 會讀完所有 blob，資料量大時建議排在離峰。
- **只能有一個 API 實例**：上述保護只涵蓋 `verify`。不要讓兩個 API 服務共用同一個 blob 目錄或資料庫，它們的上傳與清理沒有互斥。
- **告警**：設定 `ALERT_WEBHOOK_URL` 才會啟用，只接受 `https://`。沒有送測試訊息的指令；設定後請留意 log 的 `alert webhook sent` 或 `alert webhook failed`。
- **外部監看**：API 停止時無法自己發出告警。請用另一台機器定期檢查 `https://<網域>/api/v1/health/ready` 是否為 200。
- **指標**：在 Compose 內請設 `METRICS_ADDR=:9090`。設成 `127.0.0.1:9090` 只有容器自己連得到。端點沒有驗證，不可對外公開。先在容器內確認：

  ```bash
  dc exec savehub-api wget -qO- http://127.0.0.1:9090/metrics
  ```

- 若用 `deploy/compose.override.yaml` 發布指標埠：指令帶了 `-f deploy/compose.yaml` 時**不會**自動載入 override，要再加 `-f deploy/compose.override.yaml`。

### 收到告警

| 事件 | 處理 |
| --- | --- |
| `storage_unavailable` | 確認 NAS 已掛載、`BLOB_HOST_DIR` 正確、`PUID:PGID` 可讀寫。修好掛載後重建容器：`dc up -d --force-recreate savehub-api` |
| `storage_low_space` | 清出空間。刪除遊戲或調降保留版數不會立即釋放，見[儲存配額](#儲存配額)的釋放時間 |
| `blob_corruption` | 見下方缺檔處理，並檢查磁碟健康狀態 |
| `blob_unreadable` | 狀態未知，沒有標記遺失。先檢查磁碟與檔案系統，再跑一次 `verify --checksum` |

缺檔或損壞時：

1. `dc exec savehub-api savehub-api verify --checksum` 找出範圍。有問題的 blob 會印在當下的終端機，並標記為遺失。不必停止 API，見[線上執行 `verify`](#建議設定)。
2. 仍持有相同檔案的 Windows 與 Linux（`savehub`／`savehubd`）用戶端會在同步時補傳；Android 要由使用者在遊戲頁手動補傳。
3. 無法補傳時，從備份把該 blob 複製回原路徑，修正擁有者，再跑一次 `verify --checksum` 清除標記。不加 `--checksum` 不會清除標記。

補傳的條件與限制見[完整性檢查與缺檔補傳](../plan/05-production/observability-operations.md#完整性檢查與缺檔補傳)。

### 查稽核紀錄

```bash
dc logs --no-log-prefix savehub-api | grep '"msg":"audit"'
```

- 每個容器最多保留 5 個 10 MB 的 log 檔，容器重建（例如升級）後舊 log 也會消失。要長期保存請自行匯出。
- 以 `exec` 或 `run --rm` 執行的管理指令，稽核紀錄只印在當下的終端機（stderr），**不會**進入 `dc logs`。建立帳號、改配額與審核清單如需留存，請自行記錄輸出；但不要留下 `user create` 與 `user reset-password` 印出的密碼。

## 儲存配額

預設不限制。配額是帳號上限，與 NAS 剩餘空間（`MIN_FREE_BYTES`）是兩回事。

```bash
dc exec savehub-api savehub-api user quota alice
dc exec savehub-api savehub-api user set-quota alice 10GiB
dc exec savehub-api savehub-api user clear-quota alice
```

- 可用純 bytes，或 `K`/`KiB`、`M`/`MiB`、`G`/`GiB`、`T`/`TiB`（1024 進位）與 `KB`、`MB`、`GB`、`TB`（1000 進位）。不接受小數。
- `set-quota … 0` 是禁止新增內容，不是解除限制。解除要用 `clear-quota`。
- 用量包含歷史版本、釘選版本與寬限期內的資料。設定前先用 `user quota` 看目前用量。
- 可以設得比目前用量低，不會刪除資料，但會擋下新的上傳。
- 刪除遊戲或調降保留版數後，版本先經過一次 `PURGE_GRACE_DAYS` 寬限期才移除；不再被引用的 blob 再經過一次寬限期才刪檔。預設約需 14 天，用量與磁碟空間才會下降。急用時先調高配額。

計算方式與邊界見[使用者儲存配額](storage-quota.md)。

## 離線更新遊戲規則清單

server 不會連外抓取清單，更新都由管理員在 NAS 本機匯入。沒有外網的 NAS 也適用。

```text
savehub-api catalog import [--on-conflict update|skip|error] <Catalog JSON 路徑或 ->
savehub-api catalog export [Catalog JSON 路徑或 -]
```

1. **取得檔案**。來源可以是新版 repo 的 `server/internal/server/seed/game-catalog.json`，或另一台 NAS 的匯出檔。用隨身碟搬移時，兩邊各跑一次 `sha256sum` 核對。
2. **先檢查內容再匯入**。在 NAS 本機匯入就等於已審核，會立即生效，沒有待審步驟。檢查重點同[審核投稿](#審核使用者投稿)。
3. **匯出目前清單備用**：

   ```bash
   dc exec -T savehub-api savehub-api catalog export - > "catalog-$(date +%Y%m%d-%H%M%S).json"
   ```

   確認結束代碼為 0 且檔案不是空的，再繼續。指令在容器內執行，看不到 NAS 上的路徑，所以匯入與匯出都用 `-` 搭配重導向。

4. **匯入**，依需要選擇衝突處理方式：

   ```bash
   dc exec -T savehub-api savehub-api catalog import --on-conflict skip - < new-catalog.json
   ```

   | 選項 | 相同 `id` 但內容不同時 |
   | --- | --- |
   | `update`（預設） | 以檔案內容覆寫 |
   | `skip` | 保留 NAS 現有規則，只新增缺少的 |
   | `error` | 整批取消 |

5. **核對輸出**的新增、更新、未變更與略過筆數。被更新或略過的 `id` 會列出。

注意：

- **沒有試跑模式。** `--on-conflict error` 沒有遇到衝突時會直接匯入。
- **沒有刪除指令。** 把舊的匯出檔重新匯入可以還原被覆寫的規則，但不會移除後來新增的規則。
- 檔案上限 4 MiB、10,000 筆。任何一筆不合格就整批拒絕，資料庫不變。
- 檔案內的 `revision` 不會成為 NAS 的 `revision`，兩台 NAS 的數字不能互相比較。

目前 Windows 桌面版、Android 與 Linux CLI 會查詢 NAS 清單並在 `revision` 改變時更新快取。離線或舊版伺服器時，客戶端可改用內建 7 筆種子。格式與驗證規則見[遊戲規則清單後端](game-catalog-server.md)，各端行為見 [Windows 遊戲規則清單](game-catalog-windows.md)、[Android 自架遊戲清單介面](android-game-catalog.md)與 [Linux CLI 自架遊戲清單](game-catalog-linux.md)。審核仍只能由 NAS 管理員在本機執行 `savehub-api catalog`。

## 審核使用者投稿

使用者從 HTTP 送出的投稿一律是 `pending`，核准前其他人看不到。沒有新投稿的通知，請定期查看。

```text
savehub-api catalog list [--status pending|approved|rejected|all] [--limit N]
savehub-api catalog show <submissionId>
savehub-api catalog approve <submissionId> [--note <文字>] [--on-conflict error|update]
savehub-api catalog reject <submissionId> --reason <文字>
```

1. 列出待審（預設 50 筆，`--limit` 最多 200）：

   ```bash
   dc exec savehub-api savehub-api catalog list
   ```

2. 檢視內容，逐項確認：

   ```bash
   dc exec savehub-api savehub-api catalog show <submissionId>
   ```

   - `sources` 的網址能佐證存檔位置。請自行用瀏覽器查證，server 不會抓取。
   - 路徑是通用位置，沒有個人帳號名稱或 Steam ID。
   - `includePatterns` 沒有過寬。`**/*` 用在遊戲根目錄會把整個遊戲都納入同步。
   - `existingEntry` 不是 `null` 時，代表清單已有同一個 `id`，先比較兩者。

3. 核准或駁回：

   ```bash
   dc exec savehub-api savehub-api catalog approve <submissionId> --note "已確認"
   dc exec savehub-api savehub-api catalog reject <submissionId> --reason "包含個人絕對路徑"
   ```

   - 清單已有相同 `id` 但內容不同時，核准會被拒絕，投稿維持 `pending`。確定要取代現有規則才加 `--on-conflict update`。
   - `--note` 與 `--reason` 最多 500 字，投稿者看得到。
   - 核准與駁回都不能復原。誤核准只能再匯入正確內容覆寫；誤駁回要請使用者重新投稿。

規則只是建議。使用者套用時仍要自己確認位置，不會自動開始同步。

## 排障

先收集狀態：

```bash
dc ps
dc logs --tail=200 savehub-api
curl -sS https://<網域>/api/v1/health/ready
```

`ready` 回 503 時，`checks` 會指出是 `database` 還是 `storage`。使用者回報錯誤時，可用回應中的 `requestId` 對照 log 的 `request_id`。

| 現象 | 原因與處理 |
| --- | --- |
| API 反覆重啟，log 有 `資料庫由較新的版本建立，不支援降版` | image 比資料庫舊。換回新版 image，或照[回退版本](../plan/05-production/deployment.md#回退版本)還原升級前備份 |
| API 反覆重啟，log 有 `migration <檔名>: …` | 該次升級已整批回滾，資料庫沒有改變。保留 log，換回升級前的 image |
| API 反覆重啟，log 有 `無法連線資料庫` | 檢查 `dc ps` 的 postgres。若剛改過 `POSTGRES_PASSWORD`：改 `.env` 不會改變既有資料庫的密碼 |
| API 反覆重啟，log 有 `必須是…` 或 `必須為…` | `deploy/.env` 的值格式錯誤，訊息會指出變數名稱。管理指令也會因此失敗 |
| 升級後 Caddy 反覆重啟或 HTTPS 失效，log 有 `/data/caddy/…: permission denied` | 舊憑證仍屬於 root。執行[升級步驟](../plan/05-production/deployment.md#升級步驟)第 4 步的 `chown` 後再 `dc up -d` |
| 首次啟動出現 `無法初始化 blob 目錄` | blob 目錄不存在或 `PUID:PGID` 無法寫入 |
| `ready` 的 `storage` 為 `error`，API 回 503 `storage_unavailable` | 目錄未掛載、掛錯位置或沒有權限。`blob directory is not the expected storage` 表示標記檔不符。不要自行建立或修改 `.savehub-storage` |
| 升級 PostgreSQL 後資料全部不見 | 新版建立了空資料庫，舊資料仍在原 volume。停止服務，不要刪任何 volume，照 PG 大版本升級步驟處理 |
| `docker compose run` 顯示找不到 `verify` 或 `migrate` 執行檔 | 少寫一次 `savehub-api`，見[指令慣例](#指令慣例) |
| 所有人都收到 429 `rate_limited` | 所有人被視為同一個 IP，檢查 `TRUSTED_PROXIES` 與 `CLIENT_IP_HEADERS` |
| 上傳回 413 | 內容是 JSON `upload_too_large` 或 `blob_too_large` 時是 SaveHub 的限制；其他格式則來自 Cloudflare 或前置代理 |
| 上傳回 403 `quota_exceeded` | 帳號配額已滿，見[儲存配額](#儲存配額) |
| 上傳回 507 `storage_full` | NAS 剩餘空間低於保留量，與配額無關 |
| 上傳回 503 `server_busy` | 同時上傳數已滿，用戶端稍後重試即可 |
| 變更很久才出現在其他裝置 | WebSocket 沒有連上，見[即時通知](../plan/05-production/deployment.md#即時通知websocket) |
| 沒收到告警 | 查 log 的 `alert webhook failed` 與其 `reason`；失敗的告警不會自動重送 |
| 備份顯示「已有備份正在寫入」 | 可能是前次中斷的殘留，照[救援步驟](../plan/05-production/deployment.md#斷電強制終止後的救援步驟看到-backuplock-或-staging-時)處理，不要直接刪除 |
| 清單匯入被拒 | 訊息會指出不合格的欄位。修正檔案後重新匯入，先前沒有寫入任何資料 |
| 使用者忘記密碼 | `dc exec savehub-api savehub-api user reset-password <名稱>`，會登出該使用者的所有裝置 |

## 定期工作

| 頻率 | 工作 |
| --- | --- |
| 每日 | 確認備份成功、`ready` 正常 |
| 每週 | 查看待審投稿、剩餘空間與告警 |
| 每月 | 確認巡檢或 `verify --checksum` 近期有執行且沒有問題；清理舊備份 |
| 每季 | 在隔離環境做一次還原演練 |
| 升級前 | 獨立備份、保留 rollback image |
