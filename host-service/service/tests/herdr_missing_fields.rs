//! herdr 快照的 Agent 項目缺欄位時,各請求怎麼處理(raychiutw/purrdr.host#443)。
//! 以 WebSocket client 對每一種缺法問同一組請求,一列是一種缺法。

use crate::support;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, recorded, start_file_service, start_service_with_transcripts};

const SESSION: &str = "00000000-0000-0000-0000-0000000000c1";
const PROSE: &str = "The exporter now writes the header row before any data rows.";
const BORDER: &str = "────────────────────────────────────────────────────────────";

/// 每個請求有沒有用到 session。
#[derive(Debug, PartialEq)]
struct Uses {
    /// `agents.list` 帶 `session`。
    listed: bool,
    /// `slash.list` 有對話紀錄裡的 session 層 skill。
    slash: bool,
    /// `transcript.locate` 找到對話紀錄。
    located: bool,
    /// `sessions.list` 把它當成執行中而排除。
    running: bool,
    /// `expected_session` 相符,按鍵送得出去。
    guarded: bool,
    /// `agent.controls` 的模型取自對話紀錄。
    controls: bool,
    /// `pane.screen_state` 認得預覽已寫進對話紀錄。
    preview: bool,
}

fn uses(listed: bool, slash: bool, located: bool, running: bool, guarded: bool, controls: bool, preview: bool) -> Uses {
    Uses {
        listed,
        slash,
        located,
        running,
        guarded,
        controls,
        preview,
    }
}

fn agent() -> Value {
    json!({"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": "claude", "agent_status": "idle",
           "cwd": "/Users/demo/Projects/demo",
           "agent_session": {"source": "herdr:claude", "agent": "claude", "kind": "id", "value": SESSION}})
}

fn without(pointer: &str) -> Value {
    let mut agent = agent();
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    agent.pointer_mut(parent).unwrap().as_object_mut().unwrap().remove(key).unwrap();
    agent
}

fn with(pointer: &str, value: Value) -> Value {
    let mut agent = agent();
    *agent.pointer_mut(pointer).unwrap() = value;
    agent
}

fn snapshot(agent: &Value) -> Value {
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}], "agents": [agent]}}})
}

async fn herdr(agent: &Value) -> FakeHerdr {
    let screen = format!("⏺ {PROSE}\n\n✻ Pondering… (esc to interrupt)\n\n{BORDER}\n❯ \n{BORDER}\n  ? for shortcuts\n");
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", snapshot(agent)),
        (
            "pane.read",
            json!({"id": "", "result": {"type": "pane_read", "read": {"text": screen, "truncated": false}}}),
        ),
        ("pane.send_keys", recorded("pane.send_keys.ndjson")),
    ])
    .await
}

async fn observed(agent: &Value) -> Uses {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join(".claude/projects/-Users-demo-Projects-demo");
    std::fs::create_dir_all(&folder).unwrap();
    let transcript: String = [
        json!({"type": "attachment", "attachment": {"type": "skill_listing", "content": "- from-session: x", "names": ["from-session"], "isInitial": true}}),
        json!({"type": "user", "uuid": "u1", "version": "2.1.334", "timestamp": "2026-12-03T01:00:00.000Z", "cwd": "/Users/demo/Projects/demo",
               "message": {"role": "user", "content": "hi"}}),
        json!({"type": "assistant", "uuid": "a1", "version": "2.1.334", "timestamp": "2026-12-03T01:00:05.000Z",
               "message": {"role": "assistant", "model": "claude-opus-5-5", "content": [{"type": "text", "text": PROSE}]}}),
    ]
    .iter()
    .map(|line| format!("{line}\n"))
    .collect();
    std::fs::write(folder.join(format!("{SESSION}.jsonl")), transcript).unwrap();
    let herdr = herdr(agent).await;
    let environment = TranscriptEnvironment {
        home: Some(home.path().to_owned()),
        ..TranscriptEnvironment::default()
    };
    let service = start_service_with_transcripts(herdr.socket.clone(), environment).await;
    let mut client = TestClient::connect(&service).await;
    client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let listed = client.request(json!({"type": "agents.list", "request_id": "r1"})).await;
    let slash = client.request(json!({"type": "slash.list", "request_id": "r2", "pane_id": "w1:p1"})).await;
    let located = client
        .request(json!({"type": "transcript.locate", "request_id": "r3", "session": {"kind": "id", "value": SESSION}, "header": false}))
        .await;
    let sessions = client.request(json!({"type": "sessions.list", "request_id": "r4"})).await;
    let keys = client
        .request(json!({"type": "pane.send_keys", "request_id": "r5", "pane_id": "w1:p1", "keys": ["enter"], "expected_session": SESSION}))
        .await;
    let controls = client.request(json!({"type": "agent.controls", "request_id": "r6", "pane_id": "w1:p1"})).await;
    let screen = client
        .request(json!({"type": "pane.screen_state", "request_id": "r7", "pane_id": "w1:p1", "want": ["live_preview"]}))
        .await;

    assert_eq!(listed["agents"].as_array().unwrap().len(), 1, "項目不會消失:{listed}");
    Uses {
        listed: !listed["agents"][0]["session"].is_null(),
        slash: slash["commands"].as_array().unwrap().iter().any(|command| command["name"] == "from-session"),
        located: located["type"] == "transcript.locate.result",
        running: sessions["sessions"].as_array().unwrap().is_empty(),
        guarded: keys["type"] == "pane.send_keys.result",
        controls: controls["model"]["source"] == "transcript",
        preview: screen["live_preview"]["state"] == "none",
    }
}

#[tokio::test]
async fn each_request_treats_a_missing_field_in_its_own_way() {
    for (name, agent, expected) in [
        ("齊全", agent(), uses(true, true, true, true, true, true, true)),
        (
            "session 缺 kind",
            without("/agent_session/kind"),
            uses(false, false, false, true, true, true, true),
        ),
        (
            "session 的 kind 不是字串",
            with("/agent_session/kind", json!(1)),
            uses(false, false, false, true, true, true, true),
        ),
        (
            "session 缺 source",
            without("/agent_session/source"),
            uses(false, false, false, true, true, true, true),
        ),
        (
            "session 缺 agent",
            without("/agent_session/agent"),
            uses(false, false, false, true, true, true, true),
        ),
        (
            "session 缺 value",
            without("/agent_session/value"),
            uses(false, false, false, false, false, false, false),
        ),
        ("缺 Agent 名稱", without("/agent"), uses(true, false, false, true, true, false, false)),
        ("缺工作資料夾", without("/cwd"), uses(true, true, true, true, true, true, true)),
    ] {
        assert_eq!(observed(&agent).await, expected, "{name}");
    }
}

#[tokio::test]
async fn a_slash_list_for_an_empty_pane_id_uses_the_entry_without_a_pane_id() {
    let project = tempfile::tempdir_in(support::test_files_directory()).unwrap();
    std::fs::create_dir_all(project.path().join(".claude/commands")).unwrap();
    std::fs::write(project.path().join(".claude/commands/deploy.md"), "---\ndescription: deploy\n---\n").unwrap();
    let mut entry = without("/pane_id");
    entry["cwd"] = json!(project.path().to_string_lossy());
    let herdr = herdr(&entry).await;
    let home = tempfile::tempdir().unwrap();
    let options = FileServiceOptions {
        transcripts: TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            ..TranscriptEnvironment::default()
        },
        temporary_directory: None,
        state_directory: None,
    };
    let service = start_file_service(herdr.socket.clone(), options).await;
    let mut client = TestClient::connect(&service).await;
    client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let reply = client.request(json!({"type": "slash.list", "request_id": "r1", "pane_id": ""})).await;

    assert_eq!(reply["commands"][0]["name"], "deploy", "{reply}");
}

#[tokio::test]
async fn stopping_an_agent_without_a_readable_status_does_not_assume_it_is_working() {
    for (name, agent) in [
        ("缺狀態", without("/agent_status")),
        ("狀態不是字串", with("/agent_status", json!(1))),
        ("不認得的狀態", with("/agent_status", json!("sleeping"))),
    ] {
        let herdr = herdr(&agent).await;
        herdr.set_reply(
            "pane.read",
            json!({"id": "", "result": {"type": "pane_read", "read": {"text": format!("⏺ done\n\n{BORDER}\n❯ \n{BORDER}\n  ? for shortcuts\n"), "truncated": false}}}),
        );
        let service = support::start_service(herdr.socket.clone()).await;
        let mut client = TestClient::connect(&service).await;
        client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

        let reply = client
            .request(json!({"type": "agent.stop", "request_id": "r1", "pane_id": "w1:p1", "target": "turn"}))
            .await;

        assert_eq!(reply["outcome"], "nothing_running", "{name}:{reply}");
    }
}
