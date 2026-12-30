#!/usr/bin/env bash
# Windows 建置不接觸私鑰。只有受限的發行環境能簽署這個版本的安裝檔。
set -euo pipefail
: "${TAURI_SIGNING_PRIVATE_KEY:?}" "${SAVEHUB_UPDATER_PUBKEY:?}"
version=$(cat VERSION)
exe="nsis/SaveHub_${version}_x64-setup.exe"
test -s "$exe"
client-desktop/node_modules/.bin/tauri signer sign --app-version "$version" "$exe" >/dev/null
unset TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD
minisign -V -m "$exe" -p <(printf %s "$SAVEHUB_UPDATER_PUBKEY" | base64 -d) -x <(base64 -d "$exe.sig")
base64 -d "$exe.sig" | grep '^trusted comment: ' | tr '\t' '\n' | grep -Fx "version:$version"
export SAVEHUB_UPDATER_DOWNLOAD_BASE_URL="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/releases/download/v$version"
node .forgejo/scripts/windows-updater.mjs write-manifest nsis dist
