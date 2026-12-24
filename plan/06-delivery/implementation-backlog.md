# 實作 Backlog

## Milestone 0：通訊架構

- OpenAPI 初稿。
- auth / refresh token flow。
- sync target schema。
- snapshot schema。
- blob 串流上傳 / 下載。
- conflict response。
- retention API。

## Milestone 1：Docker Server 基礎

- Go server skeleton。
- PostgreSQL migration。
- blob 目錄掛載。
- Caddy compose。
- health / ready endpoints。

## Milestone 2：Auth / Device

- register。
- login。
- refresh token rotation。
- device list。
- device revoke。

## Milestone 3：Game / Sync Target

- game CRUD。
- sync target CRUD。
- include / exclude patterns。
- retention settings。

## Milestone 4：Snapshot / Blob

- create snapshot。
- blob 串流上傳（驗 SHA-256、原子改名）。
- blob 下載（Range）。
- complete snapshot。
- latest snapshot。
- conflict detection（complete transaction 內）。
- snapshot pin。

## Milestone 5：Windows Core

- scanner。
- manifest builder。
- SHA-256。
- sync planner。
- conflict 判斷。
- backup / restore。

## Milestone 6：Windows GUI

- login UI。
- game list。
- sync target picker。
- auto sync settings。
- local sqlite / job queue。
- history。
- conflict resolver。

## Milestone 7：Android MVP

- login。
- Kotlin 實作相同 API / manifest / sync 規則。
- SAF root picker。
- target picker。
- manual upload / download。
- Room jobs。
- conflict UI。
