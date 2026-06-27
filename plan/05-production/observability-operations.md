# 觀測性與營運

## Logs

JSON structured logs：

```text
timestamp
level
request_id
user_id
device_id
route
status
duration_ms
error_code
```

不記錄：

- access token。
- refresh token。
- password。
- 使用者完整本機絕對路徑。

## Metrics

Production 指標：

```text
api_request_total
api_error_total
blob_upload_bytes_total
blob_download_bytes_total
snapshot_created_total
snapshot_conflict_total
sync_job_failed_total
storage_used_bytes
db_query_duration_ms
```

## Health Checks

```http
GET /healthz
GET /readyz
```

`readyz` 要檢查：

- DB。
- BlobStorage。

## Cleanup Workers

- pending snapshot timeout cleanup。
- failed upload cleanup。
- retention worker。
- soft-deleted snapshot purge。

## Audit Log

記錄：

- login。
- device register / revoke。
- snapshot create / delete。
- conflict resolve。
- quota exceeded。

## Client Diagnostics

Client 可匯出診斷包：

- app version。
- platform。
- last sync jobs。
- error codes。
- 不包含 token 與真實存檔內容。
