//! 每訂閱上限與超量續讀(raychiutw/purrdr.host#125):慢的 app 不讓主機記憶體無限成長，事後可以補齊。
//! 從協定這一端驗證：記憶體通道的 app 端停止讀取，herdr 是假的。

use crate::support;
use crate::support::HANG_LIMIT;

use std::time::Duration;

use purrdr_host_service::transport::{MemoryPeer, OutboundFrame};
use serde_json::{Value, json};
use support::{FakeHerdr, recorded, start_service};

/// 每個訂閱的待送上限(purrdr.ios#ADR-0018)。
const PENDING_MESSAGE_LIMIT: usize = 1_000;

fn hello() -> Value {
    json!({"type": "hello", "request_id": "h1", "protocol_version": 1})
}

fn subscribe(request_id: &str, stream_id: &str) -> Value {
    json!({
        "type": "events.subscribe",
        "request_id": request_id,
        "stream_id": stream_id,
        "subscriptions": [{"event": "pane.agent_status_changed", "pane_id": "w1:p6"}]
    })
}

fn status_changed(agent_status: &str) -> Value {
    json!({"event": "pane_agent_status_changed", "data": {"pane_id": "w1:p6", "agent_status": agent_status}})
}

async fn herdr_accepting_subscriptions() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
    ])
    .await
}

async fn send(peer: &MemoryPeer, message: Value) {
    peer.send_text(message.to_string()).await.unwrap();
}

async fn receive_json(peer: &mut MemoryPeer) -> Value {
    receive_json_within(peer, HANG_LIMIT).await.expect("等回應逾時")
}

/// 下一則文字訊息;`limit` 內沒有就回 None。
async fn receive_json_within(peer: &mut MemoryPeer, limit: Duration) -> Option<Value> {
    loop {
        let frame = tokio::time::timeout(limit, peer.receive()).await.ok()?.expect("連線關閉");
        if let OutboundFrame::Text(text) = frame {
            return Some(serde_json::from_str(&text).unwrap());
        }
    }
}

/// 讀到這條串流的 `events.ended` 為止的所有文字訊息(不靠「安靜多久」判斷,#354)。
async fn drain_until_ended(peer: &mut MemoryPeer) -> Vec<Value> {
    let mut received = Vec::new();
    loop {
        let message = receive_json_within(peer, HANG_LIMIT).await.expect("等不到 events.ended");
        let ended = message["type"] == "events.ended";
        received.push(message);
        if ended {
            return received;
        }
    }
}

/// 握手並開一條事件串流，回傳 app 端。
async fn subscribed_peer(service: &support::TestHostService) -> MemoryPeer {
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    send(&peer, hello()).await;
    assert_eq!(receive_json(&mut peer).await["type"], "welcome");
    send(&peer, subscribe("r1", "s1")).await;
    assert_eq!(receive_json(&mut peer).await["type"], "events.subscribe.result");
    peer
}

#[tokio::test]
async fn events_beyond_the_pending_limit_end_the_stream_with_events_lost_so_the_app_resubscribes() {
    let pushed_events = PENDING_MESSAGE_LIMIT + 500;
    let herdr = herdr_accepting_subscriptions().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut peer = subscribed_peer(&service).await;

    for _ in 0..pushed_events {
        herdr.push_event(status_changed("working"));
    }
    // app 不讀：主機服務照樣把 herdr 的事件讀完，超過上限的不再排隊;超量後主機服務結束這條訂閱,
    // 以「herdr 那邊的訂閱已關」當條件,不靠 sleep(#354)。
    herdr.wait_until(|herdr| herdr.open_subscriptions() == 0).await;
    let received = drain_until_ended(&mut peer).await;

    let delivered_events = received.iter().filter(|message| message["type"] == "events.event").count();
    println!("app 停讀時推了 {pushed_events} 則事件，app 恢復後收到 {delivered_events} 則");
    assert!(delivered_events < pushed_events, "待送沒有上限：{delivered_events} 則全部送達");
    assert_eq!(
        received.last(),
        Some(&json!({
            "type": "events.ended",
            "stream_id": "s1",
            "code": "herdr_error",
            "message": "the app fell behind; the host service dropped events it could not deliver",
            "herdr_code": "events_lost"
        })),
        "超量後以 events_lost 結束，app 重新訂閱並對帳"
    );
    herdr.wait_until(|herdr| herdr.open_subscriptions() == 0).await;
    send(&peer, json!({"type": "agents.list", "request_id": "r2"})).await;
    assert_eq!(receive_json(&mut peer).await["type"], "agents.list.result", "連線本身照常服務");
}

#[tokio::test]
async fn a_blocked_agent_event_is_not_dropped_when_its_stream_overflows() {
    let herdr = herdr_accepting_subscriptions().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    send(&peer, hello()).await;
    receive_json(&mut peer).await;
    send(
        &peer,
        json!({
            "type": "events.subscribe",
            "request_id": "r1",
            "stream_id": "s1",
            "subscriptions": [
                {"event": "pane.agent_status_changed", "pane_id": "w1:p6"},
                {"event": "pane.agent_status_changed", "pane_id": "w1:p7"}
            ]
        }),
    )
    .await;
    receive_json(&mut peer).await;

    for index in 0..PENDING_MESSAGE_LIMIT + 500 {
        if index == PENDING_MESSAGE_LIMIT / 2 {
            herdr.push_event(json!({"event": "pane_agent_status_changed", "data": {"pane_id": "w1:p7", "agent_status": "blocked"}}));
        } else {
            herdr.push_event(status_changed("working"));
        }
    }
    herdr.wait_until(|herdr| herdr.open_subscriptions() == 0).await;
    let received = drain_until_ended(&mut peer).await;

    let delivered_events = received.iter().filter(|message| message["type"] == "events.event").count();
    assert!(delivered_events < PENDING_MESSAGE_LIMIT, "排隊的一般事件超量後丟掉：收到 {delivered_events} 則");
    assert!(
        received.iter().any(|message| message["pane_id"] == "w1:p7"),
        "等待核准(blocked)的事件不丟：收到 {delivered_events} 則事件"
    );
    assert_eq!(received.last().unwrap()["herdr_code"], "events_lost");
}
