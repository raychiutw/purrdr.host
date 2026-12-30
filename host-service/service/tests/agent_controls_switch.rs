//! `agent.controls.switch`(raychiutw/purrdr.host#345):主機送按鍵、讀畫面確認,回報結果。
//! 規則的案例表在 protocol/agent-controls-switch-cases.json(src/agent_controls_switch/tests.rs 讀);
//! 這裡驗接線:herdr 請求的順序、結果帶的狀態、被拒的情境(唯讀、session 不符、忙碌、不支援)什麼都不送。

use std::time::Duration;

use crate::support;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, HANG_LIMIT, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;
use tokio::time::timeout;

pub(crate) const SESSION: &str = "00000000-0000-0000-0000-0000000000c1";

pub(crate) fn snapshot(status: &str, agent: &str) -> Value {
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}],
        "agents": [{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": status,
                    "cwd": "/Users/demo/Projects/demo",
                    "agent_session": {"source": format!("herdr:{agent}"), "agent": agent, "kind": "id", "value": SESSION}}]
    }}})
}

pub(crate) fn screen_reply() -> Value {
    json!({"id": "", "result": {"type": "pane_read", "read": {"pane_id": "w1:p1", "source": "visible", "format": "text", "text": "", "truncated": false}}})
}

pub(crate) fn mode_screen(marker: &str) -> String {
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

/// 停在半途會停在別的模式,或把打開的選單留在畫面上。
#[tokio::test]
async fn a_switch_that_has_begun_is_finished_even_when_the_app_is_gone() {
    let modes = [
        "? for shortcuts",
        "⏵⏵ accept edits on (shift+tab to cycle)",
        "⏸ plan mode on (shift+tab to cycle)",
    ];
    let fixture = Fixture::start("idle", "claude", modes.map(mode_screen).to_vec()).await;
    let mut client = TestClient::connect(&fixture.service).await;
    client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    client.send(request("permission_mode", "plan")).await;
    let sent = async |count: usize| {
        while fixture.sent().len() < count {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    timeout(HANG_LIMIT, sent(1)).await.expect("沒有開始切換");
    drop(client);

    timeout(HANG_LIMIT, sent(2)).await.expect("斷線後停在半途");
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
pub(crate) fn typed(idle: &str, command: &str) -> String {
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

// MARK: - 切換後的讀取(raychiutw/purrdr.host#437):工作中的切換不寫紀錄,紀錄出現更新的相同欄位之前以切換為準。

pub(crate) const PANEL_EFFORT: &str = include_str!("../../../protocol/agent-controls-switch-screens/claude-panel-effort.txt");
pub(crate) const PANEL_MODEL: &str = include_str!("../../../protocol/agent-controls-switch-screens/claude-panel-model.txt");
pub(crate) const IDLE: &str = include_str!("../../../protocol/agent-controls-switch-screens/claude-idle.txt");

pub(crate) fn composer(text: &str) -> String {
    let rule = "─".repeat(60);
    format!("{rule}\n❯\u{a0}{text}\n{rule}\n  ⏵⏵ auto mode on (shift+tab to cycle)\n")
}

pub(crate) fn output(line: &str) -> String {
    format!("❯ /command\n  ⎿  {line}\n\n{IDLE}")
}

fn transcript_path() -> String {
    format!(".claude/projects/-Users-demo-Projects-demo/{SESSION}.jsonl")
}

fn assistant(model: &str, effort: &str) -> Value {
    json!({"type": "assistant", "effort": effort, "sessionId": SESSION, "version": "2.1.356",
           "message": {"model": model, "role": "assistant", "content": [{"type": "text", "text": "ok"}]}})
}

fn prompt(text: &str) -> Value {
    json!({"type": "user", "sessionId": SESSION, "version": "2.1.356", "message": {"role": "user", "content": text}})
}

impl Fixture {
    fn append(&self, records: &[Value]) {
        let path = transcript_path()
            .split('/')
            .fold(self.home.path().to_owned(), |path, component| path.join(component));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        for record in records {
            text.push_str(&format!("{record}\n"));
        }
        std::fs::write(path, text).unwrap();
    }

    async fn controls(&self) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        client.request(json!({"type": "agent.controls", "request_id": "c1", "pane_id": "w1:p1"})).await
    }
}

/// 切 effort 到 max:紀錄裡還是 medium。
async fn switched_effort_to_max() -> Fixture {
    let fixture = Fixture::start(
        "working",
        "claude",
        vec![
            composer(""),
            composer("/effort"),
            PANEL_EFFORT.to_owned(),
            // 移到 max 之後的面板:沒有 `s`,提示寫明 Enter 只用於這個 session。
            include_str!("../../../protocol/agent-controls-switch-screens/claude-panel-effort-max.txt").to_owned(),
            output("Set effort level to max (this session only)"),
        ],
    )
    .await;
    fixture.append(&[prompt("hi"), assistant("claude-sonnet-5-6", "medium")]);
    let reply = fixture.switch(request("effort", "max")).await;
    assert_eq!(reply["outcome"], "switched", "{reply}");
    fixture.herdr.script_screens(vec![output("Set effort level to max (this session only)")]);
    fixture
}

#[tokio::test]
async fn a_switch_is_still_reported_by_later_reads_until_the_transcript_catches_up() {
    let fixture = switched_effort_to_max().await;

    for _ in 0..2 {
        assert_eq!(fixture.controls().await["effort"]["value"], "max");
    }
    // 切換當下那一輪還在跑,之後寫入的回覆仍是舊等級(2.1.356 實測)。
    fixture.append(&[assistant("claude-sonnet-5-6", "medium")]);
    assert_eq!(fixture.controls().await["effort"]["value"], "max");
    // 下一輪的回覆是新的紀錄:之後以紀錄為準。
    fixture.append(&[prompt("again"), assistant("claude-sonnet-5-6", "low")]);
    assert_eq!(fixture.controls().await["effort"]["value"], "low");
}

#[tokio::test]
async fn a_newer_value_on_screen_is_not_covered_by_the_old_switch() {
    let fixture = switched_effort_to_max().await;

    fixture
        .herdr
        .script_screens(vec![format!("{IDLE}\n                         ◐ low · /effort\n")]);
    assert_eq!(fixture.controls().await["effort"]["value"], "low");
    fixture.herdr.script_screens(vec![IDLE.to_owned()]);
    assert_eq!(fixture.controls().await["effort"]["value"], "low", "終端機的改動不能被舊的切換蓋回去");
}

#[tokio::test]
async fn a_command_recorded_after_the_switch_wins() {
    let fixture = switched_effort_to_max().await;

    fixture.append(&[prompt(
        "<local-command-stdout>Set effort level to high (this session only)</local-command-stdout>",
    )]);
    assert_eq!(fixture.controls().await["effort"]["value"], "high");
}

#[tokio::test]
async fn another_session_in_the_same_pane_does_not_inherit_the_switch() {
    let fixture = switched_effort_to_max().await;

    let mut other = snapshot("idle", "claude");
    other["result"]["snapshot"]["agents"][0]["agent_session"]["value"] = json!("00000000-0000-0000-0000-0000000000c2");
    fixture.herdr.set_reply("session.snapshot", other);
    let reply = fixture.controls().await;
    assert_eq!(reply["effort"]["state"], "unknown", "{reply}");
    // 回到原本的 session 也不能復活。
    fixture.herdr.set_reply("session.snapshot", snapshot("idle", "claude"));
    assert_eq!(fixture.controls().await["effort"]["value"], "medium");
}

#[tokio::test]
async fn a_switched_model_reads_back_as_an_id() {
    let fixture = Fixture::start(
        "idle",
        "claude",
        vec![
            composer(""),
            composer("/model"),
            PANEL_MODEL.to_owned(),
            PANEL_MODEL.to_owned(),
            output("Set model to Sonnet 5.5 for this session only"),
        ],
    )
    .await;
    fixture.write(
        ".claude/cache/model-catalog/demo-cc.json",
        &json!({"catalog": {"config": {"models": [{"id": "claude-sonnet-5-5", "name": "Sonnet 5.5"}]}}}).to_string(),
    );
    fixture.append(&[prompt("hi"), assistant("claude-opus-5-5", "medium")]);

    let reply = fixture.switch(request("model", "Sonnet 5.5")).await;

    let expected = json!({"state": "known", "value": "claude-sonnet-5-5", "display": "Sonnet 5.5", "source": "screen"});
    assert_eq!(reply["controls"]["model"], expected, "{reply}");
    assert_eq!(fixture.controls().await["model"], expected);
}

/// Shift+Tab 輪一圈沒看到 plan:之後的可選項不再列它、輸入框沒被打字;在終端機換模型後重新列。
#[tokio::test]
async fn an_unreachable_plan_mode_is_not_offered_until_the_model_changes() {
    let mode = |footer: &str| {
        let rule = "─".repeat(60);
        format!("{rule}\n❯\u{a0}\n{rule}\n  {footer}\n")
    };
    let auto = mode("⏵⏵ auto mode on (shift+tab to cycle)");
    let fixture = Fixture::start(
        "idle",
        "claude",
        vec![
            auto.clone(),
            mode("? for shortcuts"),
            mode("⏵⏵ accept edits on (shift+tab to cycle)"),
            auto.clone(),
        ],
    )
    .await;
    fixture.append(&[prompt("hi"), assistant("claude-sonnet-5-6", "medium")]);
    assert!(fixture.controls().await["permission_mode_options"].as_array().unwrap().contains(&json!("plan")));

    let reply = fixture.switch(request("permission_mode", "plan")).await;

    assert_eq!(reply["reason"], "mode_not_in_cycle", "{reply}");
    let options = reply["controls"]["permission_mode_options"].clone();
    assert!(!options.as_array().unwrap().contains(&json!("plan")), "{options}");
    assert_eq!(fixture.controls().await["permission_mode_options"], options);
    assert!(!fixture.herdr.methods().contains(&"pane.send_text".to_owned()));
    fixture.append(&[prompt("again"), assistant("claude-haiku-5-5", "medium")]);
    assert!(fixture.controls().await["permission_mode_options"].as_array().unwrap().contains(&json!("plan")));
}

/// compact 摘要、任務通知、插進來的排隊訊息不是新一輪:之後同一輪的舊 effort 回覆不能讓切換失效。
#[tokio::test]
async fn system_lines_do_not_start_a_new_turn() {
    let fixture = switched_effort_to_max().await;

    fixture.append(&[
        json!({"type": "user", "isCompactSummary": true, "message": {"content": "This session is being continued"}}),
        json!({"type": "user", "origin": {"kind": "task-notification"}, "promptSource": "system", "message": {"content": "<task-notification></task-notification>"}}),
        json!({"type": "attachment", "attachment": {"type": "queued_command", "prompt": "go on", "commandMode": "prompt"}}),
        assistant("claude-sonnet-5-6", "medium"),
    ]);

    assert_eq!(fixture.controls().await["effort"]["value"], "max");
}

/// 送過鍵卻沒確認到結果:舊的切換不能再當成事實;一個鍵都沒送就保留。
#[tokio::test]
async fn an_unconfirmed_switch_drops_the_old_observation_only_if_keys_were_sent() {
    let fixture = switched_effort_to_max().await;
    fixture.herdr.script_screens(vec![composer("還沒打完")]);
    let reply = fixture.switch(request("effort", "low")).await;
    assert_eq!(reply["reason"], "input_not_empty", "{reply}");
    fixture.herdr.script_screens(vec![output("Set effort level to max (this session only)")]);
    assert_eq!(fixture.controls().await["effort"]["value"], "max");

    // 畫面腳本依累計送鍵次數換頁,前面送過的次數先墊掉;面板永遠不出現。
    let sent = fixture.herdr.methods().iter().filter(|method| method.starts_with("pane.send_")).count();
    let mut scripted = vec![IDLE.to_owned(); sent];
    scripted.extend([composer(""), composer("/effort"), IDLE.to_owned()]);
    fixture.herdr.script_screens(scripted);
    let reply = fixture.switch(request("effort", "low")).await;
    assert_eq!(reply["outcome"], "not_applied", "{reply}");
    assert_eq!(reply["controls"]["effort"]["value"], "medium", "{reply}");
}
