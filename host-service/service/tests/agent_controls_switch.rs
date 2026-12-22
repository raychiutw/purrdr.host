//! `agent.controls.switch`(raychiutw/purrdr.host#345):主機送按鍵、讀畫面確認,回報結果。
//! 規則的案例表在 protocol/agent-controls-switch-cases.json(src/agent_controls_switch/tests.rs 讀);
//! 這裡驗接線:herdr 請求的順序、結果帶的狀態、被拒的情境(唯讀、session 不符、忙碌、不支援)什麼都不送。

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

fn mode_screen(marker: &str) -> String {
    format!("╭──╮\n│ > │\n╰──╯\n  {marker}\n")
}

struct Fixture {
    home: TempDir,
    herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start(status: &str, agent: &str, screens: Vec<String>) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", snapshot(status, agent)),
            ("pane.read", screen_reply()),
            ("pane.send_keys", json!({"id": "", "result": {"type": "ok"}})),
            ("pane.send_text", json!({"id": "", "result": {"type": "ok"}})),
        ])
        .await;
        herdr.script_screens(screens);
        let service = start_service_with_transcripts(
            herdr.socket.clone(),
            TranscriptEnvironment {
                home: Some(home.path().to_owned()),
                ..TranscriptEnvironment::default()
            },
        )
        .await;
        Fixture { home, herdr, service }
    }

    async fn switch(&self, request: Value) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        client.request(request).await
    }

    fn write(&self, relative: &str, content: &str) {
        let path = relative.split('/').fold(self.home.path().to_owned(), |path, component| path.join(component));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn sent(&self) -> Vec<Value> {
        self.herdr
            .requests()
            .into_iter()
            .filter(|request| matches!(request["method"].as_str(), Some("pane.send_keys" | "pane.send_text")))
            .map(|request| json!({"method": request["method"], "params": request["params"]}))
            .collect()
    }
}

fn request(control: &str, value: &str) -> Value {
    json!({"type": "agent.controls.switch", "request_id": "s1", "pane_id": "w1:p1", "control": control, "value": value})
}

#[tokio::test]
async fn permission_mode_is_switched_with_shift_tab_and_confirmed_by_the_screen() {
    let fixture = Fixture::start(
        "idle",
        "claude",
        vec![
            mode_screen("? for shortcuts"),
            mode_screen("⏵⏵ accept edits on (shift+tab to cycle)"),
            mode_screen("⏸ plan mode on (shift+tab to cycle)"),
        ],
    )
    .await;

    let reply = fixture.switch(request("permission_mode", "plan")).await;

    assert_eq!(reply["type"], "agent.controls.switch.result", "{reply}");
    assert_eq!(reply["request_id"], "s1");
    assert_eq!(reply["control"], "permission_mode");
    assert_eq!(reply["requested"], "plan");
    assert_eq!(reply["outcome"], "switched", "{reply}");
    assert_eq!(reply.get("reason"), None);
    // 結果帶切換後重讀的狀態,同 agent.controls.result 的欄位;對話紀錄還沒寫,以畫面確認的值為準。
    assert_eq!(
        reply["controls"]["permission_mode"],
        json!({"state": "known", "value": "plan", "source": "screen"})
    );
    assert_eq!(reply["controls"]["agent"], "claude");
    assert_eq!(reply["controls"]["permission_mode_options"], json!(["normal", "acceptEdits", "plan"]));
    let press = json!({"method": "pane.send_keys", "params": {"pane_id": "w1:p1", "keys": ["shift+tab"]}});
    assert_eq!(fixture.sent(), vec![press.clone(), press]);
}

#[tokio::test]
async fn the_confirmed_value_beats_a_transcript_that_has_not_caught_up() {
    let fixture = Fixture::start(
        "idle",
        "claude",
        vec![mode_screen("⏵⏵ accept edits on (shift+tab to cycle)"), mode_screen("? for shortcuts")],
    )
    .await;
    // 對話紀錄最後一筆模式還是 acceptEdits(切到一般模式後 Claude 要等下一輪才寫);畫面對一般模式沒有標示。
    let line = json!({"type": "permission-mode", "permissionMode": "acceptEdits", "sessionId": SESSION, "version": "2.1.334"});
    fixture.write(&format!(".claude/projects/-Users-demo-Projects-demo/{SESSION}.jsonl"), &format!("{line}\n"));

    let reply = fixture.switch(request("permission_mode", "normal")).await;

    assert_eq!(reply["outcome"], "switched", "{reply}");
    assert_eq!(
        reply["controls"]["permission_mode"],
        json!({"state": "known", "value": "normal", "source": "screen"})
    );
}

#[tokio::test]
async fn a_switch_that_never_reaches_the_target_reports_not_applied_with_the_state_it_found() {
    let fixture = Fixture::start("idle", "claude", vec![mode_screen("? for shortcuts")]).await;

    let reply = fixture.switch(request("permission_mode", "plan")).await;

    assert_eq!(reply["outcome"], "not_applied", "{reply}");
    assert_eq!(reply["reason"], "not_reached");
    assert_eq!(reply["controls"]["permission_mode"]["state"], "known");
    assert_ne!(reply["controls"]["permission_mode"]["value"], "plan");
}

#[tokio::test]
async fn a_busy_agent_is_not_touched() {
    let fixture = Fixture::start("blocked", "claude", vec![mode_screen("? for shortcuts")]).await;

    let reply = fixture.switch(request("permission_mode", "plan")).await;

    assert_eq!(reply["outcome"], "busy", "{reply}");
    assert_eq!(reply["reason"], "waiting_for_answer");
    assert_eq!(fixture.sent(), Vec::<Value>::new());
}

#[tokio::test]
async fn a_value_the_agent_does_not_offer_is_refused_without_sending_keys() {
    let fixture = Fixture::start("idle", "claude", vec![mode_screen("? for shortcuts")]).await;

    let reply = fixture.switch(request("permission_mode", "bypassPermissions")).await;

    assert_eq!(reply["outcome"], "unsupported", "{reply}");
    assert_eq!(reply["reason"], "value_not_offered");
    assert_eq!(fixture.sent(), Vec::<Value>::new());
}

#[tokio::test]
async fn an_agent_without_the_control_is_unsupported() {
    let fixture = Fixture::start("idle", "codex", vec![]).await;

    let reply = fixture.switch(request("model", "gpt-5")).await;

    assert_eq!(reply["outcome"], "unsupported", "{reply}");
    assert_eq!(reply["reason"], "agent_unsupported");
    assert_eq!(reply["controls"]["permission_mode"], json!({"state": "unsupported"}));
    assert_eq!(fixture.sent(), Vec::<Value>::new());
}

#[tokio::test]
async fn an_unknown_control_name_is_an_invalid_message() {
    let fixture = Fixture::start("idle", "claude", vec![]).await;

    let reply = fixture.switch(request("volume", "11")).await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["code"], "invalid_message");
}

#[tokio::test]
async fn a_changed_session_sends_nothing() {
    let fixture = Fixture::start("idle", "claude", vec![mode_screen("? for shortcuts")]).await;
    let mut message = request("permission_mode", "plan");
    message["expected_session"] = json!("some-other-session");

    let reply = fixture.switch(message).await;

    assert_eq!(reply["code"], "pane_changed", "{reply}");
    assert_eq!(fixture.sent(), Vec::<Value>::new());
}

#[tokio::test]
async fn a_read_only_device_cannot_switch() {
    let fixture = Fixture::start("idle", "claude", vec![mode_screen("? for shortcuts")]).await;
    let read_only = fixture.service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(&fixture.service, Some(&read_only.device_token)).await;
    client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let reply = client.request(request("permission_mode", "plan")).await;

    assert_eq!(reply["code"], "read_only_device", "{reply}");
    assert_eq!(fixture.sent(), Vec::<Value>::new());
}

#[tokio::test]
async fn a_pane_without_an_agent_is_an_error() {
    let fixture = Fixture::start("idle", "claude", vec![]).await;
    let mut message = request("permission_mode", "plan");
    message["pane_id"] = json!("w9:p9");

    let reply = fixture.switch(message).await;

    assert_eq!(reply["code"], "herdr_error", "{reply}");
}

#[tokio::test]
async fn the_welcome_announces_agent_controls_switch() {
    let fixture = Fixture::start("idle", "claude", vec![]).await;
    let mut client = TestClient::connect(&fixture.service).await;

    let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let features = welcome["features"].as_array().unwrap();
    assert!(features.iter().any(|feature| feature == "agent_controls_switch"), "{welcome}");
}

/// 空輸入框打上 `command` 後的畫面。
fn typed(idle: &str, command: &str) -> String {
    assert!(idle.contains("\n❯\n"), "錄製畫面沒有空的輸入框(換行被轉成 CRLF?)");
    idle.replace("\n❯\n", &format!("\n❯ {command}\n"))
}

#[tokio::test]
async fn ultracode_is_switched_with_the_effort_command_and_confirmed_by_its_output_line() {
    let idle = include_str!("../../../protocol/agent-controls-switch-screens/claude-idle.txt").to_owned();
    let on = include_str!("../../../protocol/agent-controls-switch-screens/claude-ultracode-on.txt").to_owned();
    // 畫面依「送過幾次字或鍵」換:打字前、打完指令(輸入框只有它)、按 Enter 之後。
    let typed = typed(&idle, "/effort ultracode");
    let fixture = Fixture::start("idle", "claude", vec![idle, typed, on]).await;

    let reply = fixture.switch(request("ultracode", "on")).await;

    assert_eq!(reply["type"], "agent.controls.switch.result", "{reply}");
    assert_eq!(reply["control"], "ultracode");
    assert_eq!(reply["outcome"], "switched", "{reply}");
    assert_eq!(reply["controls"]["ultracode"], json!({"state": "known", "value": "on", "source": "screen"}));
    assert_eq!(
        fixture.sent(),
        vec![
            json!({"method": "pane.send_text", "params": {"pane_id": "w1:p1", "text": "/effort ultracode"}}),
            json!({"method": "pane.send_keys", "params": {"pane_id": "w1:p1", "keys": ["enter"]}}),
        ]
    );
}

#[tokio::test]
async fn ultracode_off_sends_the_off_argument() {
    let on = include_str!("../../../protocol/agent-controls-switch-screens/claude-ultracode-on.txt").to_owned();
    let off = include_str!("../../../protocol/agent-controls-switch-screens/claude-ultracode-off.txt").to_owned();
    let idle = include_str!("../../../protocol/agent-controls-switch-screens/claude-idle.txt");
    let typed = typed(idle, "/effort ultracode off");
    let fixture = Fixture::start("idle", "claude", vec![on, typed, off]).await;

    let reply = fixture.switch(request("ultracode", "off")).await;

    assert_eq!(reply["outcome"], "switched", "{reply}");
    assert_eq!(reply["controls"]["ultracode"]["value"], "off");
    assert_eq!(fixture.sent()[0]["params"]["text"], "/effort ultracode off");
}

#[tokio::test]
async fn a_pane_of_another_agent_cannot_switch_ultracode() {
    let fixture = Fixture::start("idle", "codex", vec![]).await;

    let reply = fixture.switch(request("ultracode", "on")).await;

    assert_eq!(reply["outcome"], "unsupported", "{reply}");
    assert_eq!(reply["reason"], "agent_unsupported");
    assert_eq!(reply["controls"]["ultracode"], json!({"state": "unsupported"}));
    assert!(fixture.sent().is_empty());
}

#[tokio::test]
async fn the_welcome_announces_agent_controls_ultracode() {
    let fixture = Fixture::start("idle", "claude", vec![]).await;
    let mut client = TestClient::connect(&fixture.service).await;

    let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let features = welcome["features"].as_array().unwrap();
    assert!(features.iter().any(|feature| feature == "agent_controls_ultracode"), "{welcome}");
}
