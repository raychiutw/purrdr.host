//! 對話紀錄(#59):主機服務依 herdr snapshot 的 agent_session 定位對話紀錄，讀視窗並追蹤尾端推給 app。
//! 以真正的 WebSocket client 連上主機服務，背後是回放錄製 snapshot 的假 herdr 與暫存家目錄裡的對話紀錄。

use crate::support;
use crate::support::HANG_LIMIT;

use std::path::{Path, PathBuf};

use purrdr_host_service::transcript::{self, LongLineScan, Record, Tail, TranscriptEnvironment};
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

/// 錄製 snapshot 裡 `w1:p6` 的 Claude Code session 與它的 cwd 轉成的專案資料夾。
const CLAUDE_SESSION: &str = "00000000-0000-0000-0000-000000000001";
const CLAUDE_PROJECT_FOLDER: &str = "-Users-demo-Projects-garden-journal";

struct Fixture {
    home: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start(snapshot: Value) -> Fixture {
        Fixture::start_in(tempfile::tempdir().unwrap(), snapshot).await
    }

    /// `home` 是對話紀錄的家目錄。
    async fn start_in(home: TempDir, snapshot: Value) -> Fixture {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot)]).await;
        let service = start_service_with_transcripts(
            herdr.socket.clone(),
            TranscriptEnvironment {
                home: Some(home.path().to_owned()),
                ..TranscriptEnvironment::default()
            },
        )
        .await;
        Fixture { home, _herdr: herdr, service }
    }

    async fn recorded_snapshot() -> Fixture {
        Fixture::start(recorded("session.snapshot.ndjson")).await
    }

    /// 在暫存家目錄寫一個檔案(含上層資料夾)。
    fn write(&self, relative: &str, content: &str) -> PathBuf {
        write_file(self.home.path(), relative, content)
    }

    fn claude_transcript(&self, content: &str) -> PathBuf {
        self.write(&format!(".claude/projects/{CLAUDE_PROJECT_FOLDER}/{CLAUDE_SESSION}.jsonl"), content)
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        assert_eq!(welcome["type"], "welcome");
        client
    }
}

/// 在 `root` 底下寫一個檔案(含上層資料夾)。
fn write_file(root: &Path, relative: &str, content: &str) -> PathBuf {
    // 逐段 join:Windows 上與主機服務回報的路徑一樣都是 `\`。
    let path = relative.split('/').fold(root.to_owned(), |path, component| path.join(component));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    path
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn locate(request_id: &str, kind: &str, value: &str) -> Value {
    json!({"type": "transcript.locate", "request_id": request_id, "session": {"kind": kind, "value": value}, "header": false})
}

#[tokio::test]
async fn locate_finds_the_claude_transcript_of_a_session_herdr_reports() {
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{\"a\":1}\n{\"b\":2}\n");
    let mut client = fixture.client().await;

    let reply = client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    assert_eq!(
        reply,
        json!({"type": "transcript.locate.result", "request_id": "r1", "path": path_text(&transcript), "size": 16})
    );
}

#[tokio::test]
async fn locate_rejects_sessions_herdr_does_not_report() {
    let fixture = Fixture::recorded_snapshot().await;
    fixture.write(".claude/projects/-tmp/secret.jsonl", "{}\n");
    let mut client = fixture.client().await;

    let reply = client.request(locate("r1", "id", "secret")).await;

    assert_eq!(reply["code"], "transcript_not_allowed");
    assert_eq!(reply["request_id"], "r1");
}

#[tokio::test]
async fn locate_reports_absent_before_the_first_prompt_writes_the_transcript() {
    let fixture = Fixture::recorded_snapshot().await;
    let mut client = fixture.client().await;

    let reply = client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    assert_eq!(reply["code"], "transcript_absent");
}

#[tokio::test]
async fn locate_falls_back_to_the_same_session_file_in_another_project_folder() {
    // worktree:Claude 以 worktree 的 cwd 建資料夾，herdr 回報的 cwd 是主資料夾(行為規格 §4.1)。
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.write(
        &format!(".claude/projects/-Users-demo-Projects-garden-journal-wt/{CLAUDE_SESSION}.jsonl"),
        "{}\n",
    );
    let mut client = fixture.client().await;

    let reply = client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    assert_eq!(reply["path"], path_text(&transcript));
}

/// 只有一個 agent 的 snapshot。
fn snapshot_with(agent: &str, kind: &str, value: &str) -> Value {
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}],
        "agents": [{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": "idle",
                    "cwd": "/Users/demo/Projects/demo",
                    "agent_session": {"source": format!("herdr:{agent}"), "agent": agent, "kind": kind, "value": value}}]
    }}})
}

const CODEX_SESSION: &str = "019a5b2c-0000-7000-8000-000000000042";

#[tokio::test]
async fn locate_finds_the_codex_rollout_and_returns_its_header() {
    let fixture = Fixture::start(snapshot_with("codex", "id", CODEX_SESSION)).await;
    let meta = format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{CODEX_SESSION}\"}}}}");
    let rollout = fixture.write(
        &format!(".codex/sessions/2026/11/17/rollout-2026-11-17T10-00-00-{CODEX_SESSION}.jsonl"),
        &format!("{meta}\n{{\"n\":2}}\n{{\"n\":3}}\n"),
    );
    let mut client = fixture.client().await;

    let reply = client
        .request(json!({"type": "transcript.locate", "request_id": "r1", "session": {"kind": "id", "value": CODEX_SESSION}, "header": true}))
        .await;

    assert_eq!(reply["path"], path_text(&rollout));
    assert_eq!(reply["header"], json!([meta, "{\"n\":2}"]));
}

#[tokio::test]
async fn locate_refuses_to_guess_between_codex_rollouts_and_reports_compressed_ones() {
    let ambiguous = Fixture::start(snapshot_with("codex", "id", CODEX_SESSION)).await;
    ambiguous.write(&format!(".codex/sessions/2026/11/17/rollout-a-{CODEX_SESSION}.jsonl"), "{}\n");
    ambiguous.write(&format!(".codex/archived_sessions/rollout-b-{CODEX_SESSION}_7.jsonl"), "{}\n");
    let compressed = Fixture::start(snapshot_with("codex", "id", CODEX_SESSION)).await;
    compressed.write(&format!(".codex/sessions/2026/11/10/rollout-a-{CODEX_SESSION}.jsonl.zst"), "zstd");

    let ambiguous_reply = ambiguous.client().await.request(locate("r1", "id", CODEX_SESSION)).await;
    let compressed_reply = compressed.client().await.request(locate("r1", "id", CODEX_SESSION)).await;

    assert_eq!(ambiguous_reply["code"], "transcript_ambiguous");
    assert_eq!(compressed_reply["code"], "transcript_compressed");
}

/// Codex rollout 的第一行(session_meta);cwd 是 pane 的工作目錄(snapshot_with 的 cwd)。
fn codex_meta(cwd: &str, timestamp: &str) -> String {
    format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{CODEX_SESSION}\",\"cwd\":\"{cwd}\",\"timestamp\":\"{timestamp}\"}}}}\n{{\"n\":2}}\n")
}

#[tokio::test]
async fn locate_picks_the_codex_rollout_whose_header_cwd_matches_the_pane() {
    let fixture = Fixture::start(snapshot_with("codex", "id", CODEX_SESSION)).await;
    fixture.write(
        &format!(".codex/sessions/2026/11/17/rollout-a-{CODEX_SESSION}.jsonl"),
        &codex_meta("/Users/demo/Projects/other", "2026-11-17T10:00:00Z"),
    );
    let wanted = fixture.write(
        &format!(".codex/archived_sessions/rollout-b-{CODEX_SESSION}_7.jsonl"),
        &codex_meta("/Users/demo/Projects/demo", "2026-11-17T09:00:00Z"),
    );

    let reply = fixture.client().await.request(locate("r1", "id", CODEX_SESSION)).await;

    assert_eq!(reply["path"], path_text(&wanted), "{reply}");
}

#[tokio::test]
async fn locate_picks_the_newest_codex_rollout_when_cwd_cannot_tell_them_apart() {
    let fixture = Fixture::start(snapshot_with("codex", "id", CODEX_SESSION)).await;
    fixture.write(
        &format!(".codex/sessions/2026/11/17/rollout-a-{CODEX_SESSION}.jsonl"),
        &codex_meta("/Users/demo/Projects/demo", "2026-11-17T09:00:00Z"),
    );
    let newest = fixture.write(
        &format!(".codex/sessions/2026/11/18/rollout-b-{CODEX_SESSION}_7.jsonl"),
        &codex_meta("/Users/demo/Projects/demo", "2026-11-18T09:00:00Z"),
    );

    let reply = fixture.client().await.request(locate("r1", "id", CODEX_SESSION)).await;

    assert_eq!(reply["path"], path_text(&newest), "{reply}");
}

#[tokio::test]
async fn locate_stays_ambiguous_when_no_codex_rollout_has_the_pane_cwd() {
    let fixture = Fixture::start(snapshot_with("codex", "id", CODEX_SESSION)).await;
    fixture.write(
        &format!(".codex/sessions/2026/11/17/rollout-a-{CODEX_SESSION}.jsonl"),
        &codex_meta("/Users/demo/Projects/other", "2026-11-17T09:00:00Z"),
    );
    fixture.write(
        &format!(".codex/sessions/2026/11/18/rollout-b-{CODEX_SESSION}_7.jsonl"),
        &codex_meta("/Users/demo/Projects/elsewhere", "2026-11-18T09:00:00Z"),
    );

    let reply = fixture.client().await.request(locate("r1", "id", CODEX_SESSION)).await;

    assert_eq!(reply["code"], "transcript_ambiguous", "{reply}");
}

#[tokio::test]
async fn locate_falls_back_to_the_newest_codex_rollout_when_no_header_has_a_cwd() {
    let fixture = Fixture::start(snapshot_with("codex", "id", CODEX_SESSION)).await;
    let without_cwd = |timestamp: &str| format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{CODEX_SESSION}\",\"timestamp\":\"{timestamp}\"}}}}\n");
    fixture.write(
        &format!(".codex/sessions/2026/11/17/rollout-a-{CODEX_SESSION}.jsonl"),
        &without_cwd("2026-11-17T09:00:00Z"),
    );
    let newest = fixture.write(
        &format!(".codex/sessions/2026/11/18/rollout-b-{CODEX_SESSION}_7.jsonl"),
        &without_cwd("2026-11-18T09:00:00Z"),
    );

    let reply = fixture.client().await.request(locate("r1", "id", CODEX_SESSION)).await;

    assert_eq!(reply["path"], path_text(&newest), "{reply}");
}

#[tokio::test]
async fn locate_stays_ambiguous_for_codex_rollouts_that_are_indistinguishable() {
    let fixture = Fixture::start(snapshot_with("codex", "id", CODEX_SESSION)).await;
    let same = codex_meta("/Users/demo/Projects/demo", "2026-11-17T09:00:00Z");
    fixture.write(&format!(".codex/sessions/2026/11/17/rollout-a-{CODEX_SESSION}.jsonl"), &same);
    fixture.write(&format!(".codex/sessions/2026/11/17/rollout-b-{CODEX_SESSION}_7.jsonl"), &same);

    let reply = fixture.client().await.request(locate("r1", "id", CODEX_SESSION)).await;

    assert_eq!(reply["code"], "transcript_ambiguous");
}

const GROK_SESSION: &str = "0198a1b2-0000-7000-8000-00000000g001";

#[tokio::test]
async fn locate_finds_the_grok_updates_log_of_a_session_id() {
    let fixture = Fixture::start(snapshot_with("grok", "id", GROK_SESSION)).await;
    let updates = fixture.write(&format!(".grok/sessions/%2FUsers%2Fdemo/{GROK_SESSION}/updates.jsonl"), "{}\n");

    let reply = fixture.client().await.request(locate("r1", "id", GROK_SESSION)).await;

    assert_eq!(reply["path"], path_text(&updates), "{reply}");
}

#[tokio::test]
async fn locate_reports_grok_absent_and_ambiguous_sessions_apart_from_unsupported_agents() {
    let absent = Fixture::start(snapshot_with("grok", "id", GROK_SESSION)).await;
    let ambiguous = Fixture::start(snapshot_with("grok", "id", GROK_SESSION)).await;
    ambiguous.write(&format!(".grok/sessions/a/{GROK_SESSION}/updates.jsonl"), "{}\n");
    ambiguous.write(&format!(".grok/sessions/b/{GROK_SESSION}/updates.jsonl"), "{}\n");
    let unsupported = Fixture::start(snapshot_with("mystery", "id", "abc")).await;
    let path_kind = Fixture::start(snapshot_with("grok", "path", "/tmp/x.jsonl")).await;

    let absent_reply = absent.client().await.request(locate("r1", "id", GROK_SESSION)).await;
    let ambiguous_reply = ambiguous.client().await.request(locate("r1", "id", GROK_SESSION)).await;
    let unsupported_reply = unsupported.client().await.request(locate("r1", "id", "abc")).await;
    let path_reply = path_kind.client().await.request(locate("r1", "path", "/tmp/x.jsonl")).await;

    assert_eq!(absent_reply["code"], "transcript_absent", "{absent_reply}");
    assert_eq!(ambiguous_reply["code"], "transcript_ambiguous");
    assert_eq!(unsupported_reply["code"], "transcript_unsupported");
    assert_eq!(path_reply["code"], "transcript_not_allowed");
}

#[tokio::test]
async fn locate_uses_the_path_an_antigravity_or_pi_integration_reports() {
    let home = tempfile::tempdir().unwrap();
    let journal = write_file(home.path(), "pi/sessions/2026-11-17_abc.jsonl", "{}\n");
    let fixture = Fixture::start_in(home, snapshot_with("pi", "path", &path_text(&journal))).await;
    let mut client = fixture.client().await;

    let reply = client.request(locate("r1", "path", &path_text(&journal))).await;

    assert_eq!(reply["path"], path_text(&journal));
    assert_eq!(reply["size"], 3);
}

#[tokio::test]
async fn locate_finds_the_antigravity_transcript_of_a_session_id() {
    let fixture = Fixture::start(snapshot_with("agy", "id", "abc-123")).await;
    let transcript = fixture.write(".gemini/antigravity-cli/brain/abc-123/.system_generated/logs/transcript.jsonl", "{}\n");

    let reply = fixture.client().await.request(locate("r1", "id", "abc-123")).await;

    assert_eq!(reply["path"], path_text(&transcript));
}

#[tokio::test]
async fn locate_rejects_unsafe_session_references_even_when_herdr_reports_them() {
    let traversal = Fixture::start(snapshot_with("claude", "id", "../../etc")).await;
    let claude_path = Fixture::start(snapshot_with("claude", "path", "/etc/passwd.jsonl")).await;
    let not_jsonl = Fixture::start(snapshot_with("pi", "path", "/etc/passwd")).await;
    let dot_dot = Fixture::start(snapshot_with("agy", "path", "/home/demo/../../etc/x.jsonl")).await;

    let replies = [
        traversal.client().await.request(locate("r1", "id", "../../etc")).await,
        claude_path.client().await.request(locate("r1", "path", "/etc/passwd.jsonl")).await,
        not_jsonl.client().await.request(locate("r1", "path", "/etc/passwd")).await,
        dot_dot.client().await.request(locate("r1", "path", "/home/demo/../../etc/x.jsonl")).await,
    ];

    for reply in replies {
        assert_eq!(reply["code"], "transcript_not_allowed", "{reply}");
    }
}

#[tokio::test]
async fn locate_reports_agents_whose_transcripts_the_host_service_cannot_read_yet() {
    let fixture = Fixture::start(snapshot_with("gemini", "id", "abc-1")).await;

    let reply = fixture.client().await.request(locate("r1", "id", "abc-1")).await;

    assert_eq!(reply["code"], "transcript_unsupported");
}

fn window(request_id: &str, path: &str, end: u64, lines: u64) -> Value {
    json!({"type": "transcript.window", "request_id": request_id, "path": path, "end": end, "lines": lines})
}

#[tokio::test]
async fn window_reads_the_last_lines_with_raw_lengths_and_images_stripped() {
    let fixture = Fixture::recorded_snapshot().await;
    let image = "A".repeat(200);
    let second = format!("{{\"image\":\"{image}\",\"uri\":\"data:image/png;base64,iVBOR\"}}");
    let content = format!("{{\"n\":1}}\n{second}\n{{\"n\":3}}\n{{\"partial\"");
    let transcript = fixture.claude_transcript(&content);
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    let reply = client.request(window("r2", &path_text(&transcript), content.len() as u64, 2)).await;

    let second_start = "{\"n\":1}\n".len();
    let complete_end = content.len() - "{\"partial\"".len();
    assert_eq!(
        reply,
        json!({
            "type": "transcript.window.result",
            "request_id": "r2",
            "start": second_start,
            "end": complete_end,
            "records": [
                {"length": second.len(), "text": "{\"image\":\"\",\"uri\":\"\"}"},
                {"length": 7, "text": "{\"n\":3}"}
            ]
        })
    );
}

#[tokio::test]
async fn window_grows_its_chunk_until_it_has_enough_lines() {
    let fixture = Fixture::recorded_snapshot().await;
    let content: String = (0..2000)
        .map(|index| format!("{{\"line\":{index:05},\"pad\":\"{}\"}}\n", "x".repeat(4000)))
        .collect();
    let transcript = fixture.claude_transcript(&content);
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    let reply = client.request(window("r2", &path_text(&transcript), content.len() as u64, 1500)).await;

    let records = reply["records"].as_array().unwrap();
    assert_eq!(records.len(), 1500);
    assert!(records[0]["text"].as_str().unwrap().starts_with("{\"line\":00500"));
    assert_eq!(reply["end"], content.len());
}

fn window_with_max_bytes(request_id: &str, path: &str, end: u64, lines: u64, max_bytes: u64) -> Value {
    let mut request = window(request_id, path, end, lines);
    request["max_bytes"] = json!(max_bytes);
    request
}

/// `n` 行，每行 20 bytes(含換行)。
fn twenty_byte_lines(count: usize) -> String {
    (0..count).map(|index| format!("{{\"n\":{index:05},\"ppp\":1}}\n")).collect()
}

#[tokio::test]
async fn window_with_max_bytes_returns_only_complete_lines_within_that_many_bytes() {
    let fixture = Fixture::recorded_snapshot().await;
    let content = twenty_byte_lines(100);
    assert_eq!(content.len(), 2000);
    let transcript = fixture.claude_transcript(&content);
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;
    let path = path_text(&transcript);

    let within = client.request(window_with_max_bytes("r2", &path, 2000, 40, 65)).await;
    let fewer_lines = client.request(window_with_max_bytes("r3", &path, 2000, 2, 65)).await;

    // 最後 65 bytes 裡第一段是被切斷的行，不算:剩 3 行完整的行(60 bytes),少於要求的 40 行。
    assert_eq!(within["start"], 1940, "{within}");
    assert_eq!(within["end"], 2000);
    let texts: Vec<&str> = within["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["{\"n\":00097,\"ppp\":1}", "{\"n\":00098,\"ppp\":1}", "{\"n\":00099,\"ppp\":1}"]);
    assert_eq!(fewer_lines["start"], 1960, "{fewer_lines}");
    assert_eq!(fewer_lines["records"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn window_with_max_bytes_smaller_than_the_last_line_is_empty() {
    let fixture = Fixture::recorded_snapshot().await;
    let content = twenty_byte_lines(3);
    let transcript = fixture.claude_transcript(&content);
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    let reply = client.request(window_with_max_bytes("r2", &path_text(&transcript), 60, 40, 10)).await;
    let zero = client.request(window_with_max_bytes("r3", &path_text(&transcript), 60, 40, 0)).await;

    // 一行都放不下：範圍是空的(start == end,app 再以 lines: 1 放寬)。
    assert_eq!(reply["records"], json!([]), "{reply}");
    assert_eq!(reply["start"], reply["end"]);
    assert_eq!(reply["end"], 60);
    assert_eq!(zero["code"], "invalid_message", "{zero}");
}

#[tokio::test]
async fn window_with_max_bytes_keeps_a_line_that_exactly_fits() {
    let fixture = Fixture::recorded_snapshot().await;
    let content = "{\"a\":1}\n{\"bb\":2}\n";
    let transcript = fixture.claude_transcript(content);
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    // 上限剛好是最後一行(含換行)的長度：範圍起點前一個 byte 是換行，第一段就是完整的行。
    let reply = client
        .request(window_with_max_bytes("r2", &path_text(&transcript), content.len() as u64, 40, 9))
        .await;

    assert_eq!(reply["records"], json!([{"length": 8, "text": "{\"bb\":2}"}]), "{reply}");
    assert_eq!(reply["start"], 8);
}

#[tokio::test]
async fn window_with_max_bytes_does_not_grow_past_the_limit() {
    let fixture = Fixture::recorded_snapshot().await;
    let content: String = (0..2000)
        .map(|index| format!("{{\"line\":{index:05},\"pad\":\"{}\"}}\n", "x".repeat(4000)))
        .collect();
    let transcript = fixture.claude_transcript(&content);
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    let reply = client
        .request(window_with_max_bytes("r2", &path_text(&transcript), content.len() as u64, 1500, 65_536))
        .await;

    let records = reply["records"].as_array().unwrap();
    let total: u64 = records.iter().map(|record| record["length"].as_u64().unwrap() + 1).sum();
    assert!(total <= 65_536, "{total}");
    assert_eq!(records.len(), 16, "65536 bytes 放得下 16 行 4024 bytes 的行");
    assert_eq!(reply["end"], content.len());
}

#[tokio::test]
async fn window_refuses_paths_this_connection_did_not_locate() {
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{}\n");
    let secret = fixture.write("secret.jsonl", "{\"token\":\"x\"}\n");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    let reply = client.request(window("r2", &path_text(&secret), 14, 10)).await;
    let other_connection = fixture.client().await.request(window("r3", &path_text(&transcript), 3, 10)).await;

    assert_eq!(reply["code"], "transcript_not_allowed");
    assert_eq!(other_connection["code"], "transcript_not_allowed");
}

fn follow(request_id: &str, stream_id: &str, path: &str, from: usize, limit: usize) -> Value {
    json!({"type": "transcript.follow", "request_id": request_id, "stream_id": stream_id, "path": path, "from": from, "limit": limit})
}

fn append(path: &Path, text: &str) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

#[tokio::test]
async fn follow_returns_lines_after_the_cursor_then_pushes_new_complete_lines() {
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{\"n\":1}\n{\"n\":2}\n");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    let started = client.request(follow("r2", "s1", &path_text(&transcript), 8, 65536)).await;
    append(&transcript, "{\"n\":3}\n{\"n\":");
    let first_push = client.receive().await;
    append(&transcript, "4}\n");
    let second_push = client.receive().await;

    assert_eq!(
        started,
        json!({"type": "transcript.follow.result", "request_id": "r2", "stream_id": "s1", "size": 16, "start": 8,
               "records": [{"length": 7, "text": "{\"n\":2}"}]})
    );
    assert_eq!(
        first_push,
        json!({"type": "transcript.update", "stream_id": "s1", "size": 29, "start": 16, "records": [{"length": 7, "text": "{\"n\":3}"}]})
    );
    assert_eq!(
        second_push,
        json!({"type": "transcript.update", "stream_id": "s1", "size": 32, "start": 24, "records": [{"length": 7, "text": "{\"n\":4}"}]})
    );
}

#[tokio::test]
async fn follow_ends_with_shrank_when_the_transcript_is_replaced_by_a_shorter_one() {
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{\"n\":1}\n{\"n\":2}\n");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;
    client.request(follow("r2", "s1", &path_text(&transcript), 16, 65536)).await;

    std::fs::write(&transcript, "{}\n").unwrap();
    let ended = client.receive().await;

    assert_eq!(
        ended,
        json!({"type": "transcript.update", "stream_id": "s1", "size": 3, "start": 16, "records": [], "ended": "shrank"})
    );
}

#[tokio::test]
async fn follow_ends_with_replaced_when_the_transcript_is_replaced_by_one_of_the_same_length() {
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{\"n\":1}\n{\"n\":2}\n");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;
    client.request(follow("r2", "s1", &path_text(&transcript), 16, 65536)).await;

    std::fs::write(&transcript, "{\"m\":1}\n{\"m\":2}\n").unwrap();
    let ended = client.receive().await;

    assert_eq!(
        ended,
        json!({"type": "transcript.update", "stream_id": "s1", "size": 16, "start": 16, "records": [], "ended": "replaced"})
    );
}

#[tokio::test]
async fn follow_ends_with_replaced_instead_of_pushing_lines_of_a_longer_replacement() {
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{\"n\":1}\n{\"n\":2}\n");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;
    client.request(follow("r2", "s1", &path_text(&transcript), 16, 65536)).await;

    std::fs::write(&transcript, "{\"m\":1}\n{\"m\":2}\n{\"m\":3}\n").unwrap();
    let ended = client.receive().await;

    assert_eq!(
        ended,
        json!({"type": "transcript.update", "stream_id": "s1", "size": 24, "start": 16, "records": [], "ended": "replaced"})
    );
}

#[tokio::test]
async fn follow_that_starts_far_behind_sends_from_the_cursor_in_chunks_within_the_limit() {
    // #173:與 SSH 的分段接著讀(#130)相同：落後超過 limit 不結束追蹤，每次送不超過 limit 的完整行，接著送下一段。
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    let started = client.request(follow("r2", "s1", &path_text(&transcript), 0, 16)).await;
    let next_chunk = client.receive().await;

    assert_eq!(
        started,
        json!({"type": "transcript.follow.result", "request_id": "r2", "stream_id": "s1", "size": 24, "start": 0,
               "records": [{"length": 7, "text": "{\"n\":1}"}, {"length": 7, "text": "{\"n\":2}"}]})
    );
    assert_eq!(
        next_chunk,
        json!({"type": "transcript.update", "stream_id": "s1", "size": 24, "start": 16, "records": [{"length": 7, "text": "{\"n\":3}"}]})
    );
}

#[tokio::test]
async fn follow_sends_a_line_longer_than_the_limit_truncated_and_moves_past_it() {
    // 第一行就超過 limit:只送那一行，剝除圖片後的內容截短到 limit bytes,長度照原始長度(游標照樣前進，不卡住)。
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{\"long\":\"abcdefghijklmnopqrstuvwxyz\"}\n{\"n\":2}\n");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    let started = client.request(follow("r2", "s1", &path_text(&transcript), 0, 10)).await;
    let next_chunk = client.receive().await;

    assert_eq!(
        started,
        json!({"type": "transcript.follow.result", "request_id": "r2", "stream_id": "s1", "size": 46, "start": 0,
               "records": [{"length": 37, "text": "{\"long\":\"a"}]})
    );
    assert_eq!(
        next_chunk,
        json!({"type": "transcript.update", "stream_id": "s1", "size": 46, "start": 38, "records": [{"length": 7, "text": "{\"n\":2}"}]})
    );
}

#[tokio::test]
async fn follow_waits_for_a_long_line_to_finish_before_sending_it_truncated() {
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{\"long\":\"abcdefghijklmnopqrstuvwxyz");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    let started = client.request(follow("r2", "s1", &path_text(&transcript), 0, 10)).await;
    append(&transcript, "\"}\n");
    let finished = client.receive().await;

    assert_eq!(
        started,
        json!({"type": "transcript.follow.result", "request_id": "r2", "stream_id": "s1", "size": 35, "start": 0, "records": []})
    );
    assert_eq!(
        finished,
        json!({"type": "transcript.update", "stream_id": "s1", "size": 38, "start": 0, "records": [{"length": 37, "text": "{\"long\":\"a"}]})
    );
}

#[tokio::test]
async fn follow_truncates_a_long_line_after_stripping_images() {
    // 與 SSH 腳本相同：先剝除圖片再截短(原始 217 bytes 超過上限，剝除後 17 bytes 不必截)。
    let fixture = Fixture::recorded_snapshot().await;
    let image = "A".repeat(200);
    let transcript = fixture.claude_transcript(&format!("{{\"i\":\"{image}\",\"t\":\"ok\"}}\n"));
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;

    let started = client.request(follow("r2", "s1", &path_text(&transcript), 0, 20)).await;

    assert_eq!(started["records"], json!([{"length": 217, "text": "{\"i\":\"\",\"t\":\"ok\"}"}]));
    assert_eq!(started.get("ended"), None);
}

#[tokio::test]
async fn unfollow_stops_pushing_updates() {
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{\"n\":1}\n");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;
    client.request(follow("r2", "s1", &path_text(&transcript), 8, 65536)).await;

    let stopped = client
        .request(json!({"type": "transcript.unfollow", "request_id": "r3", "stream_id": "s1"}))
        .await;
    append(&transcript, "{\"n\":2}\n");
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let next = client.request(json!({"type": "agents.list", "request_id": "r4"})).await;

    assert_eq!(stopped, json!({"type": "transcript.unfollow.result", "request_id": "r3"}));
    assert_eq!(next["type"], "agents.list.result");
}

#[tokio::test]
async fn follow_refuses_paths_this_connection_did_not_locate() {
    let fixture = Fixture::recorded_snapshot().await;
    let secret = fixture.write("secret.jsonl", "{\"token\":\"x\"}\n");
    let mut client = fixture.client().await;

    let reply = client.request(follow("r1", "s1", &path_text(&secret), 0, 65536)).await;

    assert_eq!(reply["code"], "transcript_not_allowed");
}

/// 一行約 256 KiB 的對話紀錄(換行另計);文字有空白，不會被當成 base64 圖片剝掉。
fn large_line(index: usize) -> String {
    format!("{{\"n\":{index},\"t\":\"{}\"}}\n", "lorem ipsum ".repeat((256 << 10) / 12))
}

/// 讀 transcript.update 直到結束或收滿 `expected_bytes`;回傳收到的總行長與結束原因，並檢查各段首尾相接。
async fn read_updates(client: &mut TestClient, mut cursor: u64, expected_bytes: Option<u64>) -> (u64, Option<String>) {
    let mut delivered = 0;
    loop {
        let update = client.receive_within(HANG_LIMIT).await;
        assert_eq!(update["type"], "transcript.update");
        assert_eq!(update["start"].as_u64(), Some(cursor), "內容不缺：每段從上一段結束的位置開始");
        for record in update["records"].as_array().unwrap() {
            let length = record["length"].as_u64().unwrap();
            delivered += length + 1;
            cursor += length + 1;
        }
        if let Some(ended) = update["ended"].as_str() {
            return (delivered, Some(ended.to_owned()));
        }
        if expected_bytes.is_some_and(|expected| delivered >= expected) {
            return (delivered, None);
        }
    }
}

#[tokio::test]
async fn an_app_that_falls_behind_a_followed_transcript_gets_every_line_once_it_reads_again() {
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{}\n");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;
    client.request(follow("r2", "s1", &path_text(&transcript), 3, 1 << 20)).await;

    // 超過每訂閱 8 MiB 的量，app 這段時間不讀。
    let appended: String = (0..40).map(large_line).collect();
    append(&transcript, &appended);
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let (delivered, ended) = read_updates(&mut client, 3, Some(appended.len() as u64)).await;

    assert_eq!(ended, None);
    assert_eq!(delivered, appended.len() as u64);
}

#[tokio::test]
async fn the_host_does_not_read_a_followed_transcript_far_ahead_of_an_app_that_stopped_reading() {
    const APPENDED_LINES: usize = 192;
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{}\n");
    // 固定小的接收緩衝：不然 TCP 自動調整(Linux 可到 32 MiB)會替主機服務吸掉大半的量。
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(64 << 10).unwrap();
    let tcp = socket.connect(fixture.service.local_addr()).await.unwrap();
    let mut client = TestClient::handshake(&fixture.service, Some(&fixture.service.device_token), Box::new(tcp), None).await;
    client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;
    client.request(follow("r2", "s1", &path_text(&transcript), 3, 4 << 20)).await;

    // 48 MiB:沒有上限時主機服務幾秒內就全部讀進記憶體排隊;有上限時停在約 20 MiB(待送 8 MiB 加讀到一半與 TCP 緩衝)。
    append(&transcript, &(0..APPENDED_LINES).map(large_line).collect::<String>());
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    std::fs::write(&transcript, "{}\n").unwrap();
    let (delivered, ended) = read_updates(&mut client, 3, None).await;

    println!("app 停讀時對話紀錄長了 48 MiB,恢復後先收到 {} MiB 才看到檔案變小", delivered >> 20);
    assert_eq!(ended.as_deref(), Some("shrank"));
    assert!(delivered < 36 << 20, "主機服務先讀了 {} MiB 排隊，待送沒有上限", delivered >> 20);
}

#[tokio::test]
async fn two_streams_on_one_connection_are_followed_independently() {
    let fixture = Fixture::recorded_snapshot().await;
    let transcript = fixture.claude_transcript("{\"n\":1}\n");
    let mut client = fixture.client().await;
    client.request(locate("r1", "id", CLAUDE_SESSION)).await;
    client.request(follow("r2", "first", &path_text(&transcript), 8, 65536)).await;
    client.request(follow("r3", "second", &path_text(&transcript), 0, 65536)).await;
    client
        .request(json!({"type": "transcript.unfollow", "request_id": "r4", "stream_id": "second"}))
        .await;

    append(&transcript, "{\"n\":2}\n");
    let pushed = client.receive().await;
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let next = client.request(json!({"type": "agents.list", "request_id": "r5"})).await;

    assert_eq!(pushed["stream_id"], "first");
    assert_eq!(next["type"], "agents.list.result");
}

// MARK: - 超過上限的單行(直接呼叫 `transcript::tail`)

/// `tail` 的一次檢查：回傳這次的紀錄與新游標。
fn check(path: &Path, from: u64, limit: u64, anchor: &[u8], scan: &mut LongLineScan) -> (Vec<Record>, u64) {
    match transcript::tail(path, from, limit, anchor, scan).expect("讀得到對話紀錄") {
        Tail::Lines { chunk, .. } => (chunk.records, chunk.end),
        other => panic!("不該是 {other:?}"),
    }
}

fn write_raw(path: &Path, bytes: &[u8]) {
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(bytes).unwrap();
}

#[test]
fn tail_resumes_an_unfinished_long_line_from_where_it_stopped_scanning() {
    // 那一行還沒寫完時，下一次檢查從掃描到的位置接著找換行，不從頭重讀(每 250ms 一次)。
    // 從外面看得到的證據：在已掃描過的範圍裡改寫出一個換行，接著讀時看不到它，行尾仍是後來寫的換行。
    let home = TempDir::new().unwrap();
    let path = write_file(home.path(), "t.jsonl", "");
    // 不是 base64 字元(否則整串會被當成圖片剝除)。
    let body = "-".repeat(3 << 20);
    write_raw(&path, format!("{{\"long\":\"{body}").as_bytes());
    let mut scan = LongLineScan::default();

    let (records, cursor) = check(&path, 0, 10, &[], &mut scan);
    assert!(records.is_empty());
    assert_eq!(cursor, 0, "還沒寫完：游標不動");
    let size = std::fs::metadata(&path).unwrap().len();
    assert_eq!(scan.scanned(), Some(size), "記住掃描到檔尾");

    {
        use std::io::{Seek, SeekFrom, Write};
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(1 << 20)).unwrap();
        file.write_all(b"\n").unwrap();
    }
    write_raw(&path, b"\"}\n");
    let (records, cursor) = check(&path, 0, 10, &[], &mut scan);

    let length = size + 2;
    assert_eq!(
        records,
        vec![Record {
            length,
            text: "{\"long\":\"-".to_owned()
        }]
    );
    assert_eq!(cursor, length + 1);
    assert_eq!(scan.scanned(), None, "送出後不再有進行中的超長行");
}

#[test]
fn tail_keeps_only_about_the_limit_of_an_unfinished_long_line_in_memory() {
    // 幾 MB 的圖片行還沒寫完：記憶體只留截短後的內容與還沒決定的引號字串，不留整行。
    let home = TempDir::new().unwrap();
    let path = write_file(home.path(), "t.jsonl", "");
    let image = "A".repeat(3 << 20);
    write_raw(&path, format!("{{\"i\":\"{image}").as_bytes());
    let mut scan = LongLineScan::default();

    let (records, _) = check(&path, 0, 64, &[], &mut scan);
    assert!(records.is_empty());
    assert!(scan.scanned().is_some(), "還沒寫完的超長行要記住掃描進度");
    // 上限是 limit 與判斷 base64 圖片所需的 128 bytes 取大，再加幾個 byte 的狀態。
    assert!(scan.retained_bytes() <= 256, "留了 {} bytes", scan.retained_bytes());

    write_raw(&path, b"\",\"t\":\"ok\"}\n");
    let (records, _) = check(&path, 0, 64, &[], &mut scan);
    let length = (image.len() + 17) as u64;
    assert_eq!(
        records,
        vec![Record {
            length,
            text: "{\"i\":\"\",\"t\":\"ok\"}".to_owned()
        }]
    );
}

#[test]
fn tail_strips_images_of_a_long_line_written_in_parts_like_the_whole_line() {
    // 分次寫完的超長行：結果與整行剝除圖片後截短相同(與 SSH 腳本一致)，圖片後面的內容也看得到。
    let home = TempDir::new().unwrap();
    let path = write_file(home.path(), "t.jsonl", "");
    let line = format!(
        "{{\"u\":\"data:image/png;base64,{}\",\"b\":\"{}\",\"t\":\"{}\"}}",
        "B".repeat(2 << 20),
        "C".repeat(300),
        "x".repeat(100)
    );
    let (first, rest) = line.split_at((1 << 20) + 5);
    write_raw(&path, first.as_bytes());
    let mut scan = LongLineScan::default();
    assert!(check(&path, 0, 40, &[], &mut scan).0.is_empty());
    write_raw(&path, rest.as_bytes());
    write_raw(&path, b"\n");

    let (records, _) = check(&path, 0, 40, &[], &mut scan);

    let mut expected = transcript::strip_images(line.as_bytes());
    expected.truncate(40);
    assert_eq!(
        records,
        vec![Record {
            length: line.len() as u64,
            text: String::from_utf8(expected).unwrap()
        }]
    );
}

// MARK: - 分叉定位(#340)

const FORK_A: &str = "00000000-0000-0000-0000-0000000000a1";
const FORK_B: &str = "00000000-0000-0000-0000-0000000000b2";
const FORK_C: &str = "00000000-0000-0000-0000-0000000000c3";

/// 真實分叉檔的開頭:兩行沒有 forkedFrom 的中繼資料,第 3 行起每行帶 forkedFrom。
fn fork_content(parent_session: &str) -> String {
    let forked_from = json!({"sessionId": parent_session, "messageUuid": "m1"});
    format!(
        "{}\n{}\n{}\n",
        json!({"type": "session-owner"}),
        json!({"type": "api-request-route"}),
        json!({"type": "user", "uuid": "u1", "forkedFrom": forked_from})
    )
}

fn set_modified_seconds(path: &Path, seconds_since_epoch: u64) {
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds_since_epoch);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

impl Fixture {
    fn claude_session_file(&self, session: &str, content: &str, modified_seconds: u64) -> PathBuf {
        let path = self.write(&format!(".claude/projects/{CLAUDE_PROJECT_FOLDER}/{session}.jsonl"), content);
        set_modified_seconds(&path, modified_seconds);
        path
    }

    async fn located_path(&self) -> Value {
        self.client().await.request(locate("r1", "id", CLAUDE_SESSION)).await["path"].clone()
    }
}

#[tokio::test]
async fn locate_follows_a_newer_fork_of_the_reported_claude_session() {
    let fixture = Fixture::recorded_snapshot().await;
    fixture.claude_session_file(CLAUDE_SESSION, "{}\n", 1_000);
    let fork = fixture.claude_session_file(FORK_A, &fork_content(CLAUDE_SESSION), 2_000);

    assert_eq!(fixture.located_path().await, json!(path_text(&fork)));
}

#[tokio::test]
async fn locate_follows_a_fork_of_a_fork_to_the_latest() {
    let fixture = Fixture::recorded_snapshot().await;
    fixture.claude_session_file(CLAUDE_SESSION, "{}\n", 1_000);
    fixture.claude_session_file(FORK_A, &fork_content(CLAUDE_SESSION), 2_000);
    let second_fork = fixture.claude_session_file(FORK_B, &fork_content(FORK_A), 3_000);

    assert_eq!(fixture.located_path().await, json!(path_text(&second_fork)));
}

#[tokio::test]
async fn locate_picks_the_most_recently_written_of_several_forks() {
    let fixture = Fixture::recorded_snapshot().await;
    fixture.claude_session_file(CLAUDE_SESSION, "{}\n", 1_000);
    fixture.claude_session_file(FORK_A, &fork_content(CLAUDE_SESSION), 3_000);
    let newest = fixture.claude_session_file(FORK_B, &fork_content(CLAUDE_SESSION), 4_000);
    fixture.claude_session_file(FORK_C, &fork_content(CLAUDE_SESSION), 2_000);

    assert_eq!(fixture.located_path().await, json!(path_text(&newest)));
}

#[tokio::test]
async fn locate_keeps_the_original_when_it_is_newer_than_its_forks() {
    let fixture = Fixture::recorded_snapshot().await;
    let original = fixture.claude_session_file(CLAUDE_SESSION, "{}\n", 5_000);
    fixture.claude_session_file(FORK_A, &fork_content(CLAUDE_SESSION), 2_000);

    assert_eq!(fixture.located_path().await, json!(path_text(&original)));
}

#[tokio::test]
async fn locate_uses_a_fork_when_the_reported_session_file_is_missing() {
    let fixture = Fixture::recorded_snapshot().await;
    let fork = fixture.claude_session_file(FORK_A, &fork_content(CLAUDE_SESSION), 2_000);

    assert_eq!(fixture.located_path().await, json!(path_text(&fork)));
}

#[tokio::test]
async fn locate_ignores_forks_in_other_project_folders_and_subagent_folders() {
    let fixture = Fixture::recorded_snapshot().await;
    let original = fixture.claude_session_file(CLAUDE_SESSION, "{}\n", 1_000);
    let other_project = fixture.write(&format!(".claude/projects/-other-project/{FORK_A}.jsonl"), &fork_content(CLAUDE_SESSION));
    set_modified_seconds(&other_project, 2_000);
    let subagent = fixture.write(
        &format!(".claude/projects/{CLAUDE_PROJECT_FOLDER}/{CLAUDE_SESSION}/subagents/{FORK_B}.jsonl"),
        &fork_content(CLAUDE_SESSION),
    );
    set_modified_seconds(&subagent, 2_000);

    assert_eq!(fixture.located_path().await, json!(path_text(&original)));
}

#[tokio::test]
async fn locate_survives_forked_from_cycles_and_unreadable_fork_heads() {
    let fixture = Fixture::recorded_snapshot().await;
    fixture.claude_session_file(CLAUDE_SESSION, &fork_content(FORK_A), 1_000);
    let cyclic_fork = fixture.claude_session_file(FORK_A, &fork_content(CLAUDE_SESSION), 2_000);
    fixture.claude_session_file(FORK_B, "這不是 JSON\n\u{0}\u{1}\n", 3_000);

    assert_eq!(fixture.located_path().await, json!(path_text(&cyclic_fork)));
}
