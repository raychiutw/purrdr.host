//! 中繼接回與撤銷(raychiutw/purrdr.host#220、ADR-0029「撤銷」):等待接回期間被撤銷的裝置,接回時不再收到補送。
//! 與 `relay_resume.rs` 不同,主機端是真的主機服務(真的 `connection::serve`、真的裝置檔與撤銷廣播),
//! app 端是 `support::relay_app`,中間是假 relay、假 herdr。用真實時間(真的 serve 帶心跳計時器與檔案 I/O)。

use crate::support;

use std::time::Duration;

use purrdr_host_service::relay::handshake;
use purrdr_host_service::relay::{Pairing, PairingStore, RelayKey, RelayRuntime};
use serde_json::{Value, json};
use support::fake_relay::{FakeConnection, FakeRelay};
use support::relay_app::{App, AppChannel, SUITE, fingerprint};
use support::{FakeHerdr, TestHostService, recorded, start_service_with_relay};
use tempfile::TempDir;
use x25519_dalek::{PublicKey, StaticSecret};

const HOST_SECRET: [u8; 32] = [0x42; 32];
const KEY: &str = "ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56";
const FIRST_APP: [u8; 16] = [0xa; 16];
const SECOND_APP: [u8; 16] = [0xb; 16];
const SESSION: [u8; 16] = [1; 16];

struct Env {
    service: TestHostService,
    herdr: FakeHerdr,
    connection: FakeConnection,
    _directory: TempDir,
}

async fn setup() -> Env {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    PairingStore::new(directory.path())
        .save(&Pairing {
            key: RelayKey::parse(KEY).unwrap(),
            ticket_endpoint: "https://backend.example/v1/relay/host-ticket".to_owned(),
            relay_endpoint: "wss://relay.example".to_owned(),
        })
        .unwrap();
    let relay = FakeRelay::new();
    let service = start_service_with_relay(
        herdr.socket.clone(),
        directory.path().to_owned(),
        RelayRuntime {
            backend: relay.backend(),
            handshake: Some(handshake::handshake(HOST_SECRET)),
            ..RelayRuntime::default()
        },
    )
    .await;
    let connection = tokio::time::timeout(Duration::from_secs(20), relay.wait_for_connection(1))
        .await
        .expect("主機服務讀到中繼配對金鑰並連線");
    Env {
        service,
        herdr,
        connection,
        _directory: directory,
    }
}

async fn from_host(connection: &FakeConnection, id: [u8; 16]) -> Vec<u8> {
    loop {
        let (from, bytes) = tokio::time::timeout(Duration::from_secs(10), connection.app_receives())
            .await
            .expect("等主機回應逾時");
        if from == id {
            return bytes;
        }
    }
}

/// 以 `SESSION` 連上、握手、送權杖與接回請求;回加密通道與接回回覆。
async fn open_app(env: &Env, id: [u8; 16], token: &str, last_received: u64) -> (AppChannel, Value) {
    let host_public = PublicKey::from(&StaticSecret::from(HOST_SECRET)).to_bytes();
    let app = App::from_seed([id[0]; 64]);
    env.connection.app_up(id).await;
    env.connection.app_sends(id, app.hello(1, &[SUITE]).as_bytes()).await;
    let reply = String::from_utf8(from_host(&env.connection, id).await).unwrap();
    let handshake = app.answer(&[SUITE], &reply, &fingerprint(&host_public), None).expect("握手成功");
    env.connection.app_sends(id, &handshake.noise_message_1).await;
    let (mut channel, _) = handshake.finish(&from_host(&env.connection, id).await).unwrap();
    env.connection.app_sends(id, &channel.auth(token)).await;
    env.connection.app_sends(id, &channel.resume_request(SESSION, last_received)).await;
    let (kind, content) = channel.open(&from_host(&env.connection, id).await).unwrap();
    assert_eq!(kind, 7, "接回回覆");
    (channel, serde_json::from_slice(&content).unwrap())
}

/// 主機送來的下一則有序號訊息(跳過 ack),解析成 JSON;逾時回 None。
async fn next_message(env: &Env, id: [u8; 16], channel: &mut AppChannel, wait: Duration) -> Option<(u64, Value)> {
    let mut text = Vec::new();
    loop {
        let bytes = tokio::time::timeout(wait, from_host(&env.connection, id)).await.ok()?;
        let (kind, content) = channel.open(&bytes).unwrap();
        if kind == 8 || kind == 9 {
            let seq = u64::from_be_bytes(content[..8].try_into().unwrap());
            text.extend_from_slice(&content[8..]);
            if kind == 9 {
                return Some((seq, serde_json::from_slice(&text).unwrap_or(Value::Null)));
            }
        }
    }
}

/// app 送一則協定訊息(序號 `seq`),等主機回覆。
async fn ask(env: &Env, id: [u8; 16], channel: &mut AppChannel, seq: u64, message: Value) -> Value {
    env.connection.app_sends(id, &channel.sequenced(seq, &message.to_string())).await;
    next_message(env, id, channel, Duration::from_secs(10)).await.expect("主機回覆").1
}

/// 已配對的手機連上、訂閱事件,然後 app 這一側的連線斷了;回到「等待接回」並已有一則事件在重送緩衝裡。
/// 回 app 已收到的最後序號。
async fn detached_with_buffered_event(env: &Env, token: &str) -> u64 {
    let (mut app, answer) = open_app(env, FIRST_APP, token, 0).await;
    assert_eq!(answer["resumed"], json!(false));
    let hello = ask(env, FIRST_APP, &mut app, 1, json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
    assert_eq!(hello["type"], "welcome", "{hello}");
    let subscribed = ask(
        env,
        FIRST_APP,
        &mut app,
        2,
        json!({"type": "events.subscribe", "request_id": "r1", "stream_id": "s1", "subscriptions": [{"event": "workspace.created"}]}),
    )
    .await;
    assert_eq!(subscribed["type"], "events.subscribe.result", "{subscribed}");
    env.connection.app_down(FIRST_APP).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    // 斷線期間主機端產生輸出:進重送緩衝。
    env.herdr.push_event(json!({"event": "workspace_created", "data": {"workspace_id": "w9"}}));
    tokio::time::sleep(Duration::from_millis(300)).await;
    2
}

/// 重連後主機在短時間內送來的全部有序號訊息。
async fn drain(env: &Env, id: [u8; 16], channel: &mut AppChannel) -> Vec<Value> {
    let mut messages = Vec::new();
    while let Some((_, message)) = next_message(env, id, channel, Duration::from_millis(1500)).await {
        messages.push(message);
    }
    messages
}

#[tokio::test]
async fn control_a_device_that_is_not_revoked_gets_the_event_it_missed_replayed() {
    let env = setup().await;
    let phone = env.service.pair_device("手機", false);
    let received = detached_with_buffered_event(&env, &phone.device_token).await;

    let (mut app, answer) = open_app(&env, SECOND_APP, &phone.device_token, received).await;
    assert_eq!(answer["resumed"], json!(true), "沒被撤銷就接回");
    let replayed = drain(&env, SECOND_APP, &mut app).await;

    assert!(
        replayed.iter().any(|message| message["type"] == "events.event"),
        "斷線期間的事件被補送:{replayed:?}"
    );
}

#[tokio::test]
async fn a_device_revoked_while_its_session_waits_gets_no_replay_and_a_fresh_session() {
    let env = setup().await;
    let phone = env.service.pair_device("遺失的手機", false);
    let received = detached_with_buffered_event(&env, &phone.device_token).await;

    // 另一台裝置撤銷它(走撤銷廣播,與 `revocation_interrupt.rs` 相同的路)。
    let mut requester = env.service.service.connect_in_memory(Some(env.service.device_token.clone()));
    requester
        .send_text(json!({"type": "hello", "request_id": "h", "protocol_version": 1}).to_string())
        .await
        .unwrap();
    requester.receive().await;
    requester
        .send_text(json!({"type": "devices.revoke", "request_id": "r2", "device_id": phone.device.device_id}).to_string())
        .await
        .unwrap();
    requester.receive().await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let (mut app, answer) = open_app(&env, SECOND_APP, &phone.device_token, received).await;
    assert_eq!(answer["resumed"], json!(false), "被撤銷的裝置接不回原 session(重新同步)");
    let after = drain(&env, SECOND_APP, &mut app).await;

    assert!(after.iter().all(|message| message["type"] != "events.event"), "撤銷後不再補送事件:{after:?}");
}
