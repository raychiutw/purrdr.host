//! 驗證碼由雙方各自算出(ADR-0043):新裝置承諾亂數、主機回亂數、新裝置揭露,之後才進入待核准。
//! 主機是行程內真的主機服務;新裝置這一側是 `support::relay_app` 照規格獨立寫的一份,正常路徑另以真的 client 走一次。

use crate::support;

use std::time::SystemTime;

use purrdr_host_service::connection_transport::ConnectionTransport;
use purrdr_host_service::device_store::{Approval, DeviceStore, NewPairingCode};
use purrdr_relay_client::Stage;
use purrdr_relay_client::test_support::{Connector, Dial, TrafficCounter, Wire};
use serde_json::{Value, json};
use support::relay_app::{App, AppChannel, SUITE, lowercase_hex, nonce_from_hex, pairing_app_key_of_link, pairing_code, pairing_commitment};

use crate::pair_terminal_approval::Screen;
use crate::relay_client::{Env, from_host, next, waiting, within};
use crate::relay_pairing_flow::Approver;

pub const DEVICE_NONCE: [u8; 32] = [0x99; 32];

pub fn link_parameter<'a>(link: &'a str, name: &str) -> &'a str {
    let query = link.split_once('?').unwrap().1;
    query.split('&').find_map(|item| item.strip_prefix(name)?.strip_prefix('=')).unwrap()
}

/// 以連結連到主機、完成握手的新裝置;要送什麼由測試決定。
pub struct NewDevice {
    wire: Wire,
    channel: AppChannel,
    handshake_hash: Vec<u8>,
    pairing_code: String,
    name: &'static str,
}

impl NewDevice {
    pub async fn connect(env: &Env, link: &str, name: &'static str) -> Self {
        let dial = Dial {
            relay_url: "https://relay.example".to_owned(),
            room: support::relay_app::hex_of_base64url(link_parameter(link, "rk")),
            app_key: pairing_app_key_of_link(link),
            traffic: TrafficCounter::default(),
        };
        let mut wire = Connector::connect(&env.relay, dial).await.expect("連結還有效");
        let app = App::from_seed([5; 64]);
        wire.outgoing.send(app.hello(1, &[SUITE]).into_bytes()).await.unwrap();
        let reply = String::from_utf8(from_host(&mut wire).await).unwrap();
        let fingerprint = support::relay_app::hex_of_base64url(link_parameter(link, "hf"));
        let handshake = app.answer(&[SUITE], &reply, &fingerprint, None).unwrap();
        wire.outgoing.send(handshake.noise_message_1.clone()).await.unwrap();
        let (channel, handshake_hash) = handshake.finish(&from_host(&mut wire).await).unwrap();
        NewDevice {
            wire,
            channel,
            handshake_hash,
            pairing_code: link_parameter(link, "code").to_owned(),
            name,
        }
    }

    pub async fn send(&mut self, kind: u8, content: &str) {
        let message = self.channel.raw(kind, content);
        self.wire.outgoing.send(message).await.unwrap();
    }

    pub async fn status(&mut self) -> Value {
        self.channel.open_pairing_status(&from_host(&mut self.wire).await).unwrap().1
    }

    /// 送配對請求並回第一則狀態;`commitment` 是 `None` 時就是舊版裝置。
    pub async fn request(&mut self, commitment: Option<&str>) -> Value {
        let mut request = json!({"v": 1, "pairing_code": self.pairing_code, "device_name": self.name, "device_approval": true});
        if let Some(commitment) = commitment {
            request["commitment"] = json!(commitment);
        }
        self.send(11, &request.to_string()).await;
        self.status().await
    }

    /// 送出承諾,回(待核准的狀態, 揭露之後的驗證碼)。
    pub async fn commit(&mut self) -> (Value, String) {
        let commitment = pairing_commitment(&self.handshake_hash, &DEVICE_NONCE);
        let pending = self.request(Some(&commitment)).await;
        assert_eq!(pending["status"], "pending", "{pending}");
        if let Some(code) = pending["verification_code"].as_str() {
            let code = code.to_owned();
            return (pending, code);
        }
        let host_nonce = nonce_from_hex(pending["host_nonce"].as_str().unwrap());
        (pending, pairing_code(&self.handshake_hash, &DEVICE_NONCE, &host_nonce))
    }

    pub async fn reveal(&mut self) {
        self.send(13, &reveal_of(&DEVICE_NONCE)).await;
    }
}

fn reveal_of(nonce: &[u8; 32]) -> String {
    json!({"v": 1, "device_nonce": lowercase_hex(nonce)}).to_string()
}

fn approval_of(env: &Env, name: &str) -> Approval {
    let devices = env.service.store().devices().unwrap();
    devices.iter().find(|device| device.name == name).expect("裝置在清單上").approval
}

fn audited(env: &Env, name: &str, value: &str) -> usize {
    let log = env.service.audit_log();
    let events = log.lines().map(|line| serde_json::from_str::<Value>(line).unwrap());
    events.filter(|event| event[name] == value).count()
}

#[tokio::test]
async fn the_code_both_sides_compute_gets_the_device_approved_and_never_crosses_the_wire() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut device = NewDevice::connect(&env, &env.link().await, "Laptop").await;

    let (pending, code) = device.commit().await;
    assert_eq!(pending.get("verification_code"), None, "{pending}");
    device.reveal().await;
    let approval_id = approver.opened().await;
    assert_eq!(pending["approval_id"], approval_id);
    let answered = approver.answer(&approval_id, true, Some(&code)).await;

    assert_eq!(answered["outcome"], "approved", "{answered}");
    let approved = device.status().await;
    assert_eq!(approved["status"], "approved", "{approved}");
    assert!(approved["device_token"].is_string() && approved["app_key"].is_string());
    let paired = env.service.store().authenticate(approved["device_token"].as_str().unwrap()).unwrap();
    assert_eq!(paired.authorized_transport, Some(ConnectionTransport::Relay));
    let log = env.service.audit_log();
    for secret in [&code, &lowercase_hex(&DEVICE_NONCE), pending["host_nonce"].as_str().unwrap()] {
        assert!(!log.contains(secret), "{log}");
    }
}

#[tokio::test]
async fn the_host_terminal_approves_the_first_device_with_the_code_the_client_shows() {
    let env = Env::start().await;
    let store = env.service.store();
    for device in store.devices().unwrap() {
        store.revoke(&device.device_id, SystemTime::now()).unwrap();
    }
    let screen = Screen::start("pair --wait --address https://studio.example-tailnet.ts.net", &env.service.state_path);
    screen.pairing_code();
    let text = screen.text();
    let link = text.lines().find_map(|line| line.strip_prefix("  Link:         ")).unwrap().to_owned();
    within(env.connection.wait_until_app_key_is_listed(&pairing_app_key_of_link(&link), true)).await;

    let mut pairing = env.pair(&link);
    let code = waiting(&mut pairing).await;
    screen.wait_for("wants to pair");
    screen.type_line(&code);

    assert!(matches!(next(&mut pairing).await, Ok(Stage::Approved(_))));
    assert!(screen.close().0.is_ok());
}

#[tokio::test]
async fn nobody_is_asked_and_nothing_can_be_approved_before_the_device_reveals_its_nonce() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut device = NewDevice::connect(&env, &env.link().await, "Laptop").await;
    let (pending, code) = device.commit().await;
    let approval_id = pending["approval_id"].as_str().unwrap().to_owned();

    assert_eq!(env.service.store().pending_approvals(SystemTime::now()).unwrap(), []);
    let answer = json!({"type": "device_approval.answer", "request_id": "a", "approval_id": approval_id, "approve": true, "verification_code": code});
    let refused = approver.ask(answer).await;
    assert_eq!(refused["message"], "this approval is closed or unknown", "先收到別的就是提早通知了:{refused}");

    device.reveal().await;
    assert_eq!(approver.opened().await, approval_id);
    let answered = approver.answer(&approval_id, true, Some(&code)).await;
    assert_eq!(answered["outcome"], "approved", "{answered}");
}

#[test]
fn the_host_terminal_does_not_ask_before_the_device_reveals_its_nonce() {
    let directory = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(directory.path());
    let now = SystemTime::now();
    store.touch_terminal_session("screen", now).unwrap();
    let options = NewPairingCode {
        terminal_session: Some("screen".to_owned()),
        ..NewPairingCode::default()
    };
    let code = store.create_pairing_code_with(&options, now).unwrap().code;
    let device = store.redeem_pairing_code_awaiting_reveal(&code, "Laptop", now).unwrap().device;

    assert_eq!(device.verification_code, None);
    assert_eq!(store.terminal_pending("screen", now).unwrap(), []);
    let recorded = store.record_verification_code(&device.device_id, "042815".to_owned(), now).unwrap().unwrap();
    assert_eq!(store.terminal_pending("screen", now).unwrap(), [recorded]);
    let again = store.record_verification_code(&device.device_id, "111111".to_owned(), now).unwrap();
    assert_eq!(again, None, "驗證碼只能定一次");
}

#[tokio::test]
async fn anything_but_the_committed_nonce_voids_the_request_and_is_audited() {
    let request = json!({"v": 1, "pairing_code": "K7QM-2XPA", "device_name": "x", "device_approval": true}).to_string();
    let other_nonce = reveal_of(&[0x98; 32]);
    let uppercase = json!({"v": 1, "device_nonce": "AB".repeat(32)}).to_string();
    let short = json!({"v": 1, "device_nonce": "ab"}).to_string();
    let next_version = json!({"v": 2, "device_nonce": lowercase_hex(&DEVICE_NONCE)}).to_string();
    let oversized = format!("{}{}", reveal_of(&DEVICE_NONCE), " ".repeat(4096));
    let cases = [
        (13, other_nonce.as_str(), "pairing_reveal_mismatch"),
        (13, &uppercase, "pairing_reveal_invalid_message"),
        (13, &short, "pairing_reveal_invalid_message"),
        (13, &next_version, "pairing_reveal_invalid_message"),
        (13, &oversized, "pairing_reveal_invalid_message"),
        (13, r#"{"v":1}"#, "pairing_reveal_invalid_message"),
        (11, &request, "pairing_reveal_invalid_message"),
        (1, "{}", "pairing_reveal_invalid_message"),
    ];
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    for (index, (kind, content, reason)) in cases.into_iter().enumerate() {
        let audited_before = audited(&env, "reason", reason);
        let mut device = NewDevice::connect(&env, &env.link().await, "Laptop").await;
        let (pending, code) = device.commit().await;
        device.send(kind, content).await;

        let failed = device.status().await;
        assert_eq!(
            (&failed["status"], &failed["reason"]),
            (&json!("failed"), &json!("invalid_message")),
            "第 {index} 個"
        );
        let answer =
            json!({"type": "device_approval.answer", "request_id": "a", "approval_id": pending["approval_id"], "approve": true, "verification_code": code});
        assert_eq!(approver.ask(answer).await["message"], "this approval is closed or unknown", "第 {index} 個");
        assert_eq!(audited(&env, "reason", reason), audited_before + 1, "第 {index} 個");
        assert_eq!(audited(&env, "result", "cancelled"), index + 1, "第 {index} 個");
        let devices = env.service.store().devices().unwrap();
        assert!(
            devices
                .iter()
                .filter(|device| device.name == "Laptop")
                .all(|device| device.approval == Approval::Denied)
        );
    }
}

#[tokio::test]
async fn a_second_reveal_voids_the_request() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut device = NewDevice::connect(&env, &env.link().await, "Laptop").await;
    device.commit().await;
    device.reveal().await;
    let approval_id = approver.opened().await;
    device.reveal().await;

    assert_eq!(device.status().await["reason"], "invalid_message");
    assert_eq!(approver.closed().await, approval_id);
    assert_eq!(approval_of(&env, "Laptop"), Approval::Denied);
}

#[tokio::test]
async fn a_reveal_nobody_asked_for_is_refused() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;

    let mut first_message = NewDevice::connect(&env, &env.link().await, "Laptop").await;
    first_message.reveal().await;
    assert_eq!(first_message.status().await["reason"], "invalid_message");
    assert_eq!(audited(&env, "reason", "pairing_request_invalid_message"), 1);

    let mut old_device = NewDevice::connect(&env, &env.link().await, "Old phone").await;
    old_device.request(None).await;
    let approval_id = approver.opened().await;
    old_device.reveal().await;
    assert_eq!(old_device.status().await["reason"], "invalid_message");
    assert_eq!(approver.closed().await, approval_id);
    assert_eq!(approval_of(&env, "Old phone"), Approval::Denied);
}

#[tokio::test]
async fn a_damaged_commitment_is_refused_instead_of_being_treated_as_an_old_device() {
    let env = Env::start().await;
    let _approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    for commitment in ["", "ab", &"AB".repeat(32), &"zz".repeat(32)] {
        let refused = NewDevice::connect(&env, &link, "Laptop").await.request(Some(commitment)).await;
        assert_eq!(
            (&refused["status"], &refused["reason"]),
            (&json!("failed"), &json!("invalid_message")),
            "{commitment}"
        );
    }
    let pending = NewDevice::connect(&env, &link, "Laptop").await.commit().await.0;
    assert_eq!(pending["status"], "pending", "配對碼沒有被消耗");
}

/// 等揭露的裝置被收回:撤銷、記一次作廢,而且核准的人從頭到尾沒聽說過它。
async fn assert_withdrawn_unannounced(env: &Env, approver: &mut Approver, pending: &Value, code: &str) {
    within(async {
        while audited(env, "result", "cancelled") == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_eq!(approval_of(env, "Laptop"), Approval::Denied);
    assert_eq!(audited(env, "result", "cancelled"), 1);
    assert_eq!(audited(env, "by", "undelivered"), 0, "沒有核准過");
    let answer =
        json!({"type": "device_approval.answer", "request_id": "a", "approval_id": pending["approval_id"], "approve": true, "verification_code": code});
    let refused = approver.ask(answer).await;
    assert_eq!(refused["message"], "this approval is closed or unknown", "先收到別的就是通知了:{refused}");
    let stored = std::fs::read_to_string(env.service.state_path.join("devices.json")).unwrap();
    for left in [pending["host_nonce"].as_str().unwrap(), "commitment", "verification_code"] {
        assert!(!stored.contains(left), "{left} 留在裝置檔:{stored}");
    }
}

#[tokio::test]
async fn a_device_that_leaves_before_revealing_is_withdrawn() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut device = NewDevice::connect(&env, &env.link().await, "Laptop").await;
    let (pending, code) = device.commit().await;
    drop(device);
    assert_withdrawn_unannounced(&env, &mut approver, &pending, &code).await;
}

#[tokio::test]
async fn a_device_waiting_to_reveal_is_withdrawn_when_the_host_loses_the_relay() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut device = NewDevice::connect(&env, &env.link().await, "Laptop").await;
    let (pending, code) = device.commit().await;
    env.connection.close(Some(1006)).await;
    assert_withdrawn_unannounced(&env, &mut approver, &pending, &code).await;
}

#[tokio::test]
async fn a_restarted_host_withdraws_a_device_that_was_waiting_to_reveal() {
    let env = Env::start().await;
    let store = env.service.store();
    let link = env.link().await;
    let issued = store
        .redeem_pairing_code_awaiting_reveal(link_parameter(&link, "code"), "Laptop", SystemTime::now())
        .unwrap();
    let env = env.restart_host().await;
    assert_eq!(approval_of(&env, "Laptop"), Approval::Denied);
    assert_eq!(audited(&env, "result", "cancelled"), 1);
    let late = store
        .record_verification_code(&issued.device.device_id, "042815".to_owned(), SystemTime::now())
        .unwrap();
    assert_eq!(late, None);
}

#[tokio::test]
async fn a_device_revoked_before_revealing_cannot_come_back() {
    let env = Env::start().await;
    let mut device = NewDevice::connect(&env, &env.link().await, "Laptop").await;
    let (pending, _) = device.commit().await;
    env.service.store().revoke(pending["approval_id"].as_str().unwrap(), SystemTime::now()).unwrap();
    device.reveal().await;
    assert_eq!(device.status().await["status"], "denied");
    assert_eq!(approval_of(&env, "Laptop"), Approval::Denied);
}
