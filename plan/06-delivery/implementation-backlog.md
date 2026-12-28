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
- 儲存區 ID 與掛載檢查。
- 備份腳本與 `verify`。

## Milestone 2：Auth / Device

- 本機指令建立帳號、重設密碼。
- register（預設關閉）。
- login、修改密碼。
- refresh token rotation。
- device list。
- device revoke。

## Milestone 3：Game / Sync Target

- game CRUD。
- sync target CRUD 與裝置綁定。
- include / exclude patterns。
- retention settings。

## Milestone 4：Snapshot / Blob

- create snapshot。
- blob 分段上傳（驗 SHA-256、原子改名）。
- blob 下載（Range）。
- complete snapshot。
- latest snapshot。
- conflict detection（complete transaction 內）。
- conflict resolve、publish。
- snapshot pin。
- retention 與 cleanup worker。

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
- local sqlite（保存綁定、base、未確認請求與還原 journal，不另建獨立 job 佇列表）。
- history。
- conflict resolver。

## Milestone 7：Android MVP

- login。
- Kotlin 實作相同 API / manifest / sync 規則。
- SAF root picker。
- Winlator / mtool 選路引導。
- target picker。
- manual upload / download。
- Room 本機狀態與中斷還原 journal（`UploadState`／`RestoreJob`，不另建獨立 job 佇列表）。
- conflict UI。
