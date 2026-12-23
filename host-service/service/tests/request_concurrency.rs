//! 請求並行(raychiutw/purrdr.host#124):herdr 慢時同連線其他請求不等。從協定這一端驗證，herdr 是假的。

use crate::support;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, HoldGate, TestClient, recorded, start_file_service, start_service};

fn hello() -> Value {
    json!({"type": "hello", "request_id": "h1", "protocol_version": 1})
}

fn tab_rename(request_id: &str) -> Value {
    json!({"type": "tab.rename", "request_id": request_id, "tab_id": "w1:t1", "label": "build-logs"})
}

/// herdr 的 `tab.rename` 還沒回時,之後送的 agents.list 先回來。閘門在收到回應後才放行:
/// agents.list 若排在它後面,只能等到 herdr 請求逾時,先到的就會是 `tab.rename` 的錯誤。
#[tokio::test]
async fn other_requests_do_not_wait_while_herdr_is_busy_with_an_earlier_one() {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("tab.rename", recorded("tab.rename.ndjson")),
    ])
    .await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;
    let rename = herdr.hold_next("tab.rename");

    client.send(tab_rename("slow")).await;
    herdr.wait_until(|herdr| herdr.count("tab.rename") == 1).await;
    client.send(json!({"type": "agents.list", "request_id": "fast"})).await;
    let first = client.receive().await;
    rename.release();
    let second = client.receive().await;

    assert_eq!(first["request_id"], "fast", "agents.list 排在慢請求後面:{first}");
    assert_eq!(second["type"], "tab.rename.result", "{second}");
}

fn send_text(request_id: &str, pane_id: &str) -> Value {
    json!({"type": "pane.send_text", "request_id": request_id, "pane_id": pane_id, "text": "make test"})
}

fn send_enter(request_id: &str, pane_id: &str) -> Value {
    json!({"type": "pane.send_keys", "request_id": request_id, "pane_id": pane_id, "keys": ["enter"]})
}

/// `pane.send_text` 由測試的閘門放行、`pane.send_keys` 立刻回的 herdr。
async fn herdr_for_writes() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("pane.send_text", recorded("pane.send_keys.ndjson")),
        ("pane.send_keys", recorded("pane.send_keys.ndjson")),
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
    let herdr = herdr_for_writes().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;
    let text = herdr.hold_next("pane.send_text");

    client.send(send_text("text-p1", "w1:p1")).await;
    client.send(send_enter("enter-p1", "w1:p1")).await;
    client.send(send_enter("enter-p2", "w1:p2")).await;
    let other_pane = reply_order(&mut client, 1).await;
    text.release();

    assert_eq!(other_pane, ["enter-p2"]);
    assert_eq!(reply_order(&mut client, 2).await, ["text-p1", "enter-p1"]);
}

#[tokio::test]
async fn keys_from_another_device_are_not_inserted_into_a_write_in_progress() {
    let herdr = herdr_for_writes().await;
    let text = herdr.hold_next("pane.send_text");
    let service = start_service(herdr.socket.clone()).await;
    let mut typing = TestClient::connect(&service).await;
    typing.request(hello()).await;
    let other_device = service.pair_device("另一支手機", false);
    let mut interrupting = TestClient::connect_with_token(&service, Some(&other_device.device_token)).await;
    interrupting.request(hello()).await;

    typing.send(send_text("text-p1", "w1:p1")).await;
    herdr.wait_until(|herdr| herdr.methods().contains(&"pane.send_text".to_owned())).await;
    interrupting.send(send_enter("enter-p1", "w1:p1")).await;
    // 之後送的另一個 Pane 先回,代表 Enter 那則已經進了服務、還排著。
    interrupting.send(send_enter("enter-p2", "w1:p2")).await;
    assert_eq!(interrupting.receive().await["request_id"], "enter-p2");
    text.release();
    assert_eq!(interrupting.receive().await["request_id"], "enter-p1");

    let methods: Vec<String> = herdr.methods().into_iter().filter(|method| method.starts_with("pane.")).collect();
    assert_eq!(methods, ["pane.send_text", "pane.send_keys", "pane.send_keys"]);
    let written = herdr.requests().into_iter().rfind(|request| request["method"] == "pane.send_keys").unwrap();
    assert_eq!(written["params"]["pane_id"], "w1:p1", "Enter 插進還沒完成的文字");
    assert_eq!(typing.receive().await["request_id"], "text-p1");
}

#[tokio::test]
async fn heavy_reads_on_one_connection_run_at_most_two_at_a_time() {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("pane.read", recorded("pane.read.visible.ndjson")),
    ])
    .await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;
    // 拿 `pane.read` 當慢的那一步:snapshot 會被同時的請求共用,看不出同時跑了幾個重讀取。
    let mut gates: std::collections::VecDeque<_> = (0..5).map(|_| herdr.hold_next("pane.read")).collect();

    for index in 0..5 {
        client
            .send(json!({"type": "pane.screen_state", "request_id": format!("g{index}"), "pane_id": "w1:p6", "want": ["live_preview"]}))
            .await;
    }
    herdr.wait_until(|herdr| herdr.count("pane.read") == 2).await;
    // 之後送的輕請求走完一輪,排在前面的重讀取該送到 herdr 的都送到了。
    client.send(json!({"type": "agents.list", "request_id": "light"})).await;
    assert_eq!(client.receive().await["request_id"], "light");
    assert_eq!(herdr.count("pane.read"), 2, "超過上限的重讀取要排隊");

    // 放行一個才輪到下一個。
    for started in 3..=5 {
        gates.pop_front().unwrap().release();
        client.receive().await;
        herdr.wait_until(|herdr| herdr.count("pane.read") == started).await;
    }
    gates.drain(..).for_each(HoldGate::release);
    for _ in 3..5 {
        client.receive().await;
    }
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
