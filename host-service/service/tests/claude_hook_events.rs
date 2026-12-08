//! Claude hook 事件進主機服務(raychiutw/purrdr.host#128、purrdr.ios#ADR-0020、#161):
//! hook 以 `POST /v1/hook` 交給主機服務;只收帶正確 hook 權杖、且對話紀錄在 Claude 專案資料夾裡的事件。

use crate::support;

use std::path::{Path, PathBuf};

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestHostService, http_request, recorded, start_file_service};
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
}

#[tokio::test]
async fn events_without_the_hook_token_are_rejected() {
    let fixture = Fixture::start().await;
    let path = fixture.transcript_path();
    fixture.write_transcript(&path, &["{}".to_owned()]);

    let (without_token, _) = fixture.post_event(None, &path).await;
    let (wrong_token, _) = fixture.post_event(Some("not-the-token"), &path).await;
    let (device_token, _) = fixture.post_event(Some(&fixture.service.device_token), &path).await;

    assert_eq!((without_token, wrong_token, device_token), (401, 401, 401));
}

#[tokio::test]
async fn transcripts_outside_the_claude_projects_folder_are_rejected() {
    let fixture = Fixture::start().await;
    let token = fixture.hook_token();
    let outside = fixture.home.path().join("notes/secret.jsonl");
    fixture.write_transcript(&outside, &["{}".to_owned()]);
    let traversal = fixture.home.path().join(".claude/projects/../../notes/secret.jsonl");
    let not_jsonl = fixture.home.path().join(".claude/projects/p/notes.txt");
    fixture.write_transcript(&not_jsonl, &["{}".to_owned()]);

    let (outside_status, _) = fixture.post_event(Some(&token), &outside).await;
    let (traversal_status, _) = fixture.post_event(Some(&token), &traversal).await;
    let (extension_status, _) = fixture.post_event(Some(&token), &not_jsonl).await;

    assert_eq!((outside_status, traversal_status, extension_status), (400, 400, 400));
}

#[tokio::test]
async fn an_event_for_a_transcript_that_does_not_exist_yet_is_accepted_and_ignored() {
    let fixture = Fixture::start().await;

    let (status, _) = fixture.post_event(Some(&fixture.hook_token()), &fixture.transcript_path()).await;

    assert_eq!(status, 204, "新 session 的第一個事件可能早於對話紀錄");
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
