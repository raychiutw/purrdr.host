//! context 用量(raychiutw/purrdr.host#143):追蹤對話紀錄時，主機服務從每則回覆的 token 數算出 context,
//! 上限取自 Agent 回報的值或隨主機服務發行的模型目錄，不依賴 status line。

use crate::support;

use std::path::{Path, PathBuf};

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const CLAUDE_SESSION: &str = "00000000-0000-0000-0000-000000000001";
const CLAUDE_PROJECT_FOLDER: &str = "-Users-demo-Projects-garden-journal";
const CODEX_SESSION: &str = "019a0000-0000-7000-8000-000000000143";
const ANTIGRAVITY_SESSION: &str = "agy-143";

struct Fixture {
    home: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start(snapshot: Value) -> Fixture {
        let home = tempfile::tempdir().unwrap();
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

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = relative.split('/').fold(self.home.path().to_owned(), |path, component| path.join(component));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    /// 定位 session 並從檔尾開始追蹤，回傳連線、對話紀錄路徑與 follow 的回應。
    async fn follow_from_end(&self, session: &str, transcript: &Path) -> (TestClient, Value) {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        let located = client
            .request(json!({"type": "transcript.locate", "request_id": "r1", "session": {"kind": "id", "value": session}, "header": false}))
            .await;
        assert_eq!(located["path"], path_text(transcript));
        let size = located["size"].as_u64().unwrap();
        let started = client
            .request(json!({"type": "transcript.follow", "request_id": "r2", "stream_id": "s1", "path": path_text(transcript), "from": size, "limit": 65536}))
            .await;
        (client, started)
    }
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn append(path: &Path, text: &str) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

fn snapshot_with(agent: &str, value: &str) -> Value {
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}],
        "agents": [{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": "idle",
                    "cwd": "/Users/demo/Projects/demo",
                    "agent_session": {"source": format!("herdr:{agent}"), "agent": agent, "kind": "id", "value": value}}]
    }}})
}

fn claude_reply(model: &str, input: i64, cache_creation: i64, cache_read: i64, output: i64) -> String {
    json!({"type": "assistant", "isSidechain": false, "uuid": "u1", "message": {"model": model, "role": "assistant",
        "content": [{"type": "text", "text": "好"}],
        "usage": {"input_tokens": input, "cache_creation_input_tokens": cache_creation, "cache_read_input_tokens": cache_read, "output_tokens": output}}})
    .to_string()
        + "\n"
}

async fn claude_fixture(existing: &str) -> (Fixture, PathBuf) {
    let fixture = Fixture::start(recorded("session.snapshot.ndjson")).await;
    let transcript = fixture.write(&format!(".claude/projects/{CLAUDE_PROJECT_FOLDER}/{CLAUDE_SESSION}.jsonl"), existing);
    (fixture, transcript)
}

/// 追蹤 Claude 對話紀錄、附加 `appended` 後收到的推送。
async fn claude_push_after(appended: &str) -> Value {
    let (fixture, transcript) = claude_fixture("{\"type\":\"user\"}\n").await;
    let (mut client, _) = fixture.follow_from_end(CLAUDE_SESSION, &transcript).await;
    append(&transcript, appended);
    client.receive().await
}

#[tokio::test]
async fn claude_reply_counts_input_cache_reads_and_writes_and_output_against_the_catalog_window() {
    let push = claude_push_after(&claude_reply("claude-haiku-4-5-20251001", 100, 20, 300, 50)).await;

    assert_eq!(push["type"], "transcript.update");
    assert_eq!(push["context"], json!({"tokens": 470, "limit": 200000}));
}

#[tokio::test]
async fn the_latest_reply_in_a_push_wins() {
    let push = claude_push_after(&(claude_reply("claude-haiku-4-5", 1, 0, 0, 1) + &claude_reply("claude-haiku-4-5", 10, 0, 0, 5))).await;

    assert_eq!(push["context"], json!({"tokens": 15, "limit": 200000}));
}

#[tokio::test]
async fn subagent_replies_do_not_count_toward_the_conversation_context() {
    let sidechain = claude_reply("claude-haiku-4-5", 9000, 0, 0, 9).replace("\"isSidechain\":false", "\"isSidechain\":true");

    let push = claude_push_after(&sidechain).await;

    assert_eq!(push["records"].as_array().unwrap().len(), 1);
    assert_eq!(push.get("context"), None);
}

#[tokio::test]
async fn synthetic_and_api_error_replies_do_not_reset_the_context() {
    let synthetic = claude_reply("<synthetic>", 0, 0, 0, 0);
    let api_error = claude_reply("claude-haiku-4-5", 0, 0, 0, 0).replace("\"isSidechain\":false", "\"isSidechain\":false,\"isApiErrorMessage\":true");

    let push = claude_push_after(&(synthetic + &api_error)).await;

    assert_eq!(push.get("context"), None);
}

#[tokio::test]
async fn a_model_with_both_200k_and_1m_windows_gives_only_tokens_until_the_tokens_settle_it() {
    let within_both = claude_push_after(&claude_reply("claude-opus-4-6", 150_000, 0, 0, 1000)).await;
    let beyond_200k = claude_push_after(&claude_reply("claude-opus-4-6", 250_000, 0, 0, 1000)).await;

    assert_eq!(within_both["context"], json!({"tokens": 151000}));
    assert_eq!(beyond_200k["context"], json!({"tokens": 251000, "limit": 1000000}));
}

#[tokio::test]
async fn a_model_id_marked_1m_uses_the_1m_window() {
    let push = claude_push_after(&claude_reply("claude-opus-4-6[1m]", 150_000, 0, 0, 1000)).await;

    assert_eq!(push["context"], json!({"tokens": 151000, "limit": 1000000}));
}

#[tokio::test]
async fn following_from_an_earlier_cursor_reports_the_last_reply_in_the_returned_lines() {
    let (fixture, transcript) = claude_fixture(&(claude_reply("claude-haiku-4-5", 100, 0, 0, 10) + &claude_reply("claude-haiku-4-5", 200, 0, 0, 20))).await;
    let mut client = TestClient::connect(&fixture.service).await;
    client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
    client
        .request(json!({"type": "transcript.locate", "request_id": "r1", "session": {"kind": "id", "value": CLAUDE_SESSION}, "header": false}))
        .await;

    let started = client
        .request(json!({"type": "transcript.follow", "request_id": "r2", "stream_id": "s1", "path": path_text(&transcript), "from": 0, "limit": 65536}))
        .await;

    assert_eq!(started["records"].as_array().unwrap().len(), 2);
    assert_eq!(started["context"], json!({"tokens": 220, "limit": 200000}));
}

#[tokio::test]
async fn a_model_the_catalog_does_not_know_gives_only_tokens() {
    let push = claude_push_after(&claude_reply("claude-future-9", 10, 0, 0, 5)).await;

    assert_eq!(push["context"], json!({"tokens": 15}));
}

#[tokio::test]
async fn following_from_the_end_reports_the_context_of_the_last_reply_already_written() {
    let (fixture, transcript) = claude_fixture(&(claude_reply("claude-haiku-4-5", 100, 0, 0, 10) + "{\"type\":\"user\"}\n")).await;

    let (_client, started) = fixture.follow_from_end(CLAUDE_SESSION, &transcript).await;

    assert_eq!(started["records"], json!([]));
    assert_eq!(started["context"], json!({"tokens": 110, "limit": 200000}));
}

#[tokio::test]
async fn lines_without_a_reply_carry_no_context() {
    let (fixture, transcript) = claude_fixture("{\"type\":\"user\"}\n").await;

    let (mut client, started) = fixture.follow_from_end(CLAUDE_SESSION, &transcript).await;
    append(&transcript, "{\"type\":\"user\"}\n");
    let push = client.receive().await;

    assert_eq!(started.get("context"), None);
    assert_eq!(push.get("context"), None);
}

fn codex_token_count(total: i64, window: Option<i64>) -> String {
    let mut info = json!({"last_token_usage": {"input_tokens": total - 100, "cached_input_tokens": 50, "output_tokens": 100, "total_tokens": total},
                          "total_token_usage": {"total_tokens": total * 10}});
    if let Some(window) = window {
        info["model_context_window"] = json!(window);
    }
    json!({"type": "event_msg", "payload": {"type": "token_count", "info": info}}).to_string() + "\n"
}

async fn codex_push_after(appended: &str) -> Value {
    let fixture = Fixture::start(snapshot_with("codex", CODEX_SESSION)).await;
    let meta = format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{CODEX_SESSION}\"}}}}\n");
    let rollout = fixture.write(&format!(".codex/sessions/2026/12/01/rollout-2026-12-01T10-00-00-{CODEX_SESSION}.jsonl"), &meta);
    let (mut client, _) = fixture.follow_from_end(CODEX_SESSION, &rollout).await;
    append(&rollout, appended);
    client.receive().await
}

#[tokio::test]
async fn codex_uses_the_last_turn_total_and_the_window_it_reports() {
    let push = codex_push_after(&codex_token_count(12_345, Some(258_400))).await;

    assert_eq!(push["context"], json!({"tokens": 12345, "limit": 258400}));
}

#[tokio::test]
async fn codex_without_a_reported_window_gives_only_tokens() {
    let push = codex_push_after(&codex_token_count(12_345, None)).await;

    assert_eq!(push["context"], json!({"tokens": 12345}));
}

fn antigravity_step(model: &str, input: i64, cache_read: i64, output: i64) -> String {
    json!({"step_index": 3, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-01T10:00:00Z",
           "content": "好", "model": model, "input_tokens": input, "cache_read_tokens": cache_read, "output_tokens": output})
    .to_string()
        + "\n"
}

async fn antigravity_push_after(appended: &str) -> Value {
    let fixture = Fixture::start(snapshot_with("agy", ANTIGRAVITY_SESSION)).await;
    let transcript = fixture.write(
        &format!(".gemini/antigravity-cli/brain/{ANTIGRAVITY_SESSION}/.system_generated/logs/transcript.jsonl"),
        "{\"step_index\":0}\n",
    );
    let (mut client, _) = fixture.follow_from_end(ANTIGRAVITY_SESSION, &transcript).await;
    append(&transcript, appended);
    client.receive().await
}

#[tokio::test]
async fn antigravity_uses_the_step_tokens_against_the_catalog_window() {
    let push = antigravity_push_after(&antigravity_step("gemini-3-pro-high", 1000, 500, 200)).await;

    assert_eq!(push["context"], json!({"tokens": 1700, "limit": 1048576}));
}

#[tokio::test]
async fn antigravity_model_the_catalog_does_not_know_gives_only_tokens() {
    let push = antigravity_push_after(&antigravity_step("gemini-4-neon-medium", 1000, 500, 200)).await;

    assert_eq!(push["context"], json!({"tokens": 1700}));
}

#[test]
fn the_model_catalog_ships_with_the_host_service_and_every_entry_is_well_formed() {
    let catalog: Value = serde_json::from_str(purrdr_host_service::model_catalog::CATALOG_JSON).unwrap();
    let models = catalog["models"].as_array().unwrap();

    assert!(!models.is_empty());
    for model in models {
        assert!(model["id"].as_str().is_some_and(|id| !id.is_empty()), "{model}");
        let windows = model["windows"].as_array().unwrap();
        assert!(
            !windows.is_empty() && windows.iter().all(|window| window.as_i64().is_some_and(|size| size > 0)),
            "{model}"
        );
    }
}
