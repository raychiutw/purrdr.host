//! 以 client 讀取與切換執行中的 Agent 的設定。對面是行程內真的主機服務,herdr 與畫面是假的。

use crate::support;

use std::path::Path;
use std::sync::Arc;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{Capability, Chat, Connection, Error, PermissionMode, Setting, Switch, SwitchOutcome};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};
use tempfile::TempDir;

use crate::agent_controls_switch::{PANEL_EFFORT, PANEL_MODEL, SESSION, composer, mode_screen, output, screen_reply, snapshot, typed};

struct Fixture {
    host: RelayHost,
    home: TempDir,
}

/// 主機依序讀到 `screens`:每送一次字或鍵就換下一個。
async fn host_with(status: &str, agent: &str, screens: Vec<String>) -> Fixture {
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
    let path = home.path().to_owned();
    let configure = move |config| HostServiceConfig {
        transcripts: TranscriptEnvironment {
            home: Some(path.clone()),
            ..TranscriptEnvironment::default()
        },
        ..config
    };
    Fixture {
        host: RelayHost::start_with(herdr, configure).await,
        home,
    }
}

fn write_transcript(home: &Path) {
    let folder = home.join(".claude/projects/-Users-demo-Projects-demo");
    std::fs::create_dir_all(&folder).unwrap();
    let lines = [
        json!({"type": "permission-mode", "permissionMode": "acceptEdits", "sessionId": SESSION}),
        json!({"type": "user", "uuid": "u1", "timestamp": "2026-12-03T01:00:00.000Z", "version": "2.1.334", "message": {"role": "user", "content": "整理"}}),
        json!({"type": "assistant", "uuid": "a1", "timestamp": "2026-12-03T01:00:01.000Z", "version": "2.1.334", "effort": "medium",
               "message": {"role": "assistant", "model": "claude-opus-5-5", "content": [{"type": "text", "text": "好"}]}}),
    ];
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(folder.join(format!("{SESSION}.jsonl")), text).unwrap();
}

async fn chat(connection: &Connection) -> Chat {
    within(connection.chats()).await.unwrap().remove(0)
}

fn sent(herdr: &FakeHerdr) -> Vec<Value> {
    let requests = herdr.requests().into_iter();
    requests
        .filter(|request| matches!(request["method"].as_str(), Some("pane.send_keys" | "pane.send_text")))
        .map(|request| request["params"].clone())
        .collect()
}

async fn the_controls_of_an_agent_are_read_with_what_can_be_chosen(way: Way) {
    let fixture = host_with("idle", "claude", vec![mode_screen("⏵⏵ accept edits on (shift+tab to cycle)")]).await;
    write_transcript(fixture.home.path());
    let connection = fixture.host.connect_read_only(way).await;
    for capability in [
        Capability::Controls,
        Capability::SwitchControls,
        Capability::SwitchWhileWorking,
        Capability::Ultracode,
    ] {
        assert!(connection.supports(capability), "{capability:?}");
    }
    let chat = chat(&connection).await;

    let controls = within(connection.controls(&chat)).await.unwrap();

    assert_eq!(controls.kind.as_ref().unwrap().as_str(), "claude");
    let Setting::Known(model) = &controls.model else { panic!("{controls:?}") };
    assert_eq!((model.id.as_str(), model.name.as_str()), ("claude-opus-5-5", "Opus 5.5"));
    assert_eq!(controls.effort, Setting::Known("medium".to_owned()));
    assert_eq!(controls.permission_mode, Setting::Known(PermissionMode::AcceptEdits));
    assert_eq!(controls.ultracode, Setting::Unknown);
    assert_eq!(controls.efforts, ["low", "medium", "high", "xhigh", "max"]);
    assert!(controls.efforts_are_guessed, "主機上沒有模型目錄");
    assert_eq!(
        controls.permission_modes,
        [PermissionMode::Manual, PermissionMode::AcceptEdits, PermissionMode::Plan]
    );
}

async fn what_an_agent_does_not_have_can_be_told_apart(way: Way) {
    let fixture = host_with("idle", "codex", vec![]).await;
    let connection = fixture.host.connect(way).await;
    let chat = chat(&connection).await;

    let controls = within(connection.controls(&chat)).await.unwrap();

    assert_eq!(controls.permission_mode, Setting::Unsupported);
    assert_eq!(controls.ultracode, Setting::Unsupported);
    assert_eq!(controls.model, Setting::Unknown, "有模型,只是讀不出來");
    assert_eq!(controls.permission_modes, []);
    for change in [Switch::PermissionMode(PermissionMode::Plan), Switch::Ultracode(true)] {
        let report = within(connection.switch(&chat, &change)).await.unwrap();
        assert_eq!(report.outcome, SwitchOutcome::Unsupported, "{change:?}");
    }
    assert_eq!(sent(&fixture.host.herdr), Vec::<Value>::new());
}

async fn a_switch_reports_what_the_host_confirmed(way: Way) {
    let screens = vec![mode_screen("? for shortcuts"), mode_screen("⏵⏵ accept edits on (shift+tab to cycle)")];
    let fixture = host_with("idle", "claude", screens).await;
    let connection = fixture.host.connect(way).await;
    let chat = chat(&connection).await;

    let edits = Switch::PermissionMode(PermissionMode::AcceptEdits);
    let report = within(connection.switch(&chat, &edits)).await.unwrap();

    assert_eq!(report.outcome, SwitchOutcome::Switched);
    assert_eq!(report.controls.permission_mode, Setting::Known(PermissionMode::AcceptEdits));
    assert_eq!(sent(&fixture.host.herdr), [json!({"pane_id": "w1:p1", "keys": ["shift+tab"]})]);
}

async fn ultracode_is_switched_on(way: Way) {
    let idle = include_str!("../../../protocol/agent-controls-switch-screens/claude-idle.txt").to_owned();
    let on = include_str!("../../../protocol/agent-controls-switch-screens/claude-ultracode-on.txt").to_owned();
    let typed = typed(&idle, "/effort ultracode");
    let fixture = host_with("idle", "claude", vec![idle, typed, on]).await;
    let connection = fixture.host.connect(way).await;
    let chat = chat(&connection).await;

    let report = within(connection.switch(&chat, &Switch::Ultracode(true))).await.unwrap();

    assert_eq!(report.outcome, SwitchOutcome::Switched);
    assert_eq!(report.controls.ultracode, Setting::Known(true));
}

async fn the_model_is_switched_for_this_session(way: Way) {
    let confirmed = output("Set model to Sonnet 5.5 for this session only");
    let screens = vec![composer(""), composer("/model"), PANEL_MODEL.to_owned(), PANEL_MODEL.to_owned(), confirmed];
    let fixture = host_with("idle", "claude", screens).await;
    write_transcript(fixture.home.path());
    let cache = fixture.home.path().join(".claude/cache/model-catalog");
    std::fs::create_dir_all(&cache).unwrap();
    let models = json!({"catalog": {"config": {"models": [{"id": "claude-sonnet-5-5", "name": "Sonnet 5.5"}]}}});
    std::fs::write(cache.join("demo-cc.json"), models.to_string()).unwrap();
    let connection = fixture.host.connect(way).await;
    let chat = chat(&connection).await;

    let report = within(connection.switch(&chat, &Switch::Model("claude-sonnet-5-5".to_owned()))).await.unwrap();

    assert_eq!(report.outcome, SwitchOutcome::Switched);
    let Setting::Known(model) = &report.controls.model else {
        panic!("{report:?}")
    };
    assert_eq!((model.id.as_str(), model.name.as_str()), ("claude-sonnet-5-5", "Sonnet 5.5"));
}

async fn the_effort_is_switched_for_this_session(way: Way) {
    let screens = vec![
        composer(""),
        composer("/effort"),
        PANEL_EFFORT.to_owned(),
        include_str!("../../../protocol/agent-controls-switch-screens/claude-panel-effort-max.txt").to_owned(),
        output("Set effort level to max (this session only)"),
    ];
    let fixture = host_with("working", "claude", screens).await;
    write_transcript(fixture.home.path());
    let connection = fixture.host.connect(way).await;
    let chat = chat(&connection).await;

    let report = within(connection.switch(&chat, &Switch::Effort("max".to_owned()))).await.unwrap();

    assert_eq!(report.outcome, SwitchOutcome::Switched);
    assert_eq!(report.controls.effort, Setting::Known("max".to_owned()));
}

async fn an_effort_that_is_listed_may_still_not_be_switchable(way: Way) {
    let fixture = host_with("idle", "agy", vec![]).await;
    let connection = fixture.host.connect(way).await;
    let chat = chat(&connection).await;
    let controls = within(connection.controls(&chat)).await.unwrap();
    let listed = controls.efforts.last().expect("主機列得出來").clone();

    let report = within(connection.switch(&chat, &Switch::Effort(listed))).await.unwrap();

    assert_eq!(report.outcome, SwitchOutcome::Unsupported);
    assert_eq!(sent(&fixture.host.herdr), Vec::<Value>::new());
}

async fn a_chat_seen_before_its_session_was_known_is_checked_again(way: Way) {
    let fixture = host_with("idle", "claude", vec![mode_screen("? for shortcuts")]).await;
    let mut unknown = snapshot("idle", "claude");
    unknown["result"]["snapshot"]["agents"][0].as_object_mut().unwrap().remove("agent_session");
    fixture.host.herdr.set_reply("session.snapshot", unknown);
    let connection = fixture.host.connect(way).await;
    let seen = chat(&connection).await;
    fixture.host.herdr.set_reply("session.snapshot", snapshot("idle", "claude"));

    let plan = Switch::PermissionMode(PermissionMode::Plan);
    assert_eq!(within(connection.switch(&seen, &plan)).await, Err(Error::ChatChanged));
    assert_eq!(sent(&fixture.host.herdr), Vec::<Value>::new());
}

async fn a_switch_that_did_not_happen_says_why(way: Way) {
    let plan = Switch::PermissionMode(PermissionMode::Plan);
    let fixture = host_with("blocked", "claude", vec![mode_screen("? for shortcuts")]).await;
    let connection = fixture.host.connect(way).await;
    let waiting = chat(&connection).await;
    let report = within(connection.switch(&waiting, &plan)).await.unwrap();
    assert_eq!(report.outcome, SwitchOutcome::NeedsAnswer);

    fixture.host.herdr.set_reply("session.snapshot", snapshot("idle", "claude"));
    let bypass = Switch::PermissionMode(PermissionMode::BypassPermissions);
    let report = within(connection.switch(&waiting, &bypass)).await.unwrap();
    assert_eq!(report.outcome, SwitchOutcome::NotOffered);

    let mut another = snapshot("idle", "claude");
    another["result"]["snapshot"]["agents"][0]["agent_session"]["value"] = json!("00000000-0000-0000-0000-0000000000c2");
    fixture.host.herdr.set_reply("session.snapshot", another);
    assert_eq!(within(connection.switch(&waiting, &plan)).await, Err(Error::ChatChanged));

    let watcher = fixture.host.connect_read_only(way).await;
    assert_eq!(within(watcher.switch(&waiting, &plan)).await, Err(Error::ReadOnly));
    assert_eq!(sent(&fixture.host.herdr), Vec::<Value>::new());

    fixture.host.herdr.set_reply("session.snapshot", snapshot("idle", "claude"));
    let report = within(connection.switch(&waiting, &plan)).await.unwrap();
    assert_eq!(report.outcome, SwitchOutcome::NotConfirmed, "按了鍵,畫面沒有變");
    assert_eq!(report.controls.permission_mode, Setting::Known(PermissionMode::Manual));
}

async fn a_switch_whose_outcome_is_unknown_is_not_repeated(way: Way) {
    let Fixture { host, home: _home } = host_with("idle", "claude", vec![mode_screen("? for shortcuts")]).await;
    let connection = Arc::new(host.connect(way).await);
    let chat = chat(&connection).await;
    let _gate = host.herdr.hold_next("pane.send_keys");
    let switching = tokio::spawn({
        let connection = connection.clone();
        async move { connection.switch(&chat, &Switch::PermissionMode(PermissionMode::Plan)).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("pane.send_keys") == 1).await;

    let host = host.restart().await;

    assert_eq!(within(switching).await.unwrap(), Err(Error::OutcomeUnknown));
    within(connection.chats()).await.unwrap();
    assert_eq!(host.herdr.count("pane.send_keys"), 1);
}

crate::each_way! {
    the_controls_of_an_agent_are_read_with_what_can_be_chosen
    what_an_agent_does_not_have_can_be_told_apart
    a_switch_reports_what_the_host_confirmed
    ultracode_is_switched_on
    the_model_is_switched_for_this_session
    the_effort_is_switched_for_this_session
    an_effort_that_is_listed_may_still_not_be_switchable
    a_chat_seen_before_its_session_was_known_is_checked_again
    a_switch_that_did_not_happen_says_why
    a_switch_whose_outcome_is_unknown_is_not_repeated
}
