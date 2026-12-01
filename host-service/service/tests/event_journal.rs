//! 事件日誌(raychiutw/purrdr.host#123、ADR-0019):主機服務把對話紀錄解析成有序號的事件存檔，
//! app 帶主機 ID、日誌 ID 與序號續讀，對不上就重抓。以真正的 WebSocket client 連主機服務，背後是錄製 snapshot 的假 herdr 與暫存家目錄。

mod support;

use std::path::{Path, PathBuf};

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service};
use tempfile::TempDir;

/// 錄製 snapshot 裡 `w1:p6` 的 Claude Code session 與它的 cwd 轉成的專案資料夾。
const CLAUDE_SESSION: &str = "00000000-0000-0000-0000-000000000001";
const CLAUDE_PROJECT_FOLDER: &str = "-Users-demo-Projects-garden-journal";

struct Fixture {
    home: TempDir,
    state: TempDir,
    herdr: FakeHerdr,
    service: Option<TestHostService>,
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
        let mut fixture = Fixture {
            home,
            state,
            herdr,
            service: None,
        };
        fixture.restart().await;
        fixture
    }

    /// 停掉主機服務再以同一個主機服務資料夾啟動。
    async fn restart(&mut self) {
        self.service = None;
        self.service = Some(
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
            .await,
        );
    }

    fn journal_folder(&self) -> PathBuf {
        self.state.path().join("journal")
    }

    fn transcript_path(&self) -> PathBuf {
        [".claude", "projects", CLAUDE_PROJECT_FOLDER, &format!("{CLAUDE_SESSION}.jsonl")]
            .iter()
            .fold(self.home.path().to_owned(), |path, component| path.join(component))
    }

    fn write_transcript(&self, lines: &[String]) {
        let path = self.transcript_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
    }

    /// 已握手、已定位錄製 session 對話紀錄的連線與它的 welcome。
    async fn located_client(&self) -> (TestClient, Value) {
        let mut client = TestClient::connect(self.service.as_ref().unwrap()).await;
        let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        assert_eq!(welcome["type"], "welcome", "{welcome}");
        let located = client
            .request(json!({"type": "transcript.locate", "request_id": "r1", "session": {"kind": "id", "value": CLAUDE_SESSION}, "header": false}))
            .await;
        assert_eq!(located["type"], "transcript.locate.result", "{located}");
        (client, welcome)
    }

    async fn read(&self, position: Option<Value>) -> Value {
        let (mut client, _) = self.located_client().await;
        read_journal(&mut client, &self.transcript_path(), position).await
    }
}

async fn read_journal(client: &mut TestClient, path: &Path, position: Option<Value>) -> Value {
    let mut request = json!({"type": "journal.read", "request_id": "j1", "path": path.to_string_lossy()});
    if let Some(position) = position {
        request["position"] = position;
    }
    client.request(request).await
}

fn user_line(uuid: &str, text: &str) -> String {
    json!({"type": "user", "uuid": uuid, "timestamp": "2026-12-01T08:00:00.000Z", "message": {"role": "user", "content": text}}).to_string()
}

fn assistant_line(uuid: &str, text: &str) -> String {
    json!({"type": "assistant", "uuid": uuid, "timestamp": "2026-12-01T08:00:01.000Z", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
        .to_string()
}

/// 事件的(序號、種類、訊息 id、第一段文字)。
fn summary(result: &Value) -> Vec<(i64, String, String, String)> {
    result["events"]
        .as_array()
        .unwrap_or_else(|| panic!("{result}"))
        .iter()
        .map(|event| {
            let message: Value = serde_json::from_str(event["message"].as_str().unwrap()).unwrap();
            (
                event["seq"].as_i64().unwrap(),
                event["kind"].as_str().unwrap().to_owned(),
                message["id"].as_str().unwrap().to_owned(),
                message["parts"][0]["text"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

fn event(seq: i64, kind: &str, id: &str, text: &str) -> (i64, String, String, String) {
    (seq, kind.to_owned(), id.to_owned(), text.to_owned())
}

#[tokio::test]
async fn reading_without_a_position_returns_every_message_in_sequence_with_the_journal_id_from_welcome() {
    let fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "幫我看測試"), assistant_line("a1", "好的")]);
    let (mut client, welcome) = fixture.located_client().await;

    let result = read_journal(&mut client, &fixture.transcript_path(), None).await;

    assert_eq!(result["type"], "journal.read.result", "{result}");
    assert!(welcome["journal_id"].as_str().is_some_and(|journal_id| journal_id.len() == 32), "{welcome}");
    assert_eq!(result["journal_id"], welcome["journal_id"]);
    assert_eq!(result["host_id"], welcome["host_id"]);
    assert_eq!(result["reset"], false);
    assert_eq!(result["last_seq"], 2);
    assert_eq!(
        summary(&result),
        vec![event(1, "message", "u1", "幫我看測試"), event(2, "message", "a1", "好的")]
    );
}

fn position(result: &Value, seq: i64) -> Value {
    json!({"host_id": result["host_id"], "journal_id": result["journal_id"], "seq": seq})
}

#[tokio::test]
async fn resuming_from_a_sequence_returns_only_the_later_events() {
    let fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句"), assistant_line("a1", "第二句")]);
    let first = fixture.read(None).await;
    fixture.write_transcript(&[user_line("u1", "第一句"), assistant_line("a1", "第二句"), user_line("u2", "第三句")]);

    let resumed = fixture.read(Some(position(&first, 2))).await;

    assert_eq!(resumed["reset"], false, "{resumed}");
    assert_eq!(resumed["last_seq"], 3);
    assert_eq!(summary(&resumed), vec![event(3, "message", "u2", "第三句")]);
}

#[tokio::test]
async fn a_position_from_another_host_another_journal_or_the_future_asks_for_a_full_reread() {
    let fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句"), assistant_line("a1", "第二句")]);
    let first = fixture.read(None).await;
    let other_id = "0123456789abcdef0123456789abcdef";
    let mismatched_positions = [
        json!({"host_id": other_id, "journal_id": first["journal_id"], "seq": 1}),
        json!({"host_id": first["host_id"], "journal_id": other_id, "seq": 1}),
        position(&first, 3),
    ];

    for mismatched in mismatched_positions {
        let reread = fixture.read(Some(mismatched.clone())).await;

        assert_eq!(reread["reset"], true, "{mismatched} {reread}");
        assert_eq!(
            summary(&reread),
            vec![event(1, "message", "u1", "第一句"), event(2, "message", "a1", "第二句")],
            "{mismatched}"
        );
    }
}

#[tokio::test]
async fn when_the_transcript_changes_a_sent_message_the_journal_sends_a_correction_once() {
    let fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "原本的問題"), assistant_line("a1", "寫到一半")]);
    let first = fixture.read(None).await;
    fixture.write_transcript(&[user_line("u1", "原本的問題"), assistant_line("a1", "對話紀錄裡完整的回答")]);

    let corrected = fixture.read(Some(position(&first, 2))).await;
    let unchanged = fixture.read(Some(position(&corrected, 3))).await;

    assert_eq!(summary(&corrected), vec![event(3, "correction", "a1", "對話紀錄裡完整的回答")]);
    assert_eq!(summary(&unchanged), vec![]);
    assert_eq!(unchanged["last_seq"], 3);
}

#[tokio::test]
async fn after_the_service_restarts_the_journal_id_stays_and_resuming_continues_without_duplicates() {
    let mut fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句"), assistant_line("a1", "第二句")]);
    let before_restart = fixture.read(None).await;

    fixture.restart().await;
    let (_, welcome) = fixture.located_client().await;
    let caught_up = fixture.read(Some(position(&before_restart, 2))).await;
    fixture.write_transcript(&[user_line("u1", "第一句"), assistant_line("a1", "第二句"), user_line("u2", "重啟後")]);
    let resumed = fixture.read(Some(position(&before_restart, 2))).await;

    assert_eq!(welcome["journal_id"], before_restart["journal_id"]);
    assert_eq!(caught_up["reset"], false, "{caught_up}");
    assert_eq!(summary(&caught_up), vec![]);
    assert_eq!(summary(&resumed), vec![event(3, "message", "u2", "重啟後")]);
}

#[tokio::test]
async fn a_rebuilt_journal_gets_a_new_id_and_old_positions_are_rejected() {
    let mut fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句")]);
    let before_rebuild = fixture.read(None).await;

    std::fs::remove_file(fixture.journal_folder().join("journal-id")).unwrap();
    fixture.restart().await;
    let reread = fixture.read(Some(position(&before_rebuild, 1))).await;

    assert_ne!(reread["journal_id"], before_rebuild["journal_id"]);
    assert_eq!(reread["reset"], true, "{reread}");
    assert_eq!(summary(&reread), vec![event(1, "message", "u1", "第一句")]);
}

#[tokio::test]
async fn limit_pages_the_events_and_says_more_remain() {
    let fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "一"), assistant_line("a1", "二"), user_line("u2", "三")]);
    let (mut client, _) = fixture.located_client().await;
    let path = fixture.transcript_path().to_string_lossy().into_owned();

    let first_page = client
        .request(json!({"type": "journal.read", "request_id": "j1", "path": path, "limit": 2}))
        .await;
    let second_page = client
        .request(json!({"type": "journal.read", "request_id": "j2", "path": path, "limit": 2, "position": position(&first_page, 2)}))
        .await;

    assert_eq!(summary(&first_page), vec![event(1, "message", "u1", "一"), event(2, "message", "a1", "二")]);
    assert_eq!(first_page["more"], true);
    assert_eq!(summary(&second_page), vec![event(3, "message", "u2", "三")]);
    assert_eq!(second_page["more"], false);
}

#[tokio::test]
async fn a_path_the_connection_did_not_locate_is_not_allowed() {
    let fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句")]);
    let mut client = TestClient::connect(fixture.service.as_ref().unwrap()).await;
    client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let refused = read_journal(&mut client, &fixture.transcript_path(), None).await;

    assert_eq!(refused["code"], "transcript_not_allowed", "{refused}");
}

#[cfg(unix)]
#[tokio::test]
async fn journal_files_are_readable_only_by_the_owner() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "機密的對話")]);
    fixture.read(None).await;

    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let files: Vec<PathBuf> = std::fs::read_dir(fixture.journal_folder())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();

    assert_eq!(mode(&fixture.journal_folder()), 0o700);
    assert_eq!(files.len(), 2, "{files:?}");
    for file in files {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
}

#[tokio::test]
async fn turning_the_journal_off_removes_it_hides_the_journal_id_and_refuses_reads() {
    let mut fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句")]);
    fixture.read(None).await;

    std::fs::write(fixture.state.path().join("journal-settings.json"), r#"{"enabled": false}"#).unwrap();
    fixture.restart().await;
    let (mut client, welcome) = fixture.located_client().await;
    let refused = read_journal(&mut client, &fixture.transcript_path(), None).await;

    assert!(welcome.get("journal_id").is_none(), "{welcome}");
    assert_eq!(refused["code"], "journal_disabled", "{refused}");
    assert!(!fixture.journal_folder().exists());
}
