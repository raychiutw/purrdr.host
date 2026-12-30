use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::launch_options::claude_home;
use crate::support::fake_orca::{FakeOrca, recorded_options};
use crate::support::{HANG_LIMIT, TestClient, TestHostService, package_directory, start_service_paired_with_orca, unique_socket};

const CHAT: &str = "orca:chat-a";
const SESSION: &str = "session-a";
const PANE_KEY: &str = "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc";
const TERMINAL: &str = "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da";
const ROOT: &str = "root-t";
const SHIFT_TAB: &str = "\u{1b}[Z";

async fn orca_with_a_chat() -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", SESSION);
    orca.set_options(SESSION, recorded_options());
    orca
}

async fn app(orca: &FakeOrca, pane: &str, home: Option<PathBuf>) -> (TestHostService, TestClient) {
    let service = start_service_paired_with_orca(unique_socket(), orca, home, None).await;
    let mut client = TestClient::connect(&service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
        "accepts_agent_sources": true, "accepts_agent_source_controls": true, "accepts_herdr_state": true});
    let welcome = client.request(hello).await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("agent_source_controls")), "{welcome}");
    agent_until(&mut client, pane, |agent| agent["pane_id"] == pane).await;
    (service, client)
}

async fn agent_until(client: &mut TestClient, pane: &str, condition: impl Fn(&Value) -> bool) {
    let mut agent = Value::Null;
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
        let mut agents = list["agents"].as_array().into_iter().flatten();
        agent = agents.find(|agent| agent["pane_id"] == pane).cloned().unwrap_or_default();
        if condition(&agent) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("對話沒有變成預期的樣子:{agent}");
}

async fn answer(client: &mut TestClient, message: Value) -> Value {
    client.send(message).await;
    loop {
        let reply = client.receive_within(HANG_LIMIT).await;
        if reply["type"] != "request.accepted" {
            return reply;
        }
    }
}

async fn controls(client: &mut TestClient, pane: &str) -> Value {
    answer(client, json!({"type": "agent.controls", "request_id": "read", "pane_id": pane})).await
}

async fn switch(client: &mut TestClient, pane: &str, control: &str, value: &str) -> Value {
    let request = json!({"type": "agent.controls.switch", "request_id": "switch", "pane_id": pane, "control": control, "value": value});
    let reply = answer(client, request).await;
    assert_eq!(reply["type"], "agent.controls.switch.result", "{reply}");
    reply
}

fn outcome(reply: &Value) -> (&str, Option<&str>) {
    (reply["outcome"].as_str().unwrap(), reply["reason"].as_str())
}

fn picks(orca: &FakeOrca) -> Vec<(String, String)> {
    let asked = orca.requests("agentSession.setOption");
    let field = |request: &Value, name: &str| request["params"][name].as_str().unwrap().to_owned();
    asked.iter().map(|request| (field(request, "key"), field(request, "value"))).collect()
}

fn pick(key: &str, value: &str) -> (String, String) {
    (key.to_owned(), value.to_owned())
}

#[tokio::test]
async fn a_chat_shows_what_orca_reports_and_offers_only_that() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca, CHAT, None).await;

    let read = controls(&mut client, CHAT).await;

    assert_eq!(read["type"], "agent.controls.result", "{read}");
    assert_eq!(read["agent"], "claude");
    assert_eq!(read["model"], json!({"state": "known", "value": "claude-opus-5-5", "display": "Opus 5.5"}));
    assert_eq!(read["effort"], json!({"state": "known", "value": "medium"}));
    assert_eq!(read["permission_mode"], json!({"state": "known", "value": "normal"}));
    assert_eq!(
        read["model_options"],
        json!([{"value": "claude-opus-5-5", "display": "Opus 5.5"}, {"value": "claude-haiku-5-5", "display": "Haiku 5.5"}])
    );
    assert_eq!(read["effort_options"], json!(["low", "medium", "high"]));
    assert_eq!(read["effort_options_source"], "catalog");
    assert_eq!(
        read["permission_mode_options"],
        json!(["normal", "acceptEdits", "plan", "bypassPermissions", "auto"])
    );
    assert_eq!(read["ultracode"]["state"], "unsupported");
}

#[tokio::test]
async fn an_app_that_does_not_know_these_results_neither_sees_nor_switches_controls() {
    let orca = orca_with_a_chat().await;
    let service = start_service_paired_with_orca(unique_socket(), &orca, None, None).await;
    let mut client = TestClient::connect(&service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.61.20",
        "accepts_agent_sources": true, "accepts_herdr_state": true});
    let welcome = client.request(hello).await;
    let features = welcome["features"].as_array().unwrap();
    assert!(features.contains(&json!("agent_sources")), "{welcome}");
    assert!(!features.contains(&json!("agent_source_controls")), "{welcome}");
    agent_until(&mut client, CHAT, |agent| agent["pane_id"] == CHAT).await;

    let read = controls(&mut client, CHAT).await;
    assert_eq!(read["code"], "agent_action_unsupported", "{read}");
    let request = json!({"type": "agent.controls.switch", "request_id": "switch", "pane_id": CHAT, "control": "model", "value": "claude-haiku-5-5"});
    let refused = answer(&mut client, request).await;
    assert_eq!(refused["code"], "agent_action_unsupported", "{refused}");
    assert!(picks(&orca).is_empty());
}

#[tokio::test]
async fn a_model_without_efforts_offers_none() {
    let orca = orca_with_a_chat().await;
    orca.change_current_options(SESSION, json!({"model": "claude-haiku-5-5", "effort": null}));
    let (_service, mut client) = app(&orca, CHAT, None).await;

    let read = controls(&mut client, CHAT).await;

    assert_eq!(read["model"]["value"], "claude-haiku-5-5", "{read}");
    assert_eq!(read["effort"], json!({"state": "unsupported"}));
    assert_eq!(read["effort_options"], json!([]));
    assert_eq!(read["effort_options_source"], Value::Null);
    let modes = read["permission_mode_options"].as_array().unwrap();
    assert!(!modes.contains(&json!("auto")), "這個模型不支援自動:{read}");
    let refused = switch(&mut client, CHAT, "effort", "high").await;
    assert_eq!(outcome(&refused), ("unsupported", Some("agent_unsupported")));
}

#[tokio::test]
async fn a_model_list_orca_does_not_know_is_not_made_up() {
    let orca = orca_with_a_chat().await;
    let mut options = recorded_options();
    options["modelsKnown"] = json!(false);
    orca.set_options(SESSION, options);
    let (_service, mut client) = app(&orca, CHAT, None).await;

    let read = controls(&mut client, CHAT).await;

    assert_eq!(read["model"]["value"], "claude-opus-5-5", "{read}");
    assert_eq!(read["model_options"], Value::Null);
    let refused = switch(&mut client, CHAT, "model", "claude-haiku-5-5").await;
    assert_eq!(outcome(&refused), ("unsupported", Some("value_not_offered")));
    assert_eq!(picks(&orca), []);
}

#[tokio::test]
async fn permission_modes_follow_what_the_agent_runs_and_what_it_has() {
    for (current, running, expected) in [
        (json!({"permissionMode": "accept-edits"}), None, "acceptEdits"),
        (json!({"permissionMode": "full-access"}), Some("ask"), "normal"),
        (json!({"interactionMode": "plan"}), None, "plan"),
        (
            json!({"permissionMode": "own", "reportedPermissionMode": "bypassPermissions"}),
            None,
            "bypassPermissions",
        ),
    ] {
        let orca = orca_with_a_chat().await;
        orca.change_current_options(SESSION, current.clone());
        orca.change_summary(SESSION, json!({"runningPermissionMode": running}));
        let (_service, mut client) = app(&orca, CHAT, None).await;

        let read = controls(&mut client, CHAT).await;

        assert_eq!(read["permission_mode"]["value"], expected, "{current}:{read}");
    }

    let orca = orca_with_a_chat().await;
    orca.change_row("chat-a", json!({"agent": "codex"}));
    orca.change_current_options(SESSION, json!({"interactionMode": null}));
    let (_service, mut client) = app(&orca, CHAT, None).await;
    let read = controls(&mut client, CHAT).await;
    assert_eq!(read["permission_mode_options"], json!(["normal", "bypassPermissions", "auto"]), "{read}");

    let orca = orca_with_a_chat().await;
    orca.change_row("chat-a", json!({"agent": "pi"}));
    orca.change_current_options(SESSION, json!({"interactionMode": null, "permissionMode": null}));
    let (_service, mut client) = app(&orca, CHAT, None).await;
    let read = controls(&mut client, CHAT).await;
    assert_eq!(read["permission_mode"], json!({"state": "unsupported"}), "{read}");
    assert_eq!(read["permission_mode_options"], json!([]));
}

#[tokio::test]
async fn a_switch_the_agent_confirms_is_switched() {
    let orca = orca_with_a_chat().await;
    orca.apply_options_at_once();
    let (_service, mut client) = app(&orca, CHAT, None).await;

    let reply = switch(&mut client, CHAT, "effort", "high").await;
    assert_eq!(outcome(&reply), ("switched", None), "{reply}");
    assert_eq!(reply["controls"]["effort"]["value"], "high");
    let reply = switch(&mut client, CHAT, "permission_mode", "acceptEdits").await;
    assert_eq!(outcome(&reply), ("switched", None), "{reply}");
    assert_eq!(reply["controls"]["permission_mode"]["value"], "acceptEdits");

    assert_eq!(picks(&orca), [pick("effort", "high"), pick("permissionMode", "accept-edits")]);
}

#[tokio::test]
async fn a_switch_saved_for_the_next_turn_is_not_called_switched() {
    let orca = orca_with_a_chat().await;
    orca.begin_turn(SESSION);
    let (_service, mut client) = app(&orca, CHAT, None).await;
    agent_until(&mut client, CHAT, |agent| agent["status"] == "working").await;

    let reply = switch(&mut client, CHAT, "model", "claude-haiku-5-5").await;
    assert_eq!(outcome(&reply), ("next_turn", None), "{reply}");
    assert_eq!(reply["controls"]["model"]["value"], "claude-opus-5-5", "這一輪還在用原本的");
    let reply = switch(&mut client, CHAT, "permission_mode", "bypassPermissions").await;
    assert_eq!(outcome(&reply), ("next_turn", None), "{reply}");
    assert_eq!(reply["controls"]["permission_mode"]["value"], "normal");

    assert_eq!(picks(&orca), [pick("model", "claude-haiku-5-5"), pick("permissionMode", "full-access")]);
}

#[tokio::test]
async fn plan_is_left_only_after_the_new_permission_mode_is_set() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca, CHAT, None).await;

    assert_eq!(outcome(&switch(&mut client, CHAT, "permission_mode", "plan").await), ("next_turn", None));
    assert_eq!(controls(&mut client, CHAT).await["permission_mode"]["value"], "plan");
    assert_eq!(outcome(&switch(&mut client, CHAT, "permission_mode", "acceptEdits").await), ("next_turn", None));

    assert_eq!(
        picks(&orca),
        [
            pick("interactionMode", "plan"),
            pick("permissionMode", "accept-edits"),
            pick("interactionMode", "default")
        ]
    );
    assert_eq!(controls(&mut client, CHAT).await["permission_mode"]["value"], "acceptEdits");
}

#[tokio::test]
async fn nothing_is_changed_while_the_agent_waits_for_an_answer_or_for_a_value_it_does_not_have() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca, CHAT, None).await;

    for (control, value, expected) in [
        ("model", "claude-opus-4-1", "value_not_offered"),
        ("effort", "max", "value_not_offered"),
        ("permission_mode", "dontAsk", "value_not_offered"),
        ("ultracode", "on", "agent_unsupported"),
    ] {
        let reply = switch(&mut client, CHAT, control, value).await;
        assert_eq!(outcome(&reply), ("unsupported", Some(expected)), "{control}:{reply}");
    }

    orca.change_summary(SESSION, json!({"status": "attention"}));
    agent_until(&mut client, CHAT, |agent| agent["status"] == "blocked").await;
    let reply = switch(&mut client, CHAT, "effort", "high").await;
    assert_eq!(outcome(&reply), ("busy", Some("waiting_for_answer")), "{reply}");
    assert_eq!(reply["controls"]["effort"]["value"], "medium");
    assert_eq!(picks(&orca), []);
}

#[tokio::test]
async fn a_host_that_turned_off_bypassing_permissions_does_not_offer_it() {
    let orca = orca_with_a_chat().await;
    let (service, mut client) = app(&orca, CHAT, None).await;
    std::fs::write(service.state_path.join("host-policy.json"), r#"{"allow_bypass_permissions":false}"#).unwrap();

    let read = controls(&mut client, CHAT).await;
    assert!(
        !read["permission_mode_options"].as_array().unwrap().contains(&json!("bypassPermissions")),
        "{read}"
    );
    let reply = switch(&mut client, CHAT, "permission_mode", "bypassPermissions").await;
    assert_eq!(outcome(&reply), ("unsupported", Some("value_not_offered")), "{reply}");
    assert_eq!(picks(&orca), []);
}

#[tokio::test]
async fn a_host_that_turned_off_bypassing_permissions_does_not_offer_it_in_a_terminal_either() {
    let orca = orca_with_a_terminal("claude", &composer("", "⏵⏵ bypass permissions on (shift+tab to cycle)")).await;
    let (service, mut client) = app(&orca, TERMINAL, None).await;
    let offered = |read: Value| read["permission_mode_options"].as_array().unwrap().contains(&json!("bypassPermissions"));
    assert!(offered(controls(&mut client, TERMINAL).await), "正在用的列得出來");

    std::fs::write(service.state_path.join("host-policy.json"), r#"{"allow_bypass_permissions":false}"#).unwrap();

    assert!(!offered(controls(&mut client, TERMINAL).await));
    let reply = switch(&mut client, TERMINAL, "permission_mode", "bypassPermissions").await;
    assert_eq!(outcome(&reply), ("unsupported", Some("value_not_offered")), "{reply}");
    assert!(orca.typed_pieces().is_empty());
}

#[tokio::test]
async fn efforts_orca_does_not_know_are_not_called_unsupported_and_chat_only_ones_are_offered() {
    let orca = orca_with_a_chat().await;
    let mut options = recorded_options();
    options["models"][0]["chatEfforts"] = json!([{"value": "ultracode", "label": "Ultracode"}]);
    options["models"][1]["effortsKnown"] = json!(false);
    orca.set_options(SESSION, options);
    let (_service, mut client) = app(&orca, CHAT, None).await;

    let read = controls(&mut client, CHAT).await;
    assert_eq!(read["effort_options"], json!(["low", "medium", "high", "ultracode"]), "{read}");

    orca.change_current_options(SESSION, json!({"model": "claude-haiku-5-5", "effort": null}));
    let read = controls(&mut client, CHAT).await;
    assert_eq!(read["effort"], json!({"state": "unknown"}), "{read}");
    assert_eq!(read["effort_options"], json!([]));
}

#[tokio::test]
async fn a_refusal_and_an_unknown_result_are_told_apart() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca, CHAT, None).await;

    orca.refuse(Some("agentSession.setOption"));
    let reply = switch(&mut client, CHAT, "effort", "high").await;
    assert_eq!(outcome(&reply), ("not_applied", Some("refused")), "{reply}");

    orca.refuse_with("agentSession.setOption", "runtime_error");
    let reply = switch(&mut client, CHAT, "effort", "high").await;
    assert_eq!(outcome(&reply), ("not_applied", Some("unconfirmed")), "{reply}");
}

#[tokio::test]
async fn a_chat_that_is_another_one_now_or_cannot_be_read_is_an_error() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca, CHAT, None).await;

    let elsewhere = json!({"type": "agent.controls.switch", "request_id": "switch", "pane_id": CHAT, "control": "effort", "value": "high",
        "expected_session": "session-z"});
    assert_eq!(answer(&mut client, elsewhere).await["code"], "pane_changed");

    orca.refuse(Some("agentSession.options"));
    assert_eq!(controls(&mut client, CHAT).await["code"], "agent_action_unsupported");
    orca.refuse_with("agentSession.options", "runtime_error");
    assert_eq!(controls(&mut client, CHAT).await["code"], "agent_source_unavailable");
    assert_eq!(picks(&orca), []);
}

fn screen(name: &str) -> String {
    let path = package_directory().join("../../protocol/agent-controls-switch-screens").join(name);
    std::fs::read_to_string(path).unwrap()
}

fn composer(text: &str, footer: &str) -> String {
    let rule = "─".repeat(80);
    format!("⏺ 完成了。\n\n{rule}\n❯ {text}\n{rule}\n  {footer}\n")
}

async fn orca_with_a_terminal(agent: &str, screen: &str) -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.open_agent_terminal(PANE_KEY, ROOT, agent, screen);
    orca.change_row(ROOT, json!({"state": "done"}));
    orca
}

#[tokio::test]
async fn claude_in_a_terminal_switches_its_permission_mode_the_way_it_does_in_herdr() {
    let orca = orca_with_a_terminal("claude", &composer("", "? for shortcuts")).await;
    orca.react(PANE_KEY, SHIFT_TAB, &composer("", "⏵⏵ accept edits on (shift+tab to cycle)"));
    let (_service, mut client) = app(&orca, TERMINAL, None).await;

    let read = controls(&mut client, TERMINAL).await;
    assert_eq!(read["agent"], "claude", "{read}");
    assert_eq!(read["permission_mode"]["value"], "normal");
    let reply = switch(&mut client, TERMINAL, "permission_mode", "acceptEdits").await;

    assert_eq!(outcome(&reply), ("switched", None), "{reply}");
    assert_eq!(reply["controls"]["permission_mode"]["value"], "acceptEdits");
    assert_eq!(orca.typed_pieces(), [SHIFT_TAB]);
}

#[tokio::test]
async fn claude_in_a_terminal_takes_a_model_from_its_own_panel_and_keeps_it() {
    let home = claude_home(&json!({}));
    let orca = orca_with_a_terminal("claude", &composer("", "? for shortcuts")).await;
    orca.react(PANE_KEY, "/model", &composer("/model", "? for shortcuts"));
    orca.react(PANE_KEY, "\r", &screen("claude-panel-model.txt"));
    let done = format!("  ⎿  Set model to Haiku 5.5 for this session only\n\n{}", composer("", "? for shortcuts"));
    orca.react(PANE_KEY, "s", &done);
    let (_service, mut client) = app(&orca, TERMINAL, Some(home.path().to_owned())).await;

    let read = controls(&mut client, TERMINAL).await;
    assert_eq!(
        read["model_options"][1],
        json!({"value": "claude-sonnet-5-5", "display": "Sonnet 5.5"}),
        "{read}"
    );
    let reply = switch(&mut client, TERMINAL, "model", "Haiku 5.5").await;

    assert_eq!(outcome(&reply), ("switched", None), "{reply}");
    assert_eq!(reply["controls"]["model"]["display"], "Haiku 5.5");
    assert_eq!(controls(&mut client, TERMINAL).await["model"]["display"], "Haiku 5.5");
    assert_eq!(orca.typed_pieces(), ["/model", "\r", "\u{1b}[B\u{1b}[B\u{1b}[B", "s"]);
}

#[tokio::test]
async fn a_draft_or_a_waiting_question_in_a_terminal_is_left_alone() {
    let orca = orca_with_a_terminal("claude", &composer("還沒寫完", "? for shortcuts")).await;
    let (_service, mut client) = app(&orca, TERMINAL, None).await;

    let reply = switch(&mut client, TERMINAL, "model", "Haiku 5.5").await;
    assert_eq!(outcome(&reply), ("not_applied", Some("input_not_empty")), "{reply}");

    orca.change_row(ROOT, json!({"state": "blocked"}));
    let reply = switch(&mut client, TERMINAL, "permission_mode", "plan").await;
    assert_eq!(outcome(&reply), ("busy", Some("waiting_for_answer")), "{reply}");
    assert!(orca.typed_pieces().is_empty());
}

#[tokio::test]
async fn codex_in_a_terminal_cannot_be_switched() {
    let orca = orca_with_a_terminal("codex", "› Ask Codex to do anything\n").await;
    let (_service, mut client) = app(&orca, TERMINAL, None).await;

    let read = controls(&mut client, TERMINAL).await;
    assert_eq!(read["agent"], "codex", "{read}");
    assert_eq!((&read["model_options"], &read["effort_options"]), (&json!([]), &json!([])));
    for (control, value) in [("model", "gpt-6-luna"), ("effort", "high"), ("permission_mode", "plan")] {
        let reply = switch(&mut client, TERMINAL, control, value).await;
        assert_eq!(outcome(&reply), ("unsupported", Some("agent_unsupported")), "{control}:{reply}");
    }
    assert!(orca.typed_pieces().is_empty());
}

#[tokio::test]
async fn antigravity_in_a_terminal_lists_only_what_can_be_switched() {
    let orca = orca_with_a_terminal("antigravity", &screen("agy-idle-default.txt")).await;
    let (_service, mut client) = app(&orca, TERMINAL, None).await;

    let read = controls(&mut client, TERMINAL).await;

    assert_eq!(read["agent"], "antigravity", "{read}");
    assert_eq!((&read["model_options"], &read["effort_options"]), (&json!([]), &json!([])), "{read}");
    assert_ne!(read["permission_mode_options"], json!([]), "{read}");
}

#[tokio::test]
async fn a_terminal_that_closes_after_the_keys_were_sent_is_not_called_unchanged() {
    let orca = orca_with_a_terminal("claude", &composer("", "? for shortcuts")).await;
    let (_service, mut client) = app(&orca, TERMINAL, None).await;

    let (reply, ()) = tokio::join!(switch(&mut client, TERMINAL, "permission_mode", "acceptEdits"), async {
        while orca.typed_pieces().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        orca.close_terminal(PANE_KEY);
    });

    assert_eq!(reply["type"], "agent.controls.switch.result", "{reply}");
    assert_eq!(outcome(&reply).0, "not_applied", "{reply}");
    assert_eq!(reply["controls"]["permission_mode"]["state"], "unknown", "{reply}");
}
