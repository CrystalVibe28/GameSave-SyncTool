#!/usr/bin/env bash
# 線上備份資料庫、blob 與環境設定。用法：sudo deploy/backup.sh <目的地>
# 產出：<目的地>/{savehub.dump,blobs/,env}（還原時 env 須複製回 deploy/.env）。
# 需要 root 與 rsync；相對路徑的目的地以呼叫者所在目錄為準，與原用法相同。
# 一致性說明：pg_dump 本身是單一交易快照，blob 在之後才複製，並非同一瞬間的原子快照。
# dump 引用的 blob 只有被取消引用且超過 PURGE_GRACE_DAYS 後才會被清理；複製須遠快於這段寬限期。
# 所有項目先寫入目的地同檔案系統的暫存目錄，全部成功後才置換舊項目；失敗時保留上一份完整備份。
set -euo pipefail
umask 077

if [[ $# -lt 1 || -z "${1:-}" ]]; then
  echo "用法：sudo deploy/backup.sh <目的地>" >&2
  exit 1
fi
if [[ ${EUID:-$(id -u)} -ne 0 ]]; then
  echo "請以 root（sudo）執行，才能讀取 blob 並保留擁有者。" >&2
  exit 1
fi
if ! command -v rsync >/dev/null 2>&1; then
  echo "找不到 rsync，請先安裝 rsync。" >&2
  exit 1
fi

dest=$(mkdir -p -- "$1" && cd -- "$1" && pwd -P)
if [[ "$dest" == "/" ]]; then
  echo "目的地不可為根目錄 /。" >&2
  exit 1
fi

compose_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
cd "$compose_dir"
if [[ ! -f .env ]]; then
  echo "找不到 $compose_dir/.env，請先建立環境檔。" >&2
  exit 1
fi

# 防止並行或重複執行寫入同一目的地；異常斷電留下的空鎖目錄須人工確認後移除
lock_dir="$dest/.backup.lock"
if ! mkdir "$lock_dir" 2>/dev/null; then
  echo "已有備份正在寫入 $dest（或留有鎖目錄）。請確認無備份執行中；若為異常中斷殘留，再移除 $lock_dir。" >&2
  exit 1
fi

stage=""
cleanup() {
  local rc=$?
  trap - EXIT INT TERM
  set +eu
  if [[ -n "$stage" && "$stage" == "$dest"/.staging.* && -d "$stage" ]]; then
    # 只有開始置換（.swapping 存在）才需要把舊項目還原回目的地
    if [[ -f "$stage/.swapping" ]]; then
      for name in savehub.dump blobs env; do
        # 暫存區中的新項目已被移走，代表目的地目前是新版本，先移除再還原舊版
        if [[ ! -e "$stage/$name" && -e "$dest/$name" ]]; then
          rm -rf -- "$dest/$name"
        fi
        if [[ -e "$stage/old/$name" ]]; then
          mv -- "$stage/old/$name" "$dest/$name"
        fi
      done
    fi
    rm -rf -- "$stage"
  fi
  rmdir -- "$lock_dir" 2>/dev/null || true
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# 檢查 blob 來源：容器唯一、掛載存在且非空，避免空來源變成複製根目錄 "/"
api_ids=$(docker compose ps -q savehub-api)
if [[ -z "$api_ids" || $(wc -l <<<"$api_ids") -ne 1 ]]; then
  echo "savehub-api 執行中的容器數量不是 1，請確認服務已啟動且未有多個副本。" >&2
  exit 1
fi
mapfile -t mounts < <(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/data/blobs"}}{{.Type}}|{{.Source}}{{"\n"}}{{end}}{{end}}' "$api_ids")
if [[ ${#mounts[@]} -ne 1 ]]; then
  echo "savehub-api 缺少 /data/blobs 掛載或掛載數量異常，中止。" >&2
  exit 1
fi
if [[ "${mounts[0]}" != *"|"* ]]; then
  echo "無法解析 /data/blobs 掛載資訊，中止。" >&2
  exit 1
fi
mount_type=${mounts[0]%%|*}
raw_src=${mounts[0]#*|}
if [[ -z "$raw_src" || "$raw_src" == "/" || ! -d "$raw_src" ]]; then
  echo "blob 來源目錄不存在或不合法（${raw_src:-空}）；若使用 NAS 目錄，請確認 NAS 已掛載。" >&2
  exit 1
fi
src=$(cd -- "$raw_src" && pwd -P)

case "$dest" in
  "$src" | "$src/"*)
    echo "備份目的地不可等於或位於 blob 來源目錄內：$dest" >&2
    exit 1 ;;
esac
case "$src" in
  "$dest/"*)
    echo "blob 來源目錄不可位於備份目的地內：$src" >&2
    exit 1 ;;
esac

# 標記與 DB 的 storage_id 相符才代表掛到正確的儲存區（例如 NAS 未掛載時的本地空目錄不會通過）
if [[ ! -s "$src/.savehub-storage" ]]; then
  echo "$src 沒有有效的 .savehub-storage 標記，疑似 NAS 未掛載或掛載錯誤，中止。" >&2
  exit 1
fi
db_storage_id=$(docker compose exec -T postgres psql -U savehub -d savehub -Atc 'SELECT storage_id FROM instance LIMIT 1' | tr -d '[:space:]')
disk_storage_id=$(tr -d '[:space:]' < "$src/.savehub-storage")
if [[ -z "$disk_storage_id" || ( -n "$db_storage_id" && "$db_storage_id" != "$disk_storage_id" ) ]]; then
  echo "blob 標記與資料庫 storage_id 不符，疑似掛載到錯誤的儲存區，中止。" >&2
  exit 1
fi
if [[ "$mount_type" == "bind" && $(stat -c %d "$src") == $(stat -c %d /) ]]; then
  echo "警告：blob bind mount（$src）與系統根目錄在同一檔案系統，請確認這不是 NAS 未掛載時建立的本地目錄。" >&2
fi

# 全部先寫進暫存區；此階段任何失敗都不會改動目的地現有備份
stage=$(mktemp -d "$dest/.staging.XXXXXX")
chmod 700 "$stage"
mkdir -m 700 "$stage/blobs" "$stage/old"

docker compose exec -T postgres pg_dump -U savehub -Fc savehub >"$stage/savehub.dump.tmp"
mv -- "$stage/savehub.dump.tmp" "$stage/savehub.dump"
chmod 600 "$stage/savehub.dump"

# 複製到全新的暫存 blobs（含 .savehub-storage，排除上傳暫存區）；來源檔案若在複製中消失，
# rsync 會回傳非零並觸發中止，不會拿半套 blob 搭配新 dump 覆蓋舊備份。
rsync -a --exclude=/.tmp --exclude=/.ready-* "$src/" "$stage/blobs/"

cp -- .env "$stage/env"
chmod 600 "$stage/env"

# 同一檔案系統 rename 置換；舊項目先保留在暫存區，全部置換成功後才刪除
touch "$stage/.swapping"
for name in savehub.dump blobs env; do
  if [[ -e "$dest/$name" ]]; then
    mv -- "$dest/$name" "$stage/old/$name"
  fi
done
for name in savehub.dump blobs env; do
  mv -- "$stage/$name" "$dest/$name"
done

trap - EXIT INT TERM
rm -rf -- "$stage" || true
rmdir -- "$lock_dir" 2>/dev/null || true
echo "備份完成：$dest"
