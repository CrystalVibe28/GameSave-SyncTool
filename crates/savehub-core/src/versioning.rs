//! 版本管理（備註、遊戲封存）與安全匯出的共用 API。
//! 端點與欄位依據版本管理契約；舊版 server 缺少新欄位時以預設值解讀。

use serde_json::json;
use ureq::http::Method;

use crate::api::{Api, Game, Snapshot};
use crate::Result;

pub use crate::api::SnapshotSummary;

impl Game {
    /// `archivedAt` 不為 null 即為已封存（唯讀，停止自動清理）。
    pub fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }
}

impl Api {
    /// 設定或清空 snapshot 備註；傳入空字串即清空，server 會移除前後空白並回傳完整 snapshot。
    pub fn update_snapshot_note(&self, id: &str, note: &str) -> Result<Snapshot> {
        self.call(
            Method::PUT,
            &format!("/snapshots/{id}/note"),
            Some(json!({ "note": note })),
        )
    }

    /// 封存遊戲；可安全重送。封存期間可瀏覽、下載、匯出與調整綁定，但不可寫入存檔變更。
    pub fn archive_game(&self, id: &str) -> Result<Game> {
        self.call(Method::POST, &format!("/games/{id}/archive"), None)
    }

    /// 解除封存，恢復同步、變更與保留策略；可安全重送。
    pub fn unarchive_game(&self, id: &str) -> Result<Game> {
        self.call(Method::POST, &format!("/games/{id}/unarchive"), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::api::{Summary, TokenStore};
    use serde_json::Value;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::thread;

    struct TestTokens(Mutex<Option<String>>);

    impl TokenStore for TestTokens {
        fn load(&self) -> Option<String> {
            self.0.lock().unwrap().clone()
        }
        fn save(&self, token: Option<&str>) -> std::result::Result<(), String> {
            *self.0.lock().unwrap() = token.map(str::to_owned);
            Ok(())
        }
    }

    struct RecordedRequest {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl RecordedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    fn spawn_mock(responses: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<RecordedRequest>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut recorded = Vec::new();
            for reply in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let mut headers = Vec::new();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':') {
                        let key = k.trim().to_string();
                        let val = v.trim().to_string();
                        if key.eq_ignore_ascii_case("content-length") {
                            content_length = val.parse().unwrap_or(0);
                        }
                        headers.push((key, val));
                    }
                }
                let mut body = vec![0u8; content_length];
                if content_length > 0 {
                    reader.read_exact(&mut body).unwrap();
                }
                recorded.push(RecordedRequest { method, path, headers, body });
                stream.write_all(&reply).unwrap();
                stream.flush().unwrap();
            }
            recorded
        });
        (format!("http://{addr}"), handle)
    }

    fn http_reply(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn refresh_reply() -> Vec<u8> {
        http_reply(
            "200 OK",
            "application/json",
            br#"{"accessToken":"access-1","refreshToken":"refresh-2","expiresIn":3600}"#,
        )
    }

    fn error_reply(status: &str, code: &str) -> Vec<u8> {
        let body = json!({ "error": { "code": code, "message": code } });
        http_reply(status, "application/json", body.to_string().as_bytes())
    }

    fn game_json(id: &str, archived_at: Value) -> Value {
        json!({
            "id": id,
            "name": "遊戲",
            "configVersion": 3,
            "latest": null,
            "openConflictCount": 0,
            "deletedAt": null,
            "archivedAt": archived_at,
        })
    }

    fn summary_json(id: &str, note: Option<&str>) -> Value {
        let mut value = json!({
            "id": id,
            "deviceId": "d1",
            "deviceName": "桌機",
            "pinned": false,
            "fileCount": 0,
            "totalBytes": 0,
            "latestFileModifiedAt": null,
            "createdAt": "2026-12-27T00:00:00Z",
            "completedAt": "2026-12-27T00:01:00Z",
            "purgeAt": null,
        });
        if let Some(note) = note {
            value["note"] = json!(note);
        }
        value
    }

    fn snapshot_json(note: Option<&str>) -> Vec<u8> {
        let mut value = summary_json("s1", note);
        value["targetKeys"] = json!(["save"]);
        value["manifest"] = json!({ "entries": [] });
        serde_json::to_vec(&value).unwrap()
    }

    #[test]
    fn legacy_responses_default_note_and_archived_at() {
        let legacy_game = json!({
            "id": "g1", "name": "G", "configVersion": 1, "latest": null,
            "openConflictCount": 0, "deletedAt": null,
        });
        let game: Game = serde_json::from_value(legacy_game).unwrap();
        assert!(!game.is_archived());
        assert!(game.archived_at.is_none());

        let archived = game_json("g1", json!("2026-12-27T01:00:00Z"));
        let game: Game = serde_json::from_value(archived).unwrap();
        assert!(game.is_archived());

        let summary: Summary = serde_json::from_value(summary_json("s1", None)).unwrap();
        assert_eq!(summary.note, "");
        let summary: Summary = serde_json::from_value(summary_json("s1", Some("最終章"))).unwrap();
        assert_eq!(summary.note, "最終章");

        let alias: SnapshotSummary = summary;
        assert_eq!(alias.note, "最終章");
    }

    #[test]
    fn note_and_archive_endpoints_send_expected_requests() {
        let note_response = serde_json::from_slice::<Snapshot>(&snapshot_json(Some("通關路線"))).unwrap();
        let _ = note_response;
        let replies = vec![
            refresh_reply(),
            http_reply("200 OK", "application/json", &snapshot_json(Some("通關路線"))),
            http_reply("200 OK", "application/json", &snapshot_json(Some(""))),
            http_reply("200 OK", "application/json", game_json("g1", json!("2026-12-27T01:00:00Z")).to_string().as_bytes()),
            http_reply("200 OK", "application/json", game_json("g1", Value::Null).to_string().as_bytes()),
        ];
        let (url, handle) = spawn_mock(replies);
        let api = Api::new(url, Box::new(TestTokens(Mutex::new(Some("refresh-token".into())))));

        let snap = api.update_snapshot_note("s1", "  通關路線  ").unwrap();
        assert_eq!(snap.summary.note, "通關路線");
        let snap = api.update_snapshot_note("s1", "").unwrap();
        assert_eq!(snap.summary.note, "");
        let game = api.archive_game("g1").unwrap();
        assert!(game.is_archived());
        let game = api.unarchive_game("g1").unwrap();
        assert!(!game.is_archived());

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 5);
        assert_eq!(reqs[0].path, "/api/v1/auth/refresh");
        assert_eq!(reqs[1].method, "PUT");
        assert_eq!(reqs[1].path, "/api/v1/snapshots/s1/note");
        assert_eq!(reqs[1].header("Authorization"), Some("Bearer access-1"));
        assert_eq!(
            serde_json::from_slice::<Value>(&reqs[1].body).unwrap(),
            json!({ "note": "  通關路線  " })
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&reqs[2].body).unwrap(),
            json!({ "note": "" })
        );
        assert_eq!(reqs[3].method, "POST");
        assert_eq!(reqs[3].path, "/api/v1/games/g1/archive");
        assert!(reqs[3].body.is_empty());
        assert_eq!(reqs[4].path, "/api/v1/games/g1/unarchive");
        assert!(reqs[4].body.is_empty());
    }

    #[test]
    fn old_server_404_and_archive_409_keep_error_codes() {
        let replies = vec![
            refresh_reply(),
            error_reply("404 Not Found", "not_found"),
            error_reply("404 Not Found", "not_found"),
            error_reply("409 Conflict", "game_archived"),
        ];
        let (url, handle) = spawn_mock(replies);
        let api = Api::new(url, Box::new(TestTokens(Mutex::new(Some("refresh-token".into())))));

        for err in [
            api.update_snapshot_note("s1", "x").unwrap_err(),
            api.archive_game("g1").unwrap_err(),
            api.update_snapshot_note("s1", "x").unwrap_err(),
        ] {
            assert!(matches!(&err, Error::Api { .. }));
        }
        let (url2, handle2) = spawn_mock(vec![refresh_reply(), error_reply("409 Conflict", "game_archived")]);
        let api2 = Api::new(url2, Box::new(TestTokens(Mutex::new(Some("refresh-token".into())))));
        let err = api2.archive_game("g2").unwrap_err();
        assert_eq!(err.code(), "game_archived");
        assert!(handle.join().unwrap().len() == 4);
        handle2.join().unwrap();
    }
}
