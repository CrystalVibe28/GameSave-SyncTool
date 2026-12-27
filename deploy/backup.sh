#!/usr/bin/env bash
# 線上備份資料庫、blob 與環境設定。用法：sudo deploy/backup.sh <目的地>
# 產出：<目的地>/{savehub.dump,blobs/,env}（還原時 env 須複製回 deploy/.env）。
# 需要 root、rsync 與支援 mv -T、sync -f、stat -c 的工具（GNU coreutils）；相對路徑的目的地以呼叫者所在目錄為準。
# 建議每次指定新的日期目錄作為目的地以保留多代備份；同一目的地重複執行時，只有新備份完整且落盤後才會取代舊備份。
# 一致性說明：pg_dump 本身是單一交易快照，blob 在之後才複製，並非同一瞬間的原子快照。
# dump 引用的 blob 只有被取消引用且超過 PURGE_GRACE_DAYS 後才會被清理；複製須遠快於這段寬限期。
# 任何置換前失敗都不會改動目的地既有備份；置換中失敗會嘗試回滾，回滾若失敗則保留暫存區（含舊項目）與鎖，絕不刪除最後一份舊備份。
# 暫存區的 .swapping 標記：存在＝置換未定案，old/ 仍完整；不存在＝目的地的內容才是好的，old/ 可能已刪到一半，不可搬回。
# 因此標記的移除必須先落盤，才可刪除暫存區。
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
for cmd in rsync sync stat; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "找不到指令：$cmd，請先安裝 rsync 與 GNU coreutils。" >&2
    exit 1
  fi
done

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

# 防止並行或重複執行寫入同一目的地
lock_dir="$dest/.backup.lock"
if ! mkdir "$lock_dir" 2>/dev/null; then
  echo "已有備份正在寫入 $dest（或留有鎖目錄）。" >&2
  echo "若為斷電／強制終止後的殘留，請先檢查 $dest/.staging.*/.swapping 標記：標記存在才可把 old/ 的上一代備份搬回；標記不存在時 old/ 可能已不完整，不可搬回。步驟見 plan/05-production/deployment.md 的「斷電／強制終止後的救援步驟」，完成前切勿刪除 .staging.* 或鎖！" >&2
  exit 1
fi

stage=""
rollback_incomplete=0
cleanup() {
  local rc=$?
  # 回滾進行中忽略後續訊號，避免第二次 Ctrl-C 或 TERM 中斷回滾；回滾失敗時保留舊備份所在的 stage
  trap - EXIT
  trap '' INT TERM HUP
  set +eu

  if [[ -n "$stage" && "$stage" == "$dest"/.staging.* && -d "$stage" ]]; then
    if [[ -f "$stage/.swapping" ]]; then
      # 若新項目已移入目的地（暫存區中已消失），先用 mv -T 把它移回暫存區空位；
      # 確認目的地該項目已騰空後，才用 mv -T 把舊項目從 old/ 移回，避免巢狀移動或覆寫不乾淨。
      for name in savehub.dump blobs env; do
        if [[ ! -e "$stage/$name" && -e "$dest/$name" ]]; then
          if ! mv -T -- "$dest/$name" "$stage/$name"; then
            rollback_incomplete=1
            echo "回滾失敗：無法將 $dest/$name 移回暫存區，該項舊檔仍保留在 $stage/old/。" >&2
            continue
          fi
        fi
        if [[ -e "$stage/old/$name" ]]; then
          if ! mv -T -- "$stage/old/$name" "$dest/$name"; then
            rollback_incomplete=1
            echo "回滾失敗：無法將舊項目 $stage/old/$name 移回 $dest/$name。" >&2
          fi
        fi
      done
    fi

    # rmdir 只會移除空目錄：old/ 還有東西就代表有舊項目沒移回，不可清理
    if [[ "$rollback_incomplete" -eq 0 && -d "$stage/old" ]] && ! rmdir -- "$stage/old"; then
      rollback_incomplete=1
    fi
    # 回滾結果落盤後才撤標記，撤標記也落盤後才刪暫存區；否則斷電後會把已還原的舊備份誤判成新檔
    if [[ "$rollback_incomplete" -eq 0 && -f "$stage/.swapping" ]] \
      && ! { sync -f "$dest" && rm -f -- "$stage/.swapping" && sync -f "$dest"; }; then
      rollback_incomplete=1
    fi

    if [[ "$rollback_incomplete" -ne 0 ]]; then
      if [[ "$rc" -eq 0 ]]; then
        rc=1
      fi
      echo "======================================================================" >&2
      echo "嚴重錯誤：回滾未完全成功。為保護最後一份舊備份，已保留暫存區與鎖目錄，不執行刪除。" >&2
      echo "請勿刪除暫存區或鎖，手動救援完成前也不要重跑備份：" >&2
      echo "  剩餘舊項目位置：$stage/old/" >&2
      echo "  暫存區路徑：$stage" >&2
      echo "  備份目的地：$dest" >&2
      echo "  鎖目錄路徑：$lock_dir" >&2
      echo "請依 plan/05-production/deployment.md 的「斷電／強制終止後的救援步驟」，先看 $stage/.swapping 是否存在再決定能否搬回 old/。" >&2
      echo "======================================================================" >&2
      exit "$rc"
    fi

    rm -rf -- "$stage"
  fi
  rmdir -- "$lock_dir" 2>/dev/null || true
  if [[ "$rc" -eq 0 ]]; then
    rc=1
  fi
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# 檢查 blob 來源：容器唯一、掛載存在且非空，避免空來源變成複製根目錄 "/"
api_ids=$(docker compose ps -q savehub-api)
if [[ -z "$api_ids" || $(wc -l <<<"$api_ids") -ne 1 ]]; then
  echo "savehub-api 執行中的容器數量不是 1，請確認服務已啟動且未有多個副本。" >&2
  exit 1
fi
# docker inspect -f 會在每個物件結果後自動加一個換行；模板內不要再輸出換行，以免多出空白行元素
mount_info=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/data/blobs"}}{{.Type}}|{{.Source}}{{end}}{{end}}' "$api_ids")
if [[ -z "$mount_info" || "$mount_info" == *$'\n'* || "$mount_info" != *"|"* ]]; then
  echo "savehub-api 的 /data/blobs 掛載不存在或數量異常，中止。" >&2
  exit 1
fi
mount_type=${mount_info%%|*}
raw_src=${mount_info#*|}
if [[ -z "$mount_type" || -z "$raw_src" || "$raw_src" == "/" || ! -d "$raw_src" ]]; then
  echo "blob 來源目錄不存在或不合法（${raw_src:-空}）；若使用 NAS 目錄，請確認 NAS 已掛載。" >&2
  exit 1
fi
src=$(cd -- "$raw_src" && pwd -P)
src_dev=$(stat -c %d "$src")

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
if [[ "$mount_type" == "bind" && "$src_dev" == $(stat -c %d /) ]]; then
  echo "警告：blob bind mount（$src）與系統根目錄在同一檔案系統，請確認這不是 NAS 未掛載時建立的本地目錄。" >&2
fi

# 全部先寫進暫存區；此階段任何失敗都不會改動目的地現有備份
stage=$(mktemp -d "$dest/.staging.XXXXXX")
chmod 700 "$stage"
mkdir -m 700 "$stage/blobs" "$stage/old"

docker compose exec -T postgres pg_dump -U savehub -Fc savehub >"$stage/savehub.dump.tmp"
mv -- "$stage/savehub.dump.tmp" "$stage/savehub.dump"
chmod 600 "$stage/savehub.dump"

# 複製到全新的暫存 blobs；來源檔案若在複製中消失或讀取錯誤，rsync 回傳非零即中止，不碰舊備份
rsync -a --exclude=/.tmp --exclude=/.ready-* "$src/" "$stage/blobs/"

# 關閉「標記檢查後 NAS 在 pg_dump 期間卸載」的空窗：複製後同時核對來源與暫存區的標記與檔案系統裝置
if [[ $(stat -c %d "$src") != "$src_dev" ]]; then
  echo "複製期間 blob 來源的檔案系統裝置改變（疑似 NAS 卸載／重新掛載），中止置換。" >&2
  exit 1
fi
if [[ ! -s "$src/.savehub-storage" ]]; then
  echo "複製後來源的 .savehub-storage 已不存在，疑似 NAS 卸載或儲存異常，中止置換。" >&2
  exit 1
fi
if [[ ! -s "$stage/blobs/.savehub-storage" ]]; then
  echo "暫存 blobs 缺少 .savehub-storage 標記，複製來源不是預期的儲存區，中止置換。" >&2
  exit 1
fi
staged_storage_id=$(tr -d '[:space:]' < "$stage/blobs/.savehub-storage")
if [[ "$staged_storage_id" != "$disk_storage_id" || ( -n "$db_storage_id" && "$staged_storage_id" != "$db_storage_id" ) ]]; then
  echo "暫存 blobs 的 storage_id 與資料庫／來源標記不符，中止置換。" >&2
  exit 1
fi

cp -- .env "$stage/env"
chmod 600 "$stage/env"

# 置換前先把暫存新檔的資料與中繼資料落盤，避免斷電時目錄已換、新檔內容未寫入
if ! { sync -f "$stage" && touch "$stage/.swapping" && sync -f "$stage"; }; then
  echo "置換前 sync 落盤失敗，中止置換以保留舊備份。" >&2
  exit 1
fi

# 同一檔案系統 rename 置換（-T 確保目的地不被當成目錄巢狀移入）；舊項目先保留到落盤確認後才刪除
for name in savehub.dump blobs env; do
  if [[ -e "$dest/$name" ]]; then
    mv -T -- "$dest/$name" "$stage/old/$name"
  fi
done
for name in savehub.dump blobs env; do
  mv -T -- "$stage/$name" "$dest/$name"
done

# 確認目錄重新命名的結果也已落盤（若失敗會觸發 cleanup 回滾）
if ! sync -f "$dest"; then
  echo "置換後 sync 落盤失敗，嘗試回滾至舊備份。" >&2
  exit 1
fi

# 新備份已落盤，從這裡起不再回滾；標記的移除落盤後才刪舊備份，斷電時才不會把刪到一半的 old/ 當成好副本
trap '' INT TERM HUP
trap - EXIT
if ! { rm -f -- "$stage/.swapping" && sync -f "$dest"; }; then
  echo "新備份已在 $dest，但無法確認置換狀態已落盤；保留暫存區與鎖，不刪除舊備份：$stage" >&2
  echo "請依 plan/05-production/deployment.md 的「斷電／強制終止後的救援步驟」處理。" >&2
  exit 1
fi
rm -rf -- "$stage" || echo "警告：備份已完成，但暫存目錄清理未完全成功；其中的 old/ 已不完整，不可搬回，確認無備份執行後可移除：$stage" >&2
rmdir -- "$lock_dir" 2>/dev/null || true
echo "備份完成：$dest"
