//! 中繼模式接上真的主機服務(raychiutw/purrdr.host#219):app 協定的配對訊息、經中繼通道跑同一套主機服務協定。
//! 假 relay 與不加密的直通握手替身(握手層另案實作)，真實時間(不暫停)。

use crate::support;

use std::time::{Duration, SystemTime};

use purrdr_host_service::device_store::DeviceStore;
use purrdr_host_service::relay::session;
use purrdr_host_service::relay::{PairingStore, RelayKey, RelayRuntime, Ticket, UpdateNotice};
use purrdr_host_service::transport::{MemoryPeer, OutboundFrame};
use serde_json::{Value, json};
use support::fake_relay::{FakeConnection, FakeRelay};
use support::{FakeHerdr, recorded, start_service, start_service_with_relay};
use tempfile::TempDir;

const KEY: &str = "cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34";
const APP: [u8; 16] = [7; 16];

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

async fn ask(peer: &mut MemoryPeer, message: Value) -> Value {
    peer.send_text(message.to_string()).await.unwrap();
    receive_json(peer).await
}

fn install_message(request_id: &str) -> Value {
    json!({"type": "relay.install", "request_id": request_id, "pairing": {
        "key": KEY, "ticket_endpoint": "https://backend.example/v1/relay/host-ticket"}})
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
    let (id, payload) = tokio::time::timeout(Duration::from_secs(10), connection.app_receives())
        .await
        .expect("等中繼回應逾時");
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
    assert_eq!(relay.ticket_requests(), 0, "沒設定就不連");

    let installed = ask(&mut peer, install_message("i1")).await;
    assert_eq!(installed["type"], "relay.install.result");
    assert_eq!(installed["paired"], true);
    let key_hash = installed["key_hash"].as_str().unwrap().to_owned();
    assert_eq!(key_hash.len(), 64);
    assert!(!installed.to_string().contains(KEY), "回覆不含金鑰");
    tokio::time::timeout(Duration::from_secs(10), relay.wait_for_connection(1))
        .await
        .expect("設定後主機服務連上中繼服務");
    assert!(PairingStore::new(directory.path()).load().unwrap().is_some());

    let removed = ask(&mut peer, json!({"type": "relay.remove", "request_id": "r1"})).await;
    assert_eq!((removed["paired"].clone(), removed["state"].clone()), (json!(false), json!("not_configured")));
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());

    let audit = std::fs::read_to_string(directory.path().join("logs/audit.log")).unwrap();
    assert!(audit.contains(r#""event":"relay_pairing""#) && audit.contains(r#""action":"set""#) && audit.contains(r#""action":"removed""#));
    assert!(!audit.contains(KEY) && !audit.contains("backend.example"), "稽核紀錄不含金鑰與網址");
}

#[tokio::test]
async fn install_succeeds_without_relay_endpoint_and_ignores_it_when_an_old_app_sends_it() {
    let (service, _relay, _herdr, directory) = with_relay().await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    let endpoint = "https://backend.example/v1/relay/host-ticket";
    // 新 app 不帶、舊 app 帶合格值、舊 app 帶不合格值:一律成功(欄位已移除,靜默略過)。
    for (id, extra) in [
        ("new", None),
        ("old", Some("wss://relay.example")),
        ("old-bad", Some("https://not-wss.example")),
    ] {
        let mut pairing = json!({"key": KEY, "ticket_endpoint": endpoint});
        if let Some(relay_endpoint) = extra {
            pairing["relay_endpoint"] = json!(relay_endpoint);
        }
        let reply = ask(&mut peer, json!({"type": "relay.install", "request_id": id, "pairing": pairing})).await;
        assert_eq!(reply["type"], "relay.install.result", "{id}: {reply}");
        assert_eq!(reply["paired"], true, "{id}: {reply}");
    }
    let saved = std::fs::read_to_string(directory.path().join("relay-pairing.json")).unwrap();
    assert!(!saved.contains("relay_endpoint"), "存下的設定不含已移除的欄位:{saved}");
}

#[tokio::test]
async fn invalid_pairing_is_rejected_and_nothing_is_saved() {
    let (service, relay, _herdr, directory) = with_relay().await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    for pairing in [
        json!({"key": "short", "ticket_endpoint": "https://a.example/t"}),
        json!({"key": KEY, "ticket_endpoint": "http://a.example/t"}),
    ] {
        let reply = ask(&mut peer, json!({"type": "relay.install", "request_id": "bad", "pairing": pairing})).await;
        assert_eq!(reply["code"], "invalid_message", "{reply}");
    }
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
    assert_eq!(relay.ticket_requests(), 0);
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
            ticket_endpoint: "https://backend.example/v1/relay/host-ticket".to_owned(),
        })
        .unwrap();
    let connection = tokio::time::timeout(Duration::from_secs(15), relay.wait_for_connection(1))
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
            ticket_endpoint: "https://backend.example/v1/relay/host-ticket".to_owned(),
        })
        .unwrap();
    let connection = tokio::time::timeout(Duration::from_secs(15), relay.wait_for_connection(1)).await.unwrap();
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
            ticket_endpoint: "https://backend.example/v1/relay/host-ticket".to_owned(),
        })
        .unwrap();
    let connection = tokio::time::timeout(Duration::from_secs(15), relay.wait_for_connection(1)).await.unwrap();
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
            ticket_endpoint: "https://backend.example/v1/relay/host-ticket".to_owned(),
        })
        .unwrap();
    let connection = tokio::time::timeout(Duration::from_secs(15), relay.wait_for_connection(1)).await.unwrap();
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

fn flagged_ticket() -> Ticket {
    Ticket::new("T", Duration::from_secs(120))
        .with_relay_url("wss://relay.example")
        .with_update_notice(UpdateNotice {
            min_relay_version: "1.2.0".to_owned(),
        })
}

#[tokio::test]
async fn status_and_install_replies_carry_the_update_notice_and_a_new_pairing_drops_it() {
    let (service, relay, _herdr, _directory) = with_relay().await;
    let mut peer = service.service.connect_in_memory(Some(service.device_token.clone()));
    ask(&mut peer, json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    relay.script_ticket(Ok(flagged_ticket()));
    ask(&mut peer, install_message("i1")).await;
    tokio::time::timeout(Duration::from_secs(10), relay.wait_for_connection(1))
        .await
        .expect("設定後主機服務連上中繼服務");

    let status = ask(&mut peer, json!({"type": "relay.status", "request_id": "s1"})).await;
    assert_eq!(status["update_required"], true);
    assert_eq!(status["min_relay_version"], "1.2.0");
    let reinstalled = ask(&mut peer, install_message("i2")).await;
    assert_eq!(reinstalled["update_required"], true, "同一份配對重送,標示照舊");

    let other_key = "ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56";
    let other = json!({"type": "relay.install", "request_id": "i3", "pairing": {
        "key": other_key, "ticket_endpoint": "https://backend.example/v1/relay/host-ticket"}});
    let replaced = ask(&mut peer, other).await;
    assert_eq!(replaced["type"], "relay.install.result");
    assert!(replaced.get("update_required").is_none(), "換新配對不沿用舊標示:{replaced}");
    assert!(replaced.get("min_relay_version").is_none());
}
