#!/usr/bin/env bash
# 依 Conventional Commits 標題產生 HEAD 相對於前一個 v* tag 的發行說明；沒有前一個 tag 時涵蓋全部歷史
set -euo pipefail

prev="$(git describe --tags --match 'v*' --abbrev=0 HEAD^ 2>/dev/null || true)"
subjects="$(git log --no-merges --format=%s "${prev:+$prev..}HEAD")"

section() { # 標題 類型
  local items
  items="$(sed -nE "s/^$2(\(([^)]*)\))?!?: (.*)/- **\2** \3/p" <<<"$subjects" | sed 's/^- \*\*\*\* /- /; s/</\&lt;/g')"
  [ -n "$items" ] || return 0
  printf '\n<details open>\n<summary><b>%s（%d）</b></summary>\n\n%s\n\n</details>\n' "$1" "$(wc -l <<<"$items")" "$items"
}

cat <<'EOF'
## 下載

| 檔案 | 平台 |
| --- | --- |
| `SaveHub_*_x64-setup.exe` | Windows x64 安裝檔（未做程式碼簽章，SmartScreen 可能警告） |
| `savehub-android-debug.apk` | Android 8.0 以上（debug 簽章；簽章與版本相容時可直接覆蓋升級，不相容時請先將重要資料與備份另存至 App 私有目錄外再考慮卸載；卸載可能永久遺失 App 私有資料、設定與 SAF 授權） |
| `savehub-cli-linux-amd64.tar.gz` | Linux x86_64 的 `savehub`、`savehubd` 與 systemd user unit |
| `savehub-api-linux-amd64` | Linux x86_64 server 執行檔；一般部署請用 Docker Compose |

## 變更
EOF
section 新功能 feat
section 修正 fix
section 效能 perf
[ -z "$prev" ] || printf '\n**完整變更**：%s/%s/compare/%s...%s\n' \
  "${GITHUB_SERVER_URL:-https://github.com}" "${GITHUB_REPOSITORY:-}" "$prev" "${GITHUB_REF_NAME:-HEAD}"
