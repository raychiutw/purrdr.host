//! 連線傳輸(#318):稽核的 `connected` 與日誌記下這條連線走 `https`、`ssh`(主機橋接)或 `relay`,
//! `devices.list` 回報裝置目前連著的傳輸。

use crate::support;
use crate::support::HANG_LIMIT;

use std::time::Duration;

use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service};
use tokio::net::TcpStream;

async fn service() -> (FakeHerdr, TestHostService) {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    (herdr, service)
}

/// 直接連本機埠(像 tailscale serve 代理進來的 HTTPS),可選擇多帶一個標頭。
async fn direct(service: &TestHostService, extra_header: Option<(&'static str, &str)>) -> TestClient {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let tcp = TcpStream::connect(service.local_addr()).await.unwrap();
    let mut request = format!("ws://{}/v1/ws", service.local_addr()).into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {}", service.device_token).parse().unwrap());
    if let Some((name, value)) = extra_header {
        request.headers_mut().insert(name, value.parse().unwrap());
    }
    let (stream, _) = tokio_tungstenite::client_async(request, Box::new(tcp) as Box<dyn support::ByteStream>)
        .await
        .unwrap();
    TestClient::from_stream(stream)
}

async fn bridged(service: &TestHostService) -> TestClient {
    TestClient::connect_through_bridge(service, Some(&service.device_token)).await
}

async fn hello(client: &mut TestClient) {
    client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
}

async fn transports(client: &mut TestClient) -> Value {
    let list = client.request(json!({"type": "devices.list", "request_id": "l"})).await;
    list["devices"][0]["connected_transports"].clone()
}

fn connected_transports_in_audit(service: &TestHostService) -> Vec<String> {
    service
        .audit_log()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["event"] == "connected")
        .map(|event| event["transport"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_direct_local_connection_is_https_and_a_bridge_connection_is_ssh() {
    let (_herdr, service) = service().await;
    let mut https = direct(&service, None).await;
    hello(&mut https).await;
    let mut ssh = bridged(&service).await;
    hello(&mut ssh).await;

    assert_eq!(connected_transports_in_audit(&service), ["https", "ssh"]);
    let log = service.stored_files();
    assert!(log.contains("app connected transport=https device_id="), "{log}");
    assert!(log.contains("app connected transport=ssh device_id="), "{log}");
}

#[tokio::test]
async fn a_forged_or_wrong_bridge_header_cannot_pose_as_ssh() {
    let (_herdr, service) = service().await;
    let mut forged = direct(&service, Some(("x-purrdr-bridge", "not-the-token"))).await;
    hello(&mut forged).await;
    // 讀得到真的權杖的才冒得了(同機同使用者);這裡證明猜的不行,而且權杖本身不進稽核與日誌。
    assert_eq!(connected_transports_in_audit(&service), ["https"]);
    let token = std::fs::read_to_string(service.state_path.join("bridge-token")).unwrap();
    let logs: String = std::fs::read_dir(service.state_path.join("logs"))
        .unwrap()
        .filter_map(|entry| std::fs::read_to_string(entry.unwrap().path()).ok())
        .collect();
    assert!(!logs.is_empty() && !logs.contains(token.trim()), "權杖不進稽核與日誌");
}

#[tokio::test]
async fn devices_list_reports_the_transports_currently_connected_and_forgets_them_after() {
    let (_herdr, service) = service().await;
    let mut https = direct(&service, None).await;
    hello(&mut https).await;
    assert_eq!(transports(&mut https).await, json!(["https"]));
    {
        let mut ssh = bridged(&service).await;
        hello(&mut ssh).await;
        // 同一支裝置同時有兩條連線、各走不同傳輸;依字母排序。
        assert_eq!(transports(&mut https).await, json!(["https", "ssh"]));
    }
    // ssh 那條結束後(主機服務收到關閉要一點時間)只剩 https。
    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
        if transports(&mut https).await == json!(["https"]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(transports(&mut https).await, json!(["https"]));
    let log = service.stored_files();
    assert!(log.contains("app disconnected transport=ssh device_id="), "{log}");
}

fn service_log(service: &TestHostService) -> String {
    std::fs::read_to_string(service.state_path.join("logs").join("host-service.log")).unwrap_or_default()
}

#[tokio::test]
async fn the_first_request_and_first_response_are_logged_per_connection_with_the_transport_and_no_content() {
    let (_herdr, service) = service().await;
    let mut https = direct(&service, None).await;
    https
        .request(json!({"type": "hello", "request_id": "h", "protocol_version": 1, "note": "SECRETCONTENT"}))
        .await;
    https.request(json!({"type": "agents.list", "request_id": "a"})).await;
    let mut ssh = bridged(&service).await;
    hello(&mut ssh).await;

    let log = service_log(&service);
    for transport in ["https", "ssh"] {
        assert_eq!(log.matches(&format!("app first request transport={transport} device_id=")).count(), 1, "{log}");
        assert_eq!(log.matches(&format!("app first response transport={transport} device_id=")).count(), 1, "{log}");
    }
    assert!(log.contains(" type=hello after_connect_ms="), "{log}");
    assert!(
        !log.contains("agents.list") && !log.contains("SECRETCONTENT"),
        "只記第一個請求的種類,不記內容:{log}"
    );
}

#[tokio::test]
async fn a_connection_that_says_nothing_is_logged_as_closed_before_the_first_request() {
    let (_herdr, service) = service().await;
    {
        let _silent = direct(&service, None).await;
    }
    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
        if service_log(&service).contains("app closed before first request transport=https device_id=") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{}", service_log(&service));
}
