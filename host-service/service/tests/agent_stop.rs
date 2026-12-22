//! `agent.stop`(raychiutw/purrdr.host#429)。判斷與按鍵的案例表在 protocol/agent-stop-cases.json(src/agent_stop/tests.rs 讀);
//! 這裡驗接線:herdr 請求、被拒的情境(唯讀、session 不符、Pane 沒有 Agent)什麼都不送、welcome 的能力旗標。

use crate::support;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const SESSION: &str = "00000000-0000-0000-0000-0000000000c1";

fn snapshot(status: &str, agent: &str) -> Value {
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}],
        "agents": [{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": status,
                    "cwd": "/Users/demo/Projects/demo",
                    "agent_session": {"source": format!("herdr:{agent}"), "agent": agent, "kind": "id", "value": SESSION}}]
    }}})
}

fn screen_reply() -> Value {
    json!({"id": "", "result": {"type": "pane_read", "read": {"pane_id": "w1:p1", "source": "visible", "format": "text", "text": "", "truncated": false}}})
}

fn screen(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../protocol/agent-stop-screens/{name}.txt"));
    std::fs::read_to_string(path).unwrap()
}

struct Fixture {
    _home: TempDir,
    herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start(status: &str, agent: &str, screens: &[&str]) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", snapshot(status, agent)),
            ("pane.read", screen_reply()),
            ("pane.send_keys", json!({"id": "", "result": {"type": "ok"}})),
            ("pane.send_text", json!({"id": "", "result": {"type": "ok"}})),
        ])
        .await;
        herdr.script_screens(screens.iter().map(|name| screen(name)).collect());
        let service = start_service_with_transcripts(
            herdr.socket.clone(),
            TranscriptEnvironment {
                home: Some(home.path().to_owned()),
                ..TranscriptEnvironment::default()
            },
        )
        .await;
        Fixture { _home: home, herdr, service }
    }

    async fn send(&self, message: Value) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        client.request(message).await
    }

    fn sent_keys(&self) -> Vec<Value> {
        self.herdr
            .requests()
            .into_iter()
            .filter(|request| matches!(request["method"].as_str(), Some("pane.send_keys" | "pane.send_text")))
            .map(|request| request["params"]["keys"].clone())
            .collect()
    }
}

fn request(target: &str) -> Value {
    json!({"type": "agent.stop", "request_id": "s1", "pane_id": "w1:p1", "target": target, "expected_session": SESSION})
}

#[tokio::test]
async fn background_only_reports_the_count_and_sends_nothing() {
    let fixture = Fixture::start("working", "claude", &["background-waiting"]).await;

    let reply = fixture.send(request("turn")).await;

    assert_eq!(
        reply,
        json!({"type": "agent.stop.result", "request_id": "s1", "target": "turn", "outcome": "background_only",
               "background_agents": 1, "background_shells": 0})
    );
    assert_eq!(fixture.sent_keys(), Vec::<Value>::new());
}

#[tokio::test]
async fn stopping_background_agents_presses_the_kill_chord_twice() {
    let fixture = Fixture::start("working", "claude", &["background-waiting", "background-kill-hint", "background-stopped"]).await;

    let reply = fixture.send(request("background")).await;

    assert_eq!(reply["outcome"], "stopped", "{reply}");
    assert_eq!(fixture.sent_keys(), vec![json!(["ctrl+x", "ctrl+k"]), json!(["ctrl+x", "ctrl+k"])]);
}

#[tokio::test]
async fn a_changed_session_sends_nothing() {
    let fixture = Fixture::start("working", "claude", &["main-running"]).await;
    let mut message = request("turn");
    message["expected_session"] = json!("some-other-session");

    let reply = fixture.send(message).await;

    assert_eq!(reply["code"], "pane_changed", "{reply}");
    assert_eq!(fixture.sent_keys(), Vec::<Value>::new());
}

#[tokio::test]
async fn a_read_only_device_cannot_stop() {
    let fixture = Fixture::start("working", "claude", &["main-running"]).await;
    let read_only = fixture.service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(&fixture.service, Some(&read_only.device_token)).await;
    client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let reply = client.request(request("turn")).await;

    assert_eq!(reply["code"], "read_only_device", "{reply}");
    assert_eq!(fixture.sent_keys(), Vec::<Value>::new());
}

#[tokio::test]
async fn a_pane_without_an_agent_is_an_error() {
    let fixture = Fixture::start("working", "claude", &["main-running"]).await;
    let mut message = request("turn");
    message["pane_id"] = json!("w9:p9");
    message.as_object_mut().unwrap().remove("expected_session");

    let reply = fixture.send(message).await;

    assert_eq!(reply["code"], "herdr_error", "{reply}");
}

#[tokio::test]
async fn the_welcome_announces_agent_stop() {
    let fixture = Fixture::start("idle", "claude", &[]).await;
    let mut client = TestClient::connect(&fixture.service).await;

    let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let features = welcome["features"].as_array().unwrap();
    assert!(features.iter().any(|feature| feature == "agent_stop"), "{welcome}");
}
