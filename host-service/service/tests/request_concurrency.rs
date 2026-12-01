//! 請求並行(raychiutw/purrdr.host#124):herdr 慢時同連線其他請求不等。從協定這一端驗證，herdr 是假的。

mod support;

use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, recorded, start_file_service, start_service};

fn hello() -> Value {
    json!({"type": "hello", "request_id": "h1", "protocol_version": 1})
}

fn tab_rename(request_id: &str) -> Value {
    json!({"type": "tab.rename", "request_id": request_id, "tab_id": "w1:t1", "label": "build-logs"})
}

/// herdr 的 `tab.rename` 慢 `herdr_delay` 時，之後送的 agents.list 先回來且不必等。
async fn assert_agents_list_does_not_wait_for_slow_herdr(herdr_delay: Duration) {
    let herdr = FakeHerdr::start_delayed(vec![
        ("ping", recorded("ping.ndjson"), Duration::ZERO),
        ("session.snapshot", recorded("session.snapshot.ndjson"), Duration::ZERO),
        ("tab.rename", recorded("tab.rename.ndjson"), herdr_delay),
    ])
    .await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    client.send(tab_rename("slow")).await;
    let sent_at = Instant::now();
    client.send(json!({"type": "agents.list", "request_id": "fast"})).await;
    let first = client.receive().await;
    let waited = sent_at.elapsed();
    let second = client.receive_within(herdr_delay + Duration::from_secs(5)).await;

    println!("herdr 慢 {herdr_delay:?} 時 agents.list 等了 {waited:?}");
    assert_eq!(first["request_id"], "fast", "agents.list 排在慢請求後面:{first}");
    assert!(waited < Duration::from_millis(1000), "agents.list 等了 {waited:?}");
    assert_eq!(second["type"], "tab.rename.result");
}

#[tokio::test]
async fn other_requests_do_not_wait_while_herdr_takes_two_seconds() {
    assert_agents_list_does_not_wait_for_slow_herdr(Duration::from_secs(2)).await;
}

#[tokio::test]
async fn other_requests_do_not_wait_while_herdr_takes_four_seconds() {
    assert_agents_list_does_not_wait_for_slow_herdr(Duration::from_secs(4)).await;
}

#[tokio::test]
async fn pipelined_upload_chunks_are_stored_in_the_order_they_were_sent() {
    let home = tempfile::tempdir_in(support::test_files_directory()).unwrap();
    let temp = tempfile::tempdir_in(support::test_files_directory()).unwrap();
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_file_service(
        herdr.socket.clone(),
        FileServiceOptions {
            transcripts: TranscriptEnvironment {
                home: Some(home.path().to_owned()),
                ..TranscriptEnvironment::default()
            },
            temporary_directory: Some(temp.path().to_owned()),
            state_directory: None,
        },
    )
    .await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    client.send(json!({"type": "file.upload.start", "request_id": "u1", "size": 6})).await;
    for (index, part) in [b"ab", b"cd", b"ef"].iter().enumerate() {
        client
            .send(json!({
                "type": "file.upload.chunk", "request_id": format!("c{index}"), "upload_id": "u1",
                "offset": index * 2, "bytes": STANDARD.encode(part),
            }))
            .await;
    }
    let mut replies = Vec::new();
    for _ in 0..4 {
        replies.push(client.receive().await);
    }

    assert_eq!(replies[0]["type"], "file.upload.start.result");
    let received: Vec<Value> = replies[1..].iter().map(|reply| reply["received"].clone()).collect();
    assert_eq!(received, [json!(2), json!(4), json!(6)]);
    let stored = std::fs::read(replies[3]["path"].as_str().expect("最後一塊回路徑")).unwrap();
    assert_eq!(stored, b"abcdef");
}

#[tokio::test]
async fn unsubscribe_sent_right_after_subscribe_finds_the_stream() {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
    ])
    .await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    client
        .send(json!({"type": "events.subscribe", "request_id": "r1", "stream_id": "s1", "subscriptions": [{"event": "workspace.created"}]}))
        .await;
    client.send(json!({"type": "events.unsubscribe", "request_id": "r2", "stream_id": "s1"})).await;
    let subscribed = client.receive().await;
    let unsubscribed = client.receive().await;

    assert_eq!(subscribed["type"], "events.subscribe.result");
    assert_eq!(unsubscribed, json!({"type": "events.unsubscribe.result", "request_id": "r2"}));
    herdr.wait_until(|herdr| herdr.open_subscriptions() == 0).await;
}
