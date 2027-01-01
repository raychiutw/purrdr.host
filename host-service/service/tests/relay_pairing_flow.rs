//! 經純中繼配對的成功路徑(raychiutw/purrdr.host#256、ADR-0030):Noise 握手後第一個加密訊息是種類 11(配對請求),
//! 主機兌換配對碼、走 ADR-0026 的待核准,這條連線之後只送種類 12(配對狀態),其他訊息一律拒絕;核准後 app 以種類 5 的新權杖重連。
//! 主機端是真的主機服務(真的握手層、裝置檔、核准機制),app 端是 `support::relay_app` 照規格獨立寫的一份,中繼服務是假 relay。
//! 測試環境事先有一台已核准裝置(`service.device_token`);沒有已核准裝置就拒絕、限流與稽核(#257)也在這裡。

use crate::support;
use crate::support::HANG_LIMIT;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use purrdr_host_service::device_store::{Approval, ApprovalDecision, DeviceStore, IssuedDevice, PairingFailure};
use purrdr_host_service::relay::handshake;
use purrdr_host_service::relay::{Pairing, PairingStore, RelayKey, RelayRuntime};
use purrdr_host_service::transport::{MemoryPeer, OutboundFrame};
use serde_json::{Value, json};
use support::fake_relay::{FakeConnection, FakeRelay};
use support::relay_app::{App, AppChannel, fingerprint};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_relay};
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
    setup_with(None).await
}

/// `clock` 注入限流用的時鐘(毫秒);None 用真實時間。
async fn setup_with(clock: Option<Arc<AtomicU64>>) -> Env {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let directory = tempfile::tempdir().unwrap();
    PairingStore::new(directory.path())
        .save(&Pairing {
            key: RelayKey::parse(KEY).unwrap(),
            relay_url: "https://relay.example".to_owned(),
        })
        .unwrap();
    let relay = FakeRelay::new();
    let service = start_service_with_relay(
        herdr.socket.clone(),
        directory.path().to_owned(),
        RelayRuntime {
            backend: relay.backend(),
            handshake: Some(handshake::handshake(HOST_SECRET)),
            pairing_clock: clock.map(|now| -> purrdr_host_service::relay::PairingClock { Arc::new(move || now.load(Ordering::SeqCst)) }),
            device_poll: Some(crate::support::APPROVAL_POLL),
        },
    )
    .await;
    let connection = tokio::time::timeout(HANG_LIMIT, relay.wait_for_connection(1))
        .await
        .expect("主機服務讀到中繼配對金鑰並連線");
    Env {
        service,
        connection,
        _herdr: herdr,
        _directory: directory,
    }
}

async fn from_host(connection: &FakeConnection, id: [u8; 16]) -> Vec<u8> {
    let (from, bytes) = tokio::time::timeout(HANG_LIMIT, connection.app_receives()).await.expect("等主機回應逾時");
    assert_eq!(from, id);
    bytes
}

/// app 的握手(明文協商加 Noise),回加密通道;之後第一個加密訊息由呼叫端決定(種類 5 或 11)。
async fn open_channel(env: &Env, id: [u8; 16], seed: u8) -> AppChannel {
    open_channel_with_scope(env, id, seed, None).await
}

/// 同 `open_channel`,中繼服務的 app 連上通知帶金鑰用途(`pairing` 是配對用 app 金鑰)。
async fn open_channel_with_scope(env: &Env, id: [u8; 16], seed: u8, scope: Option<&str>) -> AppChannel {
    let app = App::from_seed([seed; 64]);
    let host_public = PublicKey::from(&StaticSecret::from(HOST_SECRET)).to_bytes();
    match scope {
        Some(scope) => env.connection.app_up_with_scope(id, scope).await,
        None => env.connection.app_up(id).await,
    }
    env.connection.app_sends(id, app.hello(1, &[support::relay_app::SUITE]).as_bytes()).await;
    let reply = String::from_utf8(from_host(&env.connection, id).await).unwrap();
    let handshake = app.answer(&[support::relay_app::SUITE], &reply, &fingerprint(&host_public), None).unwrap();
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
pub struct Approver {
    peer: MemoryPeer,
}

impl Approver {
    pub async fn connect(service: &TestHostService) -> Approver {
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
            let frame = tokio::time::timeout(HANG_LIMIT, self.peer.receive())
                .await
                .expect("等核准裝置的訊息逾時")
                .expect("連線關閉");
            if let OutboundFrame::Text(text) = frame {
                return serde_json::from_str(&text).unwrap();
            }
        }
    }

    pub async fn ask(&mut self, message: Value) -> Value {
        self.peer.send_text(message.to_string()).await.unwrap();
        self.receive().await
    }

    /// 等到這筆待核准出現,回它的 id。
    pub async fn opened(&mut self) -> String {
        let mut event = self.receive().await;
        // 前一筆結案的通知可能還沒讀走。
        while event["type"] == "device_approval.closed" {
            event = self.receive().await;
        }
        assert_eq!(event["type"], "device_approval.opened", "{event}");
        event["approval"]["approval_id"].as_str().unwrap().to_owned()
    }

    /// 等到有一筆待核准結案,回它的 id。
    pub async fn closed(&mut self) -> String {
        loop {
            let event = self.receive().await;
            if event["type"] == "device_approval.closed" {
                return event["approval_id"].as_str().unwrap().to_owned();
            }
        }
    }

    /// 回答這筆待核准;回答結果(`device_approval.answer.result` 或錯誤)。
    pub async fn answer(&mut self, approval_id: &str, approve: bool, code: Option<&str>) -> Value {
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

    let list_request = again.text(&json!({"type": "devices.list", "request_id": "l"}).to_string());
    env.connection.app_sends(RECONNECTED_APP, &list_request).await;
    let (_, content) = again.open(&from_host(&env.connection, RECONNECTED_APP).await).unwrap();
    let list: Value = serde_json::from_slice(&content).unwrap();
    let listed = list["devices"].as_array().unwrap().iter().find(|device| device["current"] == true).unwrap();
    assert_eq!(listed["authorized_transport"], "relay", "{list}");
    assert!(listed["last_connected_at"].is_string(), "{list}");
}

#[tokio::test]
async fn the_relay_pending_status_carries_the_approval_id_the_approver_sees_and_the_approved_one_does_not() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let code = env.service.pairing_code(false);
    let mut channel = open_channel(&env, NEW_APP, 1).await;
    env.connection.app_sends(NEW_APP, &channel.pairing_request(&code, "新的 iPhone", true)).await;

    let (_, pending) = status(&env, NEW_APP, &mut channel).await;
    let approval_id = approver.opened().await;

    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["approval_id"], approval_id.as_str(), "{pending}");
    let verification_code = pending["verification_code"].as_str().unwrap().to_owned();
    approver.answer(&approval_id, true, Some(&verification_code)).await;
    let (_, approved) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(approved["status"], "approved");
    assert!(approved.get("approval_id").is_none(), "{approved}");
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
async fn a_momentarily_unreadable_device_file_does_not_end_the_pending_pairing_as_denied() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (mut channel, verification_code, approval_id, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;

    // 裝置檔一時讀不到(例如有人寫到一半):待核准迴圈每 500 毫秒查一次,等過幾次查詢再還原。
    let path = env.service.state_path.join("devices.json");
    let intact = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"{").unwrap();
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    std::fs::write(&path, &intact).unwrap();

    let answered = approver.answer(&approval_id, true, Some(&verification_code)).await;
    assert_eq!(answered["outcome"], "approved", "{answered}");
    let (_, approved) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(approved["status"], "approved", "{approved}");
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

    // 主機的待核准狀態也依向量的形式:欄位順序 v、status、verification_code、expires_at、approval_id。
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let code = env.service.pairing_code(false);
    let mut channel = open_channel(&env, NEW_APP, 1).await;
    env.connection.app_sends(NEW_APP, &channel.pairing_request(&code, "Ray 的 iPhone", true)).await;
    let (bytes, pending) = status(&env, NEW_APP, &mut channel).await;
    let approval_id = approver.opened().await;
    let expected = format!(
        r#"{{"v":1,"status":"pending","verification_code":"{}","expires_at":"{}","approval_id":"{approval_id}"}}"#,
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

/// 一次猜錯的配對請求:回最後一則狀態(之後主機關閉連線)。
async fn bad_guess(env: &Env, id: [u8; 16], seed: u8) -> Value {
    let mut channel = open_channel(env, id, seed).await;
    env.connection.app_sends(id, &channel.pairing_request("ZZZZ-ZZZZ", "猜碼", true)).await;
    final_status(env, id, &mut channel).await.1
}

fn connection_id(index: u8) -> [u8; 16] {
    [100 + index; 16]
}

#[tokio::test]
async fn no_approved_device_refuses_before_redeeming_and_the_code_stays_usable() {
    let env = setup().await;
    // 撤銷唯一已核准的裝置:主機上沒有已核准且未撤銷的裝置。
    let store = purrdr_host_service::device_store::DeviceStore::new(&env.service.state_path);
    let device_id = store.devices().unwrap()[0].device_id.clone();
    store.revoke(&device_id, std::time::SystemTime::now()).unwrap();
    let code = env.service.pairing_code(false);
    let before = store.devices().unwrap().len();

    let mut channel = open_channel(&env, NEW_APP, 1).await;
    env.connection.app_sends(NEW_APP, &channel.pairing_request(&code, "新的 iPhone", true)).await;
    let (bytes, failed) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(
        (failed["status"].clone(), failed["reason"].clone()),
        (json!("failed"), json!("no_approved_device"))
    );
    assert_eq!(bytes, expected_bytes("pairing_status", "failed_no_approved_device")[1..]);
    assert_eq!(store.devices().unwrap().len(), before, "拒絕發生在兌換之前:沒有新增裝置");
    // 配對碼沒被消耗:仍可用 HTTP 路徑之外的兌換(這裡直接以 store 驗證它還在)。
    assert!(store.redeem_pairing_code(&code, "x", std::time::SystemTime::now()).is_ok(), "配對碼沒被消耗");
    assert!(!env.service.audit_log().contains(&code), "稽核不含配對碼");
    assert!(env.service.audit_log().contains("no_approved_device"));
}

#[tokio::test]
async fn only_read_only_approved_devices_refuses_with_no_approver_available_before_redeeming() {
    let env = setup().await;
    // 預先配對的可寫入裝置被撤銷,只剩一支唯讀的已核准裝置:有已核准裝置,但沒人能核准新裝置(#312)。
    let store = purrdr_host_service::device_store::DeviceStore::new(&env.service.state_path);
    let writable_id = store.devices().unwrap()[0].device_id.clone();
    env.service.pair_device("唯讀的 iPad", true);
    store.revoke(&writable_id, std::time::SystemTime::now()).unwrap();
    let code = env.service.pairing_code(false);
    let before = store.devices().unwrap().len();

    let mut channel = open_channel(&env, NEW_APP, 1).await;
    env.connection.app_sends(NEW_APP, &channel.pairing_request(&code, "新的 iPhone", true)).await;
    let (bytes, failed) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(
        (failed["status"].clone(), failed["reason"].clone()),
        (json!("failed"), json!("no_approver_available"))
    );
    assert_eq!(bytes, expected_bytes("pairing_status", "failed_no_approver_available")[1..]);
    assert_eq!(store.devices().unwrap().len(), before, "拒絕發生在兌換之前:沒有新增待核准裝置");
    assert!(store.pending_approvals(std::time::SystemTime::now()).unwrap().is_empty());
    assert!(store.redeem_pairing_code(&code, "x", std::time::SystemTime::now()).is_ok(), "配對碼沒被消耗");
    let audit = env.service.audit_log();
    assert!(audit.contains("no_approver_available"));
    assert!(!audit.contains(&code), "稽核不含配對碼");
    assert!(!audit.contains("新的 iPhone"), "稽核不含裝置名稱");
}

#[tokio::test]
async fn three_free_failures_then_rate_limited_with_doubling_delay_capped_and_reset_after_a_minute() {
    let now = Arc::new(AtomicU64::new(1_000_000));
    let env = setup_with(Some(now.clone())).await;
    // 前 3 次失敗免費(第 4 次嘗試也還放行,它失敗後才開始延遲)。
    for index in 0..4 {
        assert_eq!(bad_guess(&env, connection_id(index), index + 1).await["reason"], "invalid_pairing_code");
    }
    // 第 5 次:同一毫秒內再試,被限流,帶 retry_after_ms(第 4 次失敗後尚未滿 500 ms)。
    // 被限流的請求不進兌換。
    let limited = bad_guess(&env, connection_id(10), 14).await;
    assert_eq!(
        (limited["reason"].clone(), limited["retry_after_ms"].clone()),
        (json!("rate_limited"), json!(500)),
        "{limited}"
    );
    now.fetch_add(200, Ordering::SeqCst);
    assert_eq!(bad_guess(&env, connection_id(4), 5).await["retry_after_ms"], 300);
    // 等滿後再失敗一次(第 5 次失敗),等待倍增為 1000。
    now.fetch_add(300, Ordering::SeqCst);
    assert_eq!(bad_guess(&env, connection_id(5), 6).await["reason"], "invalid_pairing_code");
    assert_eq!(bad_guess(&env, connection_id(6), 7).await["retry_after_ms"], 1000);
    // 60 秒沒有失敗歸零:又有 3 次免費。
    now.fetch_add(60_000, Ordering::SeqCst);
    assert_eq!(bad_guess(&env, connection_id(7), 8).await["reason"], "invalid_pairing_code");
}

#[tokio::test]
async fn rate_limited_requests_do_not_reach_redeem_so_a_correct_code_waits_instead_of_failing() {
    let now = Arc::new(AtomicU64::new(1_000_000));
    let env = setup_with(Some(now.clone())).await;
    let mut approver = Approver::connect(&env.service).await;
    for index in 0..4 {
        bad_guess(&env, connection_id(index), index + 1).await;
    }
    let code = env.service.pairing_code(false);
    let mut channel = open_channel(&env, NEW_APP, 9).await;
    env.connection.app_sends(NEW_APP, &channel.pairing_request(&code, "新的 iPhone", true)).await;
    assert_eq!(final_status(&env, NEW_APP, &mut channel).await.1["reason"], "rate_limited");
    now.fetch_add(500, Ordering::SeqCst);
    let mut channel = open_channel(&env, RECONNECTED_APP, 10).await;
    env.connection
        .app_sends(RECONNECTED_APP, &channel.pairing_request(&code, "新的 iPhone", true))
        .await;
    assert_eq!(
        status(&env, RECONNECTED_APP, &mut channel).await.1["status"],
        "pending",
        "等滿之後同一組碼仍可用"
    );
    approver.opened().await;
}

#[tokio::test]
async fn expired_code_fails_with_invalid_pairing_code_and_is_audited() {
    let env = setup().await;
    let code = env.service.pairing_code(false);
    let path = env.service.state_path.join("devices.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for pending in state["pairing_codes"].as_array_mut().unwrap() {
        pending["expires_at"] = json!(1);
    }
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let mut channel = open_channel(&env, NEW_APP, 1).await;
    env.connection.app_sends(NEW_APP, &channel.pairing_request(&code, "x", true)).await;
    assert_eq!(final_status(&env, NEW_APP, &mut channel).await.1["reason"], "invalid_pairing_code");
    assert!(env.service.audit_log().contains("pairing_failed"), "{}", env.service.audit_log());
}

#[tokio::test]
async fn audit_covers_failure_pending_approved_denied_expired_without_any_secret() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut secrets: Vec<String> = Vec::new();

    // 失敗
    bad_guess(&env, connection_id(0), 1).await;
    // 核准
    let code = env.service.pairing_code(false);
    secrets.push(code.clone());
    let mut channel = open_channel(&env, NEW_APP, 2).await;
    env.connection.app_sends(NEW_APP, &channel.pairing_request(&code, "甲", true)).await;
    let (_, pending) = status(&env, NEW_APP, &mut channel).await;
    approver.opened().await;
    let verification = pending["verification_code"].as_str().unwrap().to_owned();
    secrets.push(verification.clone());
    let approval_id = {
        let store = purrdr_host_service::device_store::DeviceStore::new(&env.service.state_path);
        store.pending_approvals(std::time::SystemTime::now()).unwrap()[0].device_id.clone()
    };
    approver.answer(&approval_id, true, Some(&verification)).await;
    let (_, approved) = final_status(&env, NEW_APP, &mut channel).await;
    secrets.push(approved["device_token"].as_str().unwrap().to_owned());
    // 拒絕
    let code = env.service.pairing_code(false);
    secrets.push(code.clone());
    let mut channel = open_channel(&env, RECONNECTED_APP, 3).await;
    env.connection.app_sends(RECONNECTED_APP, &channel.pairing_request(&code, "乙", true)).await;
    let (_, pending) = status(&env, RECONNECTED_APP, &mut channel).await;
    secrets.push(pending["verification_code"].as_str().unwrap().to_owned());
    let denied_id = approver.opened().await;
    approver.answer(&denied_id, false, None).await;
    final_status(&env, RECONNECTED_APP, &mut channel).await;
    // 過期
    let code = env.service.pairing_code(false);
    secrets.push(code.clone());
    let mut channel = open_channel(&env, [9; 16], 4).await;
    env.connection.app_sends([9; 16], &channel.pairing_request(&code, "丙", true)).await;
    let (_, pending) = status(&env, [9; 16], &mut channel).await;
    let verification = pending["verification_code"].as_str().unwrap().to_owned();
    secrets.push(verification.clone());
    let expired_id = approver.opened().await;
    let path = env.service.state_path.join("devices.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for device in state["devices"].as_array_mut().unwrap() {
        if device["device_id"] == expired_id {
            device["approval_expires_at"] = json!(1);
        }
    }
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    approver.answer(&expired_id, true, Some(&verification)).await;
    final_status(&env, [9; 16], &mut channel).await;

    let log = env.service.audit_log();
    // 逐行解析成稽核事件,依事件種類與各自的 result 欄位斷言(不用整份 log 的子字串,免得別的欄位剛好含這些字)。
    let events: Vec<Value> = log.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    let approval_results = |name: &str| -> Vec<String> {
        events
            .iter()
            .filter(|event| event["event"] == "device_approval" && event["device_name"] == name)
            .map(|event| event["result"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    assert!(events.iter().any(|event| event["event"] == "pairing_failed"), "稽核缺 pairing_failed:\n{log}");
    assert_eq!(approval_results("甲"), ["pending", "approved"], "{log}");
    assert_eq!(approval_results("乙"), ["pending", "denied"], "{log}");
    assert_eq!(approval_results("丙"), ["pending", "expired"], "{log}");
    for secret in secrets {
        assert!(!log.contains(&secret), "稽核不得含 {secret}");
    }
}

#[tokio::test]
async fn an_old_app_starting_with_kind_5_is_unaffected_by_the_pairing_throttle() {
    let now = Arc::new(AtomicU64::new(1_000_000));
    let env = setup_with(Some(now)).await;
    for index in 0..5 {
        bad_guess(&env, connection_id(index), index + 1).await;
    }
    let mut again = open_channel(&env, RECONNECTED_APP, 20).await;
    env.connection.app_sends(RECONNECTED_APP, &again.auth(&env.service.device_token)).await;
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
async fn the_app_leaving_while_pending_cancels_the_pending_device_so_nobody_can_approve_an_orphan() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (_channel, verification_code, approval_id, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;

    env.connection.app_down(NEW_APP).await;

    // 其他核准裝置上的卡片消失(device_approval.closed,視同拒絕)。
    let closed = approver.receive().await;
    assert_eq!(closed["type"], "device_approval.closed", "{closed}");
    assert_eq!(
        (closed["approval_id"].clone(), closed["outcome"].clone()),
        (json!(approval_id), json!("denied"))
    );
    // 之後核准不了:沒有人持有這支權杖,不能留下孤兒的已核准裝置。
    let answered = approver.answer(&approval_id, true, Some(&verification_code)).await;
    assert_eq!(answered["type"], "error", "{answered}");
    assert!(answered["message"].as_str().unwrap().contains("closed"), "{answered}");
    let store = purrdr_host_service::device_store::DeviceStore::new(&env.service.state_path);
    assert!(store.pending_approvals(std::time::SystemTime::now()).unwrap().is_empty());
    assert!(
        store
            .devices()
            .unwrap()
            .iter()
            .all(|device| device.device_id != approval_id || device.approval != purrdr_host_service::device_store::Approval::Approved)
    );
    assert!(env.service.audit_log().contains("\"cancelled\""), "稽核記下作廢:\n{}", env.service.audit_log());
}

#[tokio::test]
async fn the_host_relay_connection_dropping_while_pending_cancels_the_pending_device_too() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (_channel, verification_code, approval_id, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;

    // 主機自己的中繼連線被回收(1006):處理待核准的 task 隨連線結束被中止,不能留下沒人持有權杖的待核准。
    env.connection.close(Some(1006)).await;

    let closed = approver.receive().await;
    assert_eq!(closed["type"], "device_approval.closed", "{closed}");
    assert_eq!(
        (closed["approval_id"].clone(), closed["outcome"].clone()),
        (json!(approval_id), json!("denied"))
    );
    let answered = approver.answer(&approval_id, true, Some(&verification_code)).await;
    assert_eq!(answered["type"], "error", "{answered}");
    let store = purrdr_host_service::device_store::DeviceStore::new(&env.service.state_path);
    assert!(store.pending_approvals(std::time::SystemTime::now()).unwrap().is_empty());
    assert!(env.service.audit_log().contains("\"cancelled\""), "稽核記下作廢:\n{}", env.service.audit_log());
}

/// 主機終端機的核准(另一個行程直接改裝置檔,主機服務要查了才知道),回裝置檔。
fn approve_elsewhere(env: &Env, approval_id: &str, verification_code: String) -> DeviceStore {
    let store = DeviceStore::new(&env.service.state_path);
    let decision = ApprovalDecision::Approve { verification_code };
    store.answer_approval(approval_id, &decision, SystemTime::now()).unwrap();
    store
}

async fn assert_withdrawn(env: &Env, store: &DeviceStore, approval_id: &str) {
    let revoked = || {
        let devices = store.devices().unwrap();
        devices.iter().find(|device| device.device_id == approval_id).unwrap().revoked_at.is_some()
    };
    let withdrawn = json!({"event": "revoked", "device_id": approval_id, "by": "undelivered"});
    let matches = |line: &Value| withdrawn.as_object().unwrap().iter().all(|(key, value)| line[key] == *value);
    let audited = || {
        let audit = env.service.audit_log();
        audit.lines().any(|line| matches(&serde_json::from_str(line).unwrap_or_default()))
    };
    let deadline = std::time::Instant::now() + HANG_LIMIT;
    while !(revoked() && audited()) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(revoked(), "沒有人拿到憑證的裝置要撤銷");
    assert!(audited(), "{}", env.service.audit_log());
}

#[tokio::test]
async fn a_device_approved_just_as_it_disconnects_is_revoked() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (_channel, verification_code, approval_id, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;

    let store = approve_elsewhere(&env, &approval_id, verification_code);
    env.connection.app_down(NEW_APP).await;

    assert_withdrawn(&env, &store, &approval_id).await;
}

#[tokio::test]
async fn a_device_approved_just_as_it_cancels_is_revoked() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (mut channel, verification_code, approval_id, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;

    let store = approve_elsewhere(&env, &approval_id, verification_code);
    env.connection.app_sends(NEW_APP, &channel.close(1000, "")).await;

    assert_withdrawn(&env, &store, &approval_id).await;
}

#[tokio::test]
async fn a_device_approved_just_as_the_host_loses_the_relay_is_revoked() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (_channel, verification_code, approval_id, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;

    let store = approve_elsewhere(&env, &approval_id, verification_code);
    env.connection.close(Some(1006)).await;

    assert_withdrawn(&env, &store, &approval_id).await;
}

#[tokio::test]
async fn a_restarted_host_withdraws_pending_relay_devices_and_lets_approved_ones_prove_they_have_their_credentials() {
    let env = setup().await;
    let store = DeviceStore::new(&env.service.state_path);
    let redeem = |redeem: fn(&DeviceStore, &str, &str, SystemTime) -> _| {
        let issued: Result<IssuedDevice, PairingFailure> = redeem(&store, &env.service.pairing_code(false), "新的 iPhone", SystemTime::now());
        issued.unwrap()
    };
    let approve = |issued: &IssuedDevice| {
        approve_elsewhere(&env, &issued.device.device_id, issued.device.verification_code.clone().unwrap());
    };
    let pending = redeem(DeviceStore::redeem_pairing_code_for_relay);
    let approved = redeem(DeviceStore::redeem_pairing_code_for_relay);
    approve(&approved);
    let over_https = redeem(|store, code, name, now| store.redeem_pairing_code_for_approval(code, name, now, None));
    approve(&over_https);
    let mut approver = Approver::connect(&env.service).await;
    let (mut channel, verification_code, approval_id, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;
    approver.answer(&approval_id, true, Some(&verification_code)).await;
    let (_, delivered) = final_status(&env, NEW_APP, &mut channel).await;
    support::fake_relay::settle().await;

    let restarted = start_service_with_relay(env._herdr.socket.clone(), env.service.state_path.clone(), RelayRuntime::default()).await;

    let approval = |token: &str| store.approval_status(token, SystemTime::now());
    assert_eq!(approval(&pending.device_token).unwrap().approval, Approval::Denied);
    let undelivered = || -> Vec<String> { store.undelivered().unwrap().into_iter().map(|device| device.device_id).collect() };
    assert_eq!(undelivered(), [approved.device.device_id.as_str()], "憑證可能送出了,等它連線");
    let mut client = TestClient::connect_with_token(&restarted, Some(&approved.device_token)).await;
    let welcome = client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    assert!(undelivered().is_empty(), "連上過就留著");
    assert!(store.authenticate(&over_https.device_token).is_ok(), "HTTPS 的裝置自己來查結果");
    assert!(store.authenticate(delivered["device_token"].as_str().unwrap()).is_ok(), "憑證送出了");
    drop(restarted);
}

#[tokio::test]
async fn the_app_leaving_after_approval_does_not_void_the_approved_device() {
    let env = setup().await;
    let mut approver = Approver::connect(&env.service).await;
    let (mut channel, verification_code, approval_id, _) = request_pairing(&env, &mut approver, NEW_APP, 1).await;
    approver.answer(&approval_id, true, Some(&verification_code)).await;
    let (_, approved) = final_status(&env, NEW_APP, &mut channel).await;
    let token = approved["device_token"].as_str().unwrap().to_owned();
    env.connection.app_down(NEW_APP).await;
    support::fake_relay::settle().await;
    let store = purrdr_host_service::device_store::DeviceStore::new(&env.service.state_path);
    assert!(store.authenticate(&token).is_ok(), "已核准的裝置不受 app 離開影響");
}

#[tokio::test]
async fn an_oversized_pairing_request_is_answered_with_invalid_message_not_a_silent_drop() {
    let env = setup().await;
    let mut channel = open_channel(&env, NEW_APP, 1).await;
    let padding = "x".repeat(3000);
    env.connection
        .app_sends(
            NEW_APP,
            &channel.pairing_request_raw(&format!(r#"{{"v":1,"pairing_code":"{padding}","device_name":"x","device_approval":true}}"#)),
        )
        .await;
    let (_, failed) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(
        (failed["status"].clone(), failed["reason"].clone()),
        (json!("failed"), json!("invalid_message"))
    );
    // 壞格式的配對請求也是配對動作失敗(#257、#284):稽核記 pairing_failed,reason 是固定字串,不含請求內容。
    let log = env.service.audit_log();
    let reasons: Vec<Value> = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["event"] == "pairing_failed")
        .map(|event| event["reason"].clone())
        .collect();
    assert_eq!(reasons, [json!("pairing_request_invalid_message")], "{log}");
    assert!(!log.contains("xxxxxxxx"), "稽核不得含請求內容");
}

#[tokio::test]
async fn a_pairing_request_with_an_unsupported_version_is_answered_and_audited_with_a_fixed_reason() {
    let env = setup().await;
    let mut channel = open_channel(&env, NEW_APP, 1).await;
    env.connection
        .app_sends(
            NEW_APP,
            &channel.pairing_request_raw(r#"{"v":2,"pairing_code":"123456","device_name":"x","device_approval":true}"#),
        )
        .await;
    let (_, failed) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(
        (failed["status"].clone(), failed["reason"].clone()),
        (json!("failed"), json!("unsupported_version"))
    );
    let log = env.service.audit_log();
    assert!(log.contains("pairing_request_unsupported_version"), "稽核缺固定 reason:\n{log}");
    assert!(!log.contains("123456"), "稽核不得含請求內容:\n{log}");
}

#[tokio::test]
async fn relay_wrong_guesses_never_feed_the_global_wipe_of_pending_codes() {
    let now = Arc::new(AtomicU64::new(1_000_000));
    let env = setup_with(Some(now.clone())).await;
    let code = env.service.pairing_code(false);
    // 遠多於 5 次的中繼猜錯(每次都等滿限流窗口,確保都進到兌換):QR 上的碼不能被作廢。
    for index in 0..8 {
        now.fetch_add(10_000, Ordering::SeqCst);
        assert_eq!(bad_guess(&env, connection_id(index), index + 1).await["reason"], "invalid_pairing_code");
    }
    let store = purrdr_host_service::device_store::DeviceStore::new(&env.service.state_path);
    assert!(
        store.redeem_pairing_code(&code, "x", std::time::SystemTime::now()).is_ok(),
        "中繼猜錯不清掉待用配對碼"
    );
}

#[tokio::test]
async fn http_wrong_guesses_still_wipe_pending_codes_after_five() {
    let env = setup().await;
    let code = env.service.pairing_code(false);
    let store = purrdr_host_service::device_store::DeviceStore::new(&env.service.state_path);
    for _ in 0..5 {
        assert!(store.redeem_pairing_code("ZZZZ-ZZZZ", "x", std::time::SystemTime::now()).is_err());
    }
    assert!(
        store.redeem_pairing_code(&code, "x", std::time::SystemTime::now()).is_err(),
        "HTTP 路徑 5 次失敗仍清碼"
    );
}

#[tokio::test]
async fn a_correct_code_after_the_throttle_window_pairs_normally() {
    let now = Arc::new(AtomicU64::new(1_000_000));
    let env = setup_with(Some(now.clone())).await;
    let mut approver = Approver::connect(&env.service).await;
    for index in 0..4 {
        bad_guess(&env, connection_id(index), index + 1).await;
    }
    now.fetch_add(500, Ordering::SeqCst);
    request_pairing(&env, &mut approver, NEW_APP, 9).await;
}

// ---- 第一台裝置由主機終端機核准(raychiutw/purrdr.host#332、ADR-0032) ----

/// 撤銷預先配對的裝置:主機上沒有任何已核准的裝置。
fn revoke_everyone(env: &Env) {
    let store = env.service.store();
    for device in store.devices().unwrap() {
        store.revoke(&device.device_id, std::time::SystemTime::now()).unwrap();
    }
}

fn sha256_hex_of_key(key: &str) -> String {
    use sha2::{Digest, Sha256};
    let bytes: Vec<u8> = (0..key.len() / 2)
        .map(|index| u8::from_str_radix(&key[index * 2..index * 2 + 2], 16).unwrap())
        .collect();
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 主機最近一次推給房間的 app 金鑰清單:(雜湊, 用途)。
fn latest_app_keys(connection: &FakeConnection) -> Vec<(String, String)> {
    let texts = connection.texts();
    let Some(list) = texts
        .iter()
        .rev()
        .filter_map(|text| serde_json::from_str::<Value>(text).ok())
        .find(|message| message["type"] == "app_keys")
    else {
        return Vec::new();
    };
    list["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| (key["hash"].as_str().unwrap().to_owned(), key["scope"].as_str().unwrap().to_owned()))
        .collect()
}

async fn wait_for_app_keys(connection: &FakeConnection, condition: impl Fn(&[(String, String)]) -> bool) -> Vec<(String, String)> {
    let deadline = std::time::Instant::now() + HANG_LIMIT;
    loop {
        let keys = latest_app_keys(connection);
        if condition(&keys) {
            return keys;
        }
        assert!(std::time::Instant::now() < deadline, "房間清單沒有變成預期的內容:{keys:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 主機終端機上的 `purrdr pair --wait`:回畫面、配對碼與配對用 app 金鑰(從連結取出)。
fn start_terminal_pair(env: &Env) -> (crate::pair_terminal_approval::Screen, String, String) {
    let screen = crate::pair_terminal_approval::Screen::start("pair --wait --address https://studio.example-tailnet.ts.net", &env.service.state_path);
    let code = screen.pairing_code();
    let output = screen.text();
    let link = output
        .lines()
        .find_map(|line| line.strip_prefix("  Link:         "))
        .expect("有印出連結")
        .to_owned();
    let pairing_app_key = crate::support::relay_app::pairing_app_key_of_link(&link);
    (screen, code, pairing_app_key)
}

/// app 以配對用 app 金鑰進房間、送配對請求,收到待核准:回(加密通道, 驗證碼)。
async fn request_pairing_with_pairing_key(env: &Env, code: &str) -> (AppChannel, String) {
    let mut channel = open_channel_with_scope(env, NEW_APP, 1, Some("pairing")).await;
    env.connection.app_sends(NEW_APP, &channel.pairing_request(code, "新的 iPhone", true)).await;
    let (_, pending) = status(env, NEW_APP, &mut channel).await;
    assert_eq!(pending["status"], "pending", "{pending}");
    (channel, pending["verification_code"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn the_first_device_pairs_over_the_relay_and_the_host_terminal_approves_it() {
    let env = setup().await;
    revoke_everyone(&env);
    let (screen, code, pairing_app_key) = start_terminal_pair(&env);
    let keys = wait_for_app_keys(&env.connection, |keys| keys.iter().any(|(_, scope)| scope == "pairing")).await;
    assert!(
        keys.contains(&(sha256_hex_of_key(&pairing_app_key), "pairing".to_owned())),
        "房間清單帶配對用 app 金鑰的雜湊:{keys:?}"
    );

    let (mut channel, verification_code) = request_pairing_with_pairing_key(&env, &code).await;
    screen.wait_for("wants to pair");
    screen.type_line(&verification_code);

    let (_, approved) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(approved["status"], "approved", "{approved}");
    let token = approved["device_token"].as_str().expect("核准事件帶新權杖").to_owned();
    let app_key = approved["app_key"].as_str().expect("核准事件帶這台裝置的長期 app 金鑰").to_owned();
    assert_eq!(app_key.len(), 64);
    // 清單在核准事件送達之前就含新金鑰(app 收到後馬上用它重連)。
    assert!(latest_app_keys(&env.connection).contains(&(sha256_hex_of_key(&app_key), "device".to_owned())));
    let audit = env.service.audit_log();
    assert!(
        !audit.contains(&app_key) && !audit.contains(&pairing_app_key) && !audit.contains(&token),
        "稽核不含金鑰與權杖"
    );

    // 之後以種類 5 的新權杖重連,跑主機服務協定。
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
    let (result, _) = screen.close();
    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn closing_pair_while_the_device_is_pending_ends_the_pairing_and_removes_the_pairing_key() {
    let env = setup().await;
    revoke_everyone(&env);
    let (screen, code, pairing_app_key) = start_terminal_pair(&env);
    wait_for_app_keys(&env.connection, |keys| keys.iter().any(|(_, scope)| scope == "pairing")).await;
    let (mut channel, _) = request_pairing_with_pairing_key(&env, &code).await;
    screen.wait_for("wants to pair");

    let (result, _) = screen.close();

    assert!(result.is_ok(), "{result:?}");
    let (_, denied) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(denied["status"], "denied", "pair 結束:待核准作廢,app 收到 denied:{denied}");
    let keys = wait_for_app_keys(&env.connection, |keys| {
        keys.iter().all(|(hash, _)| *hash != sha256_hex_of_key(&pairing_app_key))
    })
    .await;
    assert!(keys.is_empty(), "{keys:?}");
}

#[tokio::test]
async fn revoking_a_device_removes_its_app_key_from_the_room_list() {
    let env = setup().await;
    revoke_everyone(&env);
    let (screen, code, _) = start_terminal_pair(&env);
    wait_for_app_keys(&env.connection, |keys| keys.iter().any(|(_, scope)| scope == "pairing")).await;
    let (mut channel, verification_code) = request_pairing_with_pairing_key(&env, &code).await;
    screen.wait_for("wants to pair");
    screen.type_line(&verification_code);
    let (_, approved) = final_status(&env, NEW_APP, &mut channel).await;
    let app_key_hash = sha256_hex_of_key(approved["app_key"].as_str().unwrap());
    assert!(latest_app_keys(&env.connection).iter().any(|(hash, _)| *hash == app_key_hash));

    // 另一個行程(`purrdr revoke`)撤銷:房間清單隨後更新。
    let store = env.service.store();
    let device = store
        .devices()
        .unwrap()
        .into_iter()
        .find(|device| device.approval == purrdr_host_service::device_store::Approval::Approved && device.revoked_at.is_none())
        .unwrap();
    store.revoke(&device.device_id, std::time::SystemTime::now()).unwrap();

    wait_for_app_keys(&env.connection, |keys| keys.iter().all(|(hash, _)| *hash != app_key_hash)).await;
    let _ = screen.close();
}

#[tokio::test]
async fn a_connection_with_the_pairing_key_cannot_authenticate_as_a_device() {
    let env = setup().await;
    let mut channel = open_channel_with_scope(&env, NEW_APP, 1, Some("pairing")).await;

    env.connection.app_sends(NEW_APP, &channel.auth(&env.service.device_token)).await;

    let (_, failed) = final_status(&env, NEW_APP, &mut channel).await;
    assert_eq!(
        (failed["status"].clone(), failed["reason"].clone()),
        (json!("failed"), json!("invalid_message"))
    );
}
