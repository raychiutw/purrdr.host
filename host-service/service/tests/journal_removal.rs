//! 事件日誌整個移除(raychiutw/purrdr.host#161、ADR-0024):協定不再有 `journal.*`，
//! 主機服務啟動時刪掉舊版留下的日誌資料，hook 事件也不再收錄對話紀錄。

use crate::support;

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
    herdr: FakeHerdr,
}

impl Fixture {
    async fn new() -> Fixture {
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await;
        Fixture {
            home: tempfile::tempdir().unwrap(),
            state: tempfile::tempdir().unwrap(),
            herdr,
        }
    }

    async fn start(&self) -> TestHostService {
        start_file_service(
            self.herdr.socket.clone(),
            FileServiceOptions {
                transcripts: TranscriptEnvironment {
                    home: Some(self.home.path().to_owned()),
                    ..TranscriptEnvironment::default()
                },
                temporary_directory: None,
                state_directory: Some(self.state.path().to_owned()),
            },
        )
        .await
    }

    /// 舊版(0.56.0 前的開發版)留在主機服務資料夾的日誌資料。
    fn leave_old_journal(&self) {
        let journal = self.state.path().join("journal");
        std::fs::create_dir_all(&journal).unwrap();
        std::fs::write(journal.join("journal-id"), "0123456789abcdef0123456789abcdef").unwrap();
        std::fs::write(journal.join("0123456789abcdef0123456789abcdef.jsonl"), "{\"seq\":1}\n").unwrap();
        std::fs::write(self.state.path().join("journal-settings.json"), r#"{"retention":"forever"}"#).unwrap();
    }

    fn transcript_path(&self) -> PathBuf {
        [".claude", "projects", CLAUDE_PROJECT_FOLDER, &format!("{CLAUDE_SESSION}.jsonl")]
            .iter()
            .fold(self.home.path().to_owned(), |path, component| path.join(component))
    }
}

async fn hello(service: &TestHostService) -> (TestClient, Value) {
    let mut client = TestClient::connect(service).await;
    let welcome = client
        .request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;
    (client, welcome)
}

#[tokio::test]
async fn starting_the_service_deletes_the_journal_data_an_earlier_version_left_behind() {
    let fixture = Fixture::new().await;
    fixture.leave_old_journal();
    std::fs::write(fixture.state.path().join("keep-me.txt"), "other state").unwrap();

    let _service = fixture.start().await;

    assert!(!fixture.state.path().join("journal").exists());
    assert!(!fixture.state.path().join("journal-settings.json").exists());
    assert!(fixture.state.path().join("keep-me.txt").exists(), "只刪日誌自己的檔案");
}

#[tokio::test]
async fn a_journal_that_cannot_be_deleted_is_logged_and_does_not_stop_the_service() {
    let fixture = Fixture::new().await;
    fixture.leave_old_journal();
    let stuck = fixture.state.path().join("journal-settings.json");
    std::fs::remove_file(&stuck).unwrap();
    std::fs::create_dir_all(stuck.join("not-a-file")).unwrap();

    let service = fixture.start().await;
    let (_client, welcome) = hello(&service).await;

    assert_eq!(welcome["type"], "welcome");
    assert!(!fixture.state.path().join("journal").exists(), "刪得掉的照樣刪");
    let log = std::fs::read_to_string(fixture.state.path().join("logs/host-service.log")).unwrap_or_default();
    assert!(log.contains("journal"), "{log}");
}

#[tokio::test]
async fn journal_messages_are_no_longer_accepted() {
    let fixture = Fixture::new().await;
    let service = fixture.start().await;
    let (mut client, _) = hello(&service).await;

    for kind in ["journal.read", "journal.status", "journal.set_retention", "journal.clear"] {
        let reply = client
            .request(json!({"type": kind, "request_id": "j1", "path": "/nowhere/session.jsonl", "retention": "off"}))
            .await;

        assert_eq!(reply["type"], "error", "{kind}: {reply}");
        assert_eq!(reply["code"], "invalid_message", "{kind}: {reply}");
    }
}

#[tokio::test]
async fn the_welcome_no_longer_announces_a_journal() {
    let fixture = Fixture::new().await;
    let service = fixture.start().await;

    let (_client, welcome) = hello(&service).await;

    assert!(welcome.get("journal_id").is_none(), "{welcome}");
    let features = welcome["features"].as_array().unwrap();
    assert!(features.iter().all(|feature| !feature.as_str().unwrap().contains("journal")), "{welcome}");
}

#[tokio::test]
async fn a_hook_event_does_not_read_or_store_the_transcript() {
    let fixture = Fixture::new().await;
    let service = fixture.start().await;
    let path = fixture.transcript_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let line = json!({"type": "user", "uuid": "u1", "timestamp": "2026-12-01T08:00:00.000Z", "message": {"role": "user", "content": "你好"}});
    std::fs::write(&path, format!("{line}\n")).unwrap();
    let token = std::fs::read_to_string(fixture.state.path().join("hook-token")).unwrap().trim().to_owned();

    let (status, _) = post_hook(&service, &token, &path).await;

    assert_eq!(status, 204);
    assert!(!fixture.state.path().join("journal").exists());
}

async fn post_hook(service: &TestHostService, token: &str, transcript_path: &Path) -> (u16, Value) {
    let body = json!({
        "event": "PostToolUse",
        "session_id": CLAUDE_SESSION,
        "transcript_path": transcript_path.to_string_lossy(),
        "cwd": "/Users/demo/Projects/garden-journal",
        "pane_id": "w1:p6"
    });
    http_request(service, "POST", "/v1/hook", Some(token), Some(body)).await
}
