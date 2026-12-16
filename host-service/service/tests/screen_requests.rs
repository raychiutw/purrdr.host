//! 沒有 hook 時,主機讀 Pane 畫面判讀「需要你」並送 `screen_prompt` 請求(raychiutw/purrdr.host#346、purrdr.ios spec #1401)。
//!
//! herdr 與畫面都是假的(畫面取自 app 的錄製畫面);判讀規則的案例在 `screen_prompt_cases.rs`,這裡驗流程:
//! blocked 開請求、回答前核對畫面才送鍵、畫面變了收掉、判讀不出是 `unknown`、有 hook 的 Pane 不重複送。

use crate::support;

use std::time::Duration;

use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::screen_requests::ScreenTimings;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_antigravity_question_service};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

const PANE: &str = "w1:pB";
const SESSION: &str = "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f";
const CLAUDE_BASH: &str = "⏺ I'll run the forecast tests.\n\n────────────────────────────────────────────────────────────────────────────────\n Bash command\n\n   npm test -- --runInBand forecast\n   Run the forecast unit tests\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again for npm test commands in /Users/demo/weather-app\n   3. No, and tell Claude what to do differently (esc)\n";
const CLAUDE_OTHER: &str = "────────────────────────────────────────────────────────────────────────────────\n Bash command\n\n   rm -rf build\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No, and tell Claude what to do differently (esc)\n";
const NOT_A_MENU: &str = "✻ Thinking about what to do next…\n\n> \n";

struct Fixture {
    home: TempDir,
    herdr: FakeHerdr,
    service: TestHostService,
}

fn options() -> ObserverOptions {
    ObserverOptions {
        reconnect_initial: Duration::from_millis(20),
        reconnect_maximum: Duration::from_millis(80),
        screen_timings: ScreenTimings {
            settle: Duration::from_millis(30),
            antigravity_question_grace: Duration::ZERO,
            poll: Duration::from_millis(20),
        },
        ..ObserverOptions::default()
    }
}

fn pane_read(text: &str) -> Value {
    json!({"result": {"type": "pane_read", "read": {"text": text, "truncated": false}}})
}

fn snapshot(agent: &str, status: &str) -> Value {
    let mut snapshot = recorded("session.snapshot.ndjson");
    let entry = snapshot["result"]["snapshot"]["agents"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["pane_id"] == PANE)
        .unwrap();
    entry["agent"] = json!(agent);
    entry["agent_status"] = json!(status);
    entry["agent_session"] = json!({"source": "herdr:claude", "agent": agent, "kind": "id", "value": SESSION});
    snapshot
}

impl Fixture {
    async fn start(screen: &str) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start_delayed(vec![
            ("ping", recorded("ping.ndjson"), Duration::ZERO),
            ("session.snapshot", snapshot("claude", "working"), Duration::ZERO),
            ("events.subscribe", recorded("events.subscribe.started.ndjson"), Duration::ZERO),
            ("pane.send_keys", json!({"result": {"type": "ok"}}), Duration::ZERO),
            ("pane.read", pane_read(screen), Duration::ZERO),
        ])
        .await;
        let service = start_antigravity_question_service(herdr.socket.clone(), home.path().to_owned(), options(), Duration::from_secs(10)).await;
        herdr
            .wait_until(|herdr| herdr.open_subscriptions() == 1 && herdr.methods().iter().any(|method| method == "session.snapshot"))
            .await;
        Fixture { home, herdr, service }
    }

    /// herdr 回報狀態變了:快照與事件都換成這個狀態。
    fn report(&self, status: &str) {
        self.herdr.set_reply("session.snapshot", snapshot("claude", status));
        self.herdr.push_event(
            json!({"event": "pane.agent_status_changed", "data": {"agent": "claude", "agent_status": status, "pane_id": PANE, "workspace_id": "w1"}}),
        );
    }

    async fn device(&self, kinds: Value) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        let reply = client
            .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "requests-1", "kinds": kinds}))
            .await;
        assert_eq!(reply["type"], "agent_requests.subscribe.result", "{reply}");
        client
    }

    fn sent_keys(&self) -> Vec<Value> {
        self.herdr
            .requests()
            .into_iter()
            .filter(|request| request["method"] == "pane.send_keys")
            .map(|request| request["params"]["keys"].clone())
            .collect()
    }

    /// 扮演 PermissionRequest hook(同一個 Pane):送出後不等回應。
    async fn hook_permission(&self) -> TcpStream {
        let token = std::fs::read_to_string(self.service.state_path.join("hook-token")).unwrap().trim().to_owned();
        let transcript = self.home.path().join(".claude/projects/-Users-demo-garden/session.jsonl");
        let body = json!({
            "event": "PermissionRequest", "session_id": SESSION, "transcript_path": transcript.to_string_lossy(),
            "cwd": "/Users/demo/garden", "pane_id": PANE, "tool_name": "Bash", "tool_input": {"command": "npm test"},
            "permission_suggestions": [],
        })
        .to_string();
        let mut stream = TcpStream::connect(self.service.local_addr()).await.unwrap();
        let request = format!(
            "POST /v1/hook/permission HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream
    }
}

async fn next_of_type(client: &mut TestClient, wanted: &str) -> Value {
    loop {
        let message = client.receive_within(Duration::from_secs(15)).await;
        if message["type"] == wanted {
            return message;
        }
    }
}

/// 一段時間內收到的指定種類訊息。
async fn messages_of_type(client: &mut TestClient, wanted: &str, duration: Duration) -> Vec<Value> {
    let (frames, _) = client.read_for(duration).await;
    frames
        .into_iter()
        .filter_map(|frame| match frame {
            tokio_tungstenite::tungstenite::Message::Text(text) => serde_json::from_str::<Value>(text.as_str()).ok(),
            _ => None,
        })
        .filter(|value| value["type"] == wanted)
        .collect()
}

async fn answer(client: &mut TestClient, agent_request_id: &str, option_index: i64) -> Value {
    client
        .send(json!({"type": "screen_prompt.answer", "request_id": "a1", "agent_request_id": agent_request_id, "option_index": option_index}))
        .await;
    loop {
        let reply = client.receive_within(Duration::from_secs(15)).await;
        if reply["request_id"] == "a1" {
            return reply;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn welcome_declares_the_screen_requests_feature() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut client = TestClient::connect(&fixture.service).await;
    let welcome = client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;
    assert!(
        welcome["features"].as_array().unwrap().iter().any(|feature| feature == "screen_requests"),
        "{welcome}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_pane_without_hook_opens_a_screen_request_with_semantic_options() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device(json!(["screen_prompt"])).await;
    fixture.report("blocked");

    let opened = next_of_type(&mut device, "agent_request.opened").await;
    let request = &opened["agent_request"];
    assert_eq!(request["kind"], "screen_prompt");
    assert_eq!(request["source"], "screen");
    assert_eq!(request["pane_id"], PANE);
    let screen = &request["screen"];
    assert_eq!(screen["status"], "menu");
    assert_eq!(screen["question"], "Do you want to proceed?");
    assert_eq!(screen["details"]["title"], "Bash command");
    let semantics: Vec<&str> = screen["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["semantic"].as_str().unwrap())
        .collect();
    assert_eq!(semantics, ["allow", "allow", "deny"]);
    assert_eq!(screen["options"][1]["persistent"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn answering_sends_the_options_keys_after_checking_the_screen() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device(json!(["screen_prompt"])).await;
    fixture.report("blocked");
    let opened = next_of_type(&mut device, "agent_request.opened").await;
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();

    let reply = answer(&mut device, &id, 2).await;

    assert_eq!(reply["type"], "screen_prompt.answer.result", "{reply}");
    assert_eq!(fixture.sent_keys(), vec![json!(["3"])]);
    let closed = next_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], id.as_str());
    assert_eq!(closed["outcome"], "answered");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_screen_refuses_the_answer_and_sends_nothing() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device(json!(["screen_prompt"])).await;
    fixture.report("blocked");
    let opened = next_of_type(&mut device, "agent_request.opened").await;
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();
    // 畫面換成另一個選單(再次回答時不是請求當時的那一個)。
    fixture.herdr.set_reply("pane.read", pane_read(CLAUDE_OTHER));

    let reply = answer(&mut device, &id, 0).await;

    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["code"], "pane_changed");
    assert!(fixture.sent_keys().is_empty(), "畫面不同不能送任何按鍵");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_screen_that_changes_by_itself_closes_the_request_and_opens_the_next_prompt() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device(json!(["screen_prompt"])).await;
    fixture.report("blocked");
    let first = next_of_type(&mut device, "agent_request.opened").await;
    fixture.herdr.set_reply("pane.read", pane_read(CLAUDE_OTHER));

    let closed = next_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], first["agent_request"]["agent_request_id"]);
    assert_eq!(closed["outcome"], "answered_on_terminal");
    let second = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(second["agent_request"]["screen"]["details"]["content"][0], "rm -rf build");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_screen_is_reported_as_unknown_and_cannot_be_answered() {
    let fixture = Fixture::start(NOT_A_MENU).await;
    let mut device = fixture.device(json!(["screen_prompt"])).await;
    fixture.report("blocked");

    let opened = next_of_type(&mut device, "agent_request.opened").await;
    let screen = &opened["agent_request"]["screen"];
    assert_eq!(screen["status"], "unknown");
    assert_eq!(screen["terminal_only"], true);
    assert_eq!(screen["options"], json!([]));
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap();

    let reply = answer(&mut device, id, 0).await;
    assert_eq!(reply["code"], "agent_request_terminal_only", "{reply}");
    assert!(fixture.sent_keys().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_blocked_closes_the_request() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device(json!(["screen_prompt"])).await;
    fixture.report("blocked");
    let opened = next_of_type(&mut device, "agent_request.opened").await;

    fixture.report("working");

    let closed = next_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], opened["agent_request"]["agent_request_id"]);
    assert_eq!(closed["outcome"], "gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pane_with_a_hook_request_gets_no_screen_request() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device(json!(["permission", "screen_prompt"])).await;
    let _hook = fixture.hook_permission().await;
    let hook_request = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(hook_request["agent_request"]["kind"], "permission");

    fixture.report("blocked");

    let screen_requests = messages_of_type(&mut device, "agent_request.opened", Duration::from_millis(600)).await;
    assert!(screen_requests.is_empty(), "有 hook 的 Pane 不能再送畫面來源的請求:{screen_requests:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_hook_request_replaces_the_screen_request() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device(json!(["permission", "screen_prompt"])).await;
    fixture.report("blocked");
    let screen = next_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(screen["agent_request"]["kind"], "screen_prompt");

    let _hook = fixture.hook_permission().await;

    let closed = next_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], screen["agent_request"]["agent_request_id"]);
    assert_eq!(closed["outcome"], "gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_that_did_not_ask_for_screen_prompts_never_see_them() {
    let fixture = Fixture::start(CLAUDE_BASH).await;
    let mut device = fixture.device(json!(["permission", "question"])).await;

    fixture.report("blocked");

    let seen = messages_of_type(&mut device, "agent_request.opened", Duration::from_millis(500)).await;
    assert!(seen.is_empty(), "{seen:?}");
}
