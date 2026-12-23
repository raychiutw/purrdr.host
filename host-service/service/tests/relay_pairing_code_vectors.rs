//! 驗證碼推導的共用向量(ADR-0043),寫進 `fixtures/relay-pairing-code/vectors.json`,iOS 端用同一份檔案對拍。
//! 預期值是手寫在這裡的,以 Python 的 `hashlib`／`hmac` 照規格另外算出,不是從實作算出來的。
//! 重新產生:`PURRDR_REGENERATE_VECTORS=1 cargo test -p purrdr-host-service --test main relay_pairing_code_vectors::`。

use crate::support;

use std::path::PathBuf;

use purrdr_host_service::relay::pairing_code::{Commitment, Nonce, verification_code};
use purrdr_host_service::relay::pairing_wire::{
    DecodeError, PairingRequest, PairingReveal, PairingStatus, decode_request, decode_reveal, decode_status, encode_request, encode_reveal, encode_status,
};
use serde_json::{Value, json};
use support::relay_app::{lowercase_hex, nonce_from_hex, pairing_code, pairing_commitment};

const HANDSHAKE_HASH: &str = "404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f";
const OTHER_HANDSHAKE_HASH: &str = "414142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f";
const DEVICE_NONCE: &str = "808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f";
const HOST_NONCE: &str = "c0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedf";
const COMMITMENT: &str = "9637674e13d629a2ba644bd9be7e99fcea91dae267e529873a39e954641764a2";

struct Case {
    name: &'static str,
    handshake_hash: &'static str,
    host_nonce: &'static str,
    commitment: &'static str,
    hmac_sha256: &'static str,
    verification_code: &'static str,
}

const CASES: [Case; 3] = [
    Case {
        name: "fixed_inputs",
        handshake_hash: HANDSHAKE_HASH,
        host_nonce: HOST_NONCE,
        commitment: COMMITMENT,
        hmac_sha256: "2ca84aa87011b3ea4599f82563f5213b3944ca00772c811dd57cf5d26e0f1543",
        verification_code: "388906",
    },
    Case {
        name: "another_handshake",
        handshake_hash: OTHER_HANDSHAKE_HASH,
        host_nonce: HOST_NONCE,
        commitment: "d0c274eb82d3d72fd0bb8a080ef83fff9a457eb12d896fd15e7131171ecfc4a6",
        hmac_sha256: "1e60d8136cf0fd605fc9dd43270d5f87323a019c4c2cee3c348cb9a9e1cd44eb",
        verification_code: "772128",
    },
    Case {
        name: "leading_zeros",
        handshake_hash: HANDSHAKE_HASH,
        host_nonce: "000000000000000000000000000000000000000000000000000000000000005f",
        commitment: COMMITMENT,
        hmac_sha256: "34ae2110905b597f2da8006f56fe1c98d24e858d368c9957d7733c5c68962711",
        verification_code: "005951",
    },
];

fn nonce(hex: &str) -> Nonce {
    Nonce::from_bytes(nonce_from_hex(hex))
}

fn derivations() -> Value {
    CASES
        .iter()
        .map(|case| {
            json!({
                "name": case.name,
                "handshake_hash": case.handshake_hash,
                "device_nonce": DEVICE_NONCE,
                "host_nonce": case.host_nonce,
                "commitment": case.commitment,
                "hmac_sha256": case.hmac_sha256,
                "verification_code": case.verification_code,
            })
        })
        .collect()
}

fn request() -> PairingRequest {
    PairingRequest {
        pairing_code: "K7QM-2XPA".to_owned(),
        device_name: "Ray 的 iPhone".to_owned(),
        device_approval: true,
        commitment: Some(Commitment::new(&nonce_from_hex(HANDSHAKE_HASH), &nonce(DEVICE_NONCE))),
    }
}

fn awaiting_reveal() -> PairingStatus {
    PairingStatus::AwaitingReveal {
        host_nonce: nonce(HOST_NONCE),
        expires_at: "2026-12-07T10:10:00Z".to_owned(),
        approval_id: Some("9f2c41d07ab3e655".to_owned()),
    }
}

fn message(kind: u8, json: &str) -> Vec<u8> {
    [&[kind], json.as_bytes()].concat()
}

fn request_json() -> String {
    format!(r#"{{"v":1,"pairing_code":"K7QM-2XPA","device_name":"Ray 的 iPhone","device_approval":true,"commitment":"{COMMITMENT}"}}"#)
}

fn status_json() -> String {
    format!(r#"{{"v":1,"status":"pending","host_nonce":"{HOST_NONCE}","expires_at":"2026-12-07T10:10:00Z","approval_id":"9f2c41d07ab3e655"}}"#)
}

fn reveal_json() -> String {
    format!(r#"{{"v":1,"device_nonce":"{DEVICE_NONCE}"}}"#)
}

fn malformed() -> Vec<(&'static str, u8, String, DecodeError)> {
    vec![
        ("reveal_without_a_nonce", 13, r#"{"v":1}"#.to_owned(), DecodeError::Malformed),
        (
            "reveal_with_a_short_nonce",
            13,
            r#"{"v":1,"device_nonce":"80"}"#.to_owned(),
            DecodeError::Malformed,
        ),
        (
            "reveal_with_uppercase_hex",
            13,
            format!(r#"{{"v":1,"device_nonce":"{}"}}"#, "AB".repeat(32)),
            DecodeError::Malformed,
        ),
        (
            "reveal_with_an_unknown_version",
            13,
            format!(r#"{{"v":2,"device_nonce":"{DEVICE_NONCE}"}}"#),
            DecodeError::UnsupportedVersion,
        ),
        (
            "request_with_a_damaged_commitment",
            11,
            r#"{"v":1,"pairing_code":"K7QM-2XPA","device_name":"x","device_approval":true,"commitment":"96"}"#.to_owned(),
            DecodeError::Malformed,
        ),
        (
            "request_with_a_null_commitment",
            11,
            r#"{"v":1,"pairing_code":"K7QM-2XPA","device_name":"x","device_approval":true,"commitment":null}"#.to_owned(),
            DecodeError::Malformed,
        ),
        (
            "status_with_a_damaged_host_nonce",
            12,
            r#"{"v":1,"status":"pending","verification_code":"123456","host_nonce":"c0","expires_at":"2026-12-07T10:10:00Z"}"#.to_owned(),
            DecodeError::Malformed,
        ),
    ]
}

fn vectors() -> Value {
    let valid = |name: &str, kind: u8, json: String| json!({"name": name, "kind": kind, "json": json, "plaintext": lowercase_hex(&message(kind, &json))});
    let malformed: Vec<Value> = malformed()
        .into_iter()
        .map(|(name, kind, json, error)| {
            let result = match error {
                DecodeError::UnsupportedVersion => "unsupported_version",
                _ => "malformed",
            };
            json!({"name": name, "kind": kind, "json": json, "plaintext": lowercase_hex(&message(kind, &json)), "result": result})
        })
        .collect();
    json!({
        "description": "純中繼配對的驗證碼推導(ADR-0042):承諾、驗證碼與三則訊息的明文位元組(Noise 加密之前)。說明見 README.md。",
        "derivations": derivations(),
        "messages": [
            valid("request_with_commitment", 11, request_json()),
            valid("pending_with_host_nonce", 12, status_json()),
            valid("reveal", 13, reveal_json()),
        ],
        "malformed": malformed,
    })
}

#[test]
fn the_vectors_file_holds_the_expected_values() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/relay-pairing-code/vectors.json");
    if std::env::var_os("PURRDR_REGENERATE_VECTORS").is_some() {
        std::fs::write(&path, serde_json::to_string_pretty(&vectors()).unwrap() + "\n").unwrap();
    }
    let stored: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(vectors(), stored);
}

#[test]
fn both_implementations_derive_the_expected_commitment_and_code() {
    for case in &CASES {
        let handshake_hash = nonce_from_hex(case.handshake_hash);
        let commitment = Commitment::new(&handshake_hash, &nonce(DEVICE_NONCE));
        assert_eq!(serde_json::to_value(&commitment).unwrap(), case.commitment, "{}", case.name);
        assert!(commitment.matches(&handshake_hash, &nonce(DEVICE_NONCE)));
        assert!(!commitment.matches(&handshake_hash, &nonce(HOST_NONCE)));
        assert!(!commitment.matches(&[0; 32], &nonce(DEVICE_NONCE)));
        assert_eq!(
            verification_code(&handshake_hash, &nonce(DEVICE_NONCE), &nonce(case.host_nonce)),
            case.verification_code,
            "{}",
            case.name
        );
        let (device_nonce, host_nonce) = (nonce_from_hex(DEVICE_NONCE), nonce_from_hex(case.host_nonce));
        assert_eq!(pairing_commitment(&handshake_hash, &device_nonce), case.commitment, "{}", case.name);
        assert_eq!(
            pairing_code(&handshake_hash, &device_nonce, &host_nonce),
            case.verification_code,
            "{}",
            case.name
        );
    }
}

#[test]
fn the_messages_are_encoded_and_decoded_byte_for_byte() {
    let request_bytes = message(11, &request_json());
    assert_eq!(encode_request(&request()), request_bytes);
    assert_eq!(decode_request(&request_bytes), Ok(request()));
    let status_bytes = message(12, &status_json());
    assert_eq!(encode_status(&awaiting_reveal()), status_bytes);
    assert_eq!(decode_status(&status_bytes), Ok(awaiting_reveal()));
    let reveal = PairingReveal {
        device_nonce: nonce(DEVICE_NONCE),
    };
    let reveal_bytes = message(13, &reveal_json());
    assert_eq!(encode_reveal(&reveal), reveal_bytes);
    assert_eq!(decode_reveal(&reveal_bytes), Ok(reveal));
}

#[test]
fn damaged_messages_are_refused() {
    for (name, kind, json, expected) in malformed() {
        let bytes = message(kind, &json);
        let error = match kind {
            11 => decode_request(&bytes).err(),
            12 => decode_status(&bytes).err(),
            _ => decode_reveal(&bytes).err(),
        };
        assert_eq!(error, Some(expected), "{name}");
    }
}
