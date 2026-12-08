//! 中繼通道的端對端握手(raychiutw/purrdr.host#219、ADR-0027):suite 協商、ML-KEM-768 加 Noise NKpsk0。
//! 主機端是真的握手層，app 端是 `support::relay_app` 照規格獨立寫的一份;中間的「中繼服務」由測試擺弄(竄改、降級)。

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::relay::handshake::{self, SUITE_MLKEM768_NKPSK0};
use purrdr_host_service::relay::session::Accept;
use purrdr_host_service::relay::{Pairing, PairingStore, RelayControl, RelayKey};
use purrdr_host_service::service_log::ServiceLog;
use purrdr_host_service::transport::{Channel, InboundFrame, OutboundFrame};
use serde_json::Value;
use support::fake_relay::{FakeConnection, FakeRelay};
use support::relay_app::{App, AppChannel, fingerprint};
use tempfile::TempDir;
use x25519_dalek::{PublicKey, StaticSecret};

const HOST_SECRET: [u8; 32] = [0x42; 32];
const TOKEN: &str = "device-token-for-tests";

struct Env {
    connection: FakeConnection,
    tokens: Arc<Mutex<Vec<String>>>,
    host_public: [u8; 32],
    _control: RelayControl,
    _directory: TempDir,
}

async fn setup() -> Env {
    let directory = tempfile::tempdir().unwrap();
    PairingStore::new(directory.path())
        .save(&Pairing {
            key: RelayKey::parse(&"ab".repeat(32)).unwrap(),
            ticket_endpoint: "https://backend.example/v1/relay/host-ticket".to_owned(),
            relay_endpoint: "wss://relay.example".to_owned(),
        })
        .unwrap();
    let relay = FakeRelay::new();
    let tokens = Arc::new(Mutex::new(Vec::new()));
    let recorded = tokens.clone();
    let accept: Accept = Arc::new(move |mut channel: Channel, token: Option<String>| {
        recorded.lock().unwrap().push(token.unwrap_or_default());
        Box::pin(async move {
            while let Some(frame) = channel.incoming.next().await {
                if let InboundFrame::Text(text) = frame {
                    let _ = channel.outgoing.send(OutboundFrame::Text(format!("echo:{text}"))).await;
                }
            }
        })
    });
    let control = RelayControl::new(directory.path(), true);
    control.spawn(relay.backend(), handshake::handshake(HOST_SECRET), accept, ServiceLog::under(directory.path()));
    let connection = tokio::time::timeout(Duration::from_secs(10), relay.wait_for_connection(1)).await.unwrap();
    Env {
        connection,
        tokens,
        host_public: PublicKey::from(&StaticSecret::from(HOST_SECRET)).to_bytes(),
        _control: control,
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

fn error_code(bytes: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    value["error"]["code"].as_str().map(str::to_owned)
}

/// 中繼服務動的手腳。
#[derive(Default)]
struct Meddling {
    /// 轉給主機的第一則明文(app 實際送出的不變)。
    hello: Option<Box<dyn Fn(String) -> String>>,
    /// 轉給 app 的主機明文回覆。
    reply: Option<Box<dyn Fn(String) -> String>>,
}

/// app 的整個握手(含往返次數):成功回加密通道，失敗回錯誤碼(主機明文回的碼，或 app 自己解不開時的訊息)。
async fn connect(env: &Env, id: [u8; 16], app: &App, offered: &[&str], meddling: Meddling) -> Result<AppChannel, String> {
    let hello = app.hello(1, offered);
    // 真的 app 每次連線都是新的連線 id、失敗的連線由中繼服務通知離開;測試重用 id 時先讓上一次離開。
    env.connection.app_down(id).await;
    env.connection.app_up(id).await;
    let to_host = meddling.hello.as_ref().map_or_else(|| hello.clone(), |meddle| meddle(hello.clone()));
    env.connection.app_sends(id, to_host.as_bytes()).await;
    let reply = from_host(&env.connection, id).await;
    if let Some(code) = error_code(&reply) {
        return Err(code);
    }
    let reply = String::from_utf8(reply).unwrap();
    let reply = meddling.reply.as_ref().map_or_else(|| reply.clone(), |meddle| meddle(reply.clone()));
    let handshake = app.answer(offered, &reply, &fingerprint(&env_host_public(env)), None)?;
    env.connection.app_sends(id, &handshake.noise_message_1).await;
    let message_2 = from_host(&env.connection, id).await;
    if let Some(code) = error_code(&message_2) {
        return Err(code);
    }
    let (mut channel, _) = handshake.finish(&message_2)?;
    env.connection.app_sends(id, &channel.auth(TOKEN)).await;
    Ok(channel)
}

fn env_host_public(env: &Env) -> [u8; 32] {
    env.host_public
}

async fn chat(env: &Env, id: [u8; 16], channel: &mut AppChannel, text: &str) -> String {
    env.connection.app_sends(id, &channel.text(text)).await;
    let (kind, content) = channel.open(&from_host(&env.connection, id).await).unwrap();
    assert_eq!(kind, 1, "最後一段文字");
    String::from_utf8(content).unwrap()
}

fn app(seed: u8) -> App {
    App::from_seed([seed; 64])
}

const A: [u8; 16] = [0xa; 16];
const B: [u8; 16] = [0xb; 16];

#[tokio::test]
async fn negotiation_and_handshake_succeed_and_the_host_service_protocol_runs_encrypted() {
    let env = setup().await;
    let mut channel = connect(&env, A, &app(1), &[SUITE_MLKEM768_NKPSK0], Meddling::default())
        .await
        .expect("握手成功");
    assert_eq!(chat(&env, A, &mut channel, r#"{"type":"hello"}"#).await, r#"echo:{"type":"hello"}"#);
    assert_eq!(env.tokens.lock().unwrap().as_slice(), [TOKEN], "裝置權杖在加密通道裡送，主機收得到");
}

#[tokio::test]
async fn the_handshake_costs_exactly_two_round_trips_before_the_first_encrypted_message() {
    let env = setup().await;
    let app = app(2);
    env.connection.app_up(A).await;
    env.connection.app_sends(A, app.hello(1, &[SUITE_MLKEM768_NKPSK0]).as_bytes()).await; // 第 1 個 RTT 的去
    let reply = String::from_utf8(from_host(&env.connection, A).await).unwrap(); // 第 1 個 RTT 的回
    let handshake = app.answer(&[SUITE_MLKEM768_NKPSK0], &reply, &fingerprint(&env.host_public), None).unwrap();
    env.connection.app_sends(A, &handshake.noise_message_1).await; // 第 2 個 RTT 的去
    let message_2 = from_host(&env.connection, A).await; // 第 2 個 RTT 的回
    let (mut channel, _) = handshake.finish(&message_2).unwrap();
    // 主機在收到 Noise 第一則之前沒有多送任何東西，握手完成後也不會自己多送。
    env.connection.app_sends(A, &channel.auth(TOKEN)).await;
    assert_eq!(chat(&env, A, &mut channel, "hi").await, "echo:hi");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// ADR-0030:app 只有 QR 的指紋,主機公鑰由協商第 2 步帶來,格式與 QR 欄位相同(64 位小寫 hex)。
#[tokio::test]
async fn step_two_carries_the_host_public_key_as_lowercase_hex() {
    let env = setup().await;
    let app = app(20);
    env.connection.app_up(A).await;
    env.connection.app_sends(A, app.hello(1, &[SUITE_MLKEM768_NKPSK0]).as_bytes()).await;
    let reply: Value = serde_json::from_slice(&from_host(&env.connection, A).await).unwrap();
    assert_eq!(reply["host_public_key"], hex(&env.host_public));
    assert_eq!(reply["suite"], SUITE_MLKEM768_NKPSK0);
    assert!(reply["kem_ciphertext"].is_string());
}

#[tokio::test]
async fn the_app_takes_the_key_from_step_two_and_verifies_it_against_the_qr_fingerprint_before_noise_message_one() {
    let env = setup().await;
    let app = app(21);
    env.connection.app_up(A).await;
    env.connection.app_sends(A, app.hello(1, &[SUITE_MLKEM768_NKPSK0]).as_bytes()).await;
    let reply = String::from_utf8(from_host(&env.connection, A).await).unwrap();
    // app 手上只有 QR 的指紋(沒有公鑰)。
    let handshake = app.answer(&[SUITE_MLKEM768_NKPSK0], &reply, &fingerprint(&env.host_public), None).unwrap();
    env.connection.app_sends(A, &handshake.noise_message_1).await;
    let (mut channel, _) = handshake.finish(&from_host(&env.connection, A).await).unwrap();
    env.connection.app_sends(A, &channel.auth(TOKEN)).await;
    assert_eq!(chat(&env, A, &mut channel, "hi").await, "echo:hi");
}

#[tokio::test]
async fn a_fingerprint_mismatch_aborts_the_app_before_noise_message_one_so_the_host_never_sees_it() {
    let env = setup().await;
    let app = app(22);
    env.connection.app_up(A).await;
    env.connection.app_sends(A, app.hello(1, &[SUITE_MLKEM768_NKPSK0]).as_bytes()).await;
    let reply = String::from_utf8(from_host(&env.connection, A).await).unwrap();
    // QR 的指紋是別台主機的:app 中止,沒有 Noise 第一則可送。
    let other = fingerprint(&[7u8; 32]);
    let aborted = app.answer(&[SUITE_MLKEM768_NKPSK0], &reply, &other, None);
    assert_eq!(aborted.err().as_deref(), Some("host_fingerprint_mismatch"));
    // 主機沒收到任何東西(沒有 Noise 第一則)、也沒有回任何東西。
    let silent = tokio::time::timeout(Duration::from_millis(300), env.connection.app_receives()).await;
    assert!(silent.is_err());
    assert!(env.tokens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_relay_that_swaps_the_host_public_key_in_step_two_is_caught_by_the_fingerprint() {
    let env = setup().await;
    let swap: Box<dyn Fn(String) -> String> = Box::new(|reply| {
        let mut value: Value = serde_json::from_str(&reply).unwrap();
        value["host_public_key"] = Value::from(hex(&PublicKey::from(&StaticSecret::from([9u8; 32])).to_bytes()));
        value.to_string()
    });
    let result = connect(
        &env,
        A,
        &app(23),
        &[SUITE_MLKEM768_NKPSK0],
        Meddling {
            reply: Some(swap),
            ..Meddling::default()
        },
    )
    .await;
    assert_eq!(result.err().as_deref(), Some("host_fingerprint_mismatch"));
    assert!(env.tokens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_step_two_without_a_host_public_key_cannot_start_the_handshake() {
    let env = setup().await;
    let strip: Box<dyn Fn(String) -> String> = Box::new(|reply| {
        let mut value: Value = serde_json::from_str(&reply).unwrap();
        value.as_object_mut().unwrap().remove("host_public_key");
        value.to_string()
    });
    let result = connect(
        &env,
        A,
        &app(24),
        &[SUITE_MLKEM768_NKPSK0],
        Meddling {
            reply: Some(strip),
            ..Meddling::default()
        },
    )
    .await;
    assert_eq!(result.err().as_deref(), Some("no host_public_key"));
}

#[tokio::test]
async fn an_unknown_version_gets_an_explicit_error_and_no_session() {
    let env = setup().await;
    let app = app(3);
    env.connection.app_up(A).await;
    env.connection.app_sends(A, app.hello(2, &[SUITE_MLKEM768_NKPSK0]).as_bytes()).await;
    assert_eq!(error_code(&from_host(&env.connection, A).await).as_deref(), Some("relay_unsupported_version"));
    assert!(env.tokens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn no_common_suite_is_an_error_not_a_fallback() {
    let env = setup().await;
    for suites in [vec!["x25519-chachapoly-sha256-v1"], vec![], vec!["nothing-we-know"]] {
        let result = connect(&env, A, &app(4), &suites, Meddling::default()).await;
        assert_eq!(result.err().as_deref(), Some("relay_unsupported_suite"), "{suites:?}");
    }
    assert!(env.tokens.lock().unwrap().is_empty(), "沒有任何一條退回成可用的連線");
}

#[tokio::test]
async fn the_error_names_the_supported_suites_so_the_app_can_tell_the_user_to_update() {
    let env = setup().await;
    env.connection.app_up(A).await;
    env.connection.app_sends(A, app(4).hello(1, &["old"]).as_bytes()).await;
    let reply: Value = serde_json::from_slice(&from_host(&env.connection, A).await).unwrap();
    assert_eq!(reply["error"]["supported"], serde_json::json!([SUITE_MLKEM768_NKPSK0]));
}

#[tokio::test]
async fn a_downgrade_by_stripping_the_pq_suite_is_refused() {
    let env = setup().await;
    // app 同時列了後量子與較弱的 suite;中繼服務把後量子那個刪掉再轉給主機。
    let strip_pq: Box<dyn Fn(String) -> String> = Box::new(|hello| hello.replace(SUITE_MLKEM768_NKPSK0, "removed-by-relay"));
    let result = connect(
        &env,
        A,
        &app(5),
        &[SUITE_MLKEM768_NKPSK0, "x25519-chachapoly-sha256-v1"],
        Meddling {
            hello: Some(strip_pq),
            ..Meddling::default()
        },
    )
    .await;
    assert_eq!(result.err().as_deref(), Some("relay_unsupported_suite"));
    assert!(env.tokens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tampering_with_the_suites_list_is_caught_by_the_prologue() {
    let env = setup().await;
    // 加一個 suite、改順序、刪掉不相干的 suite:主機仍會選到後量子 suite，只有 prologue 能發現列表被動過。
    for tamper in [
        |hello: String| hello.replace(r#""suites":["#, r#""suites":["added-by-relay","#),
        |hello: String| hello.replace(r#"]"#, r#","added-by-relay"]"#),
        |hello: String| hello.replace(r#""added-by-app","#, ""),
        // 個數不變的改動(換名字、對調順序):只綁個數的 prologue 抓不到，要綁每個 suite 的內容與順序。
        |hello: String| hello.replace("added-by-app", "added-by-apq"),
        |hello: String| {
            let mut value: Value = serde_json::from_str(&hello).unwrap();
            value["suites"].as_array_mut().unwrap().reverse();
            value.to_string()
        },
    ] {
        let result = connect(
            &env,
            A,
            &app(6),
            &["added-by-app", SUITE_MLKEM768_NKPSK0],
            Meddling {
                hello: Some(Box::new(tamper)),
                ..Meddling::default()
            },
        )
        .await;
        assert_eq!(result.err().as_deref(), Some("relay_handshake_failed"));
    }
    assert!(env.tokens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tampering_with_the_kem_fields_makes_the_handshake_fail_with_the_generic_code() {
    let env = setup().await;
    let flip_ciphertext: Box<dyn Fn(String) -> String> = Box::new(|reply| {
        let mut value: Value = serde_json::from_str(&reply).unwrap();
        let mut bytes = base64_decode(value["kem_ciphertext"].as_str().unwrap());
        bytes[10] ^= 1;
        value["kem_ciphertext"] = Value::from(base64_encode(&bytes));
        value.to_string()
    });
    // 密文被改:ML-KEM 隱式拒絕(app 解封裝不報錯)，兩邊 PSK 與 prologue 都不同，由 Noise 層失敗。
    let result = connect(
        &env,
        A,
        &app(7),
        &[SUITE_MLKEM768_NKPSK0],
        Meddling {
            reply: Some(flip_ciphertext),
            ..Meddling::default()
        },
    )
    .await;
    assert_eq!(result.err().as_deref(), Some("relay_handshake_failed"));

    // 公鑰被換成另一把(合法的)公鑰:主機封裝給別把金鑰，app 解不出同一個 secret。
    let other = app(8);
    let swap_public_key: Box<dyn Fn(String) -> String> = Box::new(move |hello| {
        let mut value: Value = serde_json::from_str(&hello).unwrap();
        value["kem_public_key"] = Value::from(base64_encode(&other.kem_public_key));
        value.to_string()
    });
    let result = connect(
        &env,
        A,
        &app(9),
        &[SUITE_MLKEM768_NKPSK0],
        Meddling {
            hello: Some(swap_public_key),
            ..Meddling::default()
        },
    )
    .await;
    assert_eq!(result.err().as_deref(), Some("relay_handshake_failed"));
    assert!(env.tokens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_invalid_kem_public_key_is_an_invalid_hello() {
    let env = setup().await;
    for hello in [
        r#"{"v":1,"suites":["mlkem768-nkpsk0-x25519-chachapoly-sha256-v1"],"kem_public_key":"AAAA"}"#.to_owned(),
        r#"{"v":1,"suites":["mlkem768-nkpsk0-x25519-chachapoly-sha256-v1"]}"#.to_owned(),
        "not json".to_owned(),
    ] {
        env.connection.app_up(B).await;
        env.connection.app_sends(B, hello.as_bytes()).await;
        assert_eq!(
            error_code(&from_host(&env.connection, B).await).as_deref(),
            Some("relay_invalid_hello"),
            "{hello}"
        );
        env.connection.app_down(B).await;
    }
}

#[tokio::test]
async fn a_host_key_other_than_the_pinned_one_cannot_complete_the_handshake() {
    let env = setup().await;
    let app = app(10);
    env.connection.app_up(A).await;
    env.connection.app_sends(A, app.hello(1, &[SUITE_MLKEM768_NKPSK0]).as_bytes()).await;
    let reply = String::from_utf8(from_host(&env.connection, A).await).unwrap();
    // app 釘的是別台主機的公鑰(中繼服務想冒充或轉給別台)。
    let handshake = app.answer_with_key(&[SUITE_MLKEM768_NKPSK0], &reply, &[7u8; 32], None).unwrap();
    env.connection.app_sends(A, &handshake.noise_message_1).await;
    assert_eq!(error_code(&from_host(&env.connection, A).await).as_deref(), Some("relay_handshake_failed"));
}

#[tokio::test]
async fn app_connections_handshake_independently_and_one_failure_does_not_touch_another() {
    let env = setup().await;
    let broken: Box<dyn Fn(String) -> String> = Box::new(|hello| hello.replace(r#""suites":["#, r#""suites":["added-by-relay","#));
    let failed = connect(
        &env,
        A,
        &app(11),
        &[SUITE_MLKEM768_NKPSK0],
        Meddling {
            hello: Some(broken),
            ..Meddling::default()
        },
    )
    .await;
    assert_eq!(failed.err().as_deref(), Some("relay_handshake_failed"));

    env.connection.app_down(A).await; // 失敗的連線由中繼服務通知離開，空出名額
    // 同時有第二條、第三條:各自完成，互不影響。
    let mut second = connect(&env, B, &app(12), &[SUITE_MLKEM768_NKPSK0], Meddling::default()).await.unwrap();
    let third_id = [0xc; 16];
    let mut third = connect(&env, third_id, &app(13), &[SUITE_MLKEM768_NKPSK0], Meddling::default()).await.unwrap();
    assert_eq!(chat(&env, B, &mut second, "from second").await, "echo:from second");
    assert_eq!(chat(&env, third_id, &mut third, "from third").await, "echo:from third");
    // 第一條重新來過也行(新的 app 連線)。
    let mut again = connect(&env, [0xd; 16], &app(11), &[SUITE_MLKEM768_NKPSK0], Meddling::default()).await.unwrap();
    assert_eq!(chat(&env, [0xd; 16], &mut again, "retry").await, "echo:retry");
}

#[tokio::test]
async fn every_connection_derives_its_own_keys_even_for_the_same_app_key() {
    let env = setup().await;
    let same_app = app(14);
    let mut first = connect(&env, A, &same_app, &[SUITE_MLKEM768_NKPSK0], Meddling::default()).await.unwrap();
    let mut second = connect(&env, B, &same_app, &[SUITE_MLKEM768_NKPSK0], Meddling::default()).await.unwrap();
    assert_eq!(chat(&env, A, &mut first, "fine").await, "echo:fine");
    // 一條連線的密文放到另一條連線上,解不開:那條連線直接結束,不會有任何回應。
    let stolen = first.text("replayed");
    env.connection.app_sends(B, &stolen).await;
    env.connection.app_sends(B, &second.text("hello")).await;
    let silent = tokio::time::timeout(Duration::from_millis(300), env.connection.app_receives()).await;
    assert!(silent.is_err(), "密文放錯連線後，主機不該回應");
}

#[tokio::test]
async fn long_messages_are_split_into_noise_sized_pieces_and_reassembled() {
    let env = setup().await;
    let mut channel = connect(&env, A, &app(15), &[SUITE_MLKEM768_NKPSK0], Meddling::default()).await.unwrap();
    let long = "好".repeat(100_000); // 約 300 KB,超過單一 Noise 訊息的 65535 bytes
    for part in channel.text_in_parts(&long, 60_000) {
        env.connection.app_sends(A, &part).await;
    }
    let mut received = Vec::new();
    loop {
        let (kind, content) = channel.open(&from_host(&env.connection, A).await).unwrap();
        received.extend_from_slice(&content);
        if kind == 1 {
            break;
        }
    }
    assert_eq!(String::from_utf8(received).unwrap(), format!("echo:{long}"));
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn base64_decode(text: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(text).unwrap()
}

#[test]
fn the_prologue_binds_every_field_without_ambiguity() {
    let offered = |list: &[&str]| list.iter().map(|suite| (*suite).to_owned()).collect::<Vec<_>>();
    let base = handshake::prologue(1, &offered(&["a", "b"]), "a", b"pk", b"ct");
    for (name, changed) in [
        ("version", handshake::prologue(2, &offered(&["a", "b"]), "a", b"pk", b"ct")),
        ("suites 內容", handshake::prologue(1, &offered(&["a", "c"]), "a", b"pk", b"ct")),
        ("suites 順序", handshake::prologue(1, &offered(&["b", "a"]), "a", b"pk", b"ct")),
        ("suites 多一個", handshake::prologue(1, &offered(&["a", "b", "b"]), "a", b"pk", b"ct")),
        ("選定 suite", handshake::prologue(1, &offered(&["a", "b"]), "b", b"pk", b"ct")),
        ("kem 公鑰", handshake::prologue(1, &offered(&["a", "b"]), "a", b"pK", b"ct")),
        ("kem 密文", handshake::prologue(1, &offered(&["a", "b"]), "a", b"pk", b"cT")),
        ("欄位邊界", handshake::prologue(1, &offered(&["a", "b"]), "a", b"pkc", b"t")),
        ("suites 邊界", handshake::prologue(1, &offered(&["ab"]), "a", b"pk", b"ct")),
    ] {
        assert_ne!(base, changed, "prologue 沒綁定 {name}");
    }
    // 與測試用 app 的獨立實作逐位元組相同。
    assert_eq!(base, support::relay_app::prologue(1, &offered(&["a", "b"]), "a", b"pk", b"ct"));
}
