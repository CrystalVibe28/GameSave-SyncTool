#!/usr/bin/env bash
# backup.sh 置換與回滾的回歸測試；只在暫存目錄操作，docker、rm、sync 以替身取代。用法：sudo deploy/backup_test.sh
set -euo pipefail

if [[ $EUID -ne 0 ]]; then
  echo "請以 root（sudo）執行，backup.sh 需要 root。" >&2
  exit 1
fi

root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -p "$root/deploy" "$root/bin" "$root/src/aa"
cp "$(dirname -- "${BASH_SOURCE[0]}")/backup.sh" "$root/deploy/"
echo test >"$root/deploy/.env"
echo sid >"$root/src/.savehub-storage"
echo new >"$root/src/aa/blob"

cat >"$root/bin/docker" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  "compose ps"*) echo cid ;;
  inspect*) echo "bind|$SRC" ;;
  *psql*) echo sid ;;
  *pg_dump*) echo new ;;
  *) exit 1 ;;
esac
STUB
# 第 FAIL_SYNC 次之後的 sync 都失敗，模擬 NAS 落盤錯誤
cat >"$root/bin/sync" <<'STUB'
#!/usr/bin/env bash
n=$(($(cat "$STATE/syncs" 2>/dev/null || echo 0) + 1))
echo "$n" >"$STATE/syncs"
[[ "$n" -lt "${FAIL_SYNC:-99}" ]] || exit 1
echo "sync marker=$(find "$DEST" -maxdepth 2 -name .swapping | wc -l)" >>"$STATE/log"
STUB
cat >"$root/bin/rm" <<'STUB'
#!/usr/bin/env bash
echo "rm $1" >>"$STATE/log"
exec /bin/rm "$@"
STUB
chmod +x "$root"/bin/*

fail() { echo "失敗：$case_name：$*" >&2; exit 1; }

# run <名稱> <從第幾次 sync 開始失敗> <預期 exit code>；目的地預先放好上一代備份
run() {
  case_name=$1
  export STATE="$root/$1.state" DEST="$root/$1.dest" SRC="$root/src" FAIL_SYNC=$2
  mkdir -p "$STATE" "$DEST/blobs/aa"
  echo old | tee "$DEST/savehub.dump" "$DEST/env" "$DEST/blobs/aa/blob" >/dev/null
  local rc=0
  PATH="$root/bin:$PATH" bash "$root/deploy/backup.sh" "$DEST" >"$STATE/out" 2>&1 || rc=$?
  [[ "$rc" -eq "$3" ]] || { cat "$STATE/out" >&2; fail "exit code $rc，預期 $3"; }
}
dest_is() { [[ $(cat "$DEST/savehub.dump") == "$1" && $(cat "$DEST/blobs/aa/blob") == "$1" ]] || fail "目的地不是 $1 這一代"; }
stage() { find "$DEST" -maxdepth 1 -name '.staging.*'; }

run success 99 0
dest_is new
[[ -z $(stage) && ! -e "$DEST/.backup.lock" ]] || fail "殘留暫存區或鎖"
# 刪除暫存區之前，最後一次落盤必須已看不到標記
[[ $(grep -B1 -- 'rm -rf' "$STATE/log" | head -n 1) == "sync marker=0" ]] || fail "標記移除未落盤就刪除舊備份"

# 前兩次 sync 在置換之前：第 1 次失敗時尚未建立標記，可直接清理
run before_swap 1 1
dest_is old
[[ -z $(stage) && ! -e "$DEST/.backup.lock" ]] || fail "殘留暫存區或鎖"

# 第 3 次是置換後落盤：回滾回上一代，但回滾結果同樣無法落盤，必須留存
run rollback 3 1
dest_is old
[[ -e "$(stage)/.swapping" && -d "$DEST/.backup.lock" ]] || fail "回滾未落盤卻清掉暫存區或鎖"

# 第 4 次是撤標記後落盤：新備份已定案，舊備份必須原封不動
run commit 4 1
dest_is new
[[ $(cat "$(stage)/old/blobs/aa/blob") == old && -d "$DEST/.backup.lock" ]] || fail "未確認落盤就刪除舊備份"

echo "backup.sh 測試通過"
