#!/usr/bin/env bash
# 只在發行環境執行，Gradle 建置與測試不需要簽章金鑰。
set -euo pipefail
: "${ANDROID_KEYSTORE_BASE64:?}" "${ANDROID_KEYSTORE_PASSWORD:?}" "${ANDROID_KEY_ALIAS:?}" "${ANDROID_KEY_PASSWORD:?}"
expected=d70ff983bdd1deb0e1247b5ce2e5a96fdc6d54daac952654131e92e4ae50d807
tools="$ANDROID_HOME/build-tools/35.0.0"

umask 077
tmp="$(mktemp -d "${RUNNER_TEMP:-/tmp}/savehub-sign.XXXXXXXX")"
trap 'rm -rf "$tmp"' EXIT
printf '%s' "$ANDROID_KEYSTORE_BASE64" | base64 --decode > "$tmp/release.jks"
unset ANDROID_KEYSTORE_BASE64
"$tools/zipalign" -c -P 16 4 "$1"
"$tools/apksigner" sign --ks "$tmp/release.jks" --ks-key-alias "$ANDROID_KEY_ALIAS" \
  --ks-pass env:ANDROID_KEYSTORE_PASSWORD --key-pass env:ANDROID_KEY_PASSWORD \
  --out "$tmp/signed.apk" "$1"
unset ANDROID_KEYSTORE_PASSWORD ANDROID_KEY_PASSWORD

certs="$("$tools/apksigner" verify --print-certs "$tmp/signed.apk")"
digest="$(sed -nE 's/^Signer #[0-9]+ certificate SHA-256 digest: //p' <<< "$certs")"
if [[ "$digest" != "$expected" ]]; then
  echo 'Android 發行憑證 SHA-256 指紋不符，停止發布。' >&2
  exit 1
fi
# 與應用程式內更新器的套件名稱及版本檢查一致。
version=$(cat VERSION)
code=$(sed -nE 's/^[[:space:]]*versionCode = ([0-9]+)$/\1/p' client-android/app/build.gradle.kts)
test -n "$code"
"$tools/aapt" dump badging "$tmp/signed.apk" |
  grep -F "package: name='io.savehub.android' versionCode='$code' versionName='$version'"
echo "Android 發行憑證 SHA-256: $digest"
mv "$tmp/signed.apk" savehub-android.apk
