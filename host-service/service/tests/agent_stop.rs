//! `agent.stop`(raychiutw/purrdr.host#429)。判斷與按鍵的案例表在 protocol/agent-stop-cases.json(src/agent_stop/tests.rs 讀);
//! 這裡驗接線:herdr 請求、被拒的情境(唯讀、session 不符、Pane 沒有 Agent)什麼都不送、welcome 的能力旗標。

use std::io::Write;
use std::time::Duration;

use crate::support;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, HANG_LIMIT, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;
use tokio::time::timeout;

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
    home: TempDir,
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
        Fixture { home, herdr, service }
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
    for name in ["agent_stop", "agent_stop_one"] {
        assert!(features.iter().any(|feature| feature == name), "{welcome}");
    }
}

const REVIEWER: &str = "a15a7febeb2f34b5f";

const TRANSCRIPT: &str = ".claude/projects/-Users-demo-Projects-demo";

impl Fixture {
    /// 主機按下 `x` 之後,對話紀錄寫下 `status`。
    async fn ends_when_stopped(&self, status: &str) {
        let until_pressed = async {
            while !self.sent_keys().contains(&json!(["x"])) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(HANG_LIMIT, until_pressed).await.expect("沒有按下停止");
        let told = format!("<task-notification>\n<task-id>{REVIEWER}</task-id>\n<status>{status}</status>\n</task-notification>");
        let ended = json!({"type": "queue-operation", "operation": "enqueue", "content": told});
        self.append(&ended);
    }

    fn append(&self, record: &Value) {
        let transcript = self.home.path().join(TRANSCRIPT).join(format!("{SESSION}.jsonl"));
        let mut file = std::fs::File::options().append(true).open(transcript).unwrap();
        writeln!(file, "{record}").unwrap();
    }

    /// 三個背景子代理還在跑,其中兩個同名。
    fn launch_agents(&self) {
        let folder = self.home.path().join(TRANSCRIPT);
        let subagents = folder.join(SESSION).join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        let mut lines = String::new();
        for (id, name) in [(REVIEWER, "Review sign-in tests"), ("a1", "Check links"), ("a2", "Check links")] {
            let meta = json!({"agentType": "general-purpose", "description": name});
            std::fs::write(subagents.join(format!("agent-{id}.meta.json")), meta.to_string()).unwrap();
            let launched = json!({"type": "user", "toolUseResult": {"status": "async_launched", "agentId": id, "description": name}});
            lines += &format!("{launched}\n");
        }
        std::fs::write(folder.join(format!("{SESSION}.jsonl")), lines).unwrap();
    }
}

fn request_one(agent_id: &str) -> Value {
    let mut message = request("agent");
    message["agent_id"] = json!(agent_id);
    message
}

const STOPS_THE_REVIEWER: [&str; 7] = [
    "one-waiting",
    "one-typed",
    "one-list",
    "one-list-on-target",
    "one-detail",
    "one-list-after",
    "one-closed",
];

#[tokio::test]
async fn only_the_background_agent_that_was_picked_is_stopped() {
    let fixture = Fixture::start("working", "claude", &STOPS_THE_REVIEWER).await;
    fixture.launch_agents();

    let listed = fixture.send(json!({"type": "agent.background", "request_id": "b1", "pane_id": "w1:p1"})).await;

    assert_eq!(
        listed,
        json!({"type": "agent.background.result", "request_id": "b1", "can_stop_one": true, "agents": [
            {"agent_id": REVIEWER, "name": "Review sign-in tests", "kind": "general-purpose"},
            {"name": "Check links", "kind": "general-purpose"},
            {"name": "Check links", "kind": "general-purpose"},
        ]})
    );
    assert_eq!(fixture.sent_keys(), Vec::<Value>::new(), "列出來不碰終端機");

    let (reply, ()) = tokio::join!(fixture.send(request_one(REVIEWER)), fixture.ends_when_stopped("killed"));

    assert_eq!(
        reply,
        json!({"type": "agent.stop.result", "request_id": "s1", "target": "agent", "outcome": "stopped",
               "background_agents": 4, "background_shells": 0})
    );
    let keys = [
        json!(null),
        json!(["enter"]),
        json!(["down", "down", "down"]),
        json!(["enter"]),
        json!(["x"]),
        json!(["esc"]),
    ];
    assert_eq!(fixture.sent_keys(), keys);
}

#[tokio::test]
async fn one_that_is_gone_or_cannot_be_told_apart_is_not_looked_for() {
    let fixture = Fixture::start("working", "claude", &["one-waiting"]).await;
    fixture.launch_agents();

    assert_eq!(fixture.send(request_one("a9")).await["outcome"], "gone");
    assert_eq!(fixture.send(request_one("a1")).await["outcome"], "ambiguous");
    assert_eq!(fixture.send(request("agent")).await["code"], "invalid_message");
    assert_eq!(fixture.sent_keys(), Vec::<Value>::new());
}

#[tokio::test]
async fn an_agent_whose_background_agents_cannot_be_stopped_one_by_one_says_so() {
    let fixture = Fixture::start("working", "codex", &["one-waiting"]).await;

    let listed = fixture.send(json!({"type": "agent.background", "request_id": "b1", "pane_id": "w1:p1"})).await;

    assert_eq!(
        listed,
        json!({"type": "agent.background.result", "request_id": "b1", "can_stop_one": false, "agents": []})
    );
    assert_eq!(fixture.send(request_one("a1")).await["outcome"], "unsupported");
    assert_eq!(fixture.sent_keys(), Vec::<Value>::new());
}

#[tokio::test]
async fn an_idle_agent_has_no_background_agents_left() {
    let fixture = Fixture::start("idle", "claude", &["one-waiting"]).await;
    fixture.launch_agents();

    let listed = fixture.send(json!({"type": "agent.background", "request_id": "b1", "pane_id": "w1:p1"})).await;

    assert_eq!((&listed["can_stop_one"], &listed["agents"]), (&json!(true), &json!([])));
}

/// 主回合結束後 herdr 說閒著,子代理還在等自己開的指令。紀錄也可能是關掉之前留下的,所以畫面上要看得到它。
#[tokio::test]
async fn an_idle_agent_still_lists_those_that_wait_for_their_own_work() {
    for (screen, listed) in [
        ("waits-only", json!([{"name": "Check links", "kind": "general-purpose"}])),
        ("waits-only-killed", json!([])),
    ] {
        let fixture = Fixture::start("idle", "claude", &[screen]).await;
        fixture.launch_agents();
        let note = "This agent stopped with background work of its own still running.";
        for id in ["a1", REVIEWER] {
            let told = format!("<task-notification>\n<task-id>{id}</task-id>\n<status>completed</status>\n<note>{note}</note>\n</task-notification>");
            fixture.append(&json!({"type": "queue-operation", "operation": "enqueue", "content": told}));
        }

        let reply = fixture.send(json!({"type": "agent.background", "request_id": "b1", "pane_id": "w1:p1"})).await;

        assert_eq!(reply["agents"], listed, "{screen}");
        assert_eq!(fixture.sent_keys(), Vec::<Value>::new());
    }
}

#[tokio::test]
async fn whether_it_was_stopped_is_what_the_transcript_says() {
    let fixture = Fixture::start("working", "claude", &STOPS_THE_REVIEWER).await;
    fixture.launch_agents();
    assert_eq!(
        fixture.send(request_one(REVIEWER)).await["outcome"],
        "not_stopped",
        "畫面上不見了,紀錄還沒說它結束"
    );

    let fixture = Fixture::start("working", "claude", &STOPS_THE_REVIEWER).await;
    fixture.launch_agents();
    let (reply, ()) = tokio::join!(fixture.send(request_one(REVIEWER)), fixture.ends_when_stopped("completed"));
    assert_eq!(reply["outcome"], "gone", "剛好自己做完");
}

#[tokio::test]
async fn one_that_is_still_running_but_not_on_the_screen_is_not_said_to_be_gone() {
    let screens = ["one-waiting", "one-typed", "one-list-after", "one-closed"];
    let fixture = Fixture::start("working", "claude", &screens).await;
    fixture.launch_agents();

    assert_eq!(fixture.send(request_one(REVIEWER)).await["outcome"], "unreadable");
}

#[tokio::test]
async fn the_list_is_closed_again_even_when_the_app_is_gone() {
    let fixture = Fixture::start("working", "claude", &STOPS_THE_REVIEWER).await;
    fixture.launch_agents();
    let mut client = TestClient::connect(&fixture.service).await;
    client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    client.send(request_one(REVIEWER)).await;
    let sent = async |count: usize| {
        while fixture.sent_keys().len() < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(HANG_LIMIT, sent(2)).await.expect("沒有打開清單");
    drop(client);

    timeout(HANG_LIMIT, sent(6)).await.expect("斷線後清單還開著");
    assert_eq!(fixture.sent_keys().last(), Some(&json!(["esc"])));
}

#[tokio::test]
async fn not_being_able_to_read_the_transcript_is_not_an_empty_list() {
    let fixture = Fixture::start("working", "claude", &["one-waiting"]).await;
    let request = json!({"type": "agent.background", "request_id": "b1", "pane_id": "w1:p1"});
    assert_eq!(fixture.send(request.clone()).await["agents"], json!([]), "還沒有紀錄,就沒有啟動過");

    std::fs::create_dir_all(fixture.home.path().join(TRANSCRIPT).join(format!("{SESSION}.jsonl"))).unwrap();
    assert_eq!(fixture.send(request.clone()).await["code"], "transcript_unreadable");

    let mut unknown = snapshot("working", "claude");
    unknown["result"]["snapshot"]["agents"][0].as_object_mut().unwrap().remove("agent_session");
    fixture.herdr.set_reply("session.snapshot", unknown);
    assert_eq!(fixture.send(request).await["code"], "transcript_unreadable", "還不知道是哪一段對話");
}
