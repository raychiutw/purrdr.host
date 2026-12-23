use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use purrdr_host_service::orca::secure_channel::{ClientHandshake, ReadyRejection, answer_hello, decode_key};
use serde_json::Value;

use crate::support;

fn vector() -> Value {
    serde_json::from_str(&std::fs::read_to_string(support::package_directory().join("../../fixtures/orca-1.4.319/handshake.json")).unwrap()).unwrap()
}

fn key(vector: &Value, field: &str) -> [u8; 32] {
    decode_key(vector[field].as_str().unwrap()).unwrap()
}

fn client(vector: &Value) -> ClientHandshake {
    ClientHandshake::with_randomness(
        decode_key(vector["ready"]["desktopPublicKeyB64"].as_str().unwrap()).unwrap(),
        key(vector, "client_secret_b64"),
        key(vector, "client_nonce_b64"),
    )
}

#[test]
fn the_client_side_matches_what_orca_produces() {
    let vector = vector();
    let handshake = client(&vector);
    assert_eq!(serde_json::from_str::<Value>(&handshake.hello()).unwrap(), vector["hello"]);

    let mut channel = handshake.accept(&vector["ready"].to_string()).unwrap();

    assert_eq!(channel.transcript_hash(), vector["transcript_hash_b64"]);
    for message in vector["client_to_orca"].as_array().unwrap() {
        assert_eq!(channel.seal(message["plaintext"].as_str().unwrap()), message["frame"]);
    }
    for message in vector["orca_to_client"].as_array().unwrap() {
        assert_eq!(channel.open(message["frame"].as_str().unwrap()).as_deref(), message["plaintext"].as_str());
    }
}

#[test]
fn the_fake_orca_side_matches_what_orca_produces() {
    let vector = vector();
    let (ready, mut channel) = answer_hello(
        &vector["hello"].to_string(),
        key(&vector, "server_secret_b64"),
        key(&vector, "server_nonce_b64"),
    )
    .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&ready).unwrap(), vector["ready"]);
    for message in vector["orca_to_client"].as_array().unwrap() {
        assert_eq!(channel.seal(message["plaintext"].as_str().unwrap()), message["frame"]);
    }
}

fn bytes(value: &Value) -> Vec<u8> {
    STANDARD.decode(value.as_str().unwrap()).unwrap()
}

#[test]
fn a_terminal_frame_shares_its_place_in_the_order_with_the_text_messages() {
    let vector = vector();
    let terminal = &vector["orca_to_client_terminal"];
    let mut client = client(&vector).accept(&vector["ready"].to_string()).unwrap();
    let mut orca = answer_hello(
        &vector["hello"].to_string(),
        key(&vector, "server_secret_b64"),
        key(&vector, "server_nonce_b64"),
    )
    .unwrap()
    .1;
    for message in vector["orca_to_client"].as_array().unwrap() {
        assert!(client.open(message["frame"].as_str().unwrap()).is_some());
        orca.seal(message["plaintext"].as_str().unwrap());
    }

    assert_eq!(orca.seal_binary(&bytes(&terminal["plaintext_b64"])), bytes(&terminal["frame_b64"]));
    assert_eq!(client.open_binary(&bytes(&terminal["frame_b64"])), Some(bytes(&terminal["plaintext_b64"])));
    assert_eq!(
        client.open(terminal["then"]["frame"].as_str().unwrap()).as_deref(),
        terminal["then"]["plaintext"].as_str()
    );
}

#[test]
fn a_replayed_or_altered_message_does_not_open() {
    let vector = vector();
    let mut channel = client(&vector).accept(&vector["ready"].to_string()).unwrap();
    let first = vector["orca_to_client"][0]["frame"].as_str().unwrap();
    let second = vector["orca_to_client"][1]["frame"].as_str().unwrap();
    assert_eq!(channel.open(second), None);
    assert_eq!(channel.open(&first.replacen("POVl", "POVm", 1)), None);
    assert!(channel.open(first).is_some());
    assert_eq!(channel.open(first), None);
}

#[test]
fn another_key_or_another_cipher_is_not_accepted() {
    let vector = vector();
    let another = ClientHandshake::with_randomness([9; 32], key(&vector, "client_secret_b64"), key(&vector, "client_nonce_b64"));
    assert_eq!(another.accept(&vector["ready"].to_string()).err(), Some(ReadyRejection::DifferentOrca));

    let mut ready = vector["ready"].clone();
    ready["selection"]["cipher"] = "xsalsa20-poly1305".into();
    assert_eq!(client(&vector).accept(&ready.to_string()).err(), Some(ReadyRejection::Unsupported));
    assert_eq!(client(&vector).accept(r#"{"type":"e2ee_ready"}"#).err(), Some(ReadyRejection::Unsupported));
    assert_eq!(client(&vector).accept("not json").err(), Some(ReadyRejection::Unsupported));
}
