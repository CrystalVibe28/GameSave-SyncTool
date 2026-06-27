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
main
feature/*
fix/*
```

不使用完整 Git Flow。

## Commit

使用 Conventional Commits，英文：

```text
feat(server): add snapshot API
feat(cli): implement manifest upload
fix(core): reject parent directory paths
docs(plan): split production architecture
chore(deploy): add postgres compose service
```

## CI

分工作流：

```text
server.yml
rust.yml
desktop.yml
android.yml
docs.yml
```

使用 path filter，避免改文件 build Android。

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
