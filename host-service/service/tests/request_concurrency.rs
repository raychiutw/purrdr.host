//! 請求並行(raychiutw/purrdr.host#124):herdr 慢時同連線其他請求不等。從協定這一端驗證，herdr 是假的。

use crate::support;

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

fn send_text(request_id: &str, pane_id: &str) -> Value {
    json!({"type": "pane.send_text", "request_id": request_id, "pane_id": pane_id, "text": "make test"})
}

fn send_enter(request_id: &str, pane_id: &str) -> Value {
    json!({"type": "pane.send_keys", "request_id": request_id, "pane_id": pane_id, "keys": ["enter"]})
}

/// `pane.send_text` 慢 1 秒、`pane.send_keys` 立刻回的 herdr。
async fn herdr_with_slow_text() -> FakeHerdr {
    FakeHerdr::start_delayed(vec![
        ("ping", recorded("ping.ndjson"), Duration::ZERO),
        ("pane.send_text", recorded("pane.send_keys.ndjson"), Duration::from_secs(1)),
        ("pane.send_keys", recorded("pane.send_keys.ndjson"), Duration::ZERO),
    ])
    .await
}

/// 收到的回應依序列出 request_id。
async fn reply_order(client: &mut TestClient, count: usize) -> Vec<String> {
    let mut request_ids = Vec::new();
    for _ in 0..count {
        request_ids.push(client.receive().await["request_id"].as_str().unwrap_or_default().to_owned());
    }
    request_ids
}

#[tokio::test]
async fn keys_for_a_pane_wait_for_its_earlier_write_while_other_panes_do_not() {
    let herdr = herdr_with_slow_text().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    client.send(send_text("text-p1", "w1:p1")).await;
    client.send(send_enter("enter-p1", "w1:p1")).await;
    client.send(send_enter("enter-p2", "w1:p2")).await;

    assert_eq!(reply_order(&mut client, 3).await, ["enter-p2", "text-p1", "enter-p1"]);
}

#[tokio::test]
async fn keys_from_another_device_are_not_inserted_into_a_write_in_progress() {
    let herdr = herdr_with_slow_text().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut typing = TestClient::connect(&service).await;
    typing.request(hello()).await;
    let other_device = service.pair_device("另一支手機", false);
    let mut interrupting = TestClient::connect_with_token(&service, Some(&other_device.device_token)).await;
    interrupting.request(hello()).await;

    typing.send(send_text("text-p1", "w1:p1")).await;
    herdr.wait_until(|herdr| herdr.methods().contains(&"pane.send_text".to_owned())).await;
    interrupting.send(send_enter("enter-p1", "w1:p1")).await;
    interrupting.receive().await;

    let methods: Vec<String> = herdr.methods().into_iter().filter(|method| method.starts_with("pane.")).collect();
    assert_eq!(methods, ["pane.send_text", "pane.send_keys"]);
    assert_eq!(
        typing.receive_within(Duration::from_millis(100)).await["request_id"],
        "text-p1",
        "Enter 插進還沒完成的文字"
    );
}

#[tokio::test]
async fn heavy_reads_on_one_connection_run_at_most_two_at_a_time() {
    let herdr = FakeHerdr::start_delayed(vec![
        ("ping", recorded("ping.ndjson"), Duration::ZERO),
        ("session.snapshot", recorded("session.snapshot.ndjson"), Duration::ZERO),
        ("pane.read", recorded("pane.read.visible.ndjson"), Duration::from_secs(1)),
    ])
    .await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    // 拿 `pane.read` 當慢的那一步:snapshot 會被同時的請求共用,看不出同時跑了幾個重讀取。
    // 從回應時間看:每批最多 2 個,每批約 1 秒。
    let sent_at = Instant::now();
    for index in 0..5 {
        client
            .send(json!({"type": "pane.screen_state", "request_id": format!("g{index}"), "pane_id": "w1:p6", "want": ["live_preview"]}))
            .await;
    }
    let mut reply_times = Vec::new();
    for _ in 0..5 {
        client.receive().await;
        reply_times.push(sent_at.elapsed());
    }
    let first_batch = reply_times.iter().filter(|elapsed| **elapsed < Duration::from_millis(1500)).count();

    assert_eq!(first_batch, 2, "第一秒內回應的重讀取:{reply_times:?}");
    assert_eq!(reply_times.len(), 5, "超過上限的重讀取也都會回應");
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
