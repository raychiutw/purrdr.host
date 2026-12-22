//! Claude Code `/branch` 後的 session 對應(raychiutw/purrdr.host#430、ADR-0039):以 Pane 前景的 claude 行程自己寫的
//! `sessions/<pid>.json` 更正 herdr 回報的 `agent_session`。紀錄裡的行程用測試行程自己(啟動時間取自真的 `ps`)。
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;

use crate::support;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const OLD: &str = "00000000-0000-0000-0000-0000000000c1";
const NEW: &str = "00000000-0000-0000-0000-0000000000c2";
const CWD: &str = "/Users/demo/Projects/demo";
const PROJECT: &str = "-Users-demo-Projects-demo";

fn snapshot() -> Value {
    let agent = json!({"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": "claude", "agent_status": "idle",
                       "cwd": CWD, "agent_session": {"source": "herdr:claude", "agent": "claude", "kind": "id", "value": OLD}});
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}], "agents": [agent.clone()], "panes": [agent]
    }}})
}

fn process_info(pid: u32) -> Value {
    json!({"id": "", "result": {"type": "pane_process_info", "process_info": {
        "shell_pid": 1, "foreground_process_group_id": pid,
        "foreground_processes": [{"pid": pid + 1_000_000, "name": "caffeinate"}, {"pid": pid, "name": "2.1.355", "argv0": "claude"}]
    }}})
}

/// Claude Code 寫 `procStart` 的格式:UTC、C locale 的 `ps -o lstart=`。
fn started(pid: u32) -> String {
    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("TZ", "UTC")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn record() -> Value {
    let pid = std::process::id();
    json!({"pid": pid, "sessionId": NEW, "cwd": CWD, "kind": "interactive", "procStart": started(pid), "version": "2.1.355"})
}

struct Fixture {
    _home: TempDir,
    config: PathBuf,
    herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    /// `custom_config` 為真時 Claude 的設定目錄不在家目錄的 `.claude`(`CLAUDE_CONFIG_DIR`)。
    async fn start(record: Option<&str>, transcript: bool, custom_config: bool, process_info_reply: Option<Value>) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(if custom_config { "claude-config" } else { ".claude" });
        std::fs::create_dir_all(config.join("sessions")).unwrap();
        std::fs::create_dir_all(config.join("projects").join(PROJECT)).unwrap();
        if let Some(record) = record {
            std::fs::write(config.join("sessions").join(format!("{}.json", std::process::id())), record).unwrap();
        }
        // 不合法的 session id 拼出來的路徑上有檔案,也不可以拿來用。
        std::fs::write(config.join("projects").join("secret.jsonl"), "{}\n").unwrap();
        if transcript {
            std::fs::write(config.join("projects").join(PROJECT).join(format!("{NEW}.jsonl")), "{}\n").unwrap();
        }
        let mut replies = vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", snapshot()),
            ("pane.send_keys", json!({"id": "", "result": {"type": "ok"}})),
        ];
        if let Some(reply) = process_info_reply {
            replies.push(("pane.process_info", reply));
        }
        let herdr = FakeHerdr::start(replies).await;
        let service = start_service_with_transcripts(
            herdr.socket.clone(),
            TranscriptEnvironment {
                home: Some(home.path().to_owned()),
                claude_config_dir: custom_config.then(|| config.clone()),
                ..TranscriptEnvironment::default()
            },
        )
        .await;
        Fixture {
            _home: home,
            config,
            herdr,
            service,
        }
    }

    async fn healthy() -> Fixture {
        Fixture::start(Some(&record().to_string()), true, false, Some(process_info(std::process::id()))).await
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        client
    }

    /// agents.list 回報的 (agents[0], panes[0]) 的 session id。
    async fn sessions(&self) -> (String, String) {
        let reply = self.client().await.request(json!({"type": "agents.list", "request_id": "a1"})).await;
        // `agents` 的項目欄位叫 `session`,`panes` 的叫 `agent_session`(protocol 原樣)。
        let id = |list: &str, field: &str| reply[list][0][field]["value"].as_str().unwrap_or_default().to_owned();
        (id("agents", "session"), id("panes", "agent_session"))
    }

    fn process_info_requests(&self) -> usize {
        self.herdr.requests().iter().filter(|request| request["method"] == "pane.process_info").count()
    }
}

fn both(session: &str) -> (String, String) {
    (session.to_owned(), session.to_owned())
}

#[tokio::test]
async fn the_session_the_claude_process_records_replaces_the_stale_one() {
    let fixture = Fixture::healthy().await;

    assert_eq!(fixture.sessions().await, both(NEW));
}

#[tokio::test]
async fn expected_session_is_compared_with_the_new_session() {
    let fixture = Fixture::healthy().await;
    let mut client = fixture.client().await;
    let send = |expected: &str| json!({"type": "pane.send_keys", "request_id": "k1", "pane_id": "w1:p1", "keys": ["esc"], "expected_session": expected});

    assert_eq!(client.request(send(OLD)).await["code"], "pane_changed");
    assert_eq!(client.request(send(NEW)).await["type"], "pane.send_keys.result");
}

#[tokio::test]
async fn claude_config_dir_is_where_the_record_and_the_transcript_are() {
    let fixture = Fixture::start(Some(&record().to_string()), true, true, Some(process_info(std::process::id()))).await;
    assert!(fixture.config.ends_with("claude-config"));

    assert_eq!(fixture.sessions().await, both(NEW));
}

/// 任何一項對不上就維持 herdr 的值。
#[tokio::test]
async fn anything_that_does_not_match_keeps_the_session_herdr_reports() {
    let changed = |field: &str, value: Value| {
        let mut record = record();
        record[field] = value;
        record.to_string()
    };
    let cases = [
        ("pid 被重用(啟動時間不同)", changed("procStart", json!("Thu Jan 1 00:00:00 1970")), true),
        ("沒有啟動時間", changed("procStart", Value::Null), true),
        ("紀錄的 pid 是別人的", changed("pid", json!(1)), true),
        ("不是互動 session", changed("kind", json!("print")), true),
        ("session id 不是合法檔名", changed("sessionId", json!("../secret")), true),
        ("看不懂的格式", "not json".to_owned(), true),
        ("沒有對應的對話紀錄", record().to_string(), false),
    ];
    for (name, content, transcript) in cases {
        let fixture = Fixture::start(Some(&content), transcript, false, Some(process_info(std::process::id()))).await;

        assert_eq!(fixture.sessions().await, both(OLD), "{name}");
    }
}

#[tokio::test]
async fn a_herdr_that_cannot_list_processes_is_not_asked_again_right_away() {
    let fixture = Fixture::start(Some(&record().to_string()), true, false, None).await;

    assert_eq!(fixture.sessions().await, both(OLD));
    assert_eq!(fixture.sessions().await, both(OLD));
    assert_eq!(fixture.process_info_requests(), 1);
}

#[tokio::test]
async fn without_session_records_herdr_is_not_asked_for_processes() {
    let fixture = Fixture::healthy().await;
    std::fs::remove_dir_all(fixture.config.join("sessions")).unwrap();

    assert_eq!(fixture.sessions().await, both(OLD));
    assert_eq!(fixture.process_info_requests(), 0);
}
