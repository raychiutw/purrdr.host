//! 純中繼配對的共用向量(raychiutw/purrdr.host#255、ADR-0030),寫進 `fixtures/relay-pairing/vectors.json`,iOS 端用同一份檔案對拍。
//! 內容:QR／連結格式、加密訊息種類 11(配對請求)與 12(配對狀態)的明文位元組(Noise 加密之前)、配對碼猜測的限流時序。
//! 案例的預期值是手寫在這個檔案裡的(規格,不是從實作算出來的):測試同時驗證實作符合預期、且向量檔與這裡一致。
//! 重新產生:`PURRDR_REGENERATE_VECTORS=1 cargo test -p purrdr-host-service --test main relay_pairing_vectors::`。

use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use purrdr_host_service::relay::pairing_wire::{
    DecodeError, FailureReason, PairingRequest, PairingStatus, PairingThrottle, decode_request, decode_status, encode_request, encode_status, host_fingerprint,
    invitation_suffix, pair_link, pair_link_with_tls,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// 範例主機 Noise 公鑰:RFC 7748 第 6.1 節 Alice 的公鑰。
const NOISE_PUBLIC_KEY: &str = "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a";
/// 範例中繼配對金鑰(64 位小寫 hex);雜湊是那 32 bytes 的 SHA-256,由測試算出並與向量檔比對。
const RELAY_KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const ADDRESS: &str = "https://studio.example-tailnet.ts.net";
const ADDRESS_ENCODED: &str = "https%3A%2F%2Fstudio.example-tailnet.ts.net";
const CODE: &str = "K7QM-2XPA";
/// 範例中繼服務網址與配對用 app 金鑰(64 位小寫 hex)。
const RELAY_URL: &str = "https://purrdr-relay.example.workers.dev";
const RELAY_URL_ENCODED: &str = "https%3A%2F%2Fpurrdr-relay.example.workers.dev";
const PAIRING_APP_KEY: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";
/// 範例主機 TLS 公鑰(SPKI)的 SHA-256:`tf` 參數是這 32 bytes 的 base64url(無填充,43 字元)。
const TLS_SPKI_SHA256: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
const TLS_ADDRESS: &str = "https://203.0.113.5:47821";
const APP_KEY: &str = "c0c1c2c3c4c5c6c7c8c9cacbcccdcecf303132333435363738393a3b3c3d3e3f";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap())
        .collect()
}

fn noise_public_key() -> [u8; 32] {
    unhex(NOISE_PUBLIC_KEY).try_into().unwrap()
}

fn relay_key_hash() -> String {
    hex(&Sha256::digest(unhex(RELAY_KEY)))
}

fn qr_cases() -> Value {
    let fingerprint = host_fingerprint(&noise_public_key());
    let key_hash = relay_key_hash();
    let base = format!("purrdr://pair?address={ADDRESS_ENCODED}&code={CODE}");
    let with_relay = format!("{base}{}", invitation_suffix(&key_hash, &fingerprint, RELAY_URL, PAIRING_APP_KEY));
    // 手寫的預期:指紋是 32 bytes 公鑰的 SHA-256;新欄位接在既有欄位後面。
    assert_eq!(fingerprint, hex(&Sha256::digest(noise_public_key())));
    assert_eq!(
        with_relay,
        format!("{base}&relay_key_hash={key_hash}&host_fingerprint={fingerprint}&relay_url={RELAY_URL_ENCODED}&pairing_app_key={PAIRING_APP_KEY}")
    );
    // 精簡格式(QR 變小):rk／hf／ak 是 32 bytes 的 base64url(無填充),ru 省略 https://,address 的 `:` `/` 不編碼。
    let compact = pair_link("purrdr", ADDRESS, CODE, Some((&key_hash, &fingerprint, RELAY_URL, PAIRING_APP_KEY)));
    assert_eq!(
        compact,
        format!(
            "purrdr://pair?address={ADDRESS}&code={CODE}&rk={}&hf={}&ru=purrdr-relay.example.workers.dev&ak={}",
            URL_SAFE_NO_PAD.encode(unhex(&key_hash)),
            URL_SAFE_NO_PAD.encode(unhex(&fingerprint)),
            URL_SAFE_NO_PAD.encode(unhex(PAIRING_APP_KEY))
        )
    );
    assert_eq!(pair_link("purrdr", ADDRESS, CODE, None), base, "沒有中繼:與加欄位之前逐字相同");
    assert_eq!(
        pair_link(
            "purrdr",
            ADDRESS,
            CODE,
            Some((&key_hash, &fingerprint, "http://insecure.example", PAIRING_APP_KEY))
        ),
        format!(
            "{base}{}",
            invitation_suffix(&key_hash, &fingerprint, "http://insecure.example", PAIRING_APP_KEY)
        ),
        "中繼網址不是 https:退回舊格式"
    );
    assert_eq!(invitation_suffix("", "", "", ""), "", "沒有中繼就不加任何欄位");
    assert_eq!(invitation_suffix(&key_hash, &fingerprint, RELAY_URL, ""), "", "四個欄位一起出現或一起省略");
    // TLS 指紋(ADR-0036):接在所有欄位最後,只在對外 TLS 監聽(自簽憑證)時帶;沒有就與加欄位之前逐字相同。
    let tls_fingerprint = URL_SAFE_NO_PAD.encode(unhex(TLS_SPKI_SHA256));
    let tls = pair_link_with_tls("purrdr", TLS_ADDRESS, CODE, None, Some(&tls_fingerprint));
    assert_eq!(
        tls,
        format!("purrdr://pair?address=https%3A%2F%2F203.0.113.5%3A47821&code={CODE}&tf={tls_fingerprint}")
    );
    let tls_relay = pair_link_with_tls(
        "purrdr",
        ADDRESS,
        CODE,
        Some((&key_hash, &fingerprint, RELAY_URL, PAIRING_APP_KEY)),
        Some(&tls_fingerprint),
    );
    assert_eq!(tls_relay, format!("{compact}&tf={tls_fingerprint}"));
    assert_eq!(pair_link_with_tls("purrdr", ADDRESS, CODE, None, None), base, "沒有指紋:與加欄位之前逐字相同");
    assert_eq!(
        pair_link_with_tls("purrdr", ADDRESS, CODE, None, Some("not-a-fingerprint")),
        base,
        "指紋不是 43 字元的 base64url:不帶"
    );
    json!({
        "parameters": {
            "relay_key_hash": "選填:中繼配對金鑰(64 位小寫 hex = 32 bytes)的 SHA-256,小寫 hex,64 字元;與 relay.status 的 key_hash 同一個值",
            "host_fingerprint": "選填:主機 Noise 靜態公鑰(32 bytes 原始位元組)的 SHA-256,小寫 hex,64 字元",
            "relay_url": "選填:中繼服務網址(https://<網域>[:<埠>],百分比編碼);主機連線與 app 連線都用它",
            "pairing_app_key": "選填:配對用 app 金鑰(64 位小寫 hex = 32 bytes),app 以它進房間只能送配對請求(種類 11)、收配對狀態(種類 12),跟配對碼一起 5 分鐘作廢;relay_key_hash 同時是房間 id",
            "compact": "精簡格式(links.relay_enabled_compact,QR 較小,主機 0.26.0-beta.83 起送這個):rk=relay_key_hash、hf=host_fingerprint、ak=pairing_app_key 各是 32 bytes 的 base64url(無填充,43 字元,尾端位元必須是 0),ru=relay_url 省略 https://;address 的 : 與 / 不百分比編碼。app 兩種格式都收",
            "tf": "選填:主機 TLS 公鑰(SubjectPublicKeyInfo DER)的 SHA-256,32 bytes 的 base64url(無填充,43 字元);對外 TLS 監聽(自簽憑證,ADR-0036)時帶,app 以它釘選 TLS 公鑰、不經系統 CA;沒有就用系統 CA。位於其他欄位最後,與中繼欄位各自獨立(可單獨出現、可和精簡格式並存)",
            "rule": "四個欄位一起出現或一起省略;主機啟用中繼才帶;位於既有的 address、code 之後;只增不改"
        },
        "inputs": {
            "address": ADDRESS,
            "code": CODE,
            "relay_key": RELAY_KEY,
            "relay_key_hash": key_hash,
            "host_noise_public_key": NOISE_PUBLIC_KEY,
            "host_fingerprint": fingerprint,
            "relay_url": RELAY_URL,
            "pairing_app_key": PAIRING_APP_KEY,
            "tls_spki_sha256": TLS_SPKI_SHA256,
            "tls_address": TLS_ADDRESS,
        },
        "links": {
            "relay_disabled": base,
            "relay_enabled": with_relay,
            "relay_enabled_compact": compact,
            "tls": tls,
            "tls_relay_compact": tls_relay,
        },
    })
}

fn request_case(name: &str, request: &PairingRequest, json_text: &str) -> Value {
    let plaintext = encode_request(request);
    let mut expected = vec![11u8];
    expected.extend_from_slice(json_text.as_bytes());
    assert_eq!(plaintext, expected, "{name}");
    assert_eq!(&decode_request(&plaintext).unwrap(), request, "{name}");
    json!({ "name": name, "plaintext": hex(&plaintext), "json": json_text })
}

fn status_case(name: &str, status: &PairingStatus, json_text: &str) -> Value {
    let plaintext = encode_status(status);
    let mut expected = vec![12u8];
    expected.extend_from_slice(json_text.as_bytes());
    assert_eq!(plaintext, expected, "{name}");
    assert_eq!(&decode_status(&plaintext).unwrap(), status, "{name}");
    json!({ "name": name, "plaintext": hex(&plaintext), "json": json_text })
}

fn failed(reason: FailureReason, retry_after_ms: Option<u64>) -> PairingStatus {
    PairingStatus::Failed { reason, retry_after_ms }
}

fn with(kind: u8, text: &str) -> Vec<u8> {
    let mut bytes = vec![kind];
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

fn error_name(error: DecodeError) -> &'static str {
    match error {
        DecodeError::WrongKind => "wrong_kind",
        DecodeError::UnsupportedVersion => "unsupported_version",
        DecodeError::Malformed => "malformed",
    }
}

fn malformed_case(name: &str, decodes_as: &str, bytes: Vec<u8>, expect: &str) -> Value {
    let result = match decodes_as {
        "pairing_request" => decode_request(&bytes).map(|_| ()),
        _ => decode_status(&bytes).map(|_| ()),
    };
    assert_eq!(error_name(result.unwrap_err()), expect, "{name}");
    json!({ "name": name, "plaintext": hex(&bytes), "decodes_as": decodes_as, "result": expect })
}

fn messages() -> Value {
    let request = PairingRequest {
        pairing_code: CODE.to_owned(),
        device_name: "Ray 的 iPhone".to_owned(),
        device_approval: true,
        commitment: None,
    };
    let requests = json!([
        request_case(
            "request_with_device_approval",
            &request,
            r#"{"v":1,"pairing_code":"K7QM-2XPA","device_name":"Ray 的 iPhone","device_approval":true}"#,
        ),
        request_case(
            "request_without_device_approval",
            &PairingRequest {
                device_approval: false,
                ..request.clone()
            },
            r#"{"v":1,"pairing_code":"K7QM-2XPA","device_name":"Ray 的 iPhone","device_approval":false}"#,
        ),
    ]);
    let pending = PairingStatus::Pending {
        verification_code: "123456".to_owned(),
        expires_at: "2026-12-07T10:10:00Z".to_owned(),
        approval_id: None,
    };
    let statuses = json!([
        status_case(
            "pending",
            &pending,
            r#"{"v":1,"status":"pending","verification_code":"123456","expires_at":"2026-12-07T10:10:00Z"}"#
        ),
        status_case(
            "pending_with_approval_id",
            &PairingStatus::Pending {
                verification_code: "123456".to_owned(),
                expires_at: "2026-12-07T10:10:00Z".to_owned(),
                approval_id: Some("9f2c41d07ab3e655".to_owned()),
            },
            r#"{"v":1,"status":"pending","verification_code":"123456","expires_at":"2026-12-07T10:10:00Z","approval_id":"9f2c41d07ab3e655"}"#
        ),
        status_case("approved", &PairingStatus::Approved, r#"{"v":1,"status":"approved"}"#),
        status_case(
            "approved_with_device_token",
            &PairingStatus::ApprovedWithToken {
                device_token: "purrdr_dt_0123456789abcdef".to_owned(),
                app_key: None,
            },
            r#"{"v":1,"status":"approved","device_token":"purrdr_dt_0123456789abcdef"}"#,
        ),
        status_case(
            "approved_with_device_token_and_app_key",
            &PairingStatus::ApprovedWithToken {
                device_token: "purrdr_dt_0123456789abcdef".to_owned(),
                app_key: Some(APP_KEY.to_owned()),
            },
            &format!(r#"{{"v":1,"status":"approved","device_token":"purrdr_dt_0123456789abcdef","app_key":"{APP_KEY}"}}"#),
        ),
        status_case("denied", &PairingStatus::Denied, r#"{"v":1,"status":"denied"}"#),
        status_case("expired", &PairingStatus::Expired, r#"{"v":1,"status":"expired"}"#),
        status_case(
            "failed_invalid_pairing_code",
            &failed(FailureReason::InvalidPairingCode, None),
            r#"{"v":1,"status":"failed","reason":"invalid_pairing_code"}"#,
        ),
        status_case(
            "failed_rate_limited",
            &failed(FailureReason::RateLimited, Some(500)),
            r#"{"v":1,"status":"failed","reason":"rate_limited","retry_after_ms":500}"#,
        ),
        status_case(
            "failed_no_approved_device",
            &failed(FailureReason::NoApprovedDevice, None),
            r#"{"v":1,"status":"failed","reason":"no_approved_device"}"#,
        ),
        status_case(
            "failed_no_approver_available",
            &failed(FailureReason::NoApproverAvailable, None),
            r#"{"v":1,"status":"failed","reason":"no_approver_available"}"#,
        ),
        status_case(
            "failed_unsupported_version",
            &failed(FailureReason::UnsupportedVersion, None),
            r#"{"v":1,"status":"failed","reason":"unsupported_version"}"#,
        ),
        status_case(
            "failed_invalid_message",
            &failed(FailureReason::InvalidMessage, None),
            r#"{"v":1,"status":"failed","reason":"invalid_message"}"#,
        ),
        status_case(
            "failed_pairing_unavailable",
            &failed(FailureReason::PairingUnavailable, None),
            r#"{"v":1,"status":"failed","reason":"pairing_unavailable"}"#,
        ),
    ]);
    let valid_request = r#"{"v":2,"pairing_code":"K7QM-2XPA","device_name":"x","device_approval":true}"#;
    let malformed = json!([
        malformed_case("request_in_a_status_frame", "pairing_request", with(12, r#"{"v":1}"#), "wrong_kind"),
        malformed_case(
            "request_with_an_unknown_version",
            "pairing_request",
            with(11, valid_request),
            "unsupported_version"
        ),
        malformed_case(
            "request_without_a_pairing_code",
            "pairing_request",
            with(11, r#"{"v":1,"device_name":"x","device_approval":true}"#),
            "malformed"
        ),
        malformed_case("request_that_is_not_json", "pairing_request", with(11, "not json"), "malformed"),
        malformed_case("request_with_no_bytes", "pairing_request", vec![], "malformed"),
        malformed_case(
            "status_in_a_request_frame",
            "pairing_status",
            with(11, r#"{"v":1,"status":"approved"}"#),
            "wrong_kind"
        ),
        malformed_case(
            "status_with_an_unknown_version",
            "pairing_status",
            with(12, r#"{"v":2,"status":"approved"}"#),
            "unsupported_version"
        ),
        malformed_case(
            "status_with_an_unknown_status",
            "pairing_status",
            with(12, r#"{"v":1,"status":"maybe"}"#),
            "malformed"
        ),
        malformed_case(
            "status_with_an_unknown_failure_reason",
            "pairing_status",
            with(12, r#"{"v":1,"status":"failed","reason":"gremlins"}"#),
            "malformed"
        ),
    ]);
    // 額外欄位要被忽略(只增不改)。
    let extra = decode_status(&with(12, r#"{"v":1,"status":"approved","future_field":1}"#)).unwrap();
    assert_eq!(extra, PairingStatus::Approved);

    json!({
        "shape": "明文 = [種類 1 byte][UTF-8 JSON];JSON 一律帶 \"v\":1;解碼時忽略不認得的額外欄位,不認得的版本回 unsupported_version",
        "pairing_request": requests,
        "pairing_status": statuses,
        "malformed": malformed,
    })
}

/// 一個限流案例:每步是 `(動作, 時間 ms, 預期等待 ms)`,動作 `fail` 是在該時間點失敗一次,`check` 是問此刻還要等幾毫秒。
fn throttle_case(name: &str, steps: &[(&str, u64, u64)]) -> Value {
    let mut throttle = PairingThrottle::default();
    let mut rendered = Vec::new();
    for &(action, at_ms, expected_wait_ms) in steps {
        if action == "fail" {
            throttle.record_failure(at_ms);
            rendered.push(json!({ "fail_at_ms": at_ms }));
        } else {
            assert_eq!(throttle.wait_ms(at_ms), expected_wait_ms, "{name}: 在 {at_ms} ms");
            rendered.push(json!({ "check_at_ms": at_ms, "wait_ms": expected_wait_ms }));
        }
    }
    json!({ "name": name, "steps": rendered })
}

fn rate_limit() -> Value {
    let eight_failures: Vec<(&str, u64, u64)> = vec![("fail", 0, 0); 8];
    let mut reset_steps = eight_failures;
    reset_steps.extend([
        ("check", 0, 5000),
        ("check", 5000, 0),
        ("fail", 59_999, 0),
        ("check", 59_999, 5000),
        ("check", 119_999, 0),
        ("fail", 119_999, 0),
        ("fail", 119_999, 0),
        ("fail", 119_999, 0),
        ("check", 119_999, 0),
        ("fail", 119_999, 0),
        ("check", 119_999, 500),
    ]);
    json!({
        "rule": "全域(不分來源):前 3 次失敗免費;第 4 次失敗起,最近一次失敗之後要等 500 ms,之後每多一次失敗倍增,上限 5000 ms;距離最近一次失敗滿 60000 ms 沒有再失敗,失敗次數歸零;不永久鎖定。wait_ms 是「此刻還要等多久才能再試」。",
        "constants": { "free_failures": 3, "initial_delay_ms": 500, "max_delay_ms": 5000, "reset_after_ms": 60000 },
        "cases": [
            throttle_case("three_free_failures_then_doubling_delay", &[
                ("check", 0, 0),
                ("fail", 0, 0), ("check", 0, 0),
                ("fail", 10, 0), ("check", 10, 0),
                ("fail", 20, 0), ("check", 20, 0),
                ("fail", 30, 0), ("check", 30, 500), ("check", 529, 1), ("check", 530, 0),
                ("fail", 530, 0), ("check", 530, 1000), ("check", 1529, 1), ("check", 1530, 0),
                ("fail", 1530, 0), ("check", 1530, 2000),
                ("fail", 3530, 0), ("check", 3530, 4000),
                ("fail", 7530, 0), ("check", 7530, 5000),
                ("fail", 12530, 0), ("check", 12530, 5000),
            ]),
            throttle_case("failing_while_waiting_still_counts", &[
                ("fail", 0, 0), ("fail", 0, 0), ("fail", 0, 0),
                ("fail", 0, 0), ("check", 0, 500),
                ("fail", 100, 0), ("check", 100, 1000),
            ]),
            throttle_case("resets_after_sixty_seconds_without_failure", &reset_steps),
        ],
    })
}

fn vectors() -> Value {
    json!({
        "description": "純中繼配對的共用向量(purrdr.host#255、ADR-0030):QR／連結格式、加密訊息種類 11(配對請求)與 12(配對狀態)的明文位元組(Noise 加密之前)、配對碼猜測的限流時序。格式與欄位的說明見 README.md。",
        "qr": qr_cases(),
        "messages": messages(),
        "rate_limit": rate_limit(),
    })
}

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/relay-pairing/vectors.json")
}

#[test]
fn the_vectors_file_matches_what_the_implementation_produces() {
    let computed = vectors();
    if std::env::var_os("PURRDR_REGENERATE_VECTORS").is_some() {
        std::fs::create_dir_all(path().parent().unwrap()).unwrap();
        std::fs::write(path(), serde_json::to_string_pretty(&computed).unwrap() + "\n").unwrap();
    }
    let stored: Value = serde_json::from_slice(&std::fs::read(path()).expect("向量檔不存在:用 PURRDR_REGENERATE_VECTORS=1 產生")).unwrap();
    assert_eq!(computed, stored, "向量檔與實作不一致");
}

/// 以向量檔裡存的位元組(不是這裡重新編的)解碼,app 端對拍就是這樣做。
#[test]
fn the_stored_message_bytes_decode_as_the_vectors_say() {
    let stored: Value = serde_json::from_slice(&std::fs::read(path()).expect("向量檔不存在")).unwrap();
    for case in stored["messages"]["pairing_request"].as_array().unwrap() {
        let request = decode_request(&unhex(case["plaintext"].as_str().unwrap())).unwrap();
        let parsed: Value = serde_json::from_str(case["json"].as_str().unwrap()).unwrap();
        assert_eq!(request.pairing_code, parsed["pairing_code"].as_str().unwrap());
        assert_eq!(request.device_approval, parsed["device_approval"].as_bool().unwrap());
    }
    for case in stored["messages"]["pairing_status"].as_array().unwrap() {
        decode_status(&unhex(case["plaintext"].as_str().unwrap())).unwrap_or_else(|error| panic!("{}: {error:?}", case["name"]));
    }
    for case in stored["messages"]["malformed"].as_array().unwrap() {
        let bytes = unhex(case["plaintext"].as_str().unwrap());
        let result = match case["decodes_as"].as_str().unwrap() {
            "pairing_request" => decode_request(&bytes).map(|_| ()),
            _ => decode_status(&bytes).map(|_| ()),
        };
        assert_eq!(error_name(result.unwrap_err()), case["result"].as_str().unwrap(), "{}", case["name"]);
    }
}

#[test]
fn the_stored_throttle_steps_replay_to_the_stored_waits() {
    let stored: Value = serde_json::from_slice(&std::fs::read(path()).expect("向量檔不存在")).unwrap();
    for case in stored["rate_limit"]["cases"].as_array().unwrap() {
        let mut throttle = PairingThrottle::default();
        for step in case["steps"].as_array().unwrap() {
            if let Some(at) = step["fail_at_ms"].as_u64() {
                throttle.record_failure(at);
            } else {
                assert_eq!(
                    throttle.wait_ms(step["check_at_ms"].as_u64().unwrap()),
                    step["wait_ms"].as_u64().unwrap(),
                    "{}",
                    case["name"]
                );
            }
        }
    }
}
