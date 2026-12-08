//! herdr 狀態只由一個 module 維持(raychiutw/purrdr.host#121):各處不再自行請求 snapshot,同時要狀態的請求共用一次讀取，
//! 斷線重連後以 snapshot 對帳。

use crate::support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use purrdr_host_service::agent_observer::ObserverOptions;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, recorded, start_service, start_service_with_observer};

fn hello(request_id: &str) -> Value {
    json!({"type": "hello", "request_id": request_id, "protocol_version": 1})
}

fn snapshot_requests(herdr: &FakeHerdr) -> usize {
    herdr.methods().iter().filter(|method| *method == "session.snapshot").count()
}

#[tokio::test]
async fn simultaneous_agent_lists_share_one_herdr_snapshot() {
    let herdr = FakeHerdr::start_delayed(vec![
        ("ping", recorded("ping.ndjson"), Duration::ZERO),
        ("session.snapshot", recorded("session.snapshot.ndjson"), Duration::from_millis(500)),
    ])
    .await;
    let service = start_service(herdr.socket.clone()).await;
    let mut clients = Vec::new();
    for _ in 0..3 {
        let mut client = TestClient::connect(&service).await;
        client.request(hello("r1")).await;
        clients.push(client);
    }
    let before = snapshot_requests(&herdr);

    for client in &mut clients {
        client.send(json!({"type": "agents.list", "request_id": "list"})).await;
    }
    for client in &mut clients {
        let reply = client.receive_within(Duration::from_secs(5)).await;
        assert_eq!(reply["type"], "agents.list.result", "{reply}");
        assert_eq!(reply["agents"].as_array().map(Vec::len), Some(3), "{reply}");
    }

    assert_eq!(snapshot_requests(&herdr) - before, 1, "三個同時的 agents.list 應共用一次 snapshot");
}

#[tokio::test]
async fn a_later_agent_list_reads_herdr_again() {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
    ])
    .await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello("r1")).await;
    client.request(json!({"type": "agents.list", "request_id": "first"})).await;

    let mut renamed = recorded("session.snapshot.ndjson");
    renamed["result"]["snapshot"]["agents"] = json!([]);
    herdr.set_reply("session.snapshot", renamed);
    let reply = client.request(json!({"type": "agents.list", "request_id": "second"})).await;

    assert_eq!(reply["agents"], json!([]), "讀完的 snapshot 不可被當成快取重用:{reply}");
}

fn observer_options() -> ObserverOptions {
    ObserverOptions {
        reconnect_initial: Duration::from_millis(20),
        reconnect_maximum: Duration::from_millis(80),
        ..ObserverOptions::default()
    }
}

fn status(pane_id: &str, agent_status: &str) -> Value {
    json!({"event": "pane.agent_status_changed", "data": {"agent": "claude", "agent_status": agent_status, "pane_id": pane_id, "workspace_id": "w1"}})
}

fn prompts(herdr: &FakeHerdr) -> usize {
    herdr.methods().iter().filter(|method| *method == "agent.prompt").count()
}

fn snapshot_with_status(pane_id: &str, agent_status: &str) -> Value {
    let mut snapshot = recorded("session.snapshot.ndjson");
    for agent in snapshot["result"]["snapshot"]["agents"].as_array_mut().unwrap() {
        if agent["pane_id"] == pane_id {
            agent["agent_status"] = json!(agent_status);
        }
    }
    snapshot
}

#[tokio::test]
async fn reconnecting_reconciles_statuses_so_an_idle_after_a_missed_blocked_does_not_count_as_finished() {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
        ("agent.prompt", recorded("agent.prompt.ndjson")),
    ])
    .await;
    let service = start_service_with_observer(herdr.socket.clone(), None, None, observer_options()).await;
    herdr.wait_until(|herdr| herdr.open_subscriptions() == 1 && snapshot_requests(herdr) >= 2).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello("r1")).await;
    let added = client
        .request(
            json!({"type": "queue.add", "request_id": "add", "pane_id": "w1:pA", "text": "later", "expected_session": "00000000-0000-0000-0000-000000000002"}),
        )
        .await;
    assert_eq!(added["type"], "queue.add.result", "{added}");

    // 斷線期間 pA 從 working 變成 blocked:重連後的對帳要記下 blocked。
    herdr.set_reply("session.snapshot", snapshot_with_status("w1:pA", "blocked"));
    herdr.end_subscriptions(None);
    herdr
        .wait_until(|herdr| herdr.open_subscriptions() == 1 && herdr.methods().iter().filter(|method| *method == "events.subscribe").count() == 2)
        .await;
    herdr.set_reply("session.snapshot", snapshot_with_status("w1:pA", "idle"));
    herdr.push_event(status("w1:pA", "idle"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(prompts(&herdr), 0, "blocked 之後的 idle 不算做完");

    herdr.push_event(status("w1:pA", "working"));
    herdr.push_event(status("w1:pA", "idle"));
    herdr.wait_until(|herdr| prompts(herdr) == 1).await;
}

fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

#[test]
fn only_the_herdr_state_module_names_the_snapshot_method() {
    let source_directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    assert!(source_directory.join("herdr_state.rs").is_file(), "herdr 狀態 module 不存在");
    let mut files = Vec::new();
    rust_files(&source_directory, &mut files);

    let violations: Vec<String> = files
        .iter()
        .filter(|file| !file.ends_with("herdr_state.rs"))
        .filter(|file| std::fs::read_to_string(file).unwrap().contains("\"session.snapshot\""))
        .map(|file| file.display().to_string())
        .collect();

    assert!(violations.is_empty(), "這些檔案自行請求 snapshot:{violations:?}");
}
