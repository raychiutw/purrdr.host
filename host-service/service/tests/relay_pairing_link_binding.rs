//! 驗證碼綁定連線(ADR-0043):一條連線上算出的碼,只能核准同一條連線上的裝置。
//! 使用者這一側是真的 client,主機是行程內真的主機服務;另一台主機與另一台裝置照規格另寫,不呼叫任何一端的實作。

use crate::support;

use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ml_kem::ml_kem_768::EncapsulationKey;
use purrdr_host_service::device_store::Approval;
use purrdr_relay_client::test_support::{BoxFuture, Connector, Dial, DialError, Incoming, Wire};
use purrdr_relay_client::{Client, Pairing};
use serde_json::{Value, json};
use snow::{Builder, TransportState};
use support::relay_app::{NOISE_NAME, SUITE, fingerprint, lowercase_hex, nonce_from_hex, prologue};
use tokio::sync::mpsc;
use x25519_dalek::{PublicKey, StaticSecret};

use crate::relay_client::{Env, next, waiting, within};
use crate::relay_pairing_code_exchange::{DEVICE_NONCE, NewDevice, link_parameter};
use crate::relay_pairing_flow::Approver;

const OTHER_HOST_SECRET: [u8; 32] = [0x66; 32];
pub const OTHER_DEVICE: &str = "Laptop";

struct OnlyConnection(Mutex<Option<Wire>>);

impl Connector for OnlyConnection {
    fn connect(&self, _: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
        let wire = self.0.lock().unwrap().take().ok_or(DialError::Network);
        Box::pin(async move { wire })
    }
}

/// 不是發碼的那一台主機。
pub struct OtherHost {
    to_client: mpsc::Sender<Incoming>,
    from_client: mpsc::Receiver<Vec<u8>>,
    transport: TransportState,
    pub request: Value,
}

impl OtherHost {
    /// 使用者的 client 連到這台主機;回配對與已經收到配對請求的主機。
    pub async fn connected(link: &str) -> (Pairing, OtherHost) {
        let public = PublicKey::from(&StaticSecret::from(OTHER_HOST_SECRET)).to_bytes();
        let theirs = link_parameter(link, "hf");
        let replaced = link.replace(theirs, &URL_SAFE_NO_PAD.encode(nonce_from_hex(&fingerprint(&public))));
        assert_ne!(replaced, link);

        let (to_client, incoming) = mpsc::channel(64);
        let (outgoing, mut from_client) = mpsc::channel::<Vec<u8>>(64);
        let client = Client::with_connector(Arc::new(OnlyConnection(Mutex::new(Some(Wire { incoming, outgoing })))));
        let pairing = client.pair_over_relay(&replaced, "Laptop").unwrap();

        to_client.send(Incoming::Text(r#"{"type":"peer","state":"up"}"#.to_owned())).await.unwrap();
        let hello: Value = serde_json::from_slice(&within(from_client.recv()).await.unwrap()).unwrap();
        let offered: Vec<String> = serde_json::from_value(hello["suites"].clone()).unwrap();
        let kem_public = STANDARD.decode(hello["kem_public_key"].as_str().unwrap()).unwrap();
        let key = EncapsulationKey::new(&kem_public.as_slice().try_into().unwrap()).unwrap();
        let (ciphertext, shared) = key.encapsulate_deterministic(&[7; 32].into());
        let reply = json!({"v": 1, "suite": SUITE, "kem_ciphertext": STANDARD.encode(ciphertext), "host_public_key": lowercase_hex(&public)});
        to_client.send(Incoming::Binary(reply.to_string().into_bytes())).await.unwrap();
        let psk: [u8; 32] = shared.as_slice().try_into().unwrap();
        let bound = prologue(1, &offered, SUITE, &kem_public, &ciphertext);
        let mut handshake = Builder::new(NOISE_NAME.parse().unwrap())
            .local_private_key(&OTHER_HOST_SECRET)
            .unwrap()
            .psk(0, &psk)
            .unwrap()
            .prologue(&bound)
            .unwrap()
            .build_responder()
            .unwrap();
        let mut buffer = [0; 256];
        handshake.read_message(&within(from_client.recv()).await.unwrap(), &mut buffer).unwrap();
        let length = handshake.write_message(&[], &mut buffer).unwrap();
        to_client.send(Incoming::Binary(buffer[..length].to_vec())).await.unwrap();
        let mut host = OtherHost {
            to_client,
            from_client,
            transport: handshake.into_transport_mode().unwrap(),
            request: Value::Null,
        };
        host.request = host.receive(11).await;
        (pairing, host)
    }

    pub async fn receive(&mut self, kind: u8) -> Value {
        let ciphertext = within(self.from_client.recv()).await.unwrap();
        let mut plaintext = vec![0; ciphertext.len()];
        let length = self.transport.read_message(&ciphertext, &mut plaintext).unwrap();
        assert_eq!(plaintext[0], kind);
        serde_json::from_slice(&plaintext[1..length]).unwrap()
    }

    /// 送出待核准的狀態,另外帶上 `extra` 的欄位。
    pub async fn send_pending(&mut self, extra: Value) {
        let mut status = json!({"v": 1, "status": "pending", "expires_at": "2030-01-01T00:00:00Z"});
        status.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let plaintext = [&[12], status.to_string().as_bytes()].concat();
        let mut ciphertext = vec![0; plaintext.len() + 16];
        self.transport.write_message(&plaintext, &mut ciphertext).unwrap();
        self.to_client.send(Incoming::Binary(ciphertext)).await.unwrap();
    }
}

pub fn assert_other_device_is_not_approved(env: &Env) {
    let devices = env.service.store().devices().unwrap();
    let other_device = devices.iter().find(|device| device.name == OTHER_DEVICE).expect("另一台裝置送過請求");
    assert_ne!(other_device.approval, Approval::Approved, "只能核准同一條連線上的裝置");
}

/// 使用者把自己畫面上的碼輸入已核准的裝置。
pub async fn user_types(env: &Env, approver: &mut Approver, shown: &str) {
    let approval_id = approver.opened().await;
    let answered = approver.answer(&approval_id, true, Some(shown)).await;
    assert_other_device_is_not_approved(env);
    assert_eq!(answered["message"], "the verification code does not match", "{answered}");
}

#[tokio::test]
async fn a_code_from_another_connection_does_not_approve_the_device() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let mut other_device = NewDevice::connect(&env, &link, OTHER_DEVICE).await;
    let (_, code) = other_device.commit().await;
    other_device.reveal().await;

    let (mut pairing, mut other_host) = OtherHost::connected(&link).await;
    other_host
        .send_pending(json!({"verification_code": code, "host_nonce": lowercase_hex(&DEVICE_NONCE)}))
        .await;

    let shown = waiting(&mut pairing).await;
    user_types(&env, &mut approver, &shown).await;
}

#[tokio::test]
async fn a_commitment_made_on_another_connection_is_refused() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let mut other_device = NewDevice::connect(&env, &link, OTHER_DEVICE).await;
    let (mut pairing, mut other_host) = OtherHost::connected(&link).await;

    let commitment = other_host.request["commitment"].as_str().expect("client 帶承諾").to_owned();
    let pending = other_device.request(Some(&commitment)).await;
    other_host.send_pending(json!({"host_nonce": pending["host_nonce"]})).await;
    let reveal = other_host.receive(13).await;
    other_device.send(13, &reveal.to_string()).await;

    let refused = other_device.status().await;
    assert_eq!(
        (&refused["status"], &refused["reason"]),
        (&json!("failed"), &json!("invalid_message")),
        "{refused}"
    );
    let shown = waiting(&mut pairing).await;
    let approval_id = pending["approval_id"].as_str().unwrap();
    let answered = approver.answer(approval_id, true, Some(&shown)).await;
    assert_eq!(answered["message"], "this approval is closed or unknown", "{answered}");
    assert_other_device_is_not_approved(&env);
}

#[tokio::test]
async fn no_code_is_shown_without_a_host_nonce() {
    let env = Env::start().await;
    let _approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let mut other_device = NewDevice::connect(&env, &link, OTHER_DEVICE).await;
    let (_, code) = other_device.commit().await;
    other_device.reveal().await;

    let (mut pairing, mut other_host) = OtherHost::connected(&link).await;
    other_host.send_pending(json!({"verification_code": code})).await;

    let _connecting = next(&mut pairing).await.unwrap();
    let error = next(&mut pairing).await.expect_err("只顯示自己算的碼");
    assert!(error.to_string().contains("purrdr update"), "{error}");
    assert!(within(pairing.next()).await.is_none());
    assert_other_device_is_not_approved(&env);
}

#[tokio::test]
async fn the_code_a_client_computes_only_approves_that_client() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let mut other_device = NewDevice::connect(&env, &link, OTHER_DEVICE).await;
    let code = other_device.request(None).await["verification_code"]
        .as_str()
        .expect("舊版裝置照舊拿到碼")
        .to_owned();

    let (mut pairing, mut other_host) = OtherHost::connected(&link).await;
    other_host
        .send_pending(json!({"verification_code": code, "host_nonce": lowercase_hex(&DEVICE_NONCE)}))
        .await;

    let shown = waiting(&mut pairing).await;
    user_types(&env, &mut approver, &shown).await;
}
