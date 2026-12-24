#!/usr/bin/env bash
# 備份資料庫與 blob 到指定目錄，不需停機。用法：sudo deploy/backup.sh <目的地>
# 需要 root 才能讀取 blob 目錄並保留擁有者。
# 先 dump 再複製：dump 引用的 blob 至少還會保留 PURGE_GRACE_DAYS，複製須在這之前完成。
set -euo pipefail
dest=$(mkdir -p "${1:?用法：backup.sh <目的地>}" && cd "$1" && pwd)
cd "$(dirname "$0")"

docker compose exec -T postgres pg_dump -U savehub -Fc savehub >"$dest/savehub.dump.tmp"
mv "$dest/savehub.dump.tmp" "$dest/savehub.dump"

# 不使用 --delete：保留舊 blob 不影響還原
api=$(docker compose ps -q savehub-api)
src=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/data/blobs"}}{{.Source}}{{end}}{{end}}' "$api")
rsync -a --exclude=/.tmp "$src/" "$dest/blobs/"
cp .env "$dest/env"
chmod 600 "$dest/env" "$dest/savehub.dump"
echo "備份完成：$dest"
