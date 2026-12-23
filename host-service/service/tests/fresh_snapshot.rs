//! 讀取操作拿到的快照一定是呼叫之後才向 herdr 要的(raychiutw/purrdr.host#434):進行中的舊讀取被卡住時,
//! 訂閱後的對帳、寫入前的比對與 `agents.list` 都不沿用它,而是共用它結束後的下一次讀取。

use crate::support::patient_herdr_requests;
use std::time::Duration;

use crate::support;

use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::work_signal::{MarkKind, RootKind};
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, recorded, start_service, start_service_with_observer};

/// session.snapshot.ndjson 裡 w1:pA 與 w1:p6 的 Agent session。
const PA_SESSION: &str = "00000000-0000-0000-0000-000000000002";
const P6_SESSION: &str = "00000000-0000-0000-0000-000000000001";

fn hello(request_id: &str) -> Value {
    json!({"type": "hello", "request_id": request_id, "protocol_version": 1})
}

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
        ("agent.prompt", recorded("agent.prompt.ndjson")),
    ])
    .await
}

fn status(agent_status: &str) -> Value {
    json!({"event": "pane.agent_status_changed", "data": {"agent": "claude", "agent_status": agent_status, "pane_id": "w1:pA", "workspace_id": "w1"}})
}

/// w1:pA 是指定狀態,其他 Agent 一律 idle:有 blocked 的 Pane 時主機會自己反覆讀快照判讀畫面,讀取次數就不能當斷言。
fn snapshot_with_status(agent_status: &str) -> Value {
    let mut snapshot = recorded("session.snapshot.ndjson");
    for agent in snapshot["result"]["snapshot"]["agents"].as_array_mut().unwrap() {
        let status = if agent["pane_id"] == "w1:pA" { agent_status } else { "idle" };
        agent["agent_status"] = json!(status);
    }
    snapshot
}

/// queue.changed 由另一個 task 轉送,先後不固定,略過。
async fn reply_of_type(client: &mut TestClient, wanted: &str) {
    while client.receive().await["type"] != wanted {}
}

#[tokio::test]
async fn reconciliation_reads_herdr_after_subscribing_instead_of_joining_an_older_read() {
    let _patient = patient_herdr_requests();
    let herdr = herdr().await;
    herdr.set_reply("session.snapshot", snapshot_with_status("working"));
    let options = ObserverOptions {
        reconnect_initial: Duration::from_millis(20),
        reconnect_maximum: Duration::from_millis(80),
        screen_check_interval: Duration::from_secs(3600),
        shell_check_interval: Duration::from_secs(3600),
        ..ObserverOptions::default()
    };
    let service = start_service_with_observer(herdr.socket.clone(), None, None, options).await;
    service.observer_subscribed().await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello("r1")).await;
    client
        .send(json!({"type": "queue.add", "request_id": "add", "pane_id": "w1:pA", "text": "later", "expected_session": PA_SESSION}))
        .await;
    reply_of_type(&mut client, "queue.add.result").await;

    // 重連:擋住第二次訂閱的回覆,期間讓另一個請求的讀取先開始、卡住。
    let subscribing = herdr.hold_next("events.subscribe");
    herdr.end_subscriptions(None);
    herdr.wait_for_request("events.subscribe", 2, "沒有重新訂閱").await;
    let reads = herdr.count("session.snapshot");
    let older = herdr.hold_next("session.snapshot");
    client.send(json!({"type": "agents.list", "request_id": "older"})).await;
    herdr.wait_for_request("session.snapshot", reads + 1, "舊讀取沒有開始").await;
    herdr.set_reply("session.snapshot", snapshot_with_status("blocked"));
    subscribing.release();
    // 舊讀取回的是斷線前的 working;對帳要的是它之後的下一次讀取(blocked)。
    herdr.reply_once("session.snapshot", snapshot_with_status("working"));
    older.release();
    reply_of_type(&mut client, "agents.list.result").await;
    // Subscribed、Lost、Subscribed。
    service.work_signal().reached(RootKind::Event, 3).await;

    herdr.set_reply("session.snapshot", snapshot_with_status("idle"));
    herdr.push_event(status("idle"));
    service.observer_caught_up(&herdr).await;
    assert_eq!(herdr.count("agent.prompt"), 0, "blocked 之後的 idle 不算做完");

    // 正向對照:事件確實送到,working 之後的 idle 就會送出佇列。
    herdr.set_reply("session.snapshot", snapshot_with_status("working"));
    herdr.push_event(status("working"));
    service.observer_caught_up(&herdr).await;
    herdr.set_reply("session.snapshot", snapshot_with_status("idle"));
    herdr.push_event(status("idle"));
    herdr.wait_for_request("agent.prompt", 1, "事件沒有送到觀察者").await;
}

#[tokio::test]
async fn a_write_is_checked_against_a_read_made_after_the_request() {
    let _patient = patient_herdr_requests();
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut older_client = TestClient::connect(&service).await;
    older_client.request(hello("r1")).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello("r2")).await;
    let older = herdr.hold_next("session.snapshot");
    older_client.send(json!({"type": "agents.list", "request_id": "older"})).await;
    herdr.wait_for_request("session.snapshot", 1, "舊讀取沒有開始").await;
    let changed = recorded("session.snapshot.ndjson")
        .to_string()
        .replace(P6_SESSION, "00000000-0000-0000-0000-0000000000c9");
    // 卡住的舊讀取仍看到原本的 session,之後的讀取看到換過的。
    herdr.reply_once("session.snapshot", recorded("session.snapshot.ndjson"));
    herdr.set_reply("session.snapshot", serde_json::from_str(&changed).unwrap());

    client
        .send(json!({"type": "agent.prompt", "request_id": "p1", "pane_id": "w1:p6", "text": "next", "expected_session": P6_SESSION}))
        .await;
    service.work_signal().reached(MarkKind::SnapshotRequest, 2).await;
    older.release();
    let reply = client.receive().await;

    assert_eq!(reply["code"], "pane_changed", "{reply}");
    assert_eq!(herdr.count("agent.prompt"), 0);
    assert_eq!(older_client.receive().await["type"], "agents.list.result");
}

fn statuses(reply: &Value) -> Vec<Value> {
    reply["agents"].as_array().unwrap().iter().map(|agent| agent["status"].clone()).collect()
}

#[tokio::test]
async fn an_agent_list_after_an_event_does_not_join_a_read_started_before_it() {
    let _patient = patient_herdr_requests();
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut older_client = TestClient::connect(&service).await;
    older_client.request(hello("r1")).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello("r2")).await;
    let older = herdr.hold_next("session.snapshot");
    older_client.send(json!({"type": "agents.list", "request_id": "older"})).await;
    herdr.wait_for_request("session.snapshot", 1, "舊讀取沒有開始").await;
    // 事件之後:herdr 的狀態已經是 blocked,卡住的那次讀取回的仍是 working。
    herdr.reply_once("session.snapshot", snapshot_with_status("working"));
    herdr.set_reply("session.snapshot", snapshot_with_status("blocked"));

    client.send(json!({"type": "agents.list", "request_id": "newer"})).await;
    service.work_signal().reached(MarkKind::SnapshotRequest, 2).await;
    older.release();

    assert!(statuses(&older_client.receive().await).contains(&json!("working")));
    let reply = client.receive().await;
    assert!(statuses(&reply).contains(&json!("blocked")), "{reply}");
}

#[tokio::test]
async fn any_number_of_simultaneous_requests_cost_at_most_one_more_read() {
    let _patient = patient_herdr_requests();
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut older_client = TestClient::connect(&service).await;
    older_client.request(hello("r1")).await;
    let mut clients = Vec::new();
    for _ in 0..4 {
        let mut client = TestClient::connect(&service).await;
        client.request(hello("r2")).await;
        clients.push(client);
    }
    let older = herdr.hold_next("session.snapshot");
    older_client.send(json!({"type": "agents.list", "request_id": "older"})).await;
    herdr.wait_for_request("session.snapshot", 1, "舊讀取沒有開始").await;

    for client in &mut clients {
        client.send(json!({"type": "agents.list", "request_id": "newer"})).await;
    }
    // 舊讀取的一次加四個新請求。
    service.work_signal().reached(MarkKind::SnapshotRequest, 5).await;
    older.release();

    assert_eq!(older_client.receive().await["type"], "agents.list.result");
    for client in &mut clients {
        assert_eq!(client.receive().await["type"], "agents.list.result");
    }
    assert_eq!(herdr.count("session.snapshot"), 2);
}
