//! prompt 與啟動先回已收到，重送不重做(raychiutw/purrdr.host#133)。從協定這一端驗證，herdr 是假的。

use crate::support;
use crate::support::HANG_LIMIT;

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service};

fn hello() -> Value {
    json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"})
}

fn prompt(request_id: &str, idempotency_key: Option<&str>) -> Value {
    let mut message = json!({"type": "agent.prompt", "request_id": request_id, "pane_id": "w1:p6", "text": "幫我看一下測試"});
    if let Some(idempotency_key) = idempotency_key {
        message["idempotency_key"] = json!(idempotency_key);
    }
    message
}

fn agent_start(request_id: &str, idempotency_key: &str) -> Value {
    json!({
        "type": "agent.start",
        "request_id": request_id,
        "pane_id": "w3:p1",
        "name": "feature-sketch",
        "kind": "claude",
        "idempotency_key": idempotency_key
    })
}

fn agent_prompted() -> Value {
    json!({"id": "", "result": {"type": "agent_prompted", "delivery": "written_to_pty"}})
}

/// herdr 的 agent.prompt 慢 `prompt_delay`。
async fn herdr_with_prompt_delay(prompt_delay: Duration) -> FakeHerdr {
    FakeHerdr::start_delayed(vec![
        ("ping", recorded("ping.ndjson"), Duration::ZERO),
        ("session.snapshot", recorded("session.snapshot.ndjson"), Duration::ZERO),
        ("agent.prompt", agent_prompted(), prompt_delay),
        ("agent.start", recorded("agent.start.ndjson"), Duration::ZERO),
    ])
    .await
}

async fn service_in(herdr: &FakeHerdr, state_directory: Option<PathBuf>) -> TestHostService {
    start_file_service(
        herdr.socket.clone(),
        FileServiceOptions {
            transcripts: Default::default(),
            temporary_directory: None,
            state_directory,
        },
    )
    .await
}

async fn connected(service: &TestHostService) -> TestClient {
    let mut client = TestClient::connect(service).await;
    client.request(hello()).await;
    client
}

fn forwarded_count(herdr: &FakeHerdr, method: &str) -> usize {
    herdr.methods().iter().filter(|forwarded| *forwarded == method).count()
}

#[tokio::test]
async fn prompt_with_a_key_is_acknowledged_before_its_result() {
    let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
    let service = service_in(&herdr, None).await;
    let mut client = connected(&service).await;

    client.send(prompt("p1", Some("key-1"))).await;

    assert_eq!(
        client.receive().await,
        json!({"type": "request.accepted", "request_id": "p1", "idempotency_key": "key-1", "repeated": false})
    );
    assert_eq!(
        client.receive().await,
        json!({"type": "agent.prompt.result", "request_id": "p1", "delivery": "written_to_pty"})
    );
}

#[tokio::test]
async fn resent_prompt_after_it_finished_gets_the_first_result_without_reaching_herdr_again() {
    let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
    let service = service_in(&herdr, None).await;
    let mut client = connected(&service).await;
    client.send(prompt("p1", Some("key-1"))).await;
    client.receive().await;
    client.receive().await;

    client.send(prompt("p2", Some("key-1"))).await;

    assert_eq!(
        client.receive().await,
        json!({"type": "request.accepted", "request_id": "p2", "idempotency_key": "key-1", "repeated": true})
    );
    assert_eq!(
        client.receive().await,
        json!({"type": "agent.prompt.result", "request_id": "p2", "delivery": "written_to_pty"})
    );
    assert_eq!(forwarded_count(&herdr, "agent.prompt"), 1);
}

#[tokio::test]
async fn prompt_finishes_after_its_connection_drops_and_a_resend_on_a_new_connection_waits_for_it() {
    let herdr = herdr_with_prompt_delay(Duration::from_secs(1)).await;
    let service = service_in(&herdr, None).await;
    let mut dropped = connected(&service).await;
    dropped.send(prompt("p1", Some("key-1"))).await;
    assert_eq!(dropped.receive().await["type"], "request.accepted");
    drop(dropped);

    let mut reconnected = connected(&service).await;
    reconnected.send(prompt("p2", Some("key-1"))).await;

    assert_eq!(reconnected.receive().await["repeated"], true);
    assert_eq!(
        reconnected.receive().await,
        json!({"type": "agent.prompt.result", "request_id": "p2", "delivery": "written_to_pty"})
    );
    assert_eq!(forwarded_count(&herdr, "agent.prompt"), 1);
}

#[tokio::test]
async fn prompt_without_a_key_replies_without_acknowledgement_and_every_send_reaches_herdr() {
    let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
    let service = service_in(&herdr, None).await;
    let mut client = connected(&service).await;

    let first = client.request(prompt("p1", None)).await;
    let second = client.request(prompt("p2", None)).await;

    assert_eq!(first, json!({"type": "agent.prompt.result", "request_id": "p1", "delivery": "written_to_pty"}));
    assert_eq!(second["request_id"], "p2");
    assert_eq!(forwarded_count(&herdr, "agent.prompt"), 2);
}

#[tokio::test]
async fn key_reused_for_different_text_is_rejected_without_reaching_herdr() {
    let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
    let service = service_in(&herdr, None).await;
    let mut client = connected(&service).await;
    client.send(prompt("p1", Some("key-1"))).await;
    client.receive().await;
    client.receive().await;

    let mut different = prompt("p2", Some("key-1"));
    different["text"] = json!("另一段文字");
    let reply = client.request(different).await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["request_id"], "p2");
    assert_eq!(reply["code"], "invalid_message");
    assert_eq!(forwarded_count(&herdr, "agent.prompt"), 1);
}

#[tokio::test]
async fn same_key_from_another_device_is_a_separate_prompt() {
    let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
    let service = service_in(&herdr, None).await;
    let mut first_device = connected(&service).await;
    let other_device = service.pair_device("另一支手機", false);
    let mut second_device = TestClient::connect_with_token(&service, Some(&other_device.device_token)).await;
    second_device.request(hello()).await;

    first_device.send(prompt("p1", Some("key-1"))).await;
    first_device.receive().await;
    first_device.receive().await;
    second_device.send(prompt("p2", Some("key-1"))).await;

    assert_eq!(second_device.receive().await["repeated"], false);
    assert_eq!(second_device.receive().await["type"], "agent.prompt.result");
    assert_eq!(forwarded_count(&herdr, "agent.prompt"), 2);
}

#[tokio::test]
async fn resent_agent_start_is_not_started_twice() {
    let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
    let service = service_in(&herdr, None).await;
    let mut client = connected(&service).await;
    client.send(agent_start("s1", "start-1")).await;
    assert_eq!(client.receive().await["type"], "request.accepted");
    let first = client.receive().await;

    client.send(agent_start("s2", "start-1")).await;
    assert_eq!(client.receive().await["repeated"], true);
    let second = client.receive().await;

    assert_eq!(first["type"], "agent.start.result");
    assert_eq!(second["type"], first["type"]);
    assert_eq!(second["request_id"], "s2");
    assert_eq!(second["launch_pending"], first["launch_pending"]);
    assert_eq!(forwarded_count(&herdr, "agent.start"), 1);
}

#[tokio::test]
async fn resend_after_a_restart_gets_the_saved_result_without_reaching_herdr_again() {
    let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
    let state_root = tempfile::tempdir().unwrap();
    let before_restart = service_in(&herdr, Some(state_root.path().to_owned())).await;
    let mut client = connected(&before_restart).await;
    client.send(prompt("p1", Some("key-1"))).await;
    client.receive().await;
    client.receive().await;
    let device_token = before_restart.device_token.clone();
    drop(client);
    drop(before_restart);

    let after_restart = service_in(&herdr, Some(state_root.path().to_owned())).await;
    let mut client = TestClient::connect_with_token(&after_restart, Some(&device_token)).await;
    client.request(hello()).await;
    client.send(prompt("p2", Some("key-1"))).await;

    assert_eq!(client.receive().await["repeated"], true);
    assert_eq!(
        client.receive().await,
        json!({"type": "agent.prompt.result", "request_id": "p2", "delivery": "written_to_pty"})
    );
    assert_eq!(forwarded_count(&herdr, "agent.prompt"), 1);
}

#[tokio::test]
async fn resend_of_a_prompt_unfinished_at_restart_is_reported_interrupted_without_reaching_herdr_again() {
    let herdr = herdr_with_prompt_delay(Duration::from_secs(5)).await;
    let state_root = tempfile::tempdir().unwrap();
    let before_restart = service_in(&herdr, Some(state_root.path().to_owned())).await;
    let mut client = connected(&before_restart).await;
    client.send(prompt("p1", Some("key-1"))).await;
    client.receive().await;
    herdr.wait_until(|herdr| herdr.methods().contains(&"agent.prompt".to_owned())).await;
    let device_token = before_restart.device_token.clone();
    drop(client);
    drop(before_restart);

    let after_restart = service_in(&herdr, Some(state_root.path().to_owned())).await;
    let mut client = TestClient::connect_with_token(&after_restart, Some(&device_token)).await;
    client.request(hello()).await;
    client.send(prompt("p2", Some("key-1"))).await;

    assert_eq!(client.receive().await["repeated"], true);
    let reply = client.receive_within(HANG_LIMIT).await;
    assert_eq!(reply["code"], "request_interrupted");
    assert_eq!(reply["request_id"], "p2");
    assert_eq!(forwarded_count(&herdr, "agent.prompt"), 1);
}

#[tokio::test]
async fn a_key_is_remembered_for_24_hours_even_across_restarts() {
    let hour = 60 * 60;
    for (age, is_remembered) in [(23 * hour, true), (24 * hour + 60, false)] {
        let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
        let state_root = tempfile::tempdir().unwrap();
        let before_restart = service_in(&herdr, Some(state_root.path().to_owned())).await;
        let mut client = connected(&before_restart).await;
        client.send(prompt("p1", Some("key-1"))).await;
        client.receive().await;
        client.receive().await;
        let device_token = before_restart.device_token.clone();
        let file = before_restart.state_path.join("accepted-requests.json");
        drop(client);
        drop(before_restart);
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        saved[0]["accepted_at"] = json!(saved[0]["accepted_at"].as_u64().unwrap() - age);
        std::fs::write(&file, saved.to_string()).unwrap();

        let after_restart = service_in(&herdr, Some(state_root.path().to_owned())).await;
        let mut client = TestClient::connect_with_token(&after_restart, Some(&device_token)).await;
        client.request(hello()).await;
        client.send(prompt("p2", Some("key-1"))).await;

        assert_eq!(client.receive().await["repeated"], is_remembered, "{age}");
        assert_eq!(client.receive().await["type"], "agent.prompt.result");
        assert_eq!(forwarded_count(&herdr, "agent.prompt"), if is_remembered { 1 } else { 2 }, "{age}");
    }
}

#[tokio::test]
async fn saved_keys_do_not_contain_the_prompt_text() {
    let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
    let service = service_in(&herdr, None).await;
    let mut client = connected(&service).await;
    client.send(prompt("p1", Some("key-1"))).await;
    client.receive().await;
    client.receive().await;

    assert!(service.stored_files().contains("key-1"), "識別碼沒有存檔");
    assert!(!service.stored_files().contains("幫我看一下測試"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_prompt_that_never_reached_herdr_says_so_and_the_same_key_is_run_again() {
    let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
    let service = service_in(&herdr, None).await;
    let mut client = connected(&service).await;
    herdr.stop_listening();

    client.request(prompt("p1", Some("key-1"))).await;
    let failed = client.receive().await;
    assert_eq!(
        (&failed["code"], &failed["may_have_reached_herdr"]),
        (&json!("herdr_unavailable"), &json!(false)),
        "{failed}"
    );

    herdr.listen_again();
    let accepted = client.request(prompt("p2", Some("key-1"))).await;
    assert_eq!(accepted["repeated"], false, "{accepted}");
    assert_eq!(client.receive().await["type"], "agent.prompt.result");
    assert_eq!(forwarded_count(&herdr, "agent.prompt"), 1);
}

#[tokio::test]
async fn a_prompt_herdr_may_have_received_says_so_and_the_same_key_is_not_run_again() {
    let herdr = herdr_with_prompt_delay(Duration::ZERO).await;
    let service = service_in(&herdr, None).await;
    let mut client = connected(&service).await;
    herdr.drops("agent.prompt");

    for request_id in ["p1", "p2"] {
        client.request(prompt(request_id, Some("key-1"))).await;
        let failed = client.receive().await;
        assert_eq!(
            (&failed["code"], &failed["may_have_reached_herdr"]),
            (&json!("herdr_unavailable"), &json!(true)),
            "{failed}"
        );
    }
    assert_eq!(forwarded_count(&herdr, "agent.prompt"), 1);

    herdr.set_reply("agent.prompt", json!({"id": "", "error": {"code": "agent_blocked", "message": ""}}));
    client.request(prompt("p3", Some("key-2"))).await;
    let refused = client.receive().await;
    assert_eq!(
        (&refused["herdr_code"], &refused["may_have_reached_herdr"]),
        (&json!("agent_blocked"), &Value::Null),
        "{refused}"
    );
}
