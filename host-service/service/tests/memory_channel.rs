//! 協定不經 WebSocket、由記憶體通道打進主機服務(raychiutw/purrdr.host#118)。

use crate::support;

use std::time::Duration;

use purrdr_host_service::transport::{MemoryPeer, OutboundFrame};
use serde_json::{Value, json};
use support::{FakeHerdr, recorded, start_service, unique_socket};

async fn receive_json(peer: &mut MemoryPeer) -> Value {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), peer.receive())
            .await
            .expect("等回應逾時")
            .expect("連線關閉");
        if let OutboundFrame::Text(text) = frame {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

#[tokio::test]
async fn memory_channel_completes_the_same_handshake_as_websocket() {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));

    peer.send_text(json!({"type": "hello", "request_id": "r1", "protocol_version": 1}).to_string())
        .await
        .unwrap();
    let welcome = receive_json(&mut peer).await;

    assert_eq!(welcome["type"], "welcome");
    assert_eq!(welcome["request_id"], "r1");
    assert_eq!(welcome["host_service_version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn memory_channel_rejects_an_unknown_token_with_close_code() {
    let service = start_service(unique_socket()).await;
    let mut peer = service.service.connect_in_memory(Some("not-a-token".to_owned()));

    let rejected = receive_json(&mut peer).await;
    let close = tokio::time::timeout(Duration::from_secs(10), peer.receive()).await.expect("等關閉逾時");

    assert_eq!(rejected["code"], "device_token_invalid");
    assert_eq!(
        close,
        Some(OutboundFrame::Close {
            code: 4401,
            reason: "device_token_invalid".to_owned()
        })
    );
}

#[tokio::test]
async fn a_peer_that_stops_reading_cannot_grow_the_pending_queue_without_bound() {
    const ATTEMPTS: usize = 5_000;
    let service = start_service(unique_socket()).await;
    let peer = service.service.connect_in_memory(Some(service.device_token.clone()));

    // 每則都會換來一則錯誤回應;peer 不讀，服務端的待送佇列滿了就該停止收。
    let mut accepted = 0;
    for _ in 0..ATTEMPTS {
        match tokio::time::timeout(Duration::from_millis(200), peer.send_text("not json".to_owned())).await {
            Ok(Ok(())) => accepted += 1,
            _ => break,
        }
    }

    assert!(accepted < ATTEMPTS, "不讀的 peer 送了 {accepted} 則都被收下，待送佇列沒有上限");
}
