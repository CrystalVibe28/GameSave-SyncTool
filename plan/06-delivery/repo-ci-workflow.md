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

`.forgejo/workflows/ci.yml` 分 `api`、`server`、`rust` 三個 job，`desktop.yml` 檢查桌面端。Forgejo 尚無 runner，暫時只能手動觸發。

Android 開始實作時再拆出獨立 workflow，並使用 path filter 避免改文件也觸發建置。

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
v0.1.0
v0.2.0
```

不分 server / client 各自版本，等 API 穩定後再拆。
