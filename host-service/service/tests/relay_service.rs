//! 中繼模式接上真的主機服務(raychiutw/purrdr.host#219):app 協定的配對訊息、經中繼通道跑同一套主機服務協定。
//! 假 relay 與不加密的直通握手替身(握手層另案實作)，真實時間(不暫停)。

use crate::support;
use crate::support::HANG_LIMIT;

use std::time::{Duration, SystemTime};

use purrdr_host_service::device_store::DeviceStore;
use purrdr_host_service::relay::session;
use purrdr_host_service::relay::{PairingStore, RelayKey, RelayRuntime};
use purrdr_host_service::transport::{MemoryPeer, OutboundFrame};
use serde_json::{Value, json};
use support::fake_relay::{FakeConnection, FakeRelay};
use support::{FakeHerdr, recorded, start_service, start_service_with_relay};
use tempfile::TempDir;

const KEY: &str = "cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34";
const APP: [u8; 16] = [7; 16];

async fn receive_json(peer: &mut MemoryPeer) -> Value {
    loop {
        let frame = tokio::time::timeout(HANG_LIMIT, peer.receive()).await.expect("等回應逾時").expect("連線關閉");
        if let OutboundFrame::Text(text) = frame {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

async fn ask(peer: &mut MemoryPeer, message: Value) -> Value {
    peer.send_text(message.to_string()).await.unwrap();
    receive_json(peer).await
}

fn install_message(request_id: &str) -> Value {
    json!({"type": "relay.install", "request_id": request_id, "pairing": {
        "key": KEY, "relay_url": "https://relay.example"}})
}

async fn with_relay() -> (support::TestHostService, FakeRelay, FakeHerdr, TempDir) {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let relay = FakeRelay::new();
    let directory = tempfile::tempdir().unwrap();
    let service = start_service_with_relay(
        herdr.socket.clone(),
        directory.path().to_owned(),
        RelayRuntime {
            backend: relay.backend(),
            handshake: Some(session::passthrough()),
            ..Default::default()
        },
    )
    .await;
    (service, relay, herdr, directory)
}

async fn hear(connection: &FakeConnection) -> Value {
    let (id, payload) = tokio::time::timeout(HANG_LIMIT, connection.app_receives()).await.expect("等中繼回應逾時");
    assert_eq!(id, APP);
    serde_json::from_slice(&payload).unwrap()
}

#[tokio::test]
async fn pairing_messages_set_and_remove_the_relay_pairing_and_connect() {
    let (service, relay, _herdr, directory) = with_relay().await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    let welcome = ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("relay_mode")));

    let status = ask(&mut peer, json!({"type": "relay.status", "request_id": "s1"})).await;
    assert_eq!((status["paired"].clone(), status["state"].clone()), (json!(false), json!("not_configured")));
    assert!(status.get("key_hash").is_none());
    assert!(relay.connect_attempts().is_empty(), "沒設定就不連");

    let installed = ask(&mut peer, install_message("i1")).await;
    assert_eq!(installed["type"], "relay.install.result");
    assert_eq!(installed["paired"], true);
    let key_hash = installed["key_hash"].as_str().unwrap().to_owned();
    assert_eq!(key_hash.len(), 64);
    assert!(!installed.to_string().contains(KEY), "回覆不含金鑰");
    tokio::time::timeout(HANG_LIMIT, relay.wait_for_connection(1))
        .await
        .expect("設定後主機服務連上中繼服務");
    assert!(PairingStore::new(directory.path()).load().unwrap().is_some());

    let removed = ask(&mut peer, json!({"type": "relay.remove", "request_id": "r1"})).await;
    assert_eq!((removed["paired"].clone(), removed["state"].clone()), (json!(false), json!("not_configured")));
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());

    let audit = std::fs::read_to_string(directory.path().join("logs/audit.log")).unwrap();
    assert!(audit.contains(r#""event":"relay_pairing""#) && audit.contains(r#""action":"set""#) && audit.contains(r#""action":"removed""#));
    assert!(!audit.contains(KEY) && !audit.contains("relay.example"), "稽核紀錄不含金鑰與網址");
}

#[tokio::test]
async fn an_old_app_install_without_a_relay_url_is_refused_and_nothing_is_saved() {
    let (service, relay, _herdr, directory) = with_relay().await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    let old = json!({"key": KEY, "ticket_endpoint": "https://backend.example/v1/relay/host-ticket"});
    let reply = ask(&mut peer, json!({"type": "relay.install", "request_id": "old", "pairing": old})).await;
    assert_eq!(reply["code"], "invalid_message", "{reply}");
    assert!(reply["message"].as_str().unwrap().contains("setup code"), "{reply}");
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
    assert!(relay.connect_attempts().is_empty());
}

#[tokio::test]
async fn status_never_reports_an_update_notice_any_more() {
    let (service, relay, _herdr, _directory) = with_relay().await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    let installed = ask(&mut peer, install_message("i1")).await;
    tokio::time::timeout(HANG_LIMIT, relay.wait_for_connection(1))
        .await
        .expect("設定後主機服務連上中繼服務");
    let status = ask(&mut peer, json!({"type": "relay.status", "request_id": "s1"})).await;
    for reply in [installed, status] {
        assert!(reply.get("update_required").is_none() && reply.get("min_relay_version").is_none(), "{reply}");
    }
}

#[tokio::test]
async fn status_reports_todays_usage_without_any_key() {
    let (service, relay, _herdr, _directory) = with_relay().await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    ask(&mut peer, install_message("i1")).await;
    let connection = tokio::time::timeout(HANG_LIMIT, relay.wait_for_connection(1))
        .await
        .expect("設定後主機服務連上中繼服務");
    connection.app_sends(APP, b"not-a-token").await;
    let status = loop {
        let status = ask(&mut peer, json!({"type": "relay.status", "request_id": "s1"})).await;
        if status["messages_received_today"].as_i64().unwrap_or(0) >= 1 {
            break status;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    // 連上後送出的 app 金鑰清單算一則送出。
    assert!(status["messages_sent_today"].as_i64().unwrap() >= 1, "{status}");
    let date = status["usage_date"].as_str().unwrap();
    assert_eq!((date.len(), date.as_bytes()[4]), (10, b'-'), "{status}");
    assert!(!status.to_string().contains(KEY), "{status}");
}

#[tokio::test]
async fn invalid_pairing_is_rejected_and_nothing_is_saved() {
    let (service, relay, _herdr, directory) = with_relay().await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    for pairing in [
        json!({"key": "short", "relay_url": "https://a.example"}),
        json!({"key": KEY, "relay_url": "http://a.example"}),
        json!({"key": KEY, "relay_url": "https://a.example/path"}),
    ] {
        let reply = ask(&mut peer, json!({"type": "relay.install", "request_id": "bad", "pairing": pairing})).await;
        assert_eq!(reply["code"], "invalid_message", "{reply}");
    }
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
    assert!(relay.connect_attempts().is_empty());
}

#[tokio::test]
async fn read_only_devices_can_read_the_status_but_not_write_the_pairing() {
    let (service, _relay, _herdr, directory) = with_relay().await;
    let store = DeviceStore::new(&service.state_path);
    let code = store.create_pairing_code(true, SystemTime::now()).unwrap().code;
    let token = store.redeem_pairing_code(&code, "唯讀", SystemTime::now()).unwrap().device_token;
    let mut peer = service.service.connect_in_memory(Some(token));
    ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;

    assert_eq!(
        ask(&mut peer, json!({"type": "relay.status", "request_id": "s"})).await["type"],
        "relay.status.result"
    );
    assert_eq!(ask(&mut peer, install_message("i")).await["code"], "read_only_device");
    assert_eq!(
        ask(&mut peer, json!({"type": "relay.remove", "request_id": "r"})).await["code"],
        "read_only_device"
    );
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
}

#[tokio::test]
async fn the_same_host_service_protocol_runs_over_the_relay_channel() {
    let (service, relay, _herdr, directory) = with_relay().await;
    PairingStore::new(directory.path())
        .save(&purrdr_host_service::relay::Pairing {
            key: RelayKey::parse(KEY).unwrap(),
            relay_url: "https://relay.example".to_owned(),
        })
        .unwrap();
    let connection = tokio::time::timeout(HANG_LIMIT, relay.wait_for_connection(1))
        .await
        .expect("啟動後讀到配對並連線");

    // 經中繼通道的 app:先出示裝置權杖，再跑一般的 hello／relay.status。
    connection.app_up(APP).await;
    connection.app_sends(APP, service.device_token.as_bytes()).await;
    connection
        .app_sends(APP, json!({"type": "hello", "request_id": "h", "protocol_version": 1}).to_string().as_bytes())
        .await;
    let welcome = hear(&connection).await;
    assert_eq!(welcome["type"], "welcome");
    assert_eq!(welcome["host_service_version"], env!("CARGO_PKG_VERSION"));

    connection
        .app_sends(APP, json!({"type": "relay.status", "request_id": "s"}).to_string().as_bytes())
        .await;
    let status = hear(&connection).await;
    assert_eq!(
        (status["state"].clone(), status["apps"].clone(), status["paired"].clone()),
        (json!("connected"), json!(1), json!(true))
    );
}

#[tokio::test]
async fn files_messages_over_the_relay_are_answered_like_on_a_websocket_and_the_flag_is_declared() {
    let (service, relay, _herdr, directory) = with_relay().await;
    PairingStore::new(directory.path())
        .save(&purrdr_host_service::relay::Pairing {
            key: RelayKey::parse(KEY).unwrap(),
            relay_url: "https://relay.example".to_owned(),
        })
        .unwrap();
    let connection = tokio::time::timeout(HANG_LIMIT, relay.wait_for_connection(1)).await.unwrap();
    connection.app_up(APP).await;
    connection.app_sends(APP, service.device_token.as_bytes()).await;
    connection
        .app_sends(
            APP,
            json!({"type": "hello", "request_id": "h", "protocol_version": 1, "app_version": "0.58.0"})
                .to_string()
                .as_bytes(),
        )
        .await;
    let welcome = hear(&connection).await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("file_management")));

    connection
        .app_sends(APP, json!({"type": "files.roots", "request_id": "f1"}).to_string().as_bytes())
        .await;
    assert_eq!(hear(&connection).await["type"], "files.roots.result");
    // 相對路徑:與 WebSocket 一樣是 invalid_message,而且連線還在。
    connection
        .app_sends(
            APP,
            json!({"type": "files.list", "request_id": "f2", "path": "relative"}).to_string().as_bytes(),
        )
        .await;
    let refused = hear(&connection).await;
    assert_eq!((refused["type"].clone(), refused["code"].clone()), (json!("error"), json!("invalid_message")));
    connection
        .app_sends(APP, json!({"type": "files.roots", "request_id": "f3"}).to_string().as_bytes())
        .await;
    assert_eq!(hear(&connection).await["type"], "files.roots.result");
}

#[tokio::test]
async fn a_relay_connection_is_recorded_as_relay_and_devices_list_reports_it() {
    let (service, relay, _herdr, directory) = with_relay().await;
    PairingStore::new(directory.path())
        .save(&purrdr_host_service::relay::Pairing {
            key: RelayKey::parse(KEY).unwrap(),
            relay_url: "https://relay.example".to_owned(),
        })
        .unwrap();
    let connection = tokio::time::timeout(HANG_LIMIT, relay.wait_for_connection(1)).await.unwrap();
    connection.app_up(APP).await;
    connection.app_sends(APP, service.device_token.as_bytes()).await;
    connection
        .app_sends(
            APP,
            json!({"type": "hello", "request_id": "h", "protocol_version": 1, "app_version": "0.58.0"})
                .to_string()
                .as_bytes(),
        )
        .await;
    let _welcome = hear(&connection).await;
    connection
        .app_sends(APP, json!({"type": "devices.list", "request_id": "l"}).to_string().as_bytes())
        .await;
    let list = hear(&connection).await;
    assert_eq!(list["devices"][0]["connected_transports"], json!(["relay"]), "{list}");
    assert!(service.audit_log().contains(r#""event":"connected""#));
    assert!(service.audit_log().contains(r#""transport":"relay""#), "{}", service.audit_log());
    let log = std::fs::read_to_string(service.state_path.join("logs").join("host-service.log")).unwrap_or_default();
    assert!(
        log.contains("app first request transport=relay device_id=") && log.contains(" type=hello "),
        "{log}"
    );
    assert!(log.contains("app first response transport=relay device_id="), "{log}");
}

#[tokio::test]
async fn an_unknown_device_token_over_the_relay_is_rejected_like_on_a_websocket() {
    let (_service, relay, _herdr, directory) = with_relay().await;
    PairingStore::new(directory.path())
        .save(&purrdr_host_service::relay::Pairing {
            key: RelayKey::parse(KEY).unwrap(),
            relay_url: "https://relay.example".to_owned(),
        })
        .unwrap();
    let connection = tokio::time::timeout(HANG_LIMIT, relay.wait_for_connection(1)).await.unwrap();
    connection.app_up(APP).await;
    connection.app_sends(APP, b"not-a-token").await;

    let rejection = hear(&connection).await;
    assert_eq!(rejection["code"], "device_token_invalid");
}

#[tokio::test]
async fn without_a_pairing_the_feature_is_advertised_but_the_service_stays_idle() {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    let welcome = ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("relay_mode")));
    // 預設的(真實)中繼設定、沒有中繼配對金鑰:不領憑證、不連線，狀態是未設定。
    let status = ask(&mut peer, json!({"type": "relay.status", "request_id": "s"})).await;
    assert_eq!(status["state"], "not_configured");
}

fn key_hash_of(key: &str) -> String {
    use sha2::{Digest, Sha256};
    let bytes: Vec<u8> = (0..key.len() / 2)
        .map(|index| u8::from_str_radix(&key[index * 2..index * 2 + 2], 16).unwrap())
        .collect();
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 主機最近一次推給房間的清單裡,`device` 用途的雜湊。
fn device_hashes_in_latest_list(connection: &FakeConnection) -> Vec<String> {
    let latest = connection
        .texts()
        .iter()
        .rev()
        .filter_map(|text| serde_json::from_str::<Value>(text).ok())
        .find(|message| message["type"] == "app_keys");
    latest
        .map(|list| {
            list["keys"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|key| key["scope"] == "device")
                .map(|key| key["hash"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

async fn connected_with_relay_installed(service: &support::TestHostService, relay: &FakeRelay, token: &str) -> (MemoryPeer, FakeConnection) {
    let mut peer = service.service.connect_in_memory(Some(token.to_owned()));
    ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    let mut installer = service.service.connect_in_memory(Some(service.device_token.clone()));
    ask(&mut installer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    ask(&mut installer, install_message("i1")).await;
    let connection = tokio::time::timeout(HANG_LIMIT, relay.wait_for_connection(1))
        .await
        .expect("設定後主機服務連上中繼服務");
    (peer, connection)
}

#[tokio::test]
async fn relay_access_without_a_relay_pairing_returns_nothing_and_issues_no_key() {
    let (service, _relay, _herdr, _directory) = with_relay().await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;

    let access = ask(&mut peer, json!({"type": "relay.access", "request_id": "a1"})).await;

    assert_eq!(access["type"], "relay.access.result", "{access}");
    assert_eq!(access["paired"], false);
    for field in ["relay_url", "room_id", "app_key"] {
        assert!(access.get(field).is_none(), "沒設中繼不回 {field}:{access}");
    }
    assert!(!service.stored_files().contains("app_key"), "沒設中繼不替裝置產生金鑰");
}

#[tokio::test]
async fn an_approved_device_reads_its_relay_info_and_the_room_accepts_the_new_key() {
    let (service, relay, _herdr, _directory) = with_relay().await;
    let (mut peer, connection) = connected_with_relay_installed(&service, &relay, &service.device_token).await;

    let access = ask(&mut peer, json!({"type": "relay.access", "request_id": "a1"})).await;

    assert_eq!(access["type"], "relay.access.result", "{access}");
    assert_eq!(access["paired"], true);
    assert_eq!(access["relay_url"], "https://relay.example");
    assert_eq!(access["room_id"], key_hash_of(KEY), "房間 id 是主機中繼金鑰的雜湊");
    let app_key = access["app_key"].as_str().expect("回 app 金鑰").to_owned();
    assert_eq!(app_key.len(), 64);
    assert!(
        device_hashes_in_latest_list(&connection).contains(&key_hash_of(&app_key)),
        "房間清單已帶新金鑰的雜湊"
    );
    assert!(!service.stored_files().contains(&app_key), "主機只存雜湊,不存明文金鑰");
    assert!(!service.audit_log().contains(&app_key));
}

#[tokio::test]
async fn a_read_only_device_cannot_get_a_relay_key_over_https_or_ssh() {
    let (service, relay, _herdr, _directory) = with_relay().await;
    let read_only = service.pair_device("唯讀的 iPhone", true);
    let (mut peer, connection) = connected_with_relay_installed(&service, &relay, &read_only.device_token).await;
    let hashes_before = device_hashes_in_latest_list(&connection);
    let mut bridge = support::TestClient::connect_through_bridge(&service, Some(&read_only.device_token)).await;
    bridge.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;

    let request = json!({"type": "relay.access", "request_id": "a1"});
    let answers = [ask(&mut peer, request.clone()).await, bridge.request(request).await];

    for refused in answers {
        assert_eq!((&refused["type"], &refused["code"]), (&json!("error"), &json!("read_only_device")), "{refused}");
    }
    assert_eq!(device_hashes_in_latest_list(&connection), hashes_before, "不換金鑰、不推清單");
    assert!(!service.stored_files().contains("app_key_sha256"));
}

#[tokio::test]
async fn every_read_replaces_the_key_and_the_old_one_stops_working() {
    let (service, relay, _herdr, _directory) = with_relay().await;
    let (mut peer, connection) = connected_with_relay_installed(&service, &relay, &service.device_token).await;

    let first = ask(&mut peer, json!({"type": "relay.access", "request_id": "a1"})).await["app_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = ask(&mut peer, json!({"type": "relay.access", "request_id": "a2"})).await["app_key"]
        .as_str()
        .unwrap()
        .to_owned();

    assert_ne!(first, second);
    let listed = device_hashes_in_latest_list(&connection);
    assert!(listed.contains(&key_hash_of(&second)));
    assert!(!listed.contains(&key_hash_of(&first)), "舊金鑰立即從房間清單移除");
}

#[tokio::test]
async fn revoking_the_device_removes_the_key_it_read() {
    let (service, relay, _herdr, _directory) = with_relay().await;
    let other = service.pair_device("另一支 iPhone", false);
    let (mut peer, connection) = connected_with_relay_installed(&service, &relay, &other.device_token).await;
    let app_key = ask(&mut peer, json!({"type": "relay.access", "request_id": "a1"})).await["app_key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(device_hashes_in_latest_list(&connection).contains(&key_hash_of(&app_key)));

    let mut admin = service.service.connect_in_memory(Some(service.device_token.clone()));
    ask(&mut admin, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    let revoked = ask(
        &mut admin,
        json!({"type": "devices.revoke", "request_id": "r1", "device_id": other.device.device_id}),
    )
    .await;
    assert_ne!(revoked["type"], "error", "{revoked}");

    assert!(
        !device_hashes_in_latest_list(&connection).contains(&key_hash_of(&app_key)),
        "撤銷後這把金鑰失效"
    );
}

#[tokio::test]
async fn relay_access_over_the_relay_is_refused_and_no_key_is_issued() {
    let (service, relay, _herdr, _directory) = with_relay().await;
    let (_installer, connection) = connected_with_relay_installed(&service, &relay, &service.device_token).await;
    connection.app_up(APP).await;
    connection.app_sends(APP, service.device_token.as_bytes()).await;
    connection
        .app_sends(APP, json!({"type": "hello", "request_id": "h", "protocol_version": 1}).to_string().as_bytes())
        .await;
    assert_eq!(hear(&connection).await["type"], "welcome");
    let hashes_before = device_hashes_in_latest_list(&connection);

    connection
        .app_sends(APP, json!({"type": "relay.access", "request_id": "a1"}).to_string().as_bytes())
        .await;
    let refused = hear(&connection).await;

    assert_eq!(
        (refused["type"].clone(), refused["code"].clone()),
        (json!("error"), json!("invalid_message")),
        "{refused}"
    );
    assert!(refused["message"].as_str().unwrap().contains("HTTPS or SSH"), "{refused}");
    assert_eq!(device_hashes_in_latest_list(&connection), hashes_before, "不換金鑰、不推清單");
    assert!(!service.stored_files().contains("app_key_sha256"));
}

#[tokio::test]
async fn a_device_revoking_its_own_token_removes_its_key_from_the_room_at_once() {
    let (service, relay, _herdr, _directory) = with_relay().await;
    let other = service.pair_device("另一支 iPhone", false);
    let (mut peer, connection) = connected_with_relay_installed(&service, &relay, &other.device_token).await;
    let app_key = ask(&mut peer, json!({"type": "relay.access", "request_id": "a1"})).await["app_key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(device_hashes_in_latest_list(&connection).contains(&key_hash_of(&app_key)));

    let revoked = ask(&mut peer, json!({"type": "device.revoke_self", "request_id": "r1"})).await;
    assert_ne!(revoked["type"], "error", "{revoked}");

    assert!(
        !device_hashes_in_latest_list(&connection).contains(&key_hash_of(&app_key)),
        "撤銷自己後金鑰立即從房間清單移除,不等輪詢"
    );
}

#[tokio::test]
async fn the_pushed_key_list_is_recorded_for_the_pair_command_and_cleared_when_the_relay_is_removed() {
    use purrdr_host_service::relay::published_keys::FILE;
    let (service, relay, _herdr, directory) = with_relay().await;
    let (mut peer, connection) = connected_with_relay_installed(&service, &relay, &service.device_token).await;
    let app_key = ask(&mut peer, json!({"type": "relay.access", "request_id": "a1"})).await["app_key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(device_hashes_in_latest_list(&connection).contains(&key_hash_of(&app_key)));

    let recorded = std::fs::read_to_string(directory.path().join(FILE)).expect("推完清單就留下紀錄");
    assert!(recorded.contains(&key_hash_of(&app_key)), "{recorded}");
    assert!(!recorded.contains(&app_key), "只記雜湊");

    ask(&mut peer, json!({"type": "relay.remove", "request_id": "r1"})).await;
    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
        if !directory.path().join(FILE).exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("移除中繼後紀錄要清掉");
}
