//! 配對連結的解析(raychiutw/purrdr.host#457):對共用向量 `fixtures/relay-pairing/`,以及不合格的連結。

use std::path::Path;

use purrdr_relay_wire::pairing_wire::{RelayInvitation, pair_link, parse_pair_link};
use serde_json::Value;

const HASH: &str = "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd";
const FINGERPRINT: &str = "300c9c9603b92a4b39ed3958bf9240114804db4fd373012c0ca47432d63425ae";
const APP_KEY: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";
const RELAY_URL: &str = "https://purrdr-relay.example.workers.dev";

fn link(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/relay-pairing/vectors.json");
    let vectors: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    vectors["qr"]["links"][name].as_str().unwrap().to_owned()
}

fn expected() -> RelayInvitation {
    RelayInvitation {
        pairing_code: "K7QM-2XPA".to_owned(),
        relay_key_hash: HASH.to_owned(),
        host_fingerprint: FINGERPRINT.to_owned(),
        relay_url: RELAY_URL.to_owned(),
        pairing_app_key: APP_KEY.to_owned(),
    }
}

#[test]
fn both_formats_of_the_shared_vectors_give_the_same_invitation() {
    for name in ["relay_enabled", "relay_enabled_compact", "tls_relay_compact"] {
        assert!(parse_pair_link(&link(name)) == Some(expected()), "{name}");
    }
}

#[test]
fn links_without_relay_fields_are_not_relay_invitations() {
    for name in ["relay_disabled", "tls"] {
        assert!(parse_pair_link(&link(name)).is_none(), "{name}");
    }
}

#[test]
fn the_beta_scheme_surrounding_whitespace_and_a_relay_only_host_are_accepted() {
    let relay = Some((HASH, FINGERPRINT, RELAY_URL, APP_KEY));
    let link = pair_link("purrdr-beta", "", "K7QM-2XPA", relay);
    assert!(parse_pair_link(&format!("  {link}\r\n")) == Some(expected()));
}

#[test]
fn a_damaged_link_is_refused() {
    let compact = link("relay_enabled_compact");
    let legacy = link("relay_enabled");
    for length in 0..compact.len() {
        assert!(parse_pair_link(&compact[..length]).is_none(), "只有前 {length} 個字元");
    }
    let damaged = [
        compact.replace("purrdr://", "https://"),
        compact.replace("://pair?", "://host?"),
        compact.replace("code=K7QM-2XPA", "code="),
        compact.replace("code=K7QM-2XPA&", ""),
        compact.replace("&rk=", "&rx="),
        compact.replace("&hf=MAyc", "&hf=MA!c"),
        compact.replace("XEN0&hf", "XEN1&hf"),
        compact.replace("&hf=MAyc", "&hf=AAAA&hf=MAyc"),
        compact.replace("&ru=purrdr-relay", "&ru=user@purrdr-relay"),
        compact.replace("workers.dev", "workers.dev/path"),
        compact.replace("workers.dev", "workers.dev%2Fpath"),
        compact.replace("workers.dev", "workers.dev:99999"),
        legacy.replace("relay_url=https", "relay_url=http"),
        legacy.replace("&host_fingerprint=300c", "&host_fingerprint=30"),
        legacy.replace("relay_url=https%3A", "relay_url=https%3"),
        format!("{compact} trailing"),
        format!("{compact}&pad={}", "x".repeat(8192)),
    ];
    for (index, text) in damaged.iter().enumerate() {
        assert!(parse_pair_link(text).is_none(), "第 {index} 個");
    }
}

#[test]
fn an_invitation_hides_the_code_and_the_app_key_in_debug_output() {
    let text = format!("{:?}", expected());
    for secret in ["K7QM", "a0a1a2a3", HASH] {
        assert!(!text.contains(secret), "{text}");
    }
}
