//! 從 app 列出與撤銷已配對裝置(raychiutw/purrdr.host#19):devices.list 唯讀、devices.revoke 是寫入類操作。

use crate::support;

use std::time::{Duration, SystemTime};

use purrdr_host_service::Heartbeat;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service, start_service_with_heartbeat};

fn hello(request_id: &str) -> Value {
    json!({"type": "hello", "request_id": request_id, "protocol_version": 1})
}

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await
}

async fn connected(service: &TestHostService, device_token: &str) -> TestClient {
    let mut client = TestClient::connect_with_token(service, Some(device_token)).await;
    client.request(hello("r1")).await;
    client
}

fn listed_device<'a>(reply: &'a Value, device_id: &str) -> Option<&'a Value> {
    reply["devices"].as_array().unwrap().iter().find(|device| device["device_id"] == device_id)
}

#[tokio::test]
async fn devices_list_reports_paired_devices_and_marks_the_requesting_one() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let tablet = service.pair_device("Ray 的 iPad", true);
    let mut client = connected(&service, &tablet.device_token).await;

    let reply = client.request(json!({"type": "devices.list", "request_id": "r2"})).await;

    assert_eq!(reply["type"], "devices.list.result");
    assert_eq!(reply["request_id"], "r2");
    let listed_tablet = listed_device(&reply, &tablet.device.device_id).expect("列出發出請求的裝置");
    assert_eq!(listed_tablet["name"], "Ray 的 iPad");
    assert_eq!(listed_tablet["read_only"], true);
    assert_eq!(listed_tablet["current"], true);
    assert!(
        listed_tablet["paired_at"].as_str().unwrap().ends_with('Z'),
        "paired_at 是 RFC 3339 UTC:{listed_tablet}"
    );
    assert!(listed_tablet.get("last_connected_at").is_none(), "spec 沒要求最後連線時間：{listed_tablet}");
    assert_eq!(reply["devices"].as_array().unwrap().len(), 2, "預先配對的裝置也列出:{reply}");
    let others: Vec<&Value> = reply["devices"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|device| device["current"] == false)
        .collect();
    assert_eq!(others.len(), 1);
    assert_eq!(others[0]["read_only"], false);
}

#[tokio::test]
async fn devices_list_omits_revoked_devices_and_never_exposes_tokens() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let lost_phone = service.pair_device("遺失的手機", false);
    service.store().revoke(&lost_phone.device.device_id, SystemTime::now()).unwrap();
    let mut client = connected(&service, &service.device_token).await;

    let reply = client.request(json!({"type": "devices.list", "request_id": "r2"})).await;

    assert!(listed_device(&reply, &lost_phone.device.device_id).is_none(), "已撤銷的裝置不列出:{reply}");
    let reply_text = reply.to_string();
    assert!(!reply_text.contains(&service.device_token));
    assert!(!reply_text.contains("token"), "回應不含權杖或其雜湊:{reply_text}");
}

#[tokio::test]
async fn revoked_device_is_closed_with_4401_on_its_next_message() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let lost_phone = service.pair_device("遺失的手機", false);
    let mut lost_phone_client = connected(&service, &lost_phone.device_token).await;
    let mut client = connected(&service, &service.device_token).await;

    let reply = client
        .request(json!({"type": "devices.revoke", "request_id": "r2", "device_id": lost_phone.device.device_id}))
        .await;

    assert_eq!(
        reply,
        json!({"type": "devices.revoke.result", "request_id": "r2", "device_id": lost_phone.device.device_id})
    );
    let rejected = lost_phone_client.request(json!({"type": "agents.list", "request_id": "r3"})).await;
    assert_eq!(rejected["code"], "device_token_revoked");
    assert_eq!(lost_phone_client.closed().await, Some((4401, "device_token_revoked".to_owned())));
    let listed = client.request(json!({"type": "devices.list", "request_id": "r4"})).await;
    assert!(listed_device(&listed, &lost_phone.device.device_id).is_none());
}

#[tokio::test]
async fn read_only_device_cannot_revoke_other_devices() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let tablet = service.pair_device("Ray 的 iPad", true);
    let mut tablet_client = connected(&service, &tablet.device_token).await;
    let target_device_id = service.store().authenticate(&service.device_token).unwrap().device_id;

    let reply = tablet_client
        .request(json!({"type": "devices.revoke", "request_id": "r2", "device_id": target_device_id}))
        .await;

    assert_eq!(reply["code"], "read_only_device");
    assert!(service.store().authenticate(&service.device_token).is_ok(), "被要求撤銷的裝置仍可用");
}

#[tokio::test]
async fn revoking_an_unknown_device_reports_device_unknown() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = connected(&service, &service.device_token).await;

    let reply = client
        .request(json!({"type": "devices.revoke", "request_id": "r2", "device_id": "0000000000000000"}))
        .await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["request_id"], "r2");
    assert_eq!(reply["code"], "device_unknown");
}

#[tokio::test]
async fn revoking_from_the_app_is_audited_without_tokens() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let lost_phone = service.pair_device("遺失的手機", false);
    let mut client = connected(&service, &service.device_token).await;
    let requester_id = service.store().authenticate(&service.device_token).unwrap().device_id;

    client
        .request(json!({"type": "devices.revoke", "request_id": "r2", "device_id": lost_phone.device.device_id}))
        .await;

    let audit_log = service.audit_log();
    let revoked_line: Value = audit_log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|line| line["event"] == "revoked")
        .unwrap_or_else(|| panic!("沒有撤銷紀錄:{audit_log}"));
    assert_eq!(revoked_line["device_id"], lost_phone.device.device_id.as_str());
    assert_eq!(revoked_line["by"], "app");
    assert_eq!(revoked_line["by_device_id"], requester_id.as_str());
    assert!(!audit_log.contains(&lost_phone.device_token));
    assert!(!audit_log.contains(&service.device_token));
}

#[tokio::test]
async fn a_device_cannot_revoke_itself_over_the_websocket() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = connected(&service, &service.device_token).await;
    let own_device_id = service.store().authenticate(&service.device_token).unwrap().device_id;

    let reply = client
        .request(json!({"type": "devices.revoke", "request_id": "r2", "device_id": own_device_id}))
        .await;

    assert_eq!(reply["code"], "invalid_message", "{reply}");
    assert_eq!(reply["request_id"], "r2");
    assert!(reply["message"].as_str().unwrap().contains("POST /v1/revoke"), "{reply}");
    assert!(service.store().authenticate(&service.device_token).is_ok(), "自己沒有被撤銷");
}

#[tokio::test]
async fn listing_or_revoking_devices_before_hello_requires_handshake() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let lost_phone = service.pair_device("遺失的手機", false);
    let mut client = TestClient::connect_with_token(&service, Some(&service.device_token)).await;

    let listed = client.request(json!({"type": "devices.list", "request_id": "r1"})).await;
    let revoked = client
        .request(json!({"type": "devices.revoke", "request_id": "r2", "device_id": lost_phone.device.device_id}))
        .await;

    assert_eq!(listed["code"], "handshake_required", "{listed}");
    assert_eq!(revoked["code"], "handshake_required", "{revoked}");
    assert!(service.store().authenticate(&lost_phone.device_token).is_ok(), "沒有 hello 就不撤銷");
}

#[tokio::test]
async fn a_device_can_revoke_itself_and_the_connection_closes_after_the_result() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let phone = service.pair_device("臨時配對的手機", false);
    let mut client = connected(&service, &phone.device_token).await;

    let reply = client.request(json!({"type": "device.revoke_self", "request_id": "r2"})).await;
    let close = client.closed().await;

    assert_eq!(
        reply,
        json!({"type": "device.revoke_self.result", "request_id": "r2", "device_id": phone.device.device_id})
    );
    assert_eq!(close.map(|(code, _)| code), Some(1000));
    assert!(service.store().authenticate(&phone.device_token).is_err(), "權杖已撤銷");
    assert!(service.store().authenticate(&service.device_token).is_ok(), "其他裝置不受影響");
}

#[tokio::test]
async fn a_read_only_device_can_revoke_itself() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let tablet = service.pair_device("借出的 iPad", true);
    let mut client = connected(&service, &tablet.device_token).await;

    let reply = client.request(json!({"type": "device.revoke_self", "request_id": "r2"})).await;

    assert_eq!(reply["type"], "device.revoke_self.result", "{reply}");
    assert!(service.store().authenticate(&tablet.device_token).is_err());
}

#[tokio::test]
async fn revoking_itself_closes_the_other_connections_of_the_same_device_and_is_audited() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let phone = service.pair_device("臨時配對的手機", false);
    let mut other_connection = connected(&service, &phone.device_token).await;
    let mut client = connected(&service, &phone.device_token).await;

    client.request(json!({"type": "device.revoke_self", "request_id": "r2"})).await;
    let rejected = other_connection.receive().await;
    let other_close = other_connection.closed().await;

    assert_eq!(rejected["code"], "device_token_revoked", "{rejected}");
    assert_eq!(other_close, Some((4401, "device_token_revoked".to_owned())));
    let audit_log = service.audit_log();
    let revoked_by_itself = json!({"event": "revoked", "device_id": phone.device.device_id, "by": "device"});
    assert!(
        audit_log.lines().any(|line| {
            let mut event: Value = serde_json::from_str(line).unwrap();
            event.as_object_mut().unwrap().remove("time");
            event == revoked_by_itself
        }),
        "{audit_log}"
    );
}

#[tokio::test]
async fn revoking_itself_before_hello_requires_handshake() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect_with_token(&service, Some(&service.device_token)).await;

    let reply = client.request(json!({"type": "device.revoke_self", "request_id": "r1"})).await;

    assert_eq!(reply["code"], "handshake_required", "{reply}");
    assert!(service.store().authenticate(&service.device_token).is_ok());
}

#[tokio::test]
async fn welcome_announces_the_device_revoke_self_feature() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect_with_token(&service, Some(&service.device_token)).await;

    let welcome = client.request(hello("h1")).await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("device_revoke_self")), "{welcome}");
}

// 暫停的 tokio 時鐘:期限是虛擬時間,與機器快慢無關。
#[tokio::test]
async fn a_self_revoked_connection_is_dropped_even_if_the_app_keeps_sending_frames() {
    let herdr = herdr().await;
    let heartbeat = Heartbeat {
        interval: Duration::from_millis(200),
        // 比測試推進的時間長:連線被丟掉不能是靠閒置逾時。
        timeout: Duration::from_secs(3600),
    };
    let service = start_service_with_heartbeat(herdr.socket.clone(), heartbeat).await;
    let phone = service.pair_device("臨時配對的手機", false);
    let mut client = TestClient::connect_with_token_in_process(&service, &phone.device_token).await;
    client.request(hello("r1")).await;
    let log = service.state_path.join("logs").join("host-service.log");
    let dropped = || std::fs::read_to_string(&log).unwrap().contains("app disconnected");

    // 停住時鐘:之後只有 `advance` 會讓時間走,主機的期限從這一刻起算。
    let frozen = support::FrozenClock::freeze();
    client.send(json!({"type": "device.revoke_self", "request_id": "r2"})).await;
    // 只讀到 result 為止:再讀下去用戶端會回 close,主機就不是靠期限丟掉連線。
    client.result_without_replying_close().await;
    support::settle().await;

    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(client.try_ping().await);
    support::settle().await;
    // 等 app 回 close 的期限是 5 秒:到期前不丟(中途收到 frame 也不重新起算),到期就丟。
    tokio::time::advance(Duration::from_secs(3) - Duration::from_millis(2)).await;
    support::settle().await;
    assert!(!dropped(), "期限未到就丟掉了");
    tokio::time::advance(Duration::from_millis(3)).await;
    support::settle().await;
    assert!(dropped(), "app 一直送 frame 也要在期限到時被丟掉");

    // log 是主機說它結束了;讀到 EOF 才證明 socket 真的關了。
    drop(frozen);
    client.read_until_closed().await;
}
