//! Claude hook 事件進主機服務(raychiutw/purrdr.host#128、ADR-0020):
//! hook 以 `POST /v1/hook` 交給主機服務，主機服務立刻把該 session 的對話紀錄收進事件日誌(分批文字，
//! 內容以對話紀錄為準，與之後的讀取不重複);只收帶正確 hook 權杖、且對話紀錄在 Claude 專案資料夾裡的事件。

mod support;

use std::path::{Path, PathBuf};

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, http_request, recorded, start_file_service};
use tempfile::TempDir;

const CLAUDE_SESSION: &str = "00000000-0000-0000-0000-000000000001";
const CLAUDE_PROJECT_FOLDER: &str = "-Users-demo-Projects-garden-journal";

struct Fixture {
    home: TempDir,
    state: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start() -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await;
        let service = start_file_service(
            herdr.socket.clone(),
            FileServiceOptions {
                transcripts: TranscriptEnvironment {
                    home: Some(home.path().to_owned()),
                    ..TranscriptEnvironment::default()
                },
                temporary_directory: None,
                state_directory: Some(state.path().to_owned()),
            },
        )
        .await;
        Fixture {
            home,
            state,
            _herdr: herdr,
            service,
        }
    }

    fn transcript_path(&self) -> PathBuf {
        [".claude", "projects", CLAUDE_PROJECT_FOLDER, &format!("{CLAUDE_SESSION}.jsonl")]
            .iter()
            .fold(self.home.path().to_owned(), |path, component| path.join(component))
    }

    fn write_transcript(&self, path: &Path, lines: &[String]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
    }

    fn hook_token(&self) -> String {
        std::fs::read_to_string(self.state.path().join("hook-token"))
            .expect("主機服務啟動時就建好 hook 權杖")
            .trim()
            .to_owned()
    }

    async fn post_event(&self, token: Option<&str>, transcript_path: &Path) -> (u16, Value) {
        let body = json!({
            "event": "PostToolUse",
            "session_id": CLAUDE_SESSION,
            "transcript_path": transcript_path.to_string_lossy(),
            "cwd": "/Users/demo/Projects/garden-journal",
            "pane_id": "w1:p6"
        });
        http_request(&self.service, "POST", "/v1/hook", token, Some(body)).await
    }

    /// 日誌資料夾裡所有對話的事件行。
    fn journal_lines(&self) -> Vec<Value> {
        let Ok(entries) = std::fs::read_dir(self.state.path().join("journal")) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "jsonl"))
            .flat_map(|entry| {
                std::fs::read_to_string(entry.path())
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect::<Vec<Value>>()
            })
            .collect()
    }

    async fn read_journal(&self) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        client
            .request(json!({"type": "transcript.locate", "request_id": "r1", "session": {"kind": "id", "value": CLAUDE_SESSION}, "header": false}))
            .await;
        client
            .request(json!({"type": "journal.read", "request_id": "j1", "path": self.transcript_path().to_string_lossy()}))
            .await
    }
}

fn user_line(uuid: &str, text: &str) -> String {
    json!({"type": "user", "uuid": uuid, "timestamp": "2026-12-01T08:00:00.000Z", "message": {"role": "user", "content": text}}).to_string()
}

fn assistant_line(uuid: &str, text: &str) -> String {
    json!({"type": "assistant", "uuid": uuid, "timestamp": "2026-12-01T08:00:01.000Z", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
        .to_string()
}

#[tokio::test]
async fn a_hook_event_puts_the_new_transcript_text_in_the_journal_without_waiting_for_a_read() {
    let fixture = Fixture::start().await;
    let path = fixture.transcript_path();
    fixture.write_transcript(&path, &[user_line("u1", "幫我看測試"), assistant_line("a1", "先跑第一批")]);

    let (status, _) = fixture.post_event(Some(&fixture.hook_token()), &path).await;

    assert_eq!(status, 204);
    assert_eq!(fixture.journal_lines().len(), 2, "兩則訊息已收進日誌，app 還沒讀");
}

#[tokio::test]
async fn text_arriving_in_batches_shows_up_once_each_and_a_later_read_does_not_repeat_it() {
    let fixture = Fixture::start().await;
    let path = fixture.transcript_path();
    let token = fixture.hook_token();
    fixture.write_transcript(&path, &[user_line("u1", "幫我看測試"), assistant_line("a1", "第一批")]);
    fixture.post_event(Some(&token), &path).await;
    fixture.write_transcript(
        &path,
        &[user_line("u1", "幫我看測試"), assistant_line("a1", "第一批"), assistant_line("a2", "第二批")],
    );
    fixture.post_event(Some(&token), &path).await;
    fixture.post_event(Some(&token), &path).await;

    let read = fixture.read_journal().await;

    let events = read["events"].as_array().unwrap_or_else(|| panic!("{read}"));
    let sequences: Vec<i64> = events.iter().map(|event| event["seq"].as_i64().unwrap()).collect();
    assert_eq!(sequences, [1, 2, 3], "每則訊息一筆，重複的事件與之後的讀取都不重複記");
    assert!(events.iter().all(|event| event["kind"] == "message"), "{read}");
}

#[tokio::test]
async fn events_without_the_hook_token_are_rejected_and_nothing_is_ingested() {
    let fixture = Fixture::start().await;
    let path = fixture.transcript_path();
    fixture.write_transcript(&path, &[user_line("u1", "你好")]);

    let (without_token, _) = fixture.post_event(None, &path).await;
    let (wrong_token, _) = fixture.post_event(Some("not-the-token"), &path).await;
    let (device_token, _) = fixture.post_event(Some(&fixture.service.device_token), &path).await;

    assert_eq!((without_token, wrong_token, device_token), (401, 401, 401));
    assert!(fixture.journal_lines().is_empty());
}

#[tokio::test]
async fn only_transcripts_inside_the_claude_projects_folder_are_ingested() {
    let fixture = Fixture::start().await;
    let token = fixture.hook_token();
    let outside = fixture.home.path().join("notes/secret.jsonl");
    fixture.write_transcript(&outside, &[user_line("u1", "不該被收進來")]);
    let traversal = fixture.home.path().join(".claude/projects/../../notes/secret.jsonl");
    let not_jsonl = fixture.home.path().join(".claude/projects/p/notes.txt");
    fixture.write_transcript(&not_jsonl, &[user_line("u1", "不是對話紀錄")]);

    let (outside_status, _) = fixture.post_event(Some(&token), &outside).await;
    let (traversal_status, _) = fixture.post_event(Some(&token), &traversal).await;
    let (extension_status, _) = fixture.post_event(Some(&token), &not_jsonl).await;

    assert_eq!((outside_status, traversal_status, extension_status), (400, 400, 400));
    assert!(fixture.journal_lines().is_empty());
}

#[tokio::test]
async fn an_event_for_a_transcript_that_does_not_exist_yet_is_accepted_and_ignored() {
    let fixture = Fixture::start().await;

    let (status, _) = fixture.post_event(Some(&fixture.hook_token()), &fixture.transcript_path()).await;

    assert_eq!(status, 204, "新 session 的第一個事件可能早於對話紀錄");
    assert!(fixture.journal_lines().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn the_hook_token_file_is_readable_only_by_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::start().await;

    let mode = std::fs::metadata(fixture.state.path().join("hook-token")).unwrap().permissions().mode();

    assert_eq!(mode & 0o077, 0, "只有本人可讀");
    assert!(fixture.hook_token().len() >= 32);
}
