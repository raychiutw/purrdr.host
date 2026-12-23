use crate::support;

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use purrdr_host_service::connection_transport::ConnectionTransport;
use purrdr_host_service::device_store::{Approval, ApprovalDecision, DeviceStore, HttpsCommitment, HttpsReveal, IssuedDevice};
use purrdr_relay_wire::https_pairing::AddressBinding;
use purrdr_relay_wire::pairing_code::Nonce;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use support::https_app::HttpsApp;
use support::{FakeHerdr, TestClient, TestHostService, http_request, recorded, start_service, start_service_with_https};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn service() -> (FakeHerdr, TestHostService) {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    (herdr, service)
}

async fn connected(service: &TestHostService, device_token: &str) -> TestClient {
    let mut client = TestClient::connect_with_token(service, Some(device_token)).await;
    client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    client
}

async fn find_listed(client: &mut TestClient, device_id: &str) -> Option<Value> {
    let list = client.request(json!({"type": "devices.list", "request_id": "l"})).await;
    let devices = list["devices"].as_array().unwrap();
    devices.iter().find(|device| device["device_id"] == device_id).cloned()
}

async fn listed(client: &mut TestClient, device_id: &str) -> Value {
    find_listed(client, device_id).await.expect("裝置在清單上")
}

#[tokio::test]
async fn the_list_carries_the_last_connection_time_only_for_devices_that_have_connected() {
    let (_herdr, service) = service().await;
    let used = service.pair_device("用過的手機", false).device.device_id;
    let unused = service.pair_device("沒用過的手機", false).device.device_id;
    service
        .store()
        .record_connection(&used, UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    let mut client = connected(&service, &service.device_token).await;

    assert_eq!(listed(&mut client, &used).await["last_connected_at"], "2023-11-14T22:13:20Z");
    assert_eq!(listed(&mut client, &unused).await.get("last_connected_at"), None);
}

#[tokio::test]
async fn welcome_announces_paired_device_details() {
    let (_herdr, service) = service().await;
    let mut client = TestClient::connect_with_token(&service, Some(&service.device_token)).await;

    let welcome = client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("paired_device_details")), "{welcome}");
}

const ADDRESS: &str = "https://studio.example.ts.net";

async fn pair_over_http(service: &TestHostService, extra_headers: &str, body: &Value) -> Value {
    let body = body.to_string();
    let request = format!(
        "POST /v1/pair HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(service.local_addr()).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap_or_else(|error| panic!("{error}:{response}"))
}

fn new_app(service: &TestHostService) -> HttpsApp {
    HttpsApp::at(ADDRESS, None, &service.pairing_code(false), [0x99; 32])
}

fn use_address(service: &TestHostService) {
    std::fs::write(service.state_path.join("config.json"), json!({"https_address": ADDRESS}).to_string()).unwrap();
}

async fn reveal(service: &TestHostService, app: &HttpsApp, paired: &Value) -> String {
    let (reveal, code) = app.answer(&paired["approval"]).unwrap();
    let (status, revealed) = http_request(service, "POST", "/v1/pair/reveal", paired["device_token"].as_str(), Some(reveal)).await;
    assert_eq!(status, 200, "{revealed}");
    code
}

fn approve(store: &DeviceStore, device_id: &str, verification_code: String) {
    store
        .answer_approval(device_id, &ApprovalDecision::Approve { verification_code }, SystemTime::now())
        .unwrap();
}

#[tokio::test]
async fn pairing_through_the_local_port_records_the_transport_only_when_the_request_proves_it() {
    let (_herdr, service) = service().await;
    let bridge_token = std::fs::read_to_string(service.state_path.join("bridge-token")).unwrap();
    let bridge_token = bridge_token.trim();
    use_address(&service);
    let mut client = connected(&service, &service.device_token).await;

    for (headers, expected) in [
        ("X-Forwarded-Proto: https\r\n".to_owned(), json!("https")),
        ("X-Forwarded-Proto: https, http\r\n".to_owned(), json!("https")),
        (format!("X-Purrdr-Bridge: {bridge_token}\r\n"), json!("ssh")),
        ("X-Purrdr-Bridge: not-the-token\r\nX-Forwarded-Proto: https\r\n".to_owned(), json!("https")),
        ("X-Purrdr-Bridge: not-the-token\r\n".to_owned(), Value::Null),
        ("X-Forwarded-Proto: http\r\n".to_owned(), Value::Null),
        (String::new(), Value::Null),
    ] {
        for commits in [true, false] {
            let app = new_app(&service);
            let mut request = app.request("iPhone");
            if !commits {
                request.as_object_mut().unwrap().remove("commitment");
            }
            let paired = pair_over_http(&service, &headers, &request).await;
            let device_id = paired["device_id"].as_str().unwrap();
            let code = if commits {
                reveal(&service, &app, &paired).await
            } else {
                paired["approval"]["verification_code"].as_str().unwrap().to_owned()
            };
            approve(&service.store(), device_id, code);
            assert_eq!(listed(&mut client, device_id).await["authorized_transport"], expected, "{headers:?} {commits}");
        }
    }
}

async fn hello_as(client: &mut TestClient, device_name: Option<&str>) {
    let mut hello = json!({"type": "hello", "request_id": "h", "protocol_version": 1});
    if let Some(device_name) = device_name {
        hello["device_name"] = json!(device_name);
    }
    let reply = client.request(hello).await;
    assert_eq!(reply["type"], "welcome", "{reply}");
}

#[tokio::test]
async fn hello_renames_only_the_device_that_sent_it_even_when_it_is_read_only() {
    let (_herdr, service) = service().await;
    let tablet = service.pair_device("iPhone", true);
    let other = service.pair_device("iPhone", false);
    let mut client = TestClient::connect_with_token(&service, Some(&tablet.device_token)).await;

    hello_as(&mut client, Some("iPad Pro · Purrdr Beta")).await;

    assert_eq!(listed(&mut client, &tablet.device.device_id).await["name"], "iPad Pro · Purrdr Beta");
    assert_eq!(listed(&mut client, &other.device.device_id).await["name"], "iPhone");
}

#[tokio::test]
async fn hello_names_are_cleaned_like_pairing_names_and_blank_or_missing_ones_change_nothing() {
    let (_herdr, service) = service().await;
    let phone = service.pair_device("iPhone", false);
    let device_id = phone.device.device_id.as_str();
    let mut client = TestClient::connect_with_token(&service, Some(&phone.device_token)).await;

    for unchanged in [None, Some(""), Some("  \u{1b}\n ")] {
        hello_as(&mut client, unchanged).await;
        assert_eq!(listed(&mut client, device_id).await["name"], "iPhone", "{unchanged:?}");
    }
    hello_as(&mut client, Some(" \u{1b}iPhone 17\n · Purrdr ")).await;
    assert_eq!(listed(&mut client, device_id).await["name"], "iPhone 17 · Purrdr");
    hello_as(&mut client, Some(&"名".repeat(500))).await;
    assert_eq!(listed(&mut client, device_id).await["name"], "名".repeat(64));
}

#[tokio::test]
async fn a_device_is_not_listed_and_keeps_its_pairing_name_until_it_is_approved() {
    let (_herdr, service) = service().await;
    use_address(&service);
    let mut client = connected(&service, &service.device_token).await;
    let app = new_app(&service);
    let paired = pair_over_http(&service, "", &app.request(" \u{1b}Ray 的 iPhone\n")).await;
    let (device_id, device_token) = (paired["device_id"].as_str().unwrap(), paired["device_token"].as_str().unwrap());
    let store = service.store();
    let name = || store.devices().unwrap().into_iter().find(|device| device.device_id == device_id).unwrap().name;
    let mut code = None;

    for revealed in [false, true] {
        if revealed {
            code = Some(reveal(&service, &app, &paired).await);
            let waiting = store.pending_approvals(SystemTime::now()).unwrap();
            assert_eq!(waiting.iter().map(|device| device.name.as_str()).collect::<Vec<_>>(), ["Ray 的 iPhone"]);
        }
        let mut unapproved = TestClient::connect_with_token(&service, Some(device_token)).await;
        let hello = json!({"type": "hello", "request_id": "h", "protocol_version": 1, "device_name": "iPhone 17"});
        assert_eq!(unapproved.request(hello).await["type"], "error");
        store.rename(device_id, "iPhone 17").unwrap();
        assert_eq!(name(), "Ray 的 iPhone", "{revealed}");
        assert_eq!(find_listed(&mut client, device_id).await, None, "{revealed}");
    }

    approve(&store, device_id, code.unwrap());
    hello_as(&mut TestClient::connect_with_token(&service, Some(device_token)).await, Some("iPhone 17")).await;
    assert_eq!(listed(&mut client, device_id).await["name"], "iPhone 17");
}

#[test]
fn a_device_that_is_no_longer_approved_cannot_be_renamed() {
    let state = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(state.path());
    let device_id = store.issue_device("iPhone", false, SystemTime::now()).unwrap().device.device_id;
    store.revoke(&device_id, SystemTime::now()).unwrap();

    store.rename(&device_id, "iPhone 17").unwrap();

    assert_eq!(store.devices().unwrap()[0].name, "iPhone");
}

#[tokio::test]
async fn a_refused_hello_does_not_rename_the_device() {
    let (_herdr, service) = service().await;
    let phone = service.pair_device("iPhone", false);
    let mut client = TestClient::connect_with_token(&service, Some(&phone.device_token)).await;

    let refused = client
        .request(json!({"type": "hello", "request_id": "h", "protocol_version": 99, "device_name": "iPhone 17"}))
        .await;

    assert_eq!(refused["code"], "protocol_version_unsupported", "{refused}");
    hello_as(&mut client, None).await;
    assert_eq!(listed(&mut client, &phone.device.device_id).await["name"], "iPhone");
}

#[tokio::test]
async fn hello_does_not_rewrite_the_device_file_when_the_name_is_missing_or_the_same() {
    let (_herdr, service) = service().await;
    let mut client = connected(&service, &service.device_token).await;
    hello_as(&mut client, Some("iPhone 17")).await;
    let path = service.state_path.join("devices.json");
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["lost_when_rewritten"] = json!(true);
    std::fs::write(&path, file.to_string()).unwrap();
    let untouched = || std::fs::read_to_string(&path).unwrap().contains("lost_when_rewritten");

    hello_as(&mut client, None).await;
    hello_as(&mut client, Some("iPhone 17")).await;
    assert!(untouched());

    hello_as(&mut client, Some("iPhone 18")).await;
    assert!(!untouched());
}

fn stored_device(device_id: &str, extra: Value) -> Value {
    let mut device = json!({
        "device_id": device_id, "name": "iPhone", "token_sha256": "00".repeat(32), "read_only": false,
        "paired_at": 1_700_000_000, "last_connected_at": null, "revoked_at": null, "approval": "approved"
    });
    device.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    device
}

async fn authorized_transports_after_startup(devices: &[Value], rotated_audit: &[Value], audit: &[Value]) -> HashMap<String, Value> {
    let state = tempfile::tempdir().unwrap();
    let logs = state.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let lines = |events: &[Value]| events.iter().map(|event| format!("{event}\n")).collect::<String>();
    std::fs::write(logs.join("audit.log.1"), lines(rotated_audit)).unwrap();
    std::fs::write(logs.join("audit.log"), format!("not json\n{}", lines(audit))).unwrap();
    std::fs::write(state.path().join("devices.json"), json!({"devices": devices}).to_string()).unwrap();

    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service_with_https(herdr.socket.clone(), state.path().to_owned()).await;
    let mut client = connected(&service, &service.device_token).await;
    let list = client.request(json!({"type": "devices.list", "request_id": "l"})).await;
    let listed = list["devices"].as_array().unwrap().iter();
    listed
        .map(|device| (device["device_id"].as_str().unwrap().to_owned(), device["authorized_transport"].clone()))
        .collect()
}

#[tokio::test]
async fn devices_paired_before_the_upgrade_get_a_transport_only_when_the_records_prove_it() {
    let app_key = json!({"app_key_sha256": "ab".repeat(32)});
    let paired = |device_id: &str| json!({"event": "paired", "device_id": device_id, "device_name": "iPhone", "read_only": false});
    let connected = |device_id: &str, transport: &str| json!({"event": "connected", "device_id": device_id, "transport": transport});
    let devices = [
        stored_device("ssh", json!({})),
        stored_device("ssh-then-relay", app_key.clone()),
        stored_device("tls", json!({})),
        stored_device("relay", app_key.clone()),
        stored_device("relay-never-connected", app_key.clone()),
        stored_device("https-then-relay", app_key.clone()),
        stored_device("connected-before-transports-were-logged", app_key.clone()),
        stored_device("pairing-no-longer-in-the-log", app_key),
        stored_device("local-port", json!({})),
        stored_device("from-a-newer-version", json!({"authorized_transport": "carrier-pigeon"})),
    ];
    let rotated = [
        json!({"event": "paired_over_ssh", "device_id": "ssh", "device_name": "iPhone", "read_only": false}),
        json!({"event": "paired_over_ssh", "device_id": "ssh-then-relay", "device_name": "iPhone", "read_only": false}),
        paired("relay"),
        paired("https-then-relay"),
        connected("https-then-relay", "https"),
    ];
    let audit = [
        connected("ssh", "ssh"),
        connected("ssh-then-relay", "relay"),
        json!({"event": "paired", "device_id": "tls", "device_name": "iPhone", "read_only": false, "source_ip": "203.0.113.9"}),
        connected("relay", "relay"),
        connected("relay", "https"),
        paired("relay-never-connected"),
        connected("https-then-relay", "relay"),
        paired("connected-before-transports-were-logged"),
        json!({"event": "connected", "device_id": "connected-before-transports-were-logged"}),
        connected("connected-before-transports-were-logged", "relay"),
        connected("pairing-no-longer-in-the-log", "relay"),
        paired("local-port"),
        connected("local-port", "https"),
        json!({"event": "paired_over_ssh", "device_id": "from-a-newer-version", "device_name": "iPhone", "read_only": false}),
    ];

    let transports = authorized_transports_after_startup(&devices, &rotated, &audit).await;

    for (device_id, expected) in [
        ("ssh", json!("ssh")),
        ("ssh-then-relay", json!("ssh")),
        ("tls", json!("https")),
        ("relay", json!("relay")),
        ("relay-never-connected", json!("relay")),
        ("https-then-relay", Value::Null),
        ("connected-before-transports-were-logged", Value::Null),
        ("pairing-no-longer-in-the-log", Value::Null),
        ("local-port", Value::Null),
        ("from-a-newer-version", Value::Null),
    ] {
        assert_eq!(transports[device_id], expected, "{device_id}");
    }
}

#[derive(Serialize, Deserialize)]
struct DevicesFile0291 {
    #[serde(default)]
    devices: Vec<Device0291>,
    #[serde(default)]
    pairing_codes: Vec<Value>,
    #[serde(default)]
    failed_pairing_attempts: u32,
}

#[derive(Serialize, Deserialize)]
struct Device0291 {
    device_id: String,
    name: String,
    token_sha256: String,
    read_only: bool,
    paired_at: u64,
    #[serde(default)]
    last_connected_at: Option<u64>,
    #[serde(default)]
    revoked_at: Option<u64>,
    #[serde(default)]
    approval: Approval,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verification_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval_expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app_key_sha256: Option<String>,
}

#[test]
fn the_device_file_survives_a_downgrade_and_a_later_upgrade() {
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("devices.json");
    let store = DeviceStore::new(state.path());
    let issued = store.issue_device("iPhone 17 · Purrdr", false, SystemTime::now()).unwrap();
    assert!(std::fs::read_to_string(&path).unwrap().contains(r#""authorized_transport": "ssh""#));

    let read_by_old_version: DevicesFile0291 = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(read_by_old_version.devices[0].name, "iPhone 17 · Purrdr");
    std::fs::write(&path, serde_json::to_vec_pretty(&read_by_old_version).unwrap()).unwrap();

    let device = store.authenticate(&issued.device_token).unwrap();
    assert_eq!((device.name.as_str(), device.authorized_transport), ("iPhone 17 · Purrdr", None));
}

#[test]
fn a_pairing_in_progress_survives_a_restart_but_cannot_be_finished_after_a_downgrade() {
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("devices.json");
    let store = DeviceStore::new(state.path());
    let now = SystemTime::now();
    store.issue_device("已配對的手機", false, now).unwrap();
    let binding = AddressBinding::new(ADDRESS, None).unwrap();
    let device_nonce = Nonce::from_bytes([0x99; 32]);
    let committed = HttpsCommitment {
        commitment: binding.commitment(&device_nonce),
        host_nonce: Nonce::from_bytes([0x11; 32]),
    };
    let start = || -> IssuedDevice {
        let code = store.create_pairing_code(false, now).unwrap().code;
        store
            .redeem_pairing_code_with_commitment(&code, "iPhone", &committed, now, Some(ConnectionTransport::Https))
            .unwrap()
    };
    let reveal = |issued: &IssuedDevice| {
        DeviceStore::new(state.path())
            .reveal_over_https(&issued.device_token, Some(&device_nonce), std::slice::from_ref(&binding), now)
            .unwrap()
    };

    let HttpsReveal::Accepted(revealed) = reveal(&start()) else {
        panic!("重新啟動後照常揭露")
    };
    assert_eq!(revealed.authorized_transport, Some(ConnectionTransport::Https));
    store.revoke(&revealed.device_id, now).unwrap();

    let interrupted = start();
    let read_by_old_version: DevicesFile0291 = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec_pretty(&read_by_old_version).unwrap()).unwrap();

    assert!(matches!(reveal(&interrupted), HttpsReveal::NotCommitted));
    assert!(store.pending_approvals(now).unwrap().is_empty());
}
