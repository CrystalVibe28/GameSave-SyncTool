# 實作 Backlog

## Milestone 0：通訊架構

- OpenAPI 初稿。
- auth / refresh token flow。
- sync target schema。
- snapshot schema。
- blob presigned URL flow。
- conflict response。
- retention API。

## Milestone 1：Docker Server 基礎

- Go server skeleton。
- PostgreSQL migration。
- MinIO client。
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
- presigned upload URL。
- blob complete。
- complete snapshot。
- latest snapshot。
- conflict detection。

## Milestone 5：Windows Core

- scanner。
- manifest builder。
- BLAKE3。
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
