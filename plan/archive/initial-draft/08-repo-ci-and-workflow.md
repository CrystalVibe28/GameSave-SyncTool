# 08. Repo, CI And Workflow

## Git 倉庫策略

採用 Monorepo。

不採用：

- Submodule。
- Polyrepo。
- Git Flow。

原因：

- Server、client、API、sync model 早期會一起變。
- API 修改與 client 修改可在同一個 PR / commit 中完成。
- shared core、OpenAPI、fixtures、docs 集中管理。
- 不需要處理多 repo 版本相容與 submodule pointer。

## 初始目錄

```text
savehub/
  plan/
  api/
  server/
  crates/
    savehub-core/
    savehub-types/
    savehub-client/
  client-cli/
  client-desktop/
  client-android/
  deploy/
  docs/
  scripts/
  .github/
```

第一批只建立實際需要的目錄：

```text
api/
server/
crates/savehub-core/
client-cli/
deploy/compose/
```

其他等開始開發對應平台時再加。

## API 契約

MVP 跑通後建立：

```text
api/openapi.yaml
api/examples/
```

OpenAPI 是跨語言共同契約，不把 Go struct 或 Rust type 當唯一真相。

## 版本管理

早期使用單一版本：

```text
v0.1.0
v0.2.0
v0.3.0
```

不要一開始拆：

```text
server v0.x
desktop v0.x
android v0.x
core v0.x
```

等協議穩定或團隊變大再拆分版本週期。

## 分支策略

個人或小團隊：

```text
main
feature/*
fix/*
```

`main` 必須保持可 build、可跑基本測試。不要引入複雜 Git Flow。

## Commit 規範

使用 Conventional Commits，commit message 使用英文。

範例：

```text
feat(server): add snapshot creation API
feat(core): implement BLAKE3 manifest builder
fix(android): persist SAF folder permission
docs: add sync model plan
chore(deploy): add postgres compose file
```

常用 prefix：

```text
feat
fix
docs
refactor
test
chore
ci
```

## CI 策略

CI 分工作流，使用 path filter：

```text
server.yml    -> server/**
rust.yml      -> crates/**, client-cli/**, client-desktop/src-tauri/**
desktop.yml   -> client-desktop/**
android.yml   -> client-android/**
docs.yml      -> docs/**, plan/**
```

不要每次改文件就 build Android。

## 測試資料

可以 commit 小型假資料：

```text
tests/fixtures/
  rpgmaker-mv-small/
    www/data/System.json
    www/save/file1.rpgsave
    www/save/global.rpgsave

  rpgmaker-vxace-small/
    Game.ini
    Save01.rvdata2
```

不要 commit 真實遊戲本體或大型存檔。

前期避免 Git LFS；真的需要大型 fixtures 時再導入。

## .gitignore 要點

必須忽略：

```text
target/
node_modules/
dist/
build/
.gradle/
.idea/
.vscode/
.env
*.db
*.sqlite
*.log
.DS_Store
```

保留：

```text
.env.example
server/.env.example
deploy/compose/.env.example
```

## 何時才拆 repo

只有在以下情況才考慮：

- `savehub-core` 成熟且要獨立開源。
- Android / Desktop 有完全不同團隊維護。
- CI 時間長到嚴重影響開發。
- 權限需要分開。
- 某模組有獨立 release cycle。
- 外部專案需要依賴 protocol / SDK。

現在不需要。
