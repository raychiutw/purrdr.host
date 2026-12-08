//! 主機身分金鑰(raychiutw/purrdr.host#204):第一次啟動產生並存在主機服務資料夾，welcome 帶公鑰與對挑戰的簽章。
//! Noise NK 的靜態金鑰(X25519)與簽章金鑰(Ed25519)分開;簽章綁定 Noise 公鑰。

use crate::support;

use std::path::Path;

use ring::signature::{ED25519, UnparsedPublicKey};
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service};

/// 簽章的訊息格式(協定文件寫死的字面值，不從實作取):前綴、挑戰位元組、Noise 公鑰。
const SIGNED_PREFIX: &[u8] = b"purrdr-host-identity-v1\0";
const CHALLENGE: &str = "00112233445566778899aabbccddeeff";

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await
}

async fn service_in(herdr: &FakeHerdr, state_directory: &Path) -> TestHostService {
    start_file_service(
        herdr.socket.clone(),
        FileServiceOptions {
            transcripts: Default::default(),
            temporary_directory: None,
            state_directory: Some(state_directory.to_owned()),
        },
    )
    .await
}

async fn hello(service: &TestHostService, extra: Value) -> Value {
    let mut client = TestClient::connect(service).await;
    let mut message = json!({"type": "hello", "request_id": "r1", "protocol_version": 1});
    message.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    client.request(message).await
}

fn from_hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
        .collect()
}

/// app 端的驗證:簽章要對得上「前綴＋挑戰＋Noise 公鑰」。
fn verifies(identity: &Value, challenge: &str, signature: &str) -> bool {
    let signing_key = from_hex(identity["signing_public_key"].as_str().unwrap());
    let mut message = SIGNED_PREFIX.to_vec();
    message.extend(from_hex(challenge));
    message.extend(from_hex(identity["noise_public_key"].as_str().unwrap()));
    UnparsedPublicKey::new(&ED25519, signing_key).verify(&message, &from_hex(signature)).is_ok()
}

#[tokio::test]
async fn welcome_carries_the_public_keys_and_the_host_identity_feature() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();
    let service = service_in(&herdr, state_directory.path()).await;

    let welcome = hello(&service, json!({})).await;

    let identity = &welcome["host_identity"];
    assert_eq!(identity["noise_public_key"].as_str().map(str::len), Some(64), "{welcome}");
    assert_eq!(identity["signing_public_key"].as_str().map(str::len), Some(64), "{welcome}");
    assert!(identity.get("challenge_signature").is_none(), "沒帶挑戰就不簽:{welcome}");
    assert!(welcome["features"].as_array().unwrap().contains(&json!("host_identity")));
}

#[tokio::test]
async fn welcome_signature_over_the_challenge_verifies_against_the_public_keys() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();
    let service = service_in(&herdr, state_directory.path()).await;

    let welcome = hello(&service, json!({"challenge": CHALLENGE})).await;

    let identity = &welcome["host_identity"];
    let signature = identity["challenge_signature"].as_str().expect("帶了挑戰就要有簽章");
    assert_eq!(signature.len(), 128);
    assert!(verifies(identity, CHALLENGE, signature));
}

#[tokio::test]
async fn a_wrong_signature_does_not_verify() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();
    let service = service_in(&herdr, state_directory.path()).await;
    let welcome = hello(&service, json!({"challenge": CHALLENGE})).await;
    let identity = &welcome["host_identity"];
    let signature = identity["challenge_signature"].as_str().unwrap();

    // 換了挑戰(重放別次連線的簽章)。
    assert!(!verifies(identity, "ffeeddccbbaa99887766554433221100", signature));
    // 簽章被改動一個位元組。
    let mut bytes = from_hex(signature);
    bytes[0] ^= 1;
    let tampered: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    assert!(!verifies(identity, CHALLENGE, &tampered));
    // 另一台主機的簽章(別人的金鑰)。
    let other_directory = tempfile::tempdir().unwrap();
    let other_service = service_in(&herdr, other_directory.path()).await;
    let other = hello(&other_service, json!({"challenge": CHALLENGE})).await;
    assert!(!verifies(identity, CHALLENGE, other["host_identity"]["challenge_signature"].as_str().unwrap()));
    // 簽章有綁到 Noise 公鑰:換掉公鑰就驗不過。
    let mut swapped = identity.clone();
    swapped["noise_public_key"] = other["host_identity"]["noise_public_key"].clone();
    assert!(!verifies(&swapped, CHALLENGE, signature));
}

#[tokio::test]
async fn keys_stay_the_same_after_the_service_restarts() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();
    let first_run = service_in(&herdr, state_directory.path()).await;
    let first = hello(&first_run, json!({})).await["host_identity"].clone();
    drop(first_run);

    let second_run = service_in(&herdr, state_directory.path()).await;
    let welcome = hello(&second_run, json!({"challenge": CHALLENGE})).await;

    assert!(first["noise_public_key"].is_string(), "{first}");
    assert_eq!(welcome["host_identity"]["noise_public_key"], first["noise_public_key"]);
    assert_eq!(welcome["host_identity"]["signing_public_key"], first["signing_public_key"]);
    assert!(verifies(
        &welcome["host_identity"],
        CHALLENGE,
        welcome["host_identity"]["challenge_signature"].as_str().unwrap()
    ));
}

#[tokio::test]
async fn two_hosts_get_different_keys() {
    let herdr = herdr().await;
    let (first_directory, second_directory) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let first = service_in(&herdr, first_directory.path()).await;
    let second = service_in(&herdr, second_directory.path()).await;

    let (first, second) = (hello(&first, json!({})).await, hello(&second, json!({})).await);

    assert!(first["host_identity"]["noise_public_key"].is_string(), "{first}");
    assert_ne!(first["host_identity"]["noise_public_key"], second["host_identity"]["noise_public_key"]);
    assert_ne!(first["host_identity"]["signing_public_key"], second["host_identity"]["signing_public_key"]);
}

#[tokio::test]
async fn private_keys_are_saved_only_for_the_owner_and_never_sent() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();
    let service = service_in(&herdr, state_directory.path()).await;

    let welcome = hello(&service, json!({"challenge": CHALLENGE})).await;

    let saved = std::fs::read_to_string(state_directory.path().join("host-identity.json")).unwrap();
    let saved: Value = serde_json::from_str(&saved).unwrap();
    let welcome_text = welcome.to_string();
    for secret in saved.as_object().unwrap().values() {
        assert!(!welcome_text.contains(secret.as_str().unwrap()), "welcome 不能含私鑰");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(state_directory.path().join("host-identity.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn a_malformed_challenge_is_rejected() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();
    let service = service_in(&herdr, state_directory.path()).await;

    for challenge in ["", "zz", "0011", &"ab".repeat(65), "ABCDEF0123456789ABCDEF0123456789"] {
        let reply = hello(&service, json!({"challenge": challenge})).await;
        assert_eq!(reply["type"], "error", "{challenge}: {reply}");
        assert_eq!(reply["code"], "invalid_message", "{challenge}: {reply}");
    }
}

#[tokio::test]
async fn a_corrupted_key_file_is_not_overwritten_and_welcome_omits_the_identity() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();
    std::fs::write(state_directory.path().join("host-identity.json"), "not json").unwrap();
    let service = service_in(&herdr, state_directory.path()).await;

    let welcome = hello(&service, json!({"challenge": CHALLENGE})).await;

    assert_eq!(welcome["type"], "welcome");
    assert!(welcome.get("host_identity").is_none());
    assert!(!welcome["features"].as_array().unwrap().contains(&json!("host_identity")));
    assert_eq!(std::fs::read_to_string(state_directory.path().join("host-identity.json")).unwrap(), "not json");
}
