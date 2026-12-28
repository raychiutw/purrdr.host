//! 帶全部連線方式的配對連結(ADR-0044):產生、解析,以及既有的解析照舊讀得懂。

use std::path::Path;

use purrdr_relay_wire::device_link::{LinkAddress, device_link, parse_device_link};
use purrdr_relay_wire::pairing_wire::{pair_link, parse_pair_link};
use serde_json::Value;

const HASH: &str = "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd";
const FINGERPRINT: &str = "300c9c9603b92a4b39ed3958bf9240114804db4fd373012c0ca47432d63425ae";
const APP_KEY: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";
const RELAY: (&str, &str, &str, &str) = (HASH, FINGERPRINT, "https://purrdr-relay.example.workers.dev", APP_KEY);
const CODE: &str = "K7QM-2XPA";
/// 32 個 0xab 的 base64url。
const PIN: &str = "q6urq6urq6urq6urq6urq6urq6urq6urq6urq6urq6s";

fn system_ca(address: &str) -> LinkAddress {
    LinkAddress::new(address, None).unwrap()
}

fn pinned(address: &str) -> LinkAddress {
    LinkAddress::new(address, Some(PIN)).unwrap()
}

#[test]
fn a_link_with_every_way_to_connect_reads_back_in_order() {
    let addresses = [
        system_ca("https://studio.example-tailnet.ts.net"),
        pinned("https://studio.local:47821"),
        pinned("https://[2001:db8::5]:47821"),
        system_ca("https://purrdr.example.com:8443"),
    ];

    let link = device_link("purrdr", &addresses, CODE, Some(RELAY));

    assert!(
        link.ends_with(&format!(
            "&aa=studio.local:47821~{PIN}%2C%5B2001:db8::5%5D:47821~{PIN}%2Cpurrdr.example.com:8443"
        )),
        "{link}"
    );
    let read = parse_device_link(&format!(" {link}\n")).expect("讀得懂自己產生的連結");
    assert_eq!(read.addresses, addresses);
    assert_eq!(read.addresses[1].tls_fingerprint, Some([0xab; 32]));
    assert_eq!(read.pairing_code, CODE);
    assert_eq!(read.relay.unwrap().pairing_app_key, APP_KEY);
}

#[test]
fn the_relay_parser_ignores_the_other_addresses() {
    let link = device_link(
        "purrdr",
        &[pinned("https://studio.local:47821"), system_ca("https://studio.example.com")],
        CODE,
        Some(RELAY),
    );

    assert!(link.contains(&format!("&tf={PIN}&aa=studio.example.com")), "{link}");
    assert!(parse_pair_link(&link).is_some() && parse_pair_link(&link) == parse_pair_link(&pair_link("purrdr", "", CODE, Some(RELAY))));
}

#[test]
fn one_way_to_connect_keeps_the_existing_link() {
    let address = "https://studio.example.com";

    assert_eq!(
        device_link("purrdr", &[system_ca(address)], CODE, None),
        pair_link("purrdr", address, CODE, None)
    );
    assert_eq!(device_link("purrdr", &[], CODE, Some(RELAY)), pair_link("purrdr", "", CODE, Some(RELAY)));
}

#[test]
fn the_links_of_the_shared_vectors_are_read() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/relay-pairing/vectors.json");
    let vectors: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    for (name, pinned, relay) in [
        ("relay_disabled", false, false),
        ("relay_enabled", false, true),
        ("relay_enabled_compact", false, true),
        ("tls", true, false),
        ("tls_relay_compact", true, true),
    ] {
        let read = parse_device_link(vectors["qr"]["links"][name].as_str().unwrap()).unwrap_or_else(|| panic!("{name}"));

        assert_eq!(read.pairing_code, CODE, "{name}");
        let address = if name == "tls" { "tls_address" } else { "address" };
        assert_eq!(read.addresses[0].address, vectors["qr"]["inputs"][address].as_str().unwrap(), "{name}");
        assert_eq!(
            (read.addresses.len(), read.addresses[0].tls_fingerprint.is_some(), read.relay.is_some()),
            (1, pinned, relay),
            "{name}"
        );
    }
}

#[test]
fn a_damaged_address_or_fingerprint_refuses_the_whole_link() {
    let link = device_link("purrdr", &[pinned("https://studio.local:47821"), pinned("https://192.0.2.5:47821")], CODE, None);
    assert!(parse_device_link(&link).is_some());
    let damaged = [
        link.replace(&format!("&tf={PIN}"), "&tf="),
        link.replace(&format!("&tf={PIN}"), "&tf=abcd"),
        link.replace(&format!("~{PIN}"), "~"),
        link.replace(&format!("~{PIN}"), "~abcd"),
        link.replace("&aa=192.0.2.5", "&aa=user@192.0.2.5"),
        link.replace("&aa=192.0.2.5", "&aa=192.0.2.5/path"),
        link.replace("&aa=", "&aa=%2C"),
        format!("{link}%2C"),
        format!("{link}&aa=192.0.2.6"),
        link.replace("address=https", "address=http"),
        link.replace("code=K7QM-2XPA", "code="),
        "purrdr://pair?address=&code=K7QM-2XPA".to_owned(),
        "https://studio.local:47821".to_owned(),
    ];
    for (index, text) in damaged.iter().enumerate() {
        assert!(parse_device_link(text).is_none(), "第 {index} 個:{text}");
    }
}

#[test]
fn an_invitation_hides_the_code_and_the_app_key_in_debug_output() {
    let link = device_link("purrdr", &[pinned("https://studio.local:47821")], CODE, Some(RELAY));

    let text = format!("{:?}", parse_device_link(&link).unwrap());

    assert!(text.contains("studio.local"), "{text}");
    for secret in ["K7QM", "a0a1a2a3", HASH] {
        assert!(!text.contains(secret), "{text}");
    }
}
