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
        let welcome = client
            .request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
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
    client
        .request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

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

/// 已握手的連線送一個請求。
async fn request_once(fixture: &Fixture, message: Value) -> Value {
    let (mut client, _) = fixture.located_client().await;
    client.request(message).await
}

async fn journal_status(fixture: &Fixture) -> Value {
    request_once(fixture, json!({"type": "journal.status", "request_id": "s1"})).await
}

async fn set_retention(fixture: &Fixture, retention: &str) -> Value {
    request_once(fixture, json!({"type": "journal.set_retention", "request_id": "s2", "retention": retention})).await
}

#[tokio::test]
async fn status_reports_30_days_by_default_with_the_journal_id_usage_and_a_2_gib_capacity() {
    let fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句")]);
    let first = fixture.read(None).await;

    let status = journal_status(&fixture).await;

    assert_eq!(status["type"], "journal.status.result", "{status}");
    assert_eq!(status["journal"]["retention"], "days_30");
    assert_eq!(status["journal"]["journal_id"], first["journal_id"]);
    assert!(status["journal"]["used_bytes"].as_i64().is_some_and(|used| used > 0), "{status}");
    assert_eq!(status["journal"]["capacity_bytes"], 2_i64 << 30);
}

#[tokio::test]
async fn retention_can_be_set_to_7_or_90_days_or_forever_and_survives_a_restart() {
    let mut fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句")]);
    let journal_id = journal_status(&fixture).await["journal"]["journal_id"].clone();

    for retention in ["days_7", "days_90", "forever"] {
        let changed = set_retention(&fixture, retention).await;
        fixture.restart().await;
        let status = journal_status(&fixture).await;

        assert_eq!(changed["type"], "journal.set_retention.result", "{changed}");
        assert_eq!(changed["journal"]["retention"], retention);
        assert_eq!(status["journal"]["retention"], retention, "{status}");
        assert_eq!(status["journal"]["journal_id"], journal_id);
    }
}

#[tokio::test]
async fn setting_retention_off_turns_the_journal_off_and_turning_it_back_on_starts_a_new_journal() {
    let mut fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句")]);
    let before = fixture.read(None).await;

    let turned_off = set_retention(&fixture, "off").await;
    let folder_removed = !fixture.journal_folder().exists();
    let (mut client, welcome) = fixture.located_client().await;
    let refused = read_journal(&mut client, &fixture.transcript_path(), None).await;
    fixture.restart().await;
    let status_after_restart = journal_status(&fixture).await;
    let turned_on = set_retention(&fixture, "days_30").await;
    let reread = fixture.read(Some(position(&before, 1))).await;

    assert_eq!(turned_off["journal"]["retention"], "off", "{turned_off}");
    assert!(turned_off["journal"].get("journal_id").is_none(), "{turned_off}");
    assert_eq!(turned_off["journal"]["used_bytes"], 0);
    assert!(folder_removed);
    assert!(welcome.get("journal_id").is_none(), "{welcome}");
    assert_eq!(refused["code"], "journal_disabled", "{refused}");
    assert_eq!(status_after_restart["journal"]["retention"], "off", "{status_after_restart}");
    assert_ne!(turned_on["journal"]["journal_id"], before["journal_id"], "{turned_on}");
    assert_eq!(reread["journal_id"], turned_on["journal"]["journal_id"]);
    assert_eq!(reread["reset"], true, "{reread}");
    assert_eq!(summary(&reread), vec![event(1, "message", "u1", "第一句")]);
}

#[tokio::test]
async fn clearing_removes_the_events_and_gives_the_journal_a_new_id() {
    let fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句"), assistant_line("a1", "第二句")]);
    let before = fixture.read(None).await;
    let used_before = journal_status(&fixture).await["journal"]["used_bytes"].as_i64().unwrap();

    let cleared = request_once(&fixture, json!({"type": "journal.clear", "request_id": "c1"})).await;
    let (_, welcome) = fixture.located_client().await;
    let reread = fixture.read(Some(position(&before, 2))).await;

    assert_eq!(cleared["type"], "journal.clear.result", "{cleared}");
    assert_ne!(cleared["journal"]["journal_id"], before["journal_id"]);
    assert!(cleared["journal"]["used_bytes"].as_i64().unwrap() < used_before, "{cleared}");
    assert_eq!(welcome["journal_id"], cleared["journal"]["journal_id"]);
    assert_eq!(reread["reset"], true, "{reread}");
    assert_eq!(summary(&reread), vec![event(1, "message", "u1", "第一句"), event(2, "message", "a1", "第二句")]);
}

#[tokio::test]
async fn a_read_only_device_cannot_change_retention_or_clear_the_journal() {
    let fixture = Fixture::start().await;
    let service = fixture.service.as_ref().unwrap();
    let read_only = service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(service, Some(&read_only.device_token)).await;
    client
        .request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

    let retention = client
        .request(json!({"type": "journal.set_retention", "request_id": "w1", "retention": "off"}))
        .await;
    let clear = client.request(json!({"type": "journal.clear", "request_id": "w2"})).await;
    let status = client.request(json!({"type": "journal.status", "request_id": "w3"})).await;

    assert_eq!(retention["code"], "read_only_device", "{retention}");
    assert_eq!(clear["code"], "read_only_device", "{clear}");
    assert_eq!(status["journal"]["retention"], "days_30", "{status}");
}

/// 把日誌資料夾裡每段對話的最後寫入時間改成 `days` 天前。
fn age_conversations(fixture: &Fixture, days: u64) {
    let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 24 * 60 * 60);
    for entry in std::fs::read_dir(fixture.journal_folder()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|extension| extension == "jsonl") {
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(long_ago).unwrap();
        }
    }
}

#[tokio::test]
async fn conversations_idle_past_the_retention_are_removed_and_old_positions_reread_from_the_first_kept_event() {
    let mut fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句")]);
    let before = fixture.read(None).await;
    age_conversations(&fixture, 31);

    fixture.restart().await;
    let status = journal_status(&fixture).await;
    let reread = fixture.read(Some(position(&before, 1))).await;

    assert_eq!(reread["journal_id"], before["journal_id"]);
    assert!(status["journal"]["used_bytes"].as_i64().unwrap() < 200, "{status}");
    assert_eq!(reread["reset"], true, "{reread}");
    assert_eq!(summary(&reread), vec![event(2, "message", "u1", "第一句")]);
}

#[tokio::test]
async fn shortening_the_retention_removes_older_conversations_at_once_and_forever_keeps_them() {
    let fixture = Fixture::start().await;
    fixture.write_transcript(&[user_line("u1", "第一句")]);
    fixture.read(None).await;
    age_conversations(&fixture, 400);
    let used_before = journal_status(&fixture).await["journal"]["used_bytes"].as_i64().unwrap();

    let kept = set_retention(&fixture, "forever").await;
    let shortened = set_retention(&fixture, "days_7").await;

    assert_eq!(kept["journal"]["used_bytes"], used_before, "{kept}");
    assert!(shortened["journal"]["used_bytes"].as_i64().unwrap() < used_before, "{shortened}");
}

#[tokio::test]
async fn going_over_the_capacity_removes_the_conversation_written_longest_ago() {
    let mut fixture = Fixture::start().await;
    std::fs::write(fixture.state.path().join("journal-settings.json"), r#"{"capacity_bytes": 1500}"#).unwrap();
    fixture.restart().await;
    let filler = "內容".repeat(150);
    fixture.write_transcript(&[user_line("u1", &filler)]);
    let main_conversation = fixture.read(None).await;
    age_conversations(&fixture, 1);
    let subagent = fixture.transcript_path().with_extension("").join("subagents").join("agent-a1.jsonl");
    std::fs::create_dir_all(subagent.parent().unwrap()).unwrap();
    std::fs::write(&subagent, format!("{}\n", user_line("s1", &filler))).unwrap();

    let (mut client, _) = fixture.located_client().await;
    let subagent_read = read_journal(&mut client, &subagent, None).await;
    let status = client.request(json!({"type": "journal.status", "request_id": "s1"})).await;
    let main_reread = read_journal(&mut client, &fixture.transcript_path(), Some(position(&main_conversation, 1))).await;

    assert_eq!(status["journal"]["capacity_bytes"], 1500, "{status}");
    assert!(status["journal"]["used_bytes"].as_i64().unwrap() <= 1500, "{status}");
    assert_eq!(summary(&subagent_read).len(), 1, "{subagent_read}");
    assert_eq!(main_reread["reset"], true, "{main_reread}");
}

#[tokio::test]
async fn known_secret_patterns_are_masked_before_they_reach_the_journal() {
    let fixture = Fixture::start().await;
    let anthropic_key = format!("sk-ant-api03-{}", "A1b2C3d4".repeat(6));
    let github_token = format!("ghp_{}", "x9Y8z7W6".repeat(5));
    let aws_key = "AKIAIOSFODNN7EXAMPLE";
    let private_key = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----";
    let text = format!("金鑰 {anthropic_key} 與 {github_token}、{aws_key}\n{private_key}\n用 sk-learn 跑 task-runner");
    fixture.write_transcript(&[user_line("u1", &text)]);

    let result = fixture.read(None).await;
    let stored: String = std::fs::read_dir(fixture.journal_folder())
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();

    let returned = &summary(&result)[0].3;
    for secret in [anthropic_key.as_str(), github_token.as_str(), aws_key, "b3BlbnNzaC1rZXktdjEAAAAA"] {
        assert!(!returned.contains(secret), "{returned}");
        assert!(!stored.contains(secret), "{stored}");
    }
    assert!(returned.starts_with("金鑰 [REDACTED] 與 [REDACTED]、[REDACTED]\n[REDACTED]\n"), "{returned}");
    assert!(returned.ends_with("用 sk-learn 跑 task-runner"), "{returned}");
}

#[tokio::test]
async fn tool_output_is_stored_only_as_a_bounded_excerpt() {
    let fixture = Fixture::start().await;
    let long_output = "輸出行\n".repeat(3_000);
    let tool_result = json!({"type": "user", "uuid": "t1", "timestamp": "2026-12-01T08:00:02.000Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call1", "content": long_output}]}}).to_string();
    let shell_output = user_line("b1", &format!("<bash-stdout>{long_output}</bash-stdout><bash-stderr></bash-stderr>"));
    fixture.write_transcript(&[tool_result, shell_output]);

    let result = fixture.read(None).await;

    let messages: Vec<Value> = result["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| serde_json::from_str(event["message"].as_str().unwrap()).unwrap())
        .collect();
    let tool_text = messages[0]["parts"][0]["text"].as_str().unwrap();
    let shell_part = &messages[1]["parts"][0];
    assert!(tool_text.chars().count() <= 4_001, "{}", tool_text.chars().count());
    assert!(shell_part["stdout"].as_str().unwrap().chars().count() <= 4_001, "{shell_part}");
    assert_eq!(shell_part["isTruncated"], true, "{shell_part}");
}

/// 比對用的訊息摘要(角色、時間、第一段種類);id 含整行雜湊，日誌收的是剝掉圖片後的行，不拿來比。
fn message_summary(message: &Value) -> String {
    format!("{} {} {}", message["role"], message["date"], message["parts"][0]["type"])
}

/// `protocol/agent-transcript-cases.json` 裡這種解析器的第一個案例:(各行, 期望的訊息摘要，同 id 只取第一次)。
fn agent_case(parser: &str) -> (Vec<String>, Vec<String>) {
    let vectors: Value = serde_json::from_str(include_str!("../../../protocol/agent-transcript-cases.json")).unwrap();
    let case = vectors["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["agent"] == parser && case["only"].is_null())
        .unwrap_or_else(|| panic!("沒有 {parser} 的案例"));
    let lines = case["lines"].as_array().unwrap().iter().map(|line| line.as_str().unwrap().to_owned()).collect();
    let mut seen_ids: Vec<&str> = Vec::new();
    let mut summaries = Vec::new();
    for message in case["messages"].as_array().unwrap() {
        let id = message["id"].as_str().unwrap();
        if !seen_ids.contains(&id) {
            seen_ids.push(id);
            summaries.push(message_summary(message));
        }
    }
    (lines, summaries)
}

/// 以 `/` 分段接在 `root` 底下(Windows 上主機服務回報的路徑用 `\`)。
fn under(root: &Path, relative: &str) -> PathBuf {
    relative.split('/').fold(root.to_owned(), |path, segment| path.join(segment))
}

/// 以只有一個 Agent 的 snapshot 定位 `transcript` 後讀日誌，回傳 message 事件的摘要。
async fn journal_summaries_for(home: &Path, agent: &str, session_kind: &str, session_value: &str, transcript: &Path, lines: &[String]) -> Vec<String> {
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(transcript, lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
    let snapshot = json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}],
        "agents": [{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": "idle",
                    "cwd": "/Users/demo/Projects/demo",
                    "agent_session": {"source": format!("herdr:{agent}"), "agent": agent, "kind": session_kind, "value": session_value}}]
    }}});
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot)]).await;
    let service = start_file_service(
        herdr.socket.clone(),
        FileServiceOptions {
            transcripts: TranscriptEnvironment {
                home: Some(home.to_owned()),
                ..TranscriptEnvironment::default()
            },
            temporary_directory: None,
            state_directory: None,
        },
    )
    .await;
    let mut client = TestClient::connect(&service).await;
    client
        .request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;
    let located = client
        .request(json!({"type": "transcript.locate", "request_id": "r1", "session": {"kind": session_kind, "value": session_value}, "header": false}))
        .await;
    assert_eq!(located["path"], transcript.to_string_lossy().as_ref(), "{agent}:{located}");
    let result = read_journal(&mut client, transcript, None).await;
    result["events"]
        .as_array()
        .unwrap_or_else(|| panic!("{agent}:{result}"))
        .iter()
        .filter(|event| event["kind"] == "message")
        .map(|event| message_summary(&serde_json::from_str(event["message"].as_str().unwrap()).unwrap()))
        .collect()
}

#[tokio::test]
async fn each_agent_is_journaled_with_its_own_transcript_parser() {
    const CODEX_SESSION: &str = "019a5b2c-0000-7000-8000-000000000042";
    const GROK_SESSION: &str = "0000a0c0-0000-4000-8000-000000000001";
    for (agent, parser) in [
        ("codex", "codex"),
        ("grok", "grok"),
        ("agy", "antigravity"),
        ("pi", "pi-journal"),
        ("omp", "pi-journal"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let (session_kind, session_value, transcript) = match agent {
            "codex" => (
                "id",
                CODEX_SESSION.to_owned(),
                under(
                    home.path(),
                    &format!(".codex/sessions/2026/11/14/rollout-2026-11-14T09-00-00-{CODEX_SESSION}.jsonl"),
                ),
            ),
            "grok" => (
                "id",
                GROK_SESSION.to_owned(),
                under(home.path(), &format!(".grok/sessions/demo/{GROK_SESSION}/updates.jsonl")),
            ),
            _ => {
                let transcript = under(home.path(), &format!("{agent}/session.jsonl"));
                ("path", transcript.to_string_lossy().into_owned(), transcript)
            }
        };
        let (lines, expected) = agent_case(parser);

        let journaled = journal_summaries_for(home.path(), agent, session_kind, &session_value, &transcript, &lines).await;

        assert!(!expected.is_empty(), "{parser} 案例沒有訊息");
        assert_eq!(journaled, expected, "{agent}");
    }
}
