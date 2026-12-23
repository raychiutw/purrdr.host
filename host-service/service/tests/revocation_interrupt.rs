//! 撤銷以通知中斷(raychiutw/purrdr.host#125):撤銷後不等那支裝置的下一則訊息，主動關閉它的連線、停止推送。

use crate::support;
use crate::support::{HANG_LIMIT, quiet_window};

use std::time::{Duration, SystemTime};

use purrdr_host_service::Heartbeat;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, http_request, recorded, start_service, start_service_with_heartbeat};

fn hello() -> Value {
    json!({"type": "hello", "request_id": "h1", "protocol_version": 1})
}

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
    ])
    .await
}

async fn connected(service: &TestHostService, device_token: &str) -> TestClient {
    let mut client = TestClient::connect_with_token(service, Some(device_token)).await;
    client.request(hello()).await;
    client
}

/// app 什麼都不送，等撤銷後主機服務主動送的錯誤與 close。
async fn messages_until_closed(client: &mut TestClient) -> (Vec<Value>, Option<(u16, String)>) {
    // 心跳很短時 ping 不斷進來，單則的逾時不會觸發，所以整段另設上限。
    tokio::time::timeout(HANG_LIMIT, async {
        let rejected = client.receive().await;
        (vec![rejected], client.closed().await)
    })
    .await
    .expect("撤銷後沒收到錯誤與 close")
}

#[tokio::test]
async fn revoking_a_device_from_another_device_closes_its_connection_without_waiting_for_its_next_message() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let lost_phone = service.pair_device("遺失的手機", false);
    let mut lost_phone_client = connected(&service, &lost_phone.device_token).await;
    let mut requester = connected(&service, &service.device_token).await;

    requester
        .request(json!({"type": "devices.revoke", "request_id": "r2", "device_id": lost_phone.device.device_id}))
        .await;
    let (received, close) = messages_until_closed(&mut lost_phone_client).await;

    assert_eq!(
        received.last().map(|message| &message["code"]),
        Some(&json!("device_token_revoked")),
        "{received:?}"
    );
    assert_eq!(close, Some((4401, "device_token_revoked".to_owned())));
}

#[tokio::test]
async fn revoked_device_stops_receiving_events_it_subscribed_to() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let lost_phone = service.pair_device("遺失的手機", false);
    let mut lost_phone_client = connected(&service, &lost_phone.device_token).await;
    lost_phone_client
        .request(json!({
            "type": "events.subscribe",
            "request_id": "r1",
            "stream_id": "s1",
            "subscriptions": [{"event": "workspace.created"}]
        }))
        .await;
    let mut requester = connected(&service, &service.device_token).await;

    requester
        .request(json!({"type": "devices.revoke", "request_id": "r2", "device_id": lost_phone.device.device_id}))
        .await;
    let (received, close) = messages_until_closed(&mut lost_phone_client).await;
    herdr.wait_until(|herdr| herdr.open_subscriptions() == 0).await;
    herdr.push_event(json!({"event": "workspace_created", "data": {"workspace_id": "w9"}}));

    assert!(received.iter().all(|message| message["type"] != "events.event"), "{received:?}");
    assert_eq!(close, Some((4401, "device_token_revoked".to_owned())));
}

#[tokio::test]
async fn a_device_revoking_itself_over_https_has_its_open_connection_closed() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = connected(&service, &service.device_token).await;

    let (status, _) = http_request(&service, "POST", "/v1/revoke", Some(&service.device_token), None).await;
    let (received, close) = messages_until_closed(&mut client).await;

    assert_eq!(status, 204);
    assert_eq!(received.last().map(|message| &message["code"]), Some(&json!("device_token_revoked")));
    assert_eq!(close, Some((4401, "device_token_revoked".to_owned())));
}

#[tokio::test]
async fn revoking_from_the_host_command_line_closes_the_connection_within_a_heartbeat() {
    let herdr = herdr().await;
    let service = start_service_with_heartbeat(
        herdr.socket.clone(),
        Heartbeat {
            interval: Duration::from_millis(300),
            timeout: Duration::from_secs(30),
        },
    )
    .await;
    let lost_phone = service.pair_device("遺失的手機", false);
    let mut lost_phone_client = connected(&service, &lost_phone.device_token).await;

    // 主機上的 `purrdr revoke` 是另一個程序，只改裝置檔。
    service.store().revoke(&lost_phone.device.device_id, SystemTime::now()).unwrap();
    let (received, close) = messages_until_closed(&mut lost_phone_client).await;

    assert_eq!(received.last().map(|message| &message["code"]), Some(&json!("device_token_revoked")));
    assert_eq!(close, Some((4401, "device_token_revoked".to_owned())));
}

#[tokio::test]
async fn revoking_a_device_connected_through_the_bridge_ends_the_bridge_without_its_next_message() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let lost_phone = service.pair_device("遺失的手機", false);
    let mut lost_phone_client = TestClient::connect_through_bridge(&service, Some(&lost_phone.device_token)).await;
    lost_phone_client.request(hello()).await;
    let mut requester = connected(&service, &service.device_token).await;

    requester
        .request(json!({"type": "devices.revoke", "request_id": "r2", "device_id": lost_phone.device.device_id}))
        .await;
    let (_, close) = messages_until_closed(&mut lost_phone_client).await;
    lost_phone_client.read_for(quiet_window(Duration::from_millis(200))).await;
    let mut bridge = lost_phone_client.bridge.take().unwrap();
    let exit = tokio::time::timeout(HANG_LIMIT, bridge.wait()).await;

    assert_eq!(close, Some((4401, "device_token_revoked".to_owned())));
    assert_eq!(exit.ok().and_then(Result::ok).and_then(|status| status.code()), Some(0), "橋接程序結束");
}
