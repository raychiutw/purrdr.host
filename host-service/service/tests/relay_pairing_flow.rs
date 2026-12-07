//! 經中繼配對的成功路徑(raychiutw/purrdr.host#256、ADR-0030):Noise 握手後第一個加密訊息是種類 11(配對請求),
//! 主機兌換配對碼、走 ADR-0026 的待核准,這條連線之後只送種類 12(配對狀態),其他訊息一律拒絕;核准後 app 以種類 5 的新權杖重連。
//! 主機端是真的主機服務(真的握手層、裝置檔、核准機制),app 端是 `support::relay_app` 照規格獨立寫的一份,中繼服務是假 relay。
//! 測試環境事先有一台已核准裝置(`service.device_token`);「沒有已核准裝置就拒絕」與中繼專屬限流是 #257,不在這裡。

mod support;

use std::path::Path;
use std::time::Duration;

use purrdr_host_service::relay::handshake;
use purrdr_host_service::relay::{Pairing, PairingStore, RelayRuntime};
use purrdr_host_service::transport::{MemoryPeer, OutboundFrame};
use serde_json::{Value, json};
use support::fake_relay::{FakeConnection, FakeRelay};
use support::relay_app::{App, AppChannel};
use support::{FakeHerdr, TestHostService, recorded, start_service_with_relay};
use tempfile::TempDir;
use x25519_dalek::{PublicKey, StaticSecret};

const HOST_SECRET: [u8; 32] = [0x42; 32];
const KEY: &str = "cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34";
const NEW_APP: [u8; 16] = [7; 16];
const RECONNECTED_APP: [u8; 16] = [8; 16];

struct Env {
    service: TestHostService,
    connection: FakeConnection,
    _herdr: FakeHerdr,
    _directory: TempDir,
}

async fn setup() -> Env {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let directory = tempfile::tempdir().unwrap();
    PairingStore::new(directory.path())
        .save(&Pairing {
            key: KEY.to_owned(),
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
        },
    )
    .await;
    let connection = tokio::time::timeout(Duration::from_secs(20), relay.wait_for_connection(1))
        .await
        .expect("主機服務讀到中繼配對並連線");
    Env {
        service,
        connection,
        _herdr: herdr,
        _directory: directory,
    }
}

async fn from_host(connection: &FakeConnection, id: [u8; 16]) -> Vec<u8> {
    let (from, bytes) = tokio::time::timeout(Duration::from_secs(10), connection.app_receives())
        .await
        .expect("等主機回應逾時");
    assert_eq!(from, id);
    bytes
}

/// app 的握手(明文協商加 Noise),回加密通道;之後第一個加密訊息由呼叫端決定(種類 5 或 11)。
async fn open_channel(env: &Env, id: [u8; 16], seed: u8) -> AppChannel {
    let app = App::from_seed([seed; 64]);
    let host_public = PublicKey::from(&StaticSecret::from(HOST_SECRET)).to_bytes();
    env.connection.app_up(id).await;
    env.connection.app_sends(id, app.hello(1, &[support::relay_app::SUITE]).as_bytes()).await;
    let reply = String::from_utf8(from_host(&env.connection, id).await).unwrap();
    let handshake = app.answer(&[support::relay_app::SUITE], &reply, &host_public, None).unwrap();
    env.connection.app_sends(id, &handshake.noise_message_1).await;
    let message_2 = from_host(&env.connection, id).await;
    handshake.finish(&message_2).unwrap().0
}

/// 主機送來的下一則配對狀態(種類 12):(JSON 原文位元組, 解析結果)。
async fn status(env: &Env, id: [u8; 16], channel: &mut AppChannel) -> (Vec<u8>, Value) {
    let ciphertext = from_host(&env.connection, id).await;
    channel.open_pairing_status(&ciphertext).unwrap()
}

/// 最後一則配對狀態:之後主機只再送一個 close(種類 4)就結束這條連線,不再有別的。
async fn final_status(env: &Env, id: [u8; 16], channel: &mut AppChannel) -> (Vec<u8>, Value) {
    let result = status(env, id, channel).await;
    let (kind, _) = channel.open(&from_host(&env.connection, id).await).unwrap();
    assert_eq!(kind, 4, "最後一則狀態之後主機關閉這條連線");
    result
}

/// 已核准的裝置(測試環境事先有的那一台)開著訂閱,收待核准事件、輸入驗證碼回答。
struct Approver {
    peer: MemoryPeer,
}

impl Approver {
    async fn connect(service: &TestHostService) -> Approver {
        let mut approver = Approver {
            peer: service.service.connect_in_memory(Some(service.device_token.clone())),
        };
        approver.ask(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
        let subscribed = approver
            .ask(json!({"type": "device_approvals.subscribe", "request_id": "s", "stream_id": "approvals-1"}))
            .await;
        assert_eq!(subscribed["type"], "device_approvals.subscribe.result");
        approver
    }

    async fn receive(&mut self) -> Value {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), self.peer.receive())
                .await
                .expect("等核准裝置的訊息逾時")
                .expect("連線關閉");
            if let OutboundFrame::Text(text) = frame {
                return serde_json::from_str(&text).unwrap();
            }
        }
    }

    async fn ask(&mut self, message: Value) -> Value {
        self.peer.send_text(message.to_string()).await.unwrap();
        self.receive().await
    }

    /// 等到這筆待核准出現,回它的 id。
    async fn opened(&mut self) -> String {
        let event = self.receive().await;
        assert_eq!(event["type"], "device_approval.opened", "{event}");
        event["approval"]["approval_id"].as_str().unwrap().to_owned()
    }

    /// 回答這筆待核准;回答結果(`device_approval.answer.result` 或錯誤)。
    async fn answer(&mut self, approval_id: &str, approve: bool, code: Option<&str>) -> Value {
        let mut message = json!({"type": "device_approval.answer", "request_id": "a", "approval_id": approval_id, "approve": approve});
        if let Some(code) = code {
            message["verification_code"] = json!(code);
        }
        self.peer.send_text(message.to_string()).await.unwrap();
        loop {
            let reply = self.receive().await;
            if reply["request_id"] == "a" {
                return reply;
            }
        }
    }
}

/// 新 app 送出配對請求、收到待核准:回(加密通道, 驗證碼, 待核准 id, 到期時間)。
async fn request_pairing(env: &Env, approver: &mut Approver, id: [u8; 16], seed: u8) -> (AppChannel, String, String, String) {
    let code = env.service.pairing_code(false);
    let mut channel = open_channel(env, id, seed).await;
    env.connection.app_sends(id, &channel.pairing_request(&code, "新的 iPhone", true)).await;
    let (_, pending) = status(env, id, &mut channel).await;
    assert_eq!(pending["status"], "pending", "{pending}");
    let approval_id = approver.opened().await;
    (
        channel,
        pending["verification_code"].as_str().unwrap().to_owned(),
        approval_id,
        pending["expires_at"].as_str().unwrap().to_owned(),
    )
}

fn expected_bytes(section: &str, name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/relay-pairing/vectors.json");
    let vectors: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let case = vectors["messages"][section]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("向量沒有 {name}"));
    let hex = case["plaintext"].as_str().unwrap();
    (0..hex.len() / 2)
        .map(|index| u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap())
        .collect()
}

#[tokio::test]
async fn pairing_over_the_relay_then_approval_then_reconnect_with_the_new_token() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;

    let (mut channel, verification_code, approval_id, expires_at) = request_pairing(&env, &mut approver, NEW_APP, 1).await;
    assert_eq!(verification_code.len(), 6);
    assert!(verification_code.chars().all(|character| character.is_ascii_digit()));
    assert!(
        expires_at.ends_with('Z') && expires_at.len() == "2026-12-07T10:10:00Z".len(),
        "RFC 3339 UTC 到秒:{expires_at}"
    );

    // 已核准的裝置輸入新裝置畫面上的驗證碼核准(ADR-0026)。
    let answered = approver.answer(&approval_id, true, Some(&verification_code)).await;
    assert_eq!(answered["outcome"], "approved", "{answered}");

    let (_, approved) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(approved["status"], "approved");
    let token = approved["device_token"].as_str().expect("核准時把新權杖送給 app").to_owned();

    // app 以一般流程重連:新的連線 id、種類 5 的新權杖,之後跑主機服務協定。
    let mut again = open_channel(&env, RECONNECTED_APP, 2).await;
    env.connection.app_sends(RECONNECTED_APP, &again.auth(&token)).await;
    env.connection
        .app_sends(
            RECONNECTED_APP,
            &again.text(&json!({"type": "hello", "request_id": "h", "protocol_version": 1}).to_string()),
        )
        .await;
    let (kind, content) = again.open(&from_host(&env.connection, RECONNECTED_APP).await).unwrap();
    let welcome: Value = serde_json::from_slice(&content).unwrap();
    assert_eq!((kind, welcome["type"].clone()), (1, json!("welcome")), "{welcome}");
}

#[tokio::test]
async fn the_pending_token_is_not_usable_before_approval_and_never_sent_before_it() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (mut channel, _, _, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;
    // 待核准期間主機什麼都沒再送(尤其沒有權杖)。
    env.connection.app_sends(NEW_APP, &channel.ping()).await;
    let (kind, _) = channel.open(&from_host(&env.connection, NEW_APP).await).unwrap();
    assert_eq!(kind, 3, "ping 只回 pong,不洩漏別的");
}

#[tokio::test]
async fn denial_is_sent_as_a_denied_status_and_the_token_never_works() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (mut channel, _, approval_id, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;

    let answered = approver.answer(&approval_id, false, None).await;
    assert_eq!(answered["outcome"], "denied", "{answered}");

    let (bytes, denied) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(denied["status"], "denied");
    assert!(denied.get("device_token").is_none(), "拒絕時不給權杖");
    assert_eq!(bytes, expected_bytes("pairing_status", "denied")[1..], "種類 12 的位元組與共用向量一致");
}

#[tokio::test]
async fn expiry_is_sent_as_an_expired_status() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (mut channel, verification_code, approval_id, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;

    // 注入時間:把這筆待核准的期限改成過去(同 device_approval 既有測試「直接寫裝置檔」的做法)。核准裝置回答時主機先掃描作廢。
    let path = env.service.state_path.join("devices.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for device in state["devices"].as_array_mut().unwrap() {
        if device["device_id"] == approval_id {
            device["approval_expires_at"] = json!(1);
        }
    }
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();

    let answered = approver.answer(&approval_id, true, Some(&verification_code)).await;
    assert_eq!(answered["type"], "error", "{answered}");

    let (bytes, expired) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(expired["status"], "expired");
    assert_eq!(bytes, expected_bytes("pairing_status", "expired")[1..]);
}

#[tokio::test]
async fn any_other_message_while_pending_is_rejected_and_only_kind_12_comes_back() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (mut channel, _, _, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;

    // 一般的主機服務訊息:拒絕,回 failed/invalid_message(種類 12),然後關閉這條連線。
    env.connection
        .app_sends(
            NEW_APP,
            &channel.text(&json!({"type": "hello", "request_id": "h", "protocol_version": 1}).to_string()),
        )
        .await;
    let (bytes, rejected) = status(&env, NEW_APP, &mut channel).await;
    assert_eq!(
        (rejected["status"].clone(), rejected["reason"].clone()),
        (json!("failed"), json!("invalid_message"))
    );
    assert_eq!(bytes, expected_bytes("pairing_status", "failed_invalid_message")[1..]);
    let (kind, _) = channel.open(&from_host(&env.connection, NEW_APP).await).unwrap();
    assert_eq!(kind, 4, "拒絕之後主機關閉這條連線");
}

#[tokio::test]
async fn a_device_token_or_a_second_pairing_request_while_pending_is_rejected_too() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    for (seed, id, second_message) in [(1u8, NEW_APP, "auth"), (2, RECONNECTED_APP, "pairing")] {
        let (mut channel, _, _, _) = request_pairing(&env, &mut approver, id, seed).await;
        let message = if second_message == "auth" {
            channel.auth(&env.service.device_token)
        } else {
            channel.pairing_request("AAAA-BBBB", "再一次", true)
        };
        env.connection.app_sends(id, &message).await;
        let (_, rejected) = final_status(&env, id, &mut channel).await;
        assert_eq!(rejected["reason"], "invalid_message", "{second_message}:{rejected}");
    }
}

#[tokio::test]
async fn the_pairing_request_bytes_match_the_shared_vectors_and_the_host_accepts_them() {
    // app 端獨立組出的種類 11 明文與共用向量逐位元組相同。
    assert_eq!(
        AppChannel::pairing_request_plaintext("K7QM-2XPA", "Ray 的 iPhone", true),
        expected_bytes("pairing_request", "request_with_device_approval")
    );
    assert_eq!(
        AppChannel::pairing_request_plaintext("K7QM-2XPA", "Ray 的 iPhone", false),
        expected_bytes("pairing_request", "request_without_device_approval")
    );

    // 主機的待核准狀態也依向量的形式:欄位順序 v、status、verification_code、expires_at。
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let code = env.service.pairing_code(false);
    let mut channel = open_channel(&env, NEW_APP, 1).await;
    env.connection.app_sends(NEW_APP, &channel.pairing_request(&code, "Ray 的 iPhone", true)).await;
    let (bytes, pending) = status(&env, NEW_APP, &mut channel).await;
    approver.opened().await;
    let expected = format!(
        r#"{{"v":1,"status":"pending","verification_code":"{}","expires_at":"{}"}}"#,
        pending["verification_code"].as_str().unwrap(),
        pending["expires_at"].as_str().unwrap()
    );
    assert_eq!(String::from_utf8(bytes).unwrap(), expected);
}

#[tokio::test]
async fn an_unknown_pairing_code_fails_with_invalid_pairing_code_and_a_bad_request_with_invalid_message() {
    let env = setup().await;
    let mut channel = open_channel(&env, NEW_APP, 1).await;
    env.connection.app_sends(NEW_APP, &channel.pairing_request("ZZZZ-ZZZZ", "x", true)).await;
    let (bytes, failed) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(failed["reason"], "invalid_pairing_code");
    assert_eq!(bytes, expected_bytes("pairing_status", "failed_invalid_pairing_code")[1..]);

    let mut channel = open_channel(&env, RECONNECTED_APP, 2).await;
    env.connection.app_sends(RECONNECTED_APP, &channel.pairing_request_raw("not json")).await;
    assert_eq!(final_status(&env, RECONNECTED_APP, &mut channel).await.1["reason"], "invalid_message");
    let mut channel = open_channel(&env, [9; 16], 3).await;
    env.connection
        .app_sends(
            [9; 16],
            &channel.pairing_request_raw(r#"{"v":2,"pairing_code":"K7QM-2XPA","device_name":"x","device_approval":true}"#),
        )
        .await;
    assert_eq!(final_status(&env, [9; 16], &mut channel).await.1["reason"], "unsupported_version");
}
