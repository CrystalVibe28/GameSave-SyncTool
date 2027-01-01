# 部署規劃

## 目標環境

第一目標是家用 NAS + Docker，並可透過 HTTPS 公開到外網。

以下文件中的 `docker compose -f deploy/compose.yaml ...` 預設從 **repo 根目錄**執行。因為 `-f deploy/compose.yaml` 的 compose project directory 是 `deploy/`，與 `cd deploy && docker compose ...` 效果相同（預設 project name 皆為 `deploy`，並讀取 `deploy/.env`）。

- 若啟動時自訂了 project name（`-p` 或 `COMPOSE_PROJECT_NAME`），備份、還原、`run` 等所有指令都必須使用同一個 project name。最簡單的方式是把 `COMPOSE_PROJECT_NAME` 寫進 `deploy/.env`（`sudo` 預設會重設 shell 環境變數，寫在 `.env` 比依賴 export 可靠）。
- 使用 Cloudflare Tunnel 時，每次 `docker compose up -d` 都要記得加 `--profile tunnel`；也可以把 `COMPOSE_PROFILES=tunnel` 寫進 `deploy/.env`，讓所有 compose 指令自動帶入 tunnel profile。
- **任何環境都不要在正式操作時對 `down` 加 `-v`**（`-v` 會刪除具名 volumes，包含資料庫）。

## MVP Docker Compose

服務：

```text
caddy          Caddy HTTPS reverse proxy（image: caddy:2.11.9-alpine，不可低於 2.11.6-alpine）
savehub-api    Go API（由 server/ 建置，或由 SAVEHUB_API_IMAGE 指定既有 image）
postgres       PostgreSQL（預設 image: postgres:18-alpine）
cloudflared    選用；profiles: [tunnel]，只在啟用 tunnel profile 時建立（image: cloudflare/cloudflared:2026.12.2）
```

Volumes 與掛載：

| 用途 | Compose 內掛載點 | 預設位置 | 覆寫方式 |
| --- | --- | --- | --- |
| blob 儲存區 | `/data/blobs` | 具名 volume `blob_data`（實際名稱 `<專案名>_blob_data`，預設 `deploy_blob_data`） | `BLOB_HOST_DIR` 填 NAS 絕對路徑則改為 bind mount；留空則用具名 volume |
| PostgreSQL 資料 | `/var/lib/postgresql` | 具名 volume 邏輯名 `postgres_data`（實際名稱 `<專案名>_postgres_data`） | `POSTGRES_VOLUME` 填入時直接指定實際 volume 完整名稱（不加專案前綴）；留空維持預設 |
| Caddy 憑證與狀態 | `/data`（容器） | 具名 volume `caddy_data` | 不建議手動變更 |

所有容器的主程序都以非 root 執行：`caddy` 為 `1000:1000`、`savehub-api` 為 `PUID:PGID`、`postgres` 為映像內的 `postgres` 使用者、`cloudflared` 為映像預設的 `65532`。`deploy/Caddyfile` 因此須讓其他使用者可讀（`chmod 644 deploy/Caddyfile`）。既有部署第一次升級到此設定時，要先[調整 `caddy_data` 的擁有者](#升級步驟)。

PostgreSQL 18 起資料目錄位於 `/var/lib/postgresql/18/docker`（`<major>/docker` 子目錄），所以 volume **必須掛在 `/var/lib/postgresql`**，不要改掛 `/var/lib/postgresql/data`。

### 環境變數（`deploy/.env`）

由 `deploy/.env.example` 複製建立：

```bash
cp deploy/.env.example deploy/.env
```

- Compose 語法強制必填的只有 **`POSTGRES_PASSWORD`**（未設定時 Compose 直接拒絕執行）。其他變數都有預設值或留空時的 fallback，但正式 NAS 部署強烈建議設定 `BLOB_HOST_DIR` 到專用 NAS 路徑。
- 主要變數：

| 變數 | 說明 |
| --- | --- |
| `POSTGRES_PASSWORD` | `savehub` 資料庫角色密碼，建議 `openssl rand -hex 32` 產生。**只在 postgres volume 首次初始化時寫入角色**；之後只改 `.env` 不會改變既有資料庫裡的密碼 |
| `BLOB_HOST_DIR` | blob 的 NAS 絕對路徑（建議專用子目錄）；留空使用具名 volume |
| `PUID` / `PGID` | API 容器執行身分（預設 `1000:1000`），須能讀寫 blob 目錄；不要設為 `0`（root） |
| `ALLOW_REGISTRATION` | HTTP 註冊開關，預設 `false` |
| `CADDY_SITE_ADDRESS` | 對外網域（自動 ACME 憑證）、`:80`（Tunnel 或前置 HTTP 代理）或 `http://localhost` |
| `HTTP_PORT` / `HTTPS_PORT` | Caddy 對主機發布的埠，預設 `80` / `443`；也可設成 `127.0.0.1:8080` 這類值只綁本機 |
| `TRUSTED_PROXIES` | 可信任的上游代理來源網段（空白分隔 CIDR，或 `private_ranges`），決定 Caddy 是否採信轉送標頭 |
| `CLIENT_IP_HEADERS` | 從上游讀取真實 client IP 的標頭（空白分隔），預設 `CF-Connecting-IP`；非 Cloudflare 前置代理可改 `X-Forwarded-For` |
| `TUNNEL_TOKEN` | Cloudflare Tunnel token；使用 `--profile tunnel` 時必填 |
| `SAVEHUB_API_IMAGE` | API image 名稱與 tag，預設 `savehub-api:local`；`docker compose build` 會建置成此 tag，`up` 使用此 image |
| `POSTGRES_IMAGE` / `POSTGRES_VOLUME` | `POSTGRES_IMAGE` 預設 `postgres:18-alpine`；`POSTGRES_VOLUME` 預設留空（使用 `<專案名>_postgres_data`），填入時直接作為實際 volume 完整名稱 |
| `MAX_UPLOAD_BYTES` | **單次 PUT（單一 chunk）** 上限，預設 64 MiB；Cloudflare Free / Pro 單次請求上限 100 MB，不可超過 |
| `MAX_BLOB_BYTES` | **單一檔案總大小**上限，預設 10 GiB；大檔會切成多個不超過 `MAX_UPLOAD_BYTES` 的請求上傳 |
| `MIN_FREE_BYTES` | 磁碟保留空間，預設 1 GiB；應大於 8 × `MAX_UPLOAD_BYTES` |
| `PURGE_GRACE_DAYS` | 刪除寬限期（**單位：天**，最小 1），預設 7 天；線上備份與 blob 保留依賴它 |

## 第一個帳號

服務啟動並 healthy 後，在 NAS 本機建立帳號：

```bash
docker compose -f deploy/compose.yaml exec savehub-api savehub-api user create <名稱>
```

指令會印出隨機密碼，登入後可在 client 修改。忘記密碼時可重設（會登出所有裝置）：

```bash
docker compose -f deploy/compose.yaml exec savehub-api savehub-api user reset-password <名稱>
```

注意：`user create` / `reset-password` 與 `verify` 一樣，會先執行 `Migrate` 再操作資料庫，請使用與線上服務相同版本的 image。

## NAS 儲存目錄、具名 Volume 與 PUID / PGID

### 方式一：NAS 主機路徑 bind mount（`BLOB_HOST_DIR` 填絕對路徑，正式 NAS 推薦）

`BLOB_HOST_DIR` 會直接掛成容器的 `/data/blobs`。裡面會直接產生 `.savehub-storage` 標記、`.tmp/` 上傳暫存目錄與以 hash 組織的 blob 檔案，因此請使用**專用子目錄**（例如 `/volume1/savehub/blobs`），不要直接共用放滿其他檔案的根目錄。

啟動前準備（把數字換成 `.env` 的 `PUID` / `PGID`）：

```bash
sudo mkdir -p /volume1/savehub/blobs
sudo chown 1000:1000 /volume1/savehub/blobs
```

注意事項：

- **先確認 NAS 儲存池已掛載**（例如 `df -h /volume1/savehub/blobs` 確認裝置是 NAS 儲存池而非系統碟）。若 `BLOB_HOST_DIR` 落在未掛載 NAS 的本地空目錄，bind mount 會綁到系統碟上的目錄，導致資料寫進系統碟。`.savehub-storage` 標記與 `/api/v1/health/ready` 能防止運行中掛載點被抽換後繼續寫入，`backup.sh` 也會檢查標記與 DB `storage_id` 是否相符。
- Docker 若發現 bind mount 來源目錄不存在，會自動以 `root:root` 建立它；API 以非 root 的 `PUID:PGID` 執行會無法寫入。因此**一定要先手動 `mkdir` 並 `chown`**。
- Synology DSM 等 NAS 若有共用資料夾 ACL，除了 POSIX `chown` 之外，還要確認該使用者（對應 `PUID`）對父目錄有 traverse（執行）權限、對目標資料夾有讀寫權限。
- 若 `BLOB_HOST_DIR` 本身位於 NAS 再外接掛載的 NFS 目錄，注意 NFS server 的 root squash / UID 對應，確保數字 `PUID` / `PGID` 在 NFS server 端也是同一個有權限的身分。

### 方式二：Docker 具名 volume（`BLOB_HOST_DIR` 留空）

- Volume 實際名稱為 `<專案名>_blob_data`（預設 `deploy_blob_data`）。實體位置在 Docker data root（常在系統碟 `/var/lib/docker/volumes/` 下），家用 NAS 建議還是改用 `BLOB_HOST_DIR` 明確指定儲存池。
- `server/Dockerfile` 將容器內 `/data/blobs` 預設擁有者設為 `1000:1000`，全新具名 volume 第一次掛載時會沿用這個擁有者。
- 若設定的 `PUID` / `PGID` **不是 `1000:1000`**，第一次啟動 API 前先用一次性 root 容器調整 volume 擁有者（以預設 `deploy_blob_data` 為例；專案名不同時用 `docker volume ls` 確認實際 volume 全名再代入）：

```bash
# 將 1000:1000 替換為你的 PUID:PGID
docker run --rm -v deploy_blob_data:/data alpine chown -R 1000:1000 /data
```

### PostgreSQL volume

`postgres` 容器以 `user: postgres` 直接用非 root 身分啟動（alpine 為 uid 70，Debian 版為 999），不再由 entrypoint 以 root 自動 `chown`。由先前版本建立的 volume 擁有者已經正確，不需處理；但同一個 volume 不可在 alpine 與 Debian 版映像之間互換。請使用具名 volume，不要自行改成 root 擁有的主機目錄。

`POSTGRES_VOLUME` 用於讓 PG 大版本升級或還原演練切換到全新的具名 volume，避免動到舊 volume。

Compose 內 `postgres_data` 的實際 volume 名稱是透過 `name:` 插值設定的（預設 `${COMPOSE_PROJECT_NAME}` 對應的專案名 + `_postgres_data`）。升級 Compose、首次使用此設定、或搭配 `-p` 自訂專案名時，請先執行：

```bash
docker compose -f deploy/compose.yaml config
# 若啟動時會帶 -p myproj，檢查時也要帶相同參數：
docker compose -p myproj -f deploy/compose.yaml config
```

確認輸出中 `volumes.postgres_data.name` 確實是預期的 volume 全名（預設專案未設 `POSTGRES_VOLUME` 時為 `deploy_postgres_data`）。較舊版本的 Compose 對 `-p` 傳遞給插值變數或巢狀預設值的支持可能不同，未核對 `config` 前不要直接 `up`，以免建錯空 volume 或指錯既有 volume。

## 啟動

```bash
docker compose -f deploy/compose.yaml up -d --build
# 使用 Cloudflare Tunnel（或已在 deploy/.env 設定 COMPOSE_PROFILES=tunnel）：
docker compose -f deploy/compose.yaml --profile tunnel up -d --build
```

查看狀態與健康檢查：

```bash
docker compose -f deploy/compose.yaml ps
docker compose -f deploy/compose.yaml logs savehub-api
```

## HTTPS 與 Cloudflare / Tunnel / 前置代理

### Caddy 版本下限

`deploy/Caddyfile` 用到的 `read_body_idle`、`write_idle` 從 Caddy **2.11.5** 開始支援；更舊的版本會因為不認得選項而拒絕載入設定，容器反覆重啟。Docker Hub 沒有 `2.11.5-alpine`，所以可用的最低官方 image 是 `caddy:2.11.6-alpine`。

`compose.yaml` 因此固定 `caddy:2.11.9-alpine`，不使用 `2-alpine` 這種浮動 tag：`up -d` 不會重新拉取本機已有的 tag，舊快取會讓新的 Caddyfile 無法啟動。日後要更新 Caddy，請直接改 `compose.yaml` 的版本號並先看過該版的 release notes，再執行：

```bash
docker compose -f deploy/compose.yaml pull caddy
docker compose -f deploy/compose.yaml up -d caddy
docker compose -f deploy/compose.yaml exec caddy caddy version
```

### cloudflared 版本

`compose.yaml` 固定 `cloudflare/cloudflared:2026.12.2`，不使用浮動的 `latest`。查證時（2026-12-27）官方 GitHub Release `2026.12.2` 為當時最新穩定版，Docker Hub 同名 tag 與當時的 `latest` 都只提供 `linux/amd64` 與 `linux/arm64`，與既有 Tunnel 服務使用的多架構 tag 一致。Cloudflare 說明會支援距最新發布一年內的 `cloudflared` 版本。

來源：

- GitHub Releases：<https://github.com/cloudflare/cloudflared/releases>
- 本次固定版本：<https://github.com/cloudflare/cloudflared/releases/tag/2026.12.2>
- Docker Hub tags：<https://hub.docker.com/r/cloudflare/cloudflared/tags>
- Cloudflare 下載與支援範圍：<https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/downloads/>

日後要更新 cloudflared，請先核對上述來源確認新的穩定 tag 仍提供 `linux/amd64` 與 `linux/arm64`，再改 `compose.yaml` 的版本號並看過該版 release notes，然後執行：

```bash
docker compose -f deploy/compose.yaml --profile tunnel pull cloudflared
docker compose -f deploy/compose.yaml --profile tunnel up -d cloudflared
```

只執行 `pull cloudflared` 而不改 `compose.yaml` 的固定 tag，不會換成較新版本。

### HTTPS 直連（不經 Cloudflare）

- `CADDY_SITE_ADDRESS=savehub.example.com`（填你的網域），Caddy 自動申請並續期 ACME 憑證。
- `TRUSTED_PROXIES` **保持預設 `127.0.0.1/32`**，`CLIENT_IP_HEADERS` 保持 `CF-Connecting-IP` 即可：來源 TCP IP 不是信任代理，Caddy 會直接使用實際連線 IP，忽略外部偽造的 `CF-Connecting-IP`。直連時切勿把 `TRUSTED_PROXIES` 設成公開大網段。
- 路由器／防火牆需將外部 TCP 80、443 轉發到 NAS 的 `HTTP_PORT` / `HTTPS_PORT`（預設皆為 80 / 443）。若 NAS 本機 `HTTP_PORT` 改為非 80（例如 `8080`），外部標準埠 80 仍須轉發到它才能完成 ACME HTTP-01 challenge（或確保外部 443 可達以使用 TLS-ALPN-01）。
- API 容器埠 8080 **沒有**發布到主機（只存在 compose 內部網路）。不要手動把 8080 暴露出去，因為 API 直接信任 Caddy 覆寫後的 `X-Real-IP` 標頭。

### Cloudflare 代理（橘雲）

- `CADDY_SITE_ADDRESS=savehub.example.com`，`TRUSTED_PROXIES` 填 Cloudflare 官方公布的 IPv4 與 IPv6 網段（<https://www.cloudflare.com/ips/>，以**空白**分隔），`CLIENT_IP_HEADERS` 維持 `CF-Connecting-IP`。SSL/TLS 模式設 **Full (strict)**。
- 若不設 `TRUSTED_PROXIES`（或設錯），Caddy 不會採信 `CF-Connecting-IP`，所有使用者都會被視為 Cloudflare 節點 IP，共用同一個登入次數限制，一旦觸發 rate limit 會全員無法登入。
- 建議在 NAS 防火牆限制外部 TCP 80/443 只允許 Cloudflare 官方網段連入（避免有人直接繞過 Cloudflare 連 origin）。Caddy 本身也只會對 `TRUSTED_PROXIES` 內的連線採信 client IP 標頭。
- **Cloudflare 邊緣限制**：
  - Free / Pro 單次請求 body 上限 **100 MB（十進位 100,000,000 bytes，約 95.4 MiB）**。這限制的是單次 HTTP PUT（`MAX_UPLOAD_BYTES`，預設 64 MiB），不是單檔 `MAX_BLOB_BYTES`（預設 10 GiB，由 client 分段上傳）。`MAX_UPLOAD_BYTES` 請維持預設或不要超過約 90 MiB，超過會收到 Cloudflare 413。
  - Cloudflare 對來源伺服器的回應時間限制：依專案 ADR-015 與《通訊架構總覽》的約定，origin 必須在 **125 秒內**回應，超時 Cloudflare 會中斷連線（常見 HTTP 524／來源逾時）。API 上傳/下載皆為串流，單次 chunk 傳輸若在外網上行過慢導致邊緣逾時，client 可用分段續傳重試該 chunk，不需重傳整檔。
  - 在 Cloudflare **Cache Rules** 為該網域的 `/api/*`（或直接整個網域）設定 **Bypass cache**，避免 API 回應被邊緣快取。
  - 若改了代理寫入／連線設定，見下方「代理與寫入逾時」。

### Cloudflare Tunnel

設定 `deploy/.env`：

```text
TUNNEL_TOKEN=<Cloudflare Zero Trust 後台取得的 token>
CADDY_SITE_ADDRESS=:80
TRUSTED_PROXIES=private_ranges
CLIENT_IP_HEADERS=CF-Connecting-IP
```

啟動（含 tunnel profile）：

```bash
docker compose -f deploy/compose.yaml --profile tunnel up -d --build
```

Cloudflare Zero Trust 後台 Public Hostname 設定：

- Public hostname：你的對外網域（例如 `savehub.example.com`）。
- Service type：`HTTP`；URL：**`http://caddy:80`**。
- **不要**把 Tunnel 直接指向 `http://savehub-api:8080`：繞過 Caddy 後不會有覆寫 `X-Real-IP` 與 `trusted_proxies` 保護，client 可偽造 `X-Real-IP` 繞過登入次數限制。指向 `http://caddy:80` 時，cloudflared 位於 Docker 內部網路（屬於 `private_ranges`），Caddy 會採信 Cloudflare 送來的 `CF-Connecting-IP` 並覆寫 `X-Real-IP` 給 API。
- Tunnel 只需 NAS 對外建立連線（outbound），**不要在路由器對外開放／轉發 NAS 的 80 或 443**；若原本直連有做 port forwarding，切到 Tunnel 後應關掉外部轉發規則。`TRUSTED_PROXIES=private_ranges` 會信任所有私有網段，**必須同時把 Caddy 的 `ports` 改成只綁本機**（`HTTP_PORT=127.0.0.1:8080`、`HTTPS_PORT=127.0.0.1:8443`），否則內網裝置可以直連 Caddy 並用偽造的 `CF-Connecting-IP` 繞過登入次數限制。Tunnel 走的是 Docker 內部網路 `caddy:80`，不依賴主機發布埠；內網裝置也請走對外網域。
- `cloudflared` 以 `--no-autoupdate run` 執行。image 已固定為 `cloudflare/cloudflared:2026.12.2`，更新時先改 `compose.yaml` 的版本號，再依上方「cloudflared 版本」拉取並重建該服務。

### 代理與寫入／讀取逾時（HTTPS 直連、Cloudflare、上層反向代理）

先了解 API 與 Caddy 的逾時設計：

- **API server（`server/cmd/savehub-api/main.go` 與 `server/internal/server/server.go`）**：`ReadHeaderTimeout=10s`、`IdleTimeout=2m`，**沒有**全域 `ReadTimeout`/`WriteTimeout`。上傳與下載 handler 會在每次讀寫進度時把期限往後延 `60s`（`ioTimeout`）。也就是說，**中斷 60 秒沒有資料流動才會被 API 切斷；持續有進度的慢速傳輸不會因為總時間超過 60 秒而被切斷**。優雅關機等待上限 30 秒，因此 compose 設 `stop_grace_period: 40s`。
- **Caddy 對 client 的逾時（`deploy/Caddyfile` global `servers.timeouts`）**：Caddy 官方預設 `read_body_idle`（讀取 client 請求 body 的閒置上限）與 `write_idle`（寫給 client 的回應閒置上限）都是 `1m`（60 秒），會與 API 的 60 秒閒置期限差不多同時到期、由 Caddy 搶先中斷。本設定將兩者明確設為 `120s`（仍為閒置性質，每次讀／寫進度會重置），讓 API 的 60 秒閒置判定先運作；`read_header` 保持預設 1m。刻意**不設定** `timeouts.write` 與 `timeouts.read_body`，因為依 Caddy 官方文件這兩項是**整個回應／整個上傳的硬性總時限**，設了會切斷慢速大檔傳輸。
- **Caddy 對上游 API 的逾時（`reverse_proxy` 的 `transport http`）**：
  - `dial_timeout 10s`（連線到 API 的上限）
  - **刻意不設 `read_timeout` 與 `write_timeout`**（Caddy 預設不限時）。官方說明是「等待下一次讀／寫的上限」，但實作只在每次 `Read`／`Write` 呼叫開始時設定期限，兩者都可能切斷仍有進度的上傳：
    - `read_timeout`：HTTP/1.1 連線在送出 body 的同時，就有一個等待回應的讀取一直掛著，這個讀取的期限不會因為上傳有進度而延後。
    - `write_timeout`：body 會走 `TCPConn.ReadFrom` 的連續複製，繞過「每次寫入重設期限」的包裝，沿用第一次寫入時設下的期限。
    - 停滯偵測改由兩端負責：client 端由上面的 `read_body_idle`／`write_idle` 處理，API 端由 `ioTimeout` 處理。
  - `response_header_timeout 120s`：等待 API 回應標頭上限；從請求（含 body）**完整送出後**才開始計時，不會限制上傳時間。
  - `keepalive 90s`：短於 API 的 `IdleTimeout=2m`，避免重用上游正要關閉的空閒連線造成偶發 502。
- 請**不要**自行在 Caddy `servers.timeouts` 加上 `write` 或 `read_body` 硬性總時限、在 `transport http` 加回 `read_timeout`／`write_timeout`，也不要設短的 `write_idle`／`read_body_idle`，否則大檔或慢速網路上傳會被無差別中斷。

若 Caddy **前面還有一層反向代理**（NAS 內建反向代理、Nginx、Nginx Proxy Manager 等負責終止 TLS，再轉 HTTP 到 Caddy 的 `HTTP_PORT`），真實 IP 傳遞直接影響 API 的登入次數限制（API 只依 Caddy 寫入的 `X-Real-IP` 計算限流）：

1. Caddy 端：
   - `CADDY_SITE_ADDRESS=:80`（由前置代理終止 TLS，Caddy 只收內網 HTTP；若仍要維持網域 Host 檢查也可填 `http://savehub.example.com`）。
   - `TRUSTED_PROXIES` **只填緊鄰 Caddy 的前置代理 IP**（例如 `172.18.0.5/32`，依實際連入 Caddy 的來源 IP 為準），取代原值。**絕不可設成 `0.0.0.0/0` 或整個內網網段**，否則其他主機也能偽造轉送標頭。
   - 前置代理跑在 NAS 主機上時，Caddy 看到的來源通常是 Docker bridge 的 gateway。經主機發布埠連入的其他來源也可能被轉成同一個 gateway IP，所以必須同時設 `HTTP_PORT=127.0.0.1:8080`，只讓本機的前置代理連得到 Caddy。前置代理在另一台主機時，用防火牆限制只有它能連到 `HTTP_PORT`。
   - 設 `CLIENT_IP_HEADERS=X-Forwarded-For`，由前置代理覆寫這個標頭。**不要沿用預設的 `CF-Connecting-IP`**：Nginx 等代理預設會原樣轉送 client 自帶的這個標頭，Caddy 又信任該代理，client 就能任意指定自己的 IP。Caddy 只會在直接連入對方屬於 `TRUSTED_PROXIES` 時才讀這些標頭，之後仍以 `{client_ip}` 覆寫 `X-Real-IP` 給 API。
   - `deploy/Caddyfile` 已加入 **`trusted_proxies_strict`**（Caddy v2.8 以上支援）：依官方說明，預設對標頭 IP 串列是由左往右解析，左側最前面是 client 自帶的偽造 IP 時會先被選中；開啟 strict 後改為**由右往左**找第一個不可信 IP（從被信任代理那一側往回推），並在官方文件中明確建議搭配會 append 的代理使用。單一 IP 的 `CF-Connecting-IP` 不受左右方向影響。
2. 前置代理（以 Nginx 為例）對應 location／server 設定：
   - `client_max_body_size` 必須 **>= `MAX_UPLOAD_BYTES`**（例如設 `100m` 或更大；Nginx 預設 `1m` 會直接回 413，上傳完全失敗）。
   - `proxy_request_buffering off;`：避免前置代理先把整個 chunk 寫到暫存磁碟再轉給 Caddy/API，造成慢速上行時上游長時間收不到資料、額外磁碟寫入與記憶體壓力。
   - `proxy_connect_timeout 10s;`、`proxy_read_timeout 300s;`、`proxy_send_timeout 300s;`：Nginx 的 `proxy_read_timeout` / `proxy_send_timeout` 是**兩次讀寫之間的等待上限**（非總傳輸時間），設 300 秒足以涵蓋 API 的 60 秒閒置期限與外網波動；不要維持過短的自訂寫入逾時（例如把 `proxy_send_timeout` 改成幾秒鐘）。
   - **IP 標頭設定（單層前置代理直接對外）**：
     ```nginx
     proxy_http_version 1.1;
     proxy_set_header Host $host;
     proxy_set_header X-Forwarded-For $remote_addr;
     ```
     請用 **`$remote_addr`**（與 Nginx 直接建立 TCP 連線的客戶端 IP）而不是 `$proxy_add_x_forwarded_for`：`$proxy_add_x_forwarded_for` 會把 client 原本送來的 `X-Forwarded-For` 保留在左側再追加，若不當搭配代理設定容易讓偽造值混入；`$remote_addr` 完全覆寫掉 client 自帶的標頭，單層前置代理下最明確，再加上 Caddy 的 `trusted_proxies_strict` 雙重防護。若 Nginx 前面還有 Cloudflare 等代理，仍然用 `$remote_addr`，但要先依下方第 3 點還原真實 IP。**不要**因為開了 strict 就在 `CLIENT_IP_HEADERS` 同時列多個標頭（Caddy 官方定義 `client_ip_headers` 是「取第一個非空標頭的值」，多標頭不是合併鏈）。
3. Cloudflare 代理 → NAS 前置代理 → Caddy → API 的多層鏈路：**每一層只信任緊鄰自己的上一層**，由前置代理驗證 Cloudflare，Caddy 只信任前置代理：
   - 前置代理（Nginx）只採信來自 Cloudflare 官方網段的 `CF-Connecting-IP`，還原後的 `$remote_addr` 才寫進 `X-Forwarded-For`：
     ```nginx
     # 逐條列出 https://www.cloudflare.com/ips/ 的全部 IPv4／IPv6 網段；以下只是其中一條
     set_real_ip_from 173.245.48.0/20;
     real_ip_header CF-Connecting-IP;
     proxy_set_header X-Forwarded-For $remote_addr;
     ```
     來源不在 `set_real_ip_from` 內時，Nginx 會忽略 `CF-Connecting-IP`，`$remote_addr` 維持實際連線 IP，所以繞過 Cloudflare 直連也無法偽造。
   - Caddy 維持第 1 點的設定（`TRUSTED_PROXIES` 只有前置代理、`CLIENT_IP_HEADERS=X-Forwarded-For`），**不要**把 Cloudflare 網段加進 `TRUSTED_PROXIES`。
   - 前置代理不支援限制可信來源時（部分 NAS 內建反向代理），先用防火牆限制它的 80／443 只接受 Cloudflare 網段，**確認擋住其他來源後**才可改用 `CLIENT_IP_HEADERS=CF-Connecting-IP`；或改用 Cloudflare Tunnel 直接連到 Caddy。

## 即時通知（WebSocket）

`/api/v1/events` 使用 WebSocket。內附的 Caddyfile 不需修改（`reverse_proxy` 自動處理 Upgrade，且刻意未設會切斷長連線的上游 `read_timeout`／`write_timeout`）；連不上時同步仍以輪詢進行，只是較慢。

- Cloudflare：確認該網域的 Network → WebSockets 已開啟。
- 自行使用 Nginx（含前述 Caddy 前的 Nginx 前置代理）：`/api/v1/events` 該路徑需設定 `proxy_http_version 1.1`、轉送 `Upgrade` 與 `Connection` 標頭（例如 `proxy_set_header Upgrade $http_upgrade;` 與 `proxy_set_header Connection "upgrade";`），`proxy_read_timeout` 至少 60 秒（前述 300s 設定已符合）。
- 重新載入 Caddy 設定、重啟 API 或 PostgreSQL 都會中斷連線，client 會自行重連並重讀。

確認是否運作：

- API log 中 route 為 `GET /api/v1/events` 的紀錄在連線**結束時**寫入，`status` 101 表示曾成功升級，`duration_ms` 是連線時間（最長約 15 分鐘，之後以新 token 重連屬正常）。
- 出現 `event listener stopped` 表示 API 與 PostgreSQL 的通知連線中斷，每 5 秒自動重試，期間握手回 503。
- `error_code` 為 `too_many_connections` 表示連線數達上限。

## Backup（線上備份）

### 備份內容與產出格式

`sudo deploy/backup.sh <目的地>` 完成後，`<目的地>` 內會有三個項目（與原有用法相容）：

| 產出 | 來源 | 說明 |
| --- | --- | --- |
| `savehub.dump` | `pg_dump -U savehub -Fc savehub`（custom format） | 資料庫完整邏輯 dump，含帳號、裝置、snapshot 與 blob 索引 |
| `blobs/` | API 實際掛載的 `/data/blobs` 來源（host bind path 或具名 volume 的 `_data` 路徑） | `rsync -a` 完整複製，**含 `.savehub-storage`**，排除根目錄下的 `/.tmp`（上傳暫存區）與 `/.ready-*` |
| `env` | `deploy/.env` | **注意檔名是 `env`，不是 `.env`**；還原時必須複製回 `deploy/.env` |

備份不會修改或刪除線上資料，也不需要停機；目的地原本的其他無關檔案不會被清除，但同名三項目會在整份新備份完整落盤後才被整批換新。

### 保留多代備份：建議每次使用新的日期目錄

腳本相容固定 `<目的地>` 的重複用法，但**固定同一個 `<目的地>` 只會保留最新一代**（舊版累積在 `blobs/` 裡的多餘檔案也會隨整批換新而消失）。若線上某個 blob 早已遺失或損壞，之後才跑的備份同樣「成功」時，固定路徑會連最後一份好副本一起淘汰掉。

因此正式排程與日常操作建議每次指定**新的日期時間目錄**，保留多代歷史副本（並盡量有一份在不同主機／外接碟）：

```bash
# 範例：每次產出獨立的時間戳目錄，例如 /volume1/savehub-backups/20261227-030015
sudo deploy/backup.sh "/volume1/savehub-backups/$(date +%Y%m%d-%H%M%S)"
```

保留策略由操作者自行排程決定（例如保留最近 7 天每日、再保留每月 1 份）；清理舊備份時只用明確的日期目錄名稱刪除，並先確認該代備份已被更新的可用備份取代。`backup.sh` 本身**不會**幫忙輪替或刪除其他日期目錄，也不會替來源跑 `verify`；要確認線上來源 blob 本身沒有損壞，需另外依第「完整性驗證」章節安排 `verify --checksum`。

### 安全與一致性行為（新版腳本保證的範圍）

置換、回滾與落盤順序的回歸測試在 `deploy/backup_test.sh`（以替身取代 docker 與 `sync`，只動暫存目錄；需 root 與 `rsync`）：`sudo deploy/backup_test.sh`。

- **前置檢查與需求**：腳本一開始就檢查 root、`rsync`、`sync`、`stat`（後兩者為 GNU coreutils）、`deploy/.env` 存在，以及 `savehub-api` 只有一個運行中容器，不符合就立刻結束，不會動到任何既有備份。
- **先完整暫存、驗標記、`sync -f` 落盤，最後才置換**：
  - 所有新檔案先寫入 `<目的地>/.staging.<隨機>`（與目的地同一檔案系統，所以之後是原子 `rename`）。暫存目錄本身為 `700`，過程採 `umask 077`，`savehub.dump` 與 `env` 在置換前就設好 `chmod 600`（擁有者為 root）。
  - `pg_dump` 先寫 `savehub.dump.tmp` 再改名；`blobs/` 是每次從零複製的全新暫存目錄。`pg_dump` 或 `rsync` 任何非零回傳碼都會立即中止。
  - **rsync 後的來源空窗檢查**：確認 `$src` 所在檔案系統裝置 ID（`stat -c %d`）與複製前相同（沒有被卸載／換掛）、來源 `.savehub-storage` 仍存在，且暫存區 `$stage/blobs/.savehub-storage` 也存在並與複製前記錄的 `storage_id`（以及查到的 DB `storage_id`）相符，才繼續。若 NAS 在 `pg_dump` 期間卸載導致 rsync 複製到空目錄，這關就會擋下並保留舊備份。
  - **置換前落盤**：先 `sync -f` 新檔，再建立 `.swapping` 標記並再次 `sync -f`；任一步失敗即中止，不開始換檔。標記存在代表「置換未定案，`old/` 仍完整」。
  - 置換全程使用 `mv -T`（明確視目的地為單一目標，絕不把來源目錄塞成 `blobs/blobs` 巢狀結構）：先把舊項目移到 `stage/old/`，再把新項目移入目的地；之後執行 `sync -f "$dest"` 確認 rename 結果落盤。
  - **先結束置換狀態，再刪舊備份**：移除 `.swapping` 並再次 `sync -f`，成功後才刪除 `stage/old/`。所以磁碟上只要出現刪到一半的 `old/`，標記一定已經不在。這一步落盤失敗時，新備份已在目的地，腳本保留暫存區、`old/` 與鎖並回傳非零，不刪任何東西。
  - 置換前或置換中的任何失敗（含置換後 `sync -f` 失敗）會觸發 EXIT trap 回滾：對已移入目的地的新項目，先用 `mv -T` 移回暫存區空位騰出 `$dest` 位置，再把 `old/` 的舊項目 `mv -T` 移回目的地。接著以 `rmdir` 確認 `old/` 已空，並讓回滾結果與標記移除依序落盤，才清掉暫存區。因此**不會出現新舊混雜的最終備份**，也不會用半套新檔覆蓋舊檔。
  - **回滾優先保護舊備份**：回滾期間會忽略後續 `INT`/`TERM`/`HUP` 訊號（防止重複按 Ctrl-C 打斷回滾；正常執行階段本身有攔截 `HUP`/`INT`/`TERM` 轉為優雅中止）。若回滾中任何 `mv -T` 失敗（例如 NAS I/O 錯誤）、`old/` 未清空，或回滾結果無法落盤，腳本**絕不執行 `rm -rf` 暫存區或移除鎖**，而是原樣保留 `.staging.*`（含剩餘 `old/` 舊項目）、鎖目錄與回傳非零狀態，並在 stderr 印出所有確切路徑供人工救援。置換完成前新舊備份會短暫共存，目的地磁碟須有「上一份備份大小 + 新備份大小」的可用空間。
- **並行鎖**：在 `<目的地>/.backup.lock` 以 `mkdir` 原子建立鎖目錄。正常結束或一般錯誤會自動移除；若遇斷電、`SIGKILL` 或回滾失敗留下鎖目錄，腳本會拒絕執行並警告**不要直接刪除 `.staging.*`**，必須先依下方救援流程處理。
- **來源目錄與掛載檢查**（防止把系統根目錄 `/` 或錯誤磁碟備份回去）：
  - 從實際運行中 `savehub-api` 容器的 `Mounts` 取得 `/data/blobs` 來源。解析時利用命令替換去除結尾換行的特性，並拒絕空字串或內部多於一行（`docker inspect -f` 每個物件後固定補換行，模板本身不再輸出換行，不會產生多餘空白元素）。若容器數量不是 1、沒有該掛載、來源為空、`/` 或目錄不存在，直接中止（**空來源絕不會被當成 `/` 去 rsync**）。
  - 檢查備份目的地與來源目錄沒有互相包含（避免 rsync 遞迴複製自己或覆寫線上 blob）。
  - 檢查來源下有非空的 `.savehub-storage` 標記，且其內容與資料庫 `instance.storage_id` 一致（查詢 `storage_id` 的 SQL／容器指令本身失敗時會直接中止；只有查詢成功但回傳空字串時才只驗證標記非空）。若 NAS 沒掛載而容器掛到本地空目錄、或掛到另一套儲存區，這裡就會擋下。
  - 若 bind mount 來源與系統根目錄 `/` 位於同一個檔案系統裝置（`stat -c %d` 相同），會在 stderr 印出**警告**（不強制中止，因為確實可能有人刻意把 blob 放系統碟），提醒確認 NAS 是否未掛載。
- **目的地檔案系統要求**：建議目的地為支援 POSIX 權限與原子 rename 的本機／NAS 檔案系統（ext4、Btrfs、XFS、ZFS 等）。`rsync -a` 以 root 執行會保留 blob 原本的 numeric UID/GID（也就是 `PUID:PGID`）與權限；若備份到 FAT32/exFAT 或不支援 chown 的 SMB/CIFS 掛載，`rsync` 保留權限失敗時會回傳非零，腳本會安全中止並保留舊備份。另外需支援 `mv -T` 與 `sync -f` 的使用者空間工具（標準 Linux／GNU coreutils；`sync -f` 對不支援 `syncfs` 的特殊掛載若回傳錯誤，腳本會視為落盤失敗而保留舊備份中止）。

### 斷電／強制終止後的救援步驟（看到 `.backup.lock` 或 `.staging.*` 時）

斷電或 `kill -9` 無法執行 shell trap，會留下鎖與暫存區。**能不能把 `old/` 搬回去，只看該暫存區有沒有 `.swapping` 標記**，不要用 `old/` 是否有檔案來判斷：

| `.staging.*/.swapping` | 意義 | 該用哪一份 |
| --- | --- | --- |
| 存在 | 置換或回滾未定案；`old/` 尚未開始刪除，內容完整 | 依步驟 2 退回上一代 |
| 不存在 | 還沒開始置換，或置換／回滾已經落盤定案；`old/` 可能**已刪到一半** | 直接用 `$D` 目前的三項目，**絕不可搬回 `old/`** |

備份目錄是 `0700 root:root`，一般使用者的 shell 無法展開裡面的 `*`，所以下面用 `sudo find` 列出，不要寫成 `sudo ls "$D"/.staging.*`。

1. 確認沒有備份腳本正在執行，再列出殘留的暫存區與標記：

   ```bash
   ps aux | grep '[b]ackup.sh'
   D=/volume1/savehub-backups/你的備份目錄   # 換成實際絕對路徑
   sudo ls -la "$D"
   sudo find "$D" -maxdepth 1 -name '.staging.*' -print
   ```

   若有正在執行的備份，等它結束或自行回滾，不要動手。否則對列出的**每一個**暫存區分別查看內容，記下有沒有 `.swapping`：

   ```bash
   S="$D/.staging.實際隨機碼"
   sudo ls -la "$S"
   sudo ls -la "$S/old"
   ```

2. **只有 `.swapping` 存在時**才退回上一代。以下全部是同一檔案系統內的改名，不會刪除任何資料，中斷後可以從頭重跑：

   ```bash
   for name in savehub.dump blobs env; do
     # 暫存區缺少的項目，就是已經換到 $D 的新檔；先移回暫存區騰出位置
     if sudo test ! -e "$S/$name" && sudo test -e "$D/$name"; then
       sudo mv -T -- "$D/$name" "$S/$name" || break
     fi
     if sudo test -e "$S/old/$name"; then
       sudo mv -T -- "$S/old/$name" "$D/$name" || break
     fi
   done
   sudo ls -la "$D" "$S"
   ```

   - 任何 `mv` 失敗就停下來看錯誤訊息，保留現場，不要繼續後面的步驟。
   - 全部成功後，依序確認 `old/` 已空、結果落盤，再移除標記。`rmdir` 失敗代表還有舊項目沒移回，同樣要停下來；`old/` 若已不存在（中斷點在回滾尾聲）則略過 `rmdir`：

     ```bash
     sudo rmdir -- "$S/old" && sudo sync -f "$D" && sudo rm -- "$S/.swapping" && sudo sync -f "$D"
     ```

   - 若這個目的地原本沒有舊備份，做完後 `$D` 會是空的，`$S` 裡是完整但未定案的新備份；直接重跑一次備份即可。

3. **確認 `$D` 可用**：應有同一代的 `savehub.dump`、`blobs/`（含 `.savehub-storage`）與 `env`，並依下方 Restore Drill 在隔離環境確認 `pg_restore` 與 `verify --checksum` 通過。若標記不存在但 `$D` 缺項，代表中斷點不是腳本預期的狀態（例如檔案系統異常），請保留現場並改用其他代的備份。

4. 確認可用之後，才逐一刪除已處理過、**沒有 `.swapping`** 的暫存區，最後移除鎖：

   ```bash
   sudo rm -rf -- "$S"
   sudo rmdir -- "$D/.backup.lock"
   ```

### 線上 dump 與清理競爭（不要宣稱無條件原子一致）

線上備份**不是**與某個單一瞬間完全等價的原子快照，具體邊界如下：

1. `pg_dump` 本身在單一交易中執行，資料庫內容彼此自洽（記為時間點 **T0**）。
2. blob 是在 T0 **之後**才開始 `rsync` 複製，期間 API 仍在線上服務，每小時執行的 cleanup worker 仍在運作：
   - **T0 後新上傳的 blob**：可能多出現在備份 `blobs/` 裡，但 T0 的 DB dump 沒有引用它們。這類無引用 blob 對還原無害（還原後由 retention/cleanup 依寬限期清掉，或留著不影響讀取）。
   - **T0 時仍被 snapshot 引用的 blob**：若 T0 之後 snapshot 被使用者刪除或 retention 淘汰，blob 會變成 unreferenced 並開始計算 `PURGE_GRACE_DAYS`（預設 7 天，最小 1 天），cleanup 只會在 `unreferenced_since` 超過寬限期後才刪檔。**只要「T0 dump 開始到 blob 複製完成」的總時間遠短於 `PURGE_GRACE_DAYS`**（正常 NAS 本機備份通常數分鐘到數小時，遠小於 1 天），T0 dump 引用的 blob 就不會在複製完成前被清掉。
   - **可能缺 blob 的例外**：把 `PURGE_GRACE_DAYS` 調到 1 天但 blob 數量極大／外接碟極慢、備份中途暫停超過寬限期、或複製途中磁碟離線，都可能讓 dump 引用的 blob 在複製前或複製中被刪除。此時 `rsync` 若讀不到消失中的檔案會回傳非零（例如 23/24），腳本會**中止且保留上一份完整備份**；若檔案剛好已在 rsync 目錄清單後才消失而未被 rsync 判定錯誤，缺漏則會在還原後的 `verify` 被發現。
- 實務建議：
  - 在低峰時段執行，並確保單次備份時間遠小於 `PURGE_GRACE_DAYS`；不要把 `PURGE_GRACE_DAYS` 縮短到逼近單次備份耗時。
  - 腳本失敗時先查看 stderr 訊息（常見是 rsync 來源檔案變動、空間不足或權限問題），排除後**重新執行一次備份**即可；腳本不會動到上一份好的備份。
  - 備份產出必須定期用 Restore Drill 實際還原並跑 `verify --checksum` 驗證，這才是確認備份可用的標準，而不是只看腳本 exit code 0。

## 完整性驗證與一次性容器（`verify` 會先 migrate）

### `verify` 與其他子命令都會先跑 migration

`savehub-api` 二進位的入口（`server/cmd/savehub-api/main.go`）在處理幾乎所有指令前，都會先連線 DB 並呼叫 `server.Migrate`：

- `serve`（預設）：`Migrate` → 啟動 HTTP 與 cleanup worker。
- `migrate`：`Migrate` 後直接結束（在掛接 blob storage 之前返回，**不會**讀寫 `.savehub-storage`）。
- `user create` / `user reset-password`：`Migrate` 後直接操作 DB。
- `verify`：`Migrate` → `AttachStorage`（若 DB 的 `instance.storage_id` 尚未設定會寫入新 ID；正常既有安裝已有 ID，只會讀取使用）→ `Verify`。

`Migrate` 以 advisory lock 序列化多個程序同時執行，套用尚未執行的 migration；若發現 DB 的 `schema_migrations` 裡有**目前 binary 不認識的 migration 名稱**，會報 `資料庫由較新的版本建立，不支援降版` 並拒絕繼續（這是 `serve`、`verify`、`user` 都適用的保護）。

`Verify` 的行為：

1. 先檢查 `/data/blobs/.savehub-storage` 內容必須等於 DB 的 `storage_id`；不符時直接失敗（避免掛錯目錄時把正常 blob 全部誤標成遺失）。
2. 逐筆比對 DB 中所有 blob：預設比對檔案存在與大小；加 `--checksum` 時另外重算 SHA-256。
3. 把發現遺失或損壞的 blob 在 DB 標記為 `missing`（下次仍持有相同檔案的 client 同步時會自動補傳）。不加 `--checksum` 的快速模式不會清除先前 checksum 已標記的損壞標記。
4. 印出 `已檢查 N 個 blob，M 個有問題`；**M > 0 時 exit code 為非零**（1），M = 0 才回 0。

### 為什麼推薦用一次性容器跑 `migrate` / `verify`

用 `docker compose run` 會以 compose service 定義（環境變數、`/data/blobs` volume、`user: PUID:PGID`）建立一個獨立的一次性容器：

- 預設會依 `depends_on` 啟動並連到同一個 compose 專案的 `postgres`（postgres 已啟動時也可加 `--no-deps` 明確表示不重啟依賴）。
- **不會**把 service 的 8080 發布到主機埠（不會和運行中的 API 搶埠），`--rm` 讓容器結束後自動刪除。
- 可明確鎖定 `SAVEHUB_API_IMAGE` 版本，避免在線上容器裡手敲錯版本；也不會長駐一個額外的 HTTP server。

指令（postgres 需已啟動；未啟動時 `run` 也會自動啟動它）。image 只設 `CMD`、沒有 `ENTRYPOINT`，`run` 後面的內容會整段取代它，所以執行檔名稱 `savehub-api` 要再寫一次（前一個是 compose 服務名稱）：

```bash
# 只套用 migration（會先 migrate 的就是這個指令本身）
docker compose -f deploy/compose.yaml run --rm savehub-api savehub-api migrate

# 完整 SHA-256 驗證（會先跑 Migrate，再檢查 blob 並更新 DB 的 missing 標記）
docker compose -f deploy/compose.yaml run --rm savehub-api savehub-api verify --checksum
```

**重要原則**：

- 永遠使用「你準備用來啟動正式服務的**同一個 image 版本**」來跑 `verify`（和 `migrate`）。
- **絕對不要用較新版本的 image 對舊 DB 跑 `verify` 或 `user`**，因為它會先把 DB migration 升級到新版，導致原本要跑的舊版 binary 因「不支援降版」而無法啟動。
- 對線上仍在服務的正式 DB 跑 `verify` 會寫入 `missing` 標記（觸發 client 補傳），日常抽查應安排在可接受這種維護行為的時段；還原後正式開放流量前先跑一次則能確保還原完整性。

## 升級與回退版本

Compose 的 `savehub-api` 同時設有 `build` 與 `image: ${SAVEHUB_API_IMAGE:-savehub-api:local}`：

- `docker compose ... build savehub-api` 會把建置結果標成 `SAVEHUB_API_IMAGE` 指定的名稱。
- `up -d` 時若本地已存在該 tag 的 image 就直接使用（不會去 Docker Hub 拉取名為 `savehub-api` 的不存在 image）；若本地不存在且沒先 `build`，才會嘗試 pull。因此自訂 `SAVEHUB_API_IMAGE` 時請**先 `build` 再 `up`**，或明確 `docker compose ... build savehub-api` 後再 `up -d`（不必每次帶 `--build`，但首次或切換版本時帶上或先 `build` 最穩妥）。
- **預設 tag `savehub-api:local` 會在下次 build 時被覆寫**：若沒有另外 tag 舊 image，回退時就找不到原本的舊 binary（只剩 dangling image 或要去翻 digest）。所以每次升級前務必先把目前 image 另存成固定 rollback tag。

### 升級步驟

1. **先跑完整備份**，並使用獨立的日期目錄（保留升級前那一代，不被後續備份覆寫），確認產出 `savehub.dump`、`blobs/`、`env` 完整：

   ```bash
   sudo deploy/backup.sh "/volume1/savehub-backups/$(date +%Y%m%d-%H%M%S)"
   ```

2. **保留目前可運行的舊 image 作為回退路徑**：

   注意：**第一次從本分支之前的基準版本升級**時，原本 `compose.yaml` 的 `savehub-api` 只有 `build` 沒有 `image:`，Compose 預設建的 image 名稱是 `<專案名>-savehub-api`（預設專案 `deploy` 就是 `deploy-savehub-api`），此時本機**還沒有** `savehub-api:local`，直接 `docker tag savehub-api:local ...` 會報找不到 image。請改由「目前執行中的容器實際使用的 image ID」來 tag，最準確且不受舊 image 名稱影響：

   ```bash
   cid=$(docker compose -f deploy/compose.yaml ps -q savehub-api)
   old_img=$(docker inspect -f '{{.Image}}' "$cid")
   docker tag "$old_img" savehub-api:prev
   docker image inspect savehub-api:prev --format '{{.Id}}'   # 確認已存在且 ID 正確
   ```

   若目前本來就已用 `savehub-api:local` 運行，也可用這個 ID 方法（`savehub-api:local` 之後被 build 覆寫時，`savehub-api:prev` 仍指向原 image ID）。

3. 切換 repo 到目標版本（tag 或 commit），並在 `deploy/.env` 把 `SAVEHUB_API_IMAGE` 設為明確的新版本 tag（例如 `savehub-api:2026.12.27`），方便日後辨識與回退。
4. 建置並更新：

   **從 Caddy 仍以 root 執行的版本（v0.0.3 及更早）升級時**，`up -d` 之前先執行一次下面的指令，把既有憑證的擁有者改成 `1000:1000`。略過的話 Caddy 讀不到舊憑證，會反覆重啟或無法提供 HTTPS。全新安裝不需要；回退到舊版也不必改回來。

   ```bash
   docker compose -f deploy/compose.yaml stop caddy
   docker compose -f deploy/compose.yaml run --rm --no-deps --user root caddy chown -R 1000:1000 /data
   ```

   ```bash
   docker compose -f deploy/compose.yaml build savehub-api
   docker compose -f deploy/compose.yaml up -d            # Tunnel 環境加 --profile tunnel，或設 COMPOSE_PROFILES=tunnel
   ```

   API 啟動時會先跑 `Migrate`（advisory lock 保護，完成前不 listen），完成後才對外提供請求。`caddy` 的 `depends_on` 設了 `service_healthy`，會等 API 健康檢查通過。

5. 驗證升級結果：

   ```bash
   docker compose -f deploy/compose.yaml ps
   docker compose -f deploy/compose.yaml logs --tail=100 savehub-api
   curl -fsS https://<網域>/api/v1/health/ready
   ```

   若 migration 失敗，容器會因 `restart: unless-stopped` 反覆重啟（`logs` 可見錯誤原因）。**不要急著把舊 binary 直接指回已經執行過部分／全部新 migration 的 DB**；先確認 migration 是否完全沒開始（例如 DB 連線失敗）或已改變 schema，後者請走下方「含 schema 變更的回退」。

### 回退版本

回退分為兩種情況，關鍵在於 DB 的 `schema_migrations` 是否出現了舊 binary 不認識的 migration：

- **情況 A：新舊版本使用完全相同的 migration 集合（純程式修正、無 schema 變更）**
  1. 先對目前狀態做一次備份（保護現在的資料）。
  2. 把 `.env` 的 `SAVEHUB_API_IMAGE` 指回先前保留的舊 image（例如 `savehub-api:prev`，或當初記錄的舊 tag）。
  3. 切回對應版本（或直接沿用該 tag image 不重新 build）後執行：

     ```bash
     docker compose -f deploy/compose.yaml up -d          # Tunnel 環境同樣確保 tunnel profile 有帶上
     ```

  4. 確認 health/ready 與 client 同步。不需要重跑 `verify` 也能開服；若要跑 `verify`，確認用的是這個舊版 image（migration 相同則 `Migrate` 為 no-op，但 `verify` 仍會標記 `missing`）。

- **情況 B：新版曾對正式 DB 套用過新的 migration（schema 有前進）**
  - **不能只把 image 換回舊版**：舊 binary 啟動（包含 `serve`、`verify`、`user`）會在 `Migrate` 階段偵測到未知 migration 而拒絕執行。
  - 必須**連同升級前的資料庫 dump 與 blob 一起還原**（把 DB 與 blob 退回升級前的時間點，並使用升級前的 `env` 或對應設定），完整流程照下方 Restore Drill 執行；還原後的 `migrate` 與 `verify` 都要用回退目標的舊版 image（與 dump 版本相符）。
  - 提醒：還原會回到升級前備份的時間點，**升級後到回退前這段時間新同步的快照不會存在於舊 DB dump 中**（client 本地若還保有這些檔案與未上傳紀錄，重新連上舊版伺服器後會依同步協議比對並重新上傳需要的內容；操作前請先向使用者確認或暫停 client 自動同步）。

## PostgreSQL 大版本升級（PG 18 起）

PG 大版本（例如 18 → 19）**不能用改 `POSTGRES_IMAGE` tag 後直接沿用同一個 volume** 的方式升級：

- 舊 binary 無法開啟不同大版本格式的 data directory。
- 自 PG 18 起官方 image 將資料放在 `/var/lib/postgresql/<major>/docker` 下，而且 volume 掛在 `/var/lib/postgresql`。若直接把 `POSTGRES_IMAGE` 改成 19 又沿用舊 `postgres_data` volume，19 容器不會讀取 `18/docker` 裡的資料，反而可能在 `19/docker` 重新 initdb 出一個**全新空資料庫**，造成「存檔資料全不見」的假象（舊資料其實還在 `18/docker`，此時切勿刪 volume）。
- 正確作法是 **邏輯 `pg_dump` → 全新 volume 上的新版本 PostgreSQL → `pg_restore`**，舊 volume 原封不動保留，直到驗證完成。

以下以範例新版本 19 說明（實際執行時請確認 Docker Hub 上對應的 `postgres:<版本>-alpine` tag 已存在）。

### 步驟

1. 先執行一次一般線上備份留底，並記錄目前運行中的 `SAVEHUB_API_IMAGE`：

   ```bash
   sudo deploy/backup.sh /volume1/savehub-backups/before-pg-upgrade
   ```

2. 為了讓遷移用的 dump 與 blob 目錄處於完全無寫入的靜止點（沒有新上傳，也沒有 cleanup 刪檔），先停止整個 stack（**絕不加 `-v`**），再單獨啟動 postgres：

   ```bash
   docker compose -f deploy/compose.yaml down          # 不要加 -v
   docker compose -f deploy/compose.yaml up -d postgres
   ```

   確認 postgres healthy（`docker compose -f deploy/compose.yaml exec postgres pg_isready -h 127.0.0.1 -U savehub` 回傳 accepting connections）。

3. 在 API 未運行的狀態下產生一份一致性 dump 到主機安全路徑，並另存一份 blob 複製到另一個位置（若 `BLOB_HOST_DIR` 不變且 API 未啟動，原 blob 目錄本身也不會被修改；多存一份是防操作失誤的保險）。

   使用**獨立的遷移目錄**，不要放在 `/volume1/savehub-backups` 底下：`backup.sh` 會把它建立的目錄設為 `0700 root:root`，一般使用者連子目錄都進不去。shell 的 `>` 重導向與後面的 `docker compose cp` 都由**目前登入的使用者**開檔，所以目錄擁有者要設成自己；權限 `0700`，因為 dump 含帳號資料：

   ```bash
   MIGDIR=/volume1/savehub-pg-migration     # 上層目錄須允許目前使用者進入；重新登入後要再設定一次
   # 刻意不加 -p：目錄已存在就會失敗，避免覆寫或混入上次遷移的檔案；失敗時請停下來換一個新名稱
   sudo mkdir -m 700 "$MIGDIR" && sudo chown "$(id -u):$(id -g)" "$MIGDIR"
   ```

   確認目錄建立成功後再產生 dump：

   ```bash
   docker compose -f deploy/compose.yaml exec -T postgres pg_dump -U savehub -Fc savehub > "$MIGDIR/pg18.dump"
   test -s "$MIGDIR/pg18.dump" && ls -lh "$MIGDIR/pg18.dump"
   ```

   確認 `pg_dump` exit code 為 0 且 `pg18.dump` 檔案大小明顯大於 0（若失敗，這個 redirect 會留下空或不完整的檔案，不可拿去還原，修好問題後重新產生）。這份 `pg18.dump` 因為由目前使用者建立，後續一般使用者直接 `docker compose cp` 即可讀取。

   同時把 blob 複製到 `$MIGDIR/blobs/`（以 root 保留擁有者與權限）：

   - **主機路徑模式**（`BLOB_HOST_DIR` 填 NAS 絕對路徑；以下以 `/volume1/savehub/blobs` 為例，請換成與 `.env` 相同的實際路徑）：

     ```bash
     sudo mkdir -p "$MIGDIR/blobs"
     sudo rsync -a --exclude=/.tmp --exclude=/.ready-* /volume1/savehub/blobs/ "$MIGDIR/blobs/"
     sudo ls -la "$MIGDIR/blobs/.savehub-storage"
     ```

   - **具名 volume 模式**（`BLOB_HOST_DIR` 留空；volume 全名預設 `deploy_blob_data`，請用 `docker volume ls` 確認）：

     ```bash
     sudo mkdir -p "$MIGDIR/blobs"
     sudo docker run --rm -v deploy_blob_data:/source:ro -v "$MIGDIR/blobs":/target alpine \
       sh -c 'cp -a /source/. /target/'
     sudo ls -la "$MIGDIR/blobs/.savehub-storage"
     ```

4. 編輯 `deploy/.env`（或備份後修改 `.env` 對應兩行）：

   ```dotenv
   POSTGRES_IMAGE=postgres:19-alpine
   POSTGRES_VOLUME=postgres_data_pg19
   ```

   - `POSTGRES_VOLUME` 填入的字串就是 **實際的 Docker volume 完整名稱**（透過 Compose volume 的 `name:` 屬性指定，**不會**自動加 `<專案名>_` 前綴；只有留空時才用預設的 `<專案名>_postgres_data`）。因此上面範例建立的是名為 `postgres_data_pg19` 的全新 volume，舊的預設 volume（`deploy_postgres_data` 或 `<專案名>_postgres_data`）完全不動。
   - 填入前請先用 `docker volume ls` 確認這個名字**尚未存在**（或確實是你指定要啟動的目標空 volume），絕不可誤填成還在使用的舊資料庫 volume 名稱。volume 名稱字元須符合 Docker 規則（英數字、`_`、`-`、`.`）。
   - 啟動前先執行 `docker compose -f deploy/compose.yaml config`（有自訂 `-p` 就加相同 `-p`），核對輸出的 `volumes.postgres_data.name` 確為 `postgres_data_pg19`、`postgres.image` 確為新 tag。
   - 新 volume 第一次啟動時，entrypoint 會以 `.env` 的 `POSTGRES_PASSWORD` 建立 superuser `savehub` 與空資料庫 `savehub`，所以 API 之後連線用的密碼與 `.env` 自動一致。
   - 這裡不要額外指定 `POSTGRES_DB`／`POSTGRES_USER` 的 compose 覆寫（compose.yaml 已固定 `POSTGRES_DB: savehub`、`POSTGRES_USER: savehub`，與 `pg_dump` 來源一致）。

5. 啟動新版 postgres（API 仍未啟動，所以還不會寫入業務資料）：

   ```bash
   docker compose -f deploy/compose.yaml up -d postgres
   docker compose -f deploy/compose.yaml exec postgres pg_isready -h 127.0.0.1 -U savehub
   docker compose -f deploy/compose.yaml exec postgres psql -U savehub -d savehub -Atc 'SHOW server_version; SHOW data_directory;'
   ```

   確認 `server_version` 是新大版本，且 `data_directory` 位於新版本的目錄（例如 `/var/lib/postgresql/19/docker`）。

6. 將 dump 複製進 postgres 容器並用 `pg_restore` 還原到**全新的空 `savehub` 資料庫**（分三步依序執行，每一步確認成功再執行下一步）：

   ```bash
   # 1) 把主機檔案複製到容器內，讓 pg_restore 讀一般可 seek 檔案（比 stdin pipe 更不易受格式／TTY 限制）
   #    MIGDIR 是步驟 3 建立的遷移目錄；若已重新登入，先重新設定這個變數
   docker compose -f deploy/compose.yaml cp "$MIGDIR/pg18.dump" postgres:/tmp/pg-restore.dump

   #    cp 保留主機檔案的擁有者與權限，容器的 postgres 使用者可能讀不到，所以這兩步用 -u root
   # 2) 還原；--single-transaction 會自動啟用 --exit-on-error，任何錯誤都整批 rollback
   docker compose -f deploy/compose.yaml exec -u root postgres pg_restore -U savehub -d savehub --single-transaction --no-owner --no-privileges /tmp/pg-restore.dump

   # 3) 清理容器內暫存檔
   docker compose -f deploy/compose.yaml exec -u root postgres rm -f /tmp/pg-restore.dump
   ```

   - 使用 `--single-transaction` 的前提就是目標 DB 必須是**剛建好、空的** `savehub` DB（第 4 步新 volume 已保證這點）。不要對已經有表格的 DB 重複跑，也不要為了省事自行加上 `--clean` 或平行 `-j`（與 single-transaction／乾淨還原目的相衝或不必要）。
   - `--no-owner --no-privileges` 讓物件擁有者與權限都歸給執行還原的 `savehub`，避免 dump 內角色屬性造成還原錯誤。
   - 若第 2 步回傳非零：因為用了 `--single-transaction`，交易已回滾，目標 DB 不會留下半套表格。請排查 dump 或版本相容性後，在新的乾淨 volume 上重跑，不要直接手動重複執行。

7. 用**準備運行的 API 版本**（`SAVEHUB_API_IMAGE`）透過一次性容器套用 migration 並驗證：

   ```bash
   docker compose -f deploy/compose.yaml run --rm savehub-api savehub-api migrate
   docker compose -f deploy/compose.yaml run --rm savehub-api savehub-api verify --checksum
   ```

   `verify` 本身也會先跑 `Migrate`（前一條 `migrate` 已確保 schema 就緒且成功，這裡的 `Migrate` 是 no-op），接著比對 DB 與原 `/data/blobs` 裡的檔案與 SHA-256。確認輸出為 `0 個有問題` 且 exit code 為 0。

8. 啟動完整服務並檢查：

   ```bash
   docker compose -f deploy/compose.yaml up -d          # Tunnel 環境加 --profile tunnel
   docker compose -f deploy/compose.yaml ps
   curl -fsS https://<網域>/api/v1/health/ready
   ```

   用 client 登入並下載 snapshot 確認正常後，大版本升級才算完成。舊的 PG 18 volume（例如 `deploy_postgres_data`）先保留一段觀察期，確認不需要回退後才用完整 volume 名稱手動刪除（**不要**用 `docker volume prune` 或 `down -v` 大清掃）。

### PG 大版本升級後的回退

因為舊 PG 18 volume 全程沒有被改動：

1. 先 `docker compose -f deploy/compose.yaml down`（不加 `-v`）。
2. 把 `.env` 的 `POSTGRES_IMAGE` 改回 `postgres:18-alpine`，並把 `POSTGRES_VOLUME` 改回原本舊 volume 的完整名稱（預設專案即 `deploy_postgres_data`；也可直接設 `POSTGRES_VOLUME=` 留空，恢復預設 `<專案名>_postgres_data` 命名）。
3. 若升級到新版 PG 的同時也升級了 API schema，請一併把 `SAVEHUB_API_IMAGE` 換回與舊資料庫相符的版本（否則若新版套用過新 migration，舊 API 會拒絕啟動）。
4. `docker compose -f deploy/compose.yaml up -d`（Tunnel 記得 profile）並做健康檢查與 `verify`（用相同版本一次性容器）。

注意：回退到舊 PG 18 volume 會回到切換前那一刻的資料；若 PG 19 運行期間已產生新的正式同步資料且需要保留，請先對 PG 19 做一次 `pg_dump`，評估如何合回（或先備份 client 本地檔案讓其重新同步），不要直接覆蓋。

## Restore Drill（還原演練與災難復原）

建議至少每季在**隔離環境**實際演練一次。演練時務必避免與正式環境搶網域憑證、對外流量或正式 volume：可修改 `.env` 的 `HTTP_PORT` / `HTTPS_PORT`（例如 `127.0.0.1:18080` / `127.0.0.1:18443`）、`CADDY_SITE_ADDRESS`（例如 `:80`）、`POSTGRES_VOLUME`（指向新的演練用 volume 名稱）與 `BLOB_HOST_DIR`（指向新的專用測試目錄），並在隔離網路或暫停 client 連線下進行。

以下以還原一份備份到乾淨狀態為例。假設 shell 變數 `BK` 指向**選定的其中一代**備份目錄（請換成實際絕對路徑；避免用 `source deploy/.env` 載入變數，因為 `.env` 字串在 shell 下可能被特殊字元解析）：

```bash
BK=/volume1/savehub-backups/20261227-030015
```

**備份檔案權限提醒**：`backup.sh` 以 root 配合 `umask 077` 建立暫存區，`$BK` 內的 `savehub.dump` 與 `env` 是 `0600 root:root`（若曾重跑同一目錄，產出同樣為 root 600）。因此：
- 讀取或複製這些檔案到主機的指令都要加 `sudo`；只用 `sudo ls -la "$BK"` 確認三項目齊全（`savehub.dump`、`blobs/`（含隱藏檔 `.savehub-storage`）、`env`），一般使用者的 `ls` 可能連讀權限都沒有。
- 相對地，`docker compose` 會由**一般使用者**讀取 `deploy/.env`，所以還原回來的 `deploy/.env` 必須設回一般使用者可讀（見步驟 2）。

### 步驟

1. **停止現有服務（不刪 volume）**

   ```bash
   docker compose -f deploy/compose.yaml down          # 絕不加 -v
   ```

2. **先另存現有環境檔，再還原到正確檔名 `deploy/.env`**

   備份檔名是 `env`，而 Docker Compose 預設讀取的是 `deploy/.env`。先備份原本設定，再用 `sudo` 讀取備份中的 `env` 並把擁有者設回目前的一般使用者、權限 600：

   ```bash
   if [ -f deploy/.env ]; then
     sudo cp -p deploy/.env deploy/.env.before-restore
   fi
   sudo install -m 600 -o "$(id -u)" -g "$(id -g)" "$BK/env" deploy/.env
   ls -la deploy/.env deploy/.env.before-restore 2>/dev/null || ls -la deploy/.env
   ```

   - **不要**用一般 `cp` 去讀 root 600 的 `$BK/env`（會 permission denied），也**不要**複製後讓檔案變成 `root:root` 0600（否則後面一般使用者執行 `docker compose` 時讀不到 `deploy/.env`）。
   - **不要**命名成 `deploy/env` 或 `.env.example`，否則 Compose 不會讀到它（沒有 `POSTGRES_PASSWORD` 時 Compose 會拒絕執行，若只是某個非強制變數沒讀到則會悄悄用預設值啟動，風險更高）。如需回退本次還原前的 `.env`，可參考 `deploy/.env.before-restore`。
   - 若這是演練環境、另一台 NAS，或為了不覆蓋舊資料而使用全新 volume：請以目前使用者身分編輯這份 `deploy/.env`，檢查並修改 `BLOB_HOST_DIR`、`POSTGRES_VOLUME`、`PUID`/`PGID`、`HTTP_PORT`/`HTTPS_PORT`、`CADDY_SITE_ADDRESS`、`COMPOSE_PROJECT_NAME` 等，使其符合目前這台主機的實際情況；修改後照步驟 4 執行 `docker compose config` 核對 volume 名稱。
   - 密碼提醒：若使用全新的 postgres volume，初始化時 `savehub` 角色密碼就是 `.env` 裡的 `POSTGRES_PASSWORD`，與備份當時一致；若刻意沿用原本已初始化過的 postgres volume，postgres entrypoint **不會**因為 `.env` 改了 `POSTGRES_PASSWORD` 就去更新密碼。

3. **還原 blob 目錄（含 `.savehub-storage`）**

   原則：先確認 NAS 已掛載（bind 模式），目標是一個空的或專用的目錄／volume；保留 `.savehub-storage`（內容必須與 DB 的 `storage_id` 相符）。若還原檔案的 `PUID:PGID` 與 `.env` 目前設定不同，最後要 `chown -R` 對齊。

   - **主機路徑模式（`.env` 的 `BLOB_HOST_DIR` 填 NAS 絕對路徑）**：以 root 執行，保留原本 numeric UID/GID 與權限（以下把路徑換成與 `.env` 完全相同的 `BLOB_HOST_DIR` 絕對路徑，不要指向空殼未掛載點）：

     ```bash
     sudo mkdir -p /volume1/savehub/blobs
     sudo rsync -a "$BK/blobs/" /volume1/savehub/blobs/
     sudo ls -la /volume1/savehub/blobs/.savehub-storage
     # 僅當還原後檔案擁有者與 .env 的 PUID:PGID 不同時才執行（把數字換成 .env 的值）：
     # sudo chown -R 1000:1000 /volume1/savehub/blobs
     ```

     若這個目錄是舊的、非空目錄且擔心混入不同儲存區的標記，請換一個全新空目錄作為 `BLOB_HOST_DIR`（最乾淨），不要把另一套 `storage_id` 的 `.savehub-storage` 留在裡面。`rsync` 不加 `--delete` 時多出的無引用 blob 不影響還原正確性，但還原前確認目標是乾淨專用目錄最好管理。

   - **具名 volume 模式（`.env` 的 `BLOB_HOST_DIR` 留空）**：volume 全名是 `<專案名>_blob_data`（預設 `deploy_blob_data`，可用 `docker volume ls` 確認）。用一次性 root 容器把備份內容複製進 volume（`cp -a` 會保留 `.savehub-storage` 隱藏檔、權限與數字擁有者；路徑請用絕對路徑）：

     ```bash
     # 把 deploy_blob_data 換成實際 volume 全名；$BK 須為絕對路徑（不可用相對路徑或 ~ 簡寫）
     docker run --rm -v deploy_blob_data:/data -v "$BK/blobs":/backup:ro alpine \
       sh -c 'cp -a /backup/. /data/'
     # 若 .env 的 PUID:PGID 與備份檔案擁有者不同，再額外執行（替換 volume 名與 uid:gid）：
     # docker run --rm -v deploy_blob_data:/data alpine chown -R 1000:1000 /data
     ```

4. **只啟動 postgres，並準備乾淨的 `savehub` 資料庫**

   推薦使用**全新的 postgres volume**：在 `deploy/.env` 把 `POSTGRES_VOLUME` 設成一個尚未使用過的完整名字（先用 `docker volume ls` 確認不存在），例如 `postgres_data_restore_2026q4`（實際 volume 名稱就是 `postgres_data_restore_2026q4`），原舊 volume 完整保留：

   啟動前先用 `docker compose -f deploy/compose.yaml config` 核對 `volumes.postgres_data.name` 確為新的完整名稱（若有 `-p` 要加相同 `-p`），確認無誤後再執行：

   ```bash
   docker compose -f deploy/compose.yaml up -d postgres
   docker compose -f deploy/compose.yaml exec postgres pg_isready -h 127.0.0.1 -U savehub
   ```

   確認回傳 accepting connections。全新 volume 已由 entrypoint 建立空的 `savehub` 資料庫與 `savehub` superuser，沒有殘留表格，適合直接還原。（若硬要在已有表格的舊 volume 上覆蓋還原，必須先處理既有 schema，容易殘留舊資料或衝突；除非必要，請優先使用全新 `POSTGRES_VOLUME`，舊 volume 留著當保險。）

5. **使用 `pg_restore` 還原 dump**

   分三步依序執行，**前一步成功（exit code 0）才繼續下一步**。因為 `savehub.dump` 是 root `0600` 檔案，第 1 步 `docker compose cp` 由本機 CLI 讀取主機檔案，必須加 `sudo`（第 2、3 步只在容器內操作已複製進去的檔案，主機端不需加 `sudo`；但檔案在容器內仍是 root `0600`，所以要加 `-u root`）：

   ```bash
   # 1) 以 root 讀取主機 dump 並複製進容器（避免用 stdin pipe 造成 custom format 讀取或終端 TTY 問題）
   sudo docker compose -f deploy/compose.yaml cp "$BK/savehub.dump" postgres:/tmp/savehub.restore.dump

   # 2) 單一交易還原到空的 savehub DB（--single-transaction 隱含 --exit-on-error，失敗整批回滾）
   docker compose -f deploy/compose.yaml exec -u root postgres pg_restore -U savehub -d savehub --single-transaction --no-owner --no-privileges /tmp/savehub.restore.dump

   # 3) 移除容器內暫存檔
   docker compose -f deploy/compose.yaml exec -u root postgres rm -f /tmp/savehub.restore.dump
   ```

   注意：
   - `docker compose exec` 在沒有 `-it`／不加 `-T` 時預設會配置 TTY；上面 `exec` 未使用 stdin 導向（因為 dump 是先用 `cp` 放進去的一般檔案），在終端機互動執行不會有 stdin 問題。若要寫成非互動腳本，請在 `exec` 加上 `-T`。
   - `pg_restore` 若失敗：因為 `--single-transaction`，本次還原全部 rollback，不會留下半套資料表。請停止後續步驟，檢查是不是選到不完整的舊備份（或目標 DB 非空、版本不符），換新的乾淨 volume 後重新執行步驟 4–5。

6. **以一次性容器先 migrate、再跑 `verify --checksum`**

   先確認 `.env` 的 `SAVEHUB_API_IMAGE` 是你準備用來啟動服務的版本（正常還原時應與備份當時的版本相同，或你已決定要升級到的目標版本；**不要隨意用比預計運行版本更新的 image**，因為下一步 `verify` 也會先 migrate）：

   ```bash
   # 1) 明確先跑 migration，確保 schema 對這個版本就緒（若與備份版本相同，不會產生新變更）
   docker compose -f deploy/compose.yaml run --rm savehub-api savehub-api migrate

   # 2) 完整 checksum 驗證（會先執行一次 no-op Migrate 與 AttachStorage，再逐檔比對並更新 missing 旗標）
   docker compose -f deploy/compose.yaml run --rm savehub-api savehub-api verify --checksum
   ```

   判讀結果：
   - 預期輸出類似 `已檢查 N 個 blob，0 個有問題`，且指令 exit code 為 `0`（可用 shell 的 `$?` 查看上一次指令狀態，例如 `echo $?` 應為 `0`）。
   - 若提示 `.savehub-storage` 或儲存區標記錯誤（`blob directory is not the expected storage` 類似訊息）：代表還原的 blob 目錄與 DB 的 `storage_id` 不符，或掛到了錯誤目錄／volume、漏還原了 `.savehub-storage` 隱藏檔。此時**不要**直接跳過檢查開機，先修正步驟 3 的掛載與標記檔。
   - 若 `N 個有問題` 且 > 0（指令 exit code 非零）：表示 DB 記錄的某些 blob 在磁碟上遺失、大小不符或 SHA-256 不符。`verify` 已將這些 blob 標記為 `missing`。處理順序：先確認 blob 複製與擁有者／讀取權限（`PUID` 讀不到的檔案也會被視為有問題）→ 再考慮換另一份較早或另一個儲存媒介的備份重跑 → 或從其他可驗證的副本補齊後再執行 `verify --checksum` 確認歸零。驗證完成前不要開放同步。

   確認沒有缺檔後，讓 API 與所有用戶端保持停止，在對外開放前執行一次以下指令。

   ```bash
   docker compose -f deploy/compose.yaml run --rm savehub-api savehub-api finish-restore
   ```

   確認指令成功並記下新世代識別碼。這會重新起算清理寬限期，讓管理員有時間救回接近逾期的資料。逐台比對並確認保留的版本後才恢復自動同步。回退到不支援換發的舊版時，保持手動比對。另須重做備份後的密碼變更與裝置撤銷，詳見[還原操作指南](../../docs/nas-operator-guide.md#還原)。

7. **啟動 API 與 Caddy，並從 client 驗證**

   ```bash
   docker compose -f deploy/compose.yaml up -d          # Tunnel 環境加 --profile tunnel（或已設 COMPOSE_PROFILES=tunnel）
   docker compose -f deploy/compose.yaml ps
   ```

   檢查 readiness（會檢查 DB 連線、blob 標記與 blob 目錄可寫入）：

   ```bash
   # 正式網域可達時：
   curl -fsS https://<網域>/api/v1/health/ready

   # 本機直接測 Caddy（以 CADDY_SITE_ADDRESS 為網域時，帶上 Host 標頭）：
   curl -fsS -H 'Host: <網域>' http://127.0.0.1:<HTTP_PORT>/api/v1/health/ready
   ```

   最後用 Windows（或 Android）client 做端到端確認：
   - 用原本帳號登入（帳號與密碼 hash 都在 dump 裡，**不需要**重新 `user create`；若忘記密碼才用 `user reset-password`）。
   - 檢查遊戲列表與 snapshot 歷史是否完整，實際下載一個 snapshot 還原到測試目錄確認內容正確。
   - 演練環境驗證完畢後，如需移除演練用的具名 volumes，用 `docker volume ls` 確認完整名稱後逐一 `docker volume rm <明確的演練volume名稱>`，切勿使用 `docker compose down -v` 誤刪其他共用 volume。
