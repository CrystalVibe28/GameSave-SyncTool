# Repo、CI 與工作流程

## Repo

使用 Monorepo：

```text
savehub/
  api/
  server/
  crates/
  client-cli/
  client-desktop/
  client-android/
  deploy/
  docs/
  plan/
```

不使用 submodule。

## Branch

```text
master
<type>/<short-summary>
```

不使用完整 Git Flow。

## Commit

使用 Conventional Commits，說明文字使用繁體中文：

```text
feat(server): 新增 snapshot API
feat(cli): 實作 manifest 上傳
fix(core): 拒絕上層目錄路徑
docs(plan): 拆分生產架構文件
chore(deploy): 新增 postgres 服務
```

## CI

自動 CI 與發行使用 GitHub Actions（`.github/workflows/`），觸發時機見 [CI 維護](../../docs/ci.md)。

`.forgejo/workflows/` 目前有以下 workflow：

| 檔案 | 用途 |
| --- | --- |
| `ci.yml` | OpenAPI lint、Go server 與 Rust workspace 測試 |
| `e2e.yml` | 自備測試 server 的 Rust 同步 E2E |
| `desktop.yml` | 桌面端前端建置與測試 |
| `android.yml` | Android debug APK、JVM 單元測試與裝置測試 APK 組裝 |
| `cli.yml` | Linux CLI 測試與建置 |
| `image.yml` | server 映像建置檢查，不推送 |
| `compose.yml` | 以非敏感範本檢查 Compose 設定，不啟動服務 |
| `package.yml` | 各平台封裝，只留在站內 artifact |

Forgejo 尚無 runner，全部只能手動觸發，也**尚未在 runner 上跑過**，不能視為已驗證。path filter 等恢復自動觸發時再加。詳見 [CI 維護](../../docs/ci.md)。

## Fixtures

可 commit 小型 fake fixture：

```text
tests/fixtures/rpgmaker-mv-small/
tests/fixtures/rpgmaker-vxace-small/
```

不 commit 真實遊戲與大型存檔。

## Release

早期單一版本：

```text
v0.0.1
v0.0.2
v0.0.3
```

不分 server / client 各自版本，等 API 穩定後再拆。

推送 `v*` tag 後由 GitHub Actions 自動發布 Release。封裝方式與發行前檢查見[發行與封裝](../../docs/release.md)。
