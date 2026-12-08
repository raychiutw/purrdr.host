//! 中繼握手的測試向量(raychiutw/purrdr.host#219、ADR-0027):固定所有亂數，產生的每個位元組都寫進
//! `fixtures/relay-handshake/vectors.json`，iOS 端用同一份檔案對拍。這個測試重算一次並與檔案逐欄比對;
//! 規格或實作改了就會轉紅。重新產生:`PURRDR_REGENERATE_VECTORS=1 cargo test -p purrdr-host-service --test main relay_vectors::`。

use crate::support;

use std::path::PathBuf;

use purrdr_host_service::relay::frame::Frame;
use purrdr_host_service::relay::handshake::{self, Randomness, SUITE_MLKEM768_NKPSK0};
use serde_json::{Value, json};
use support::relay_app::{App, fingerprint};
use x25519_dalek::{PublicKey, StaticSecret};

const HOST_SECRET: [u8; 32] = [0x42; 32];
const APP_KEM_SEED: u8 = 0x07;
const KEM_MESSAGE: [u8; 32] = [0x11; 32];
const HOST_EPHEMERAL: [u8; 32] = [0x22; 32];
const APP_EPHEMERAL: [u8; 32] = [0x33; 32];
const TOKEN: &str = "device-token-for-vectors";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn randomness() -> Randomness {
    Randomness {
        kem_message: KEM_MESSAGE,
        noise_ephemeral: Some(HOST_EPHEMERAL),
    }
}

fn app() -> App {
    let mut seed = [0u8; 64];
    for (index, byte) in seed.iter_mut().enumerate() {
        *byte = APP_KEM_SEED.wrapping_add(index as u8);
    }
    App::from_seed(seed)
}

fn host_public() -> [u8; 32] {
    PublicKey::from(&StaticSecret::from(HOST_SECRET)).to_bytes()
}

/// 一次完整握手加兩則加密訊息。`offered` 是 app 送出的列表,`tamper` 是中繼服務對 hello 做的手腳。
fn run(offered: &[&str], tamper: impl Fn(String) -> String) -> Value {
    run_pinned(offered, &fingerprint(&host_public()), tamper)
}

/// 同 `run`,但 app 手上的 QR 指紋(`qr_host_fingerprint`)可以不是這台主機的:app 在送出 Noise 第一則之前中止。
fn run_pinned(offered: &[&str], qr_host_fingerprint: &str, tamper: impl Fn(String) -> String) -> Value {
    let app = app();
    let hello = app.hello(1, offered);
    let received_hello = tamper(hello.clone());
    let (pending, reply) = handshake::accept_hello(received_hello.as_bytes(), &host_public(), &randomness()).expect("協商成功");
    let reply = String::from_utf8(reply).unwrap();
    let app_handshake = match app.answer(offered, &reply, qr_host_fingerprint, Some(APP_EPHEMERAL)) {
        Ok(app_handshake) => app_handshake,
        Err(reason) => {
            return json!({
                "offered_suites": offered,
                "qr_host_fingerprint": qr_host_fingerprint,
                "hello_seen_by_host": received_hello,
                "hello_sent_by_app": hello,
                "host_reply": reply,
                "app_abort_reason": reason,
                "outcome": "app_aborted_before_noise_message_1",
            });
        }
    };
    let message_1 = app_handshake.noise_message_1.clone();
    let prologue = app_handshake.prologue.clone();
    let shared_secret = app_handshake.shared_secret;
    let responded = pending.respond(&HOST_SECRET, &message_1);
    let Ok((message_2, mut host_channel)) = responded else {
        return json!({
            "offered_suites": offered,
            "hello_seen_by_host": received_hello,
            "hello_sent_by_app": hello,
            "host_reply": reply,
            "app_prologue": hex(&prologue),
            "noise_message_1": hex(&message_1),
            "outcome": "handshake_failed",
        });
    };
    let (mut app_channel, handshake_hash) = app_handshake.finish(&message_2).expect("app 完成握手");
    let auth = app_channel.auth(TOKEN);
    let from_host = host_channel.seal(&Frame::Text("{\"type\":\"hello\"}".to_owned())).unwrap().remove(0);
    json!({
        "offered_suites": offered,
        "hello_seen_by_host": received_hello,
        "hello_sent_by_app": hello,
        "host_reply": reply,
        "kem_shared_secret": hex(&shared_secret),
        "prologue": hex(&prologue),
        "noise_message_1": hex(&message_1),
        "noise_message_2": hex(&message_2),
        "handshake_hash": hex(&handshake_hash),
        "app_first_encrypted_auth_frame": hex(&auth),
        "host_first_encrypted_text_frame": hex(&from_host),
        "outcome": "established",
    })
}

fn vectors() -> Value {
    let app = app();
    json!({
        "description": "Purrdr 中繼端對端握手測試向量(ADR-0027)。所有亂數固定;重新產生方式見 README.md。",
        "format_version": 1,
        "suite": SUITE_MLKEM768_NKPSK0,
        "noise_protocol": "Noise_NKpsk0_25519_ChaChaPoly_SHA256",
        "inputs": {
            "host_static_secret": hex(&HOST_SECRET),
            "host_static_public": hex(&host_public()),
            "host_fingerprint": fingerprint(&host_public()),
            "app_kem_seed_d_z": hex(&{ let mut seed = [0u8; 64]; for (i, b) in seed.iter_mut().enumerate() { *b = APP_KEM_SEED.wrapping_add(i as u8); } seed }),
            "app_kem_public_key": hex(&app.kem_public_key),
            "host_kem_message_m": hex(&KEM_MESSAGE),
            "host_noise_ephemeral_secret": hex(&HOST_EPHEMERAL),
            "app_noise_ephemeral_secret": hex(&APP_EPHEMERAL),
            "device_token": TOKEN,
        },
        "cases": {
            "success": run(&[SUITE_MLKEM768_NKPSK0], |hello| hello),
            "success_with_extra_suites": run(&["unknown-suite-a", SUITE_MLKEM768_NKPSK0, "unknown-suite-b"], |hello| hello),
            // 中繼服務在主機看到的 suites 前面插一個:主機仍選得到後量子 suite，但 prologue 不同，Noise 必須失敗。
            "relay_added_a_suite": run(&[SUITE_MLKEM768_NKPSK0], |hello| hello.replace(r#""suites":["#, r#""suites":["added-by-relay","#)),
            // QR 的指紋不是這台主機的(換了主機、或中繼服務在第 2 步換掉 host_public_key):app 驗不過就中止,不送 Noise 第一則。
            "fingerprint_mismatch": run_pinned(&[SUITE_MLKEM768_NKPSK0], &fingerprint(&[7u8; 32]), |hello| hello),
            "relay_reordered_suites": run(&["a", SUITE_MLKEM768_NKPSK0], |hello| hello.replace(r#""a","#, "").replace(r#"]"#, r#","a"]"#)),
        },
    })
}

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/relay-handshake/vectors.json")
}

#[test]
fn the_vectors_file_matches_what_the_implementation_produces() {
    let computed = vectors();
    if std::env::var_os("PURRDR_REGENERATE_VECTORS").is_some() {
        std::fs::write(path(), serde_json::to_string_pretty(&computed).unwrap() + "\n").unwrap();
    }
    let stored: Value = serde_json::from_slice(&std::fs::read(path()).expect("向量檔不存在:用 PURRDR_REGENERATE_VECTORS=1 產生")).unwrap();
    assert_eq!(computed, stored, "向量檔與實作不一致");
}

#[test]
fn the_vectors_mean_what_they_claim() {
    let computed = vectors();
    let cases = &computed["cases"];
    assert_eq!(cases["success"]["outcome"], "established");
    assert_eq!(cases["success_with_extra_suites"]["outcome"], "established");
    // 第 2 步帶主機公鑰,其 SHA-256 就是 QR 的指紋;指紋不符的案例 app 不送 Noise 第一則。
    let reply: Value = serde_json::from_str(cases["success"]["host_reply"].as_str().unwrap()).unwrap();
    assert_eq!(reply["host_public_key"], computed["inputs"]["host_static_public"]);
    assert_eq!(fingerprint(&host_public()), computed["inputs"]["host_fingerprint"].as_str().unwrap());
    assert_eq!(cases["fingerprint_mismatch"]["outcome"], "app_aborted_before_noise_message_1");
    assert_eq!(cases["fingerprint_mismatch"]["app_abort_reason"], "host_fingerprint_mismatch");
    assert!(cases["fingerprint_mismatch"].get("noise_message_1").is_none());
    // 兩份 hello 不同(中繼動過手腳)卻都選到同一個 suite:擋下它們的只有 prologue。
    for name in ["relay_added_a_suite", "relay_reordered_suites"] {
        assert_ne!(cases[name]["hello_seen_by_host"], cases[name]["hello_sent_by_app"], "{name}");
        assert_eq!(cases[name]["outcome"], "handshake_failed", "{name}");
    }
}
