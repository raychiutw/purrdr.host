//! app 金鑰只存雜湊(ADR-0032、raychiutw/purrdr.host#334):既有的明文讀到時轉成雜湊,不再寫回。

use std::time::SystemTime;

use purrdr_host_service::device_store::{AppKeyScope, DeviceStore};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn hash_of(key: &str) -> String {
    let bytes: Vec<u8> = (0..key.len() / 2)
        .map(|index| u8::from_str_radix(&key[index * 2..index * 2 + 2], 16).unwrap())
        .collect();
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn store_with_one_approved_device() -> (tempfile::TempDir, DeviceStore, String) {
    let state = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(state.path());
    let code = store.create_pairing_code(false, SystemTime::now()).unwrap().code;
    let issued = store.redeem_pairing_code(&code, "iPhone", SystemTime::now()).unwrap();
    let device_id = issued.device.device_id;
    (state, store, device_id)
}

#[test]
fn a_legacy_plaintext_app_key_becomes_a_hash_and_is_not_written_back() {
    let (state, store, device_id) = store_with_one_approved_device();
    let legacy_key = "ab".repeat(32);
    let path = state.path().join("devices.json");
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["devices"][0]["app_key"] = Value::String(legacy_key.clone());
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

    let listed = store.app_keys(SystemTime::now()).unwrap();
    assert!(
        listed
            .iter()
            .any(|entry| entry.scope == AppKeyScope::Device && entry.hash == hash_of(&legacy_key))
    );

    store.rotate_app_key(&device_id).unwrap().expect("已核准的裝置換得到金鑰");
    let rewritten = std::fs::read_to_string(&path).unwrap();
    assert!(!rewritten.contains(&legacy_key), "寫回後檔案不再有明文");
}

#[test]
fn rotating_returns_a_fresh_key_and_stores_only_its_hash() {
    let (state, store, device_id) = store_with_one_approved_device();

    let first = store.rotate_app_key(&device_id).unwrap().unwrap();
    let second = store.rotate_app_key(&device_id).unwrap().unwrap();

    assert_ne!(first, second);
    let hashes: Vec<String> = store.app_keys(SystemTime::now()).unwrap().into_iter().map(|entry| entry.hash).collect();
    assert_eq!(hashes, vec![hash_of(&second)]);
    let stored = std::fs::read_to_string(state.path().join("devices.json")).unwrap();
    assert!(!stored.contains(&first) && !stored.contains(&second));
}

#[test]
fn rotating_refuses_unknown_and_revoked_devices() {
    let (_state, store, device_id) = store_with_one_approved_device();
    assert!(store.rotate_app_key("no-such-device").unwrap().is_none());

    store.revoke(&device_id, SystemTime::now()).unwrap();
    assert!(store.rotate_app_key(&device_id).unwrap().is_none());
}
