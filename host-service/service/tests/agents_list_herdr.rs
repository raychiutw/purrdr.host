//! `agents.list` 回報 herdr 的版本與能力(raychiutw/purrdr.host#472):與 `welcome.herdr` 同一個來源,
//! 握手之後才啟動、更新或重啟的 herdr,同一條連線的下一份清單就看得到。

use crate::support;
use crate::support::patient_herdr_requests;

use purrdr_host_service::HerdrVersionDeadline;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, recorded, start_service, start_service_with_herdr_cli, start_service_with_herdr_version_deadline, unique_socket};
use tokio::sync::{mpsc, oneshot};

async fn fake_herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
    ])
    .await
}

fn pong(version: &str, capabilities: Value) -> Value {
    let mut reply = recorded("ping.ndjson");
    reply["result"]["version"] = json!(version);
    reply["result"]["capabilities"] = capabilities;
    reply
}

async fn hello(client: &mut TestClient) -> Value {
    client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "accepts_herdr_state": true}))
        .await
}

async fn list(client: &mut TestClient) -> Value {
    let reply = client.request(json!({"type": "agents.list", "request_id": "a1"})).await;
    assert_eq!(reply["type"], "agents.list.result", "{reply}");
    reply
}

#[tokio::test]
async fn the_list_reports_the_same_herdr_as_the_welcome() {
    let herdr = fake_herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    let welcome = hello(&mut client).await;

    let reply = list(&mut client).await;

    assert_eq!(welcome["herdr"]["version"], "0.9.5", "{welcome}");
    assert_eq!(reply["herdr"], welcome["herdr"]);
}

#[tokio::test]
async fn a_herdr_started_after_the_handshake_shows_up_on_the_same_connection() {
    let socket = unique_socket();
    let nowhere = purrdr_host_service::herdr_cli::HerdrCli::at_path("purrdr-test-no-such-herdr".into(), Vec::new());
    let service = start_service_with_herdr_cli(socket.clone(), nowhere).await;
    let mut client = TestClient::connect(&service).await;
    let welcome = hello(&mut client).await;
    assert_eq!(welcome["herdr"]["version"], "", "{welcome}");

    let _herdr = FakeHerdr::start_at(
        socket,
        vec![
            ("ping", recorded("ping.ndjson"), std::time::Duration::ZERO),
            ("session.snapshot", recorded("session.snapshot.ndjson"), std::time::Duration::ZERO),
        ],
    )
    .await;

    assert_eq!(list(&mut client).await["herdr"]["version"], "0.9.5");
}

/// 主機服務不記住版本:更新或重啟(同版本、能力不同也算)之後的下一份清單就是新的。
#[tokio::test]
async fn an_updated_or_restarted_herdr_is_reported_by_the_next_list() {
    let herdr = fake_herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    hello(&mut client).await;
    assert_eq!(list(&mut client).await["herdr"]["version"], "0.9.5");

    herdr.set_reply("ping", pong("0.9.6", json!({"health_check": true})));
    let updated = list(&mut client).await;
    assert_eq!(updated["herdr"]["version"], "0.9.6", "{updated}");
    assert_eq!(updated["herdr"]["capabilities"], json!(["health_check"]));

    herdr.set_reply("ping", pong("0.9.6", json!({"live_handoff": true})));
    assert_eq!(list(&mut client).await["herdr"]["capabilities"], json!(["live_handoff"]));
}

/// herdr 是選填欄位:問不到版本不讓整份清單失敗,也不回舊的。
#[tokio::test]
async fn a_list_without_an_answer_to_ping_omits_herdr() {
    let herdr = fake_herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    hello(&mut client).await;
    list(&mut client).await;

    herdr.reply_once("ping", json!({"id": "purrdr:1", "error": {"code": "internal", "message": "no"}}));
    let reply = list(&mut client).await;

    assert!(reply.get("herdr").is_none(), "{reply}");
    assert!(!reply["agents"].as_array().unwrap().is_empty(), "{reply}");
}

/// 問版本走已經在跑的 herdr 的 socket(每份清單多一個 `ping`),不執行任何 herdr 程式。
#[cfg(unix)]
#[tokio::test]
async fn the_list_asks_over_the_socket_and_runs_no_herdr_program() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let program = home.path().join("herdr");
    let ran = home.path().join("ran");
    std::fs::write(&program, format!("#!/bin/sh\n: > '{}'\n", ran.display())).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let herdr = fake_herdr().await;
    let cli = purrdr_host_service::herdr_cli::HerdrCli::at_path(program, Vec::new());
    let service = start_service_with_herdr_cli(herdr.socket.clone(), cli).await;
    let mut client = TestClient::connect(&service).await;
    hello(&mut client).await;
    let before = herdr.methods().len();

    list(&mut client).await;

    let mut asked = herdr.methods()[before..].to_vec();
    asked.sort();
    assert_eq!(asked, ["ping", "session.snapshot"]);
    assert!(!ran.exists(), "執行了 herdr 程式");
}

/// 主機服務開始等版本時交出一個「到期」開關;測試不靠經過時間。
fn manual_deadline() -> (HerdrVersionDeadline, mpsc::UnboundedReceiver<oneshot::Sender<()>>) {
    let (started, waits) = mpsc::unbounded_channel();
    let deadline = HerdrVersionDeadline(std::sync::Arc::new(move || {
        let (expire, expired) = oneshot::channel();
        let _ = started.send(expire);
        Box::pin(async move {
            let _ = expired.await;
        })
    }));
    (deadline, waits)
}

/// 版本與清單同時問;清單讀到才開始計時,到期就省略版本照回,放棄的 ping 關掉連線。
#[tokio::test]
async fn a_silent_ping_does_not_hold_back_the_list() {
    let _patient = patient_herdr_requests();
    let herdr = fake_herdr().await;
    let (deadline, mut waits) = manual_deadline();
    let service = start_service_with_herdr_version_deadline(herdr.socket.clone(), deadline).await;
    let mut client = TestClient::connect(&service).await;
    hello(&mut client).await;
    let ping = herdr.hold_next("ping");
    let snapshot = herdr.hold_next("session.snapshot");

    client.send(json!({"type": "agents.list", "request_id": "a1"})).await;
    herdr.wait_for_request("ping", 2, "版本沒有跟清單同時問").await;
    herdr.wait_for_request("session.snapshot", 1, "沒有讀清單").await;
    assert!(waits.try_recv().is_err(), "清單還沒讀到就開始計時");
    snapshot.release();
    let expire = tokio::select! {
        expire = waits.recv() => expire.unwrap(),
        reply = client.receive() => panic!("沒有期限就回了:{reply}"),
    };
    expire.send(()).unwrap();
    let reply = client.receive().await;

    assert_eq!(reply["type"], "agents.list.result", "{reply}");
    assert!(reply.get("herdr").is_none(), "{reply}");
    herdr.wait_until(|herdr| herdr.abandoned_requests() == 1).await;
    drop(ping);
    assert_eq!(list(&mut client).await["herdr"]["version"], "0.9.5");
}

#[tokio::test]
async fn a_failed_list_does_not_wait_for_the_version() {
    let herdr = fake_herdr().await;
    let (deadline, mut waits) = manual_deadline();
    let service = start_service_with_herdr_version_deadline(herdr.socket.clone(), deadline).await;
    let mut client = TestClient::connect(&service).await;
    hello(&mut client).await;
    let _ping = herdr.hold_next("ping");
    herdr.reply_once("session.snapshot", json!({"id": "purrdr:1", "error": {"code": "internal", "message": "no"}}));

    let reply = client.request(json!({"type": "agents.list", "request_id": "a1"})).await;

    assert_eq!(reply["code"], "herdr_error", "{reply}");
    assert!(waits.try_recv().is_err(), "清單失敗還在等版本");
}
