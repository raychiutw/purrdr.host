//! HTTPS 配對驗證碼推導的共用向量(ADR-0043),寫進 `fixtures/https-pairing-code/vectors.json`,iOS 端用同一份檔案對拍。
//! 預期值手寫(另以 Python 的 `hashlib`／`hmac` 算出);`PURRDR_REGENERATE_VECTORS=1` 重寫檔案。

use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use purrdr_relay_wire::https_pairing::{AddressBinding, canonical_address};
use purrdr_relay_wire::pairing_code::Nonce;
use serde_json::{Value, json};

use crate::support::https_app;
use crate::support::relay_app::nonce_from_hex;

const DEVICE_NONCE: &str = "808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f";

struct Case {
    name: &'static str,
    address: &'static str,
    tls_fingerprint: Option<&'static str>,
    canonical: &'static str,
    host_nonce: &'static str,
    binding: &'static str,
    commitment: &'static str,
    verification_code: &'static str,
}

const CASES: [Case; 5] = [
    Case {
        name: "public_ca",
        address: "https://studio.example.ts.net",
        tls_fingerprint: None,
        canonical: "https://studio.example.ts.net:443",
        host_nonce: "c0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedf",
        binding: "afaba39df2c10bf66020cbfac1cc10c6c69e40c2521c5ca3c1929c6a6cfb206c",
        commitment: "d55f878fdcdc84222479d9f42275e2f5d7842982f1da581fa11caa8e80376a03",
        verification_code: "500291",
    },
    Case {
        name: "pinned",
        address: "https://203.0.113.5:47821",
        tls_fingerprint: Some("ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8"),
        canonical: "https://203.0.113.5:47821",
        host_nonce: "c0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedf",
        binding: "e1fb52107c68a9faaf0bc8009a0bee75e2696a160aed3f37bac8688fcca26436",
        commitment: "730836196be3e41b60a61c23ce21268c1256d0389cdfd9e152fafda2225d79f3",
        verification_code: "929238",
    },
    Case {
        name: "another_fingerprint",
        address: "https://203.0.113.5:47821",
        tls_fingerprint: Some("ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9PkA"),
        canonical: "https://203.0.113.5:47821",
        host_nonce: "c0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedf",
        binding: "9734a8f0840f6aa40c21def9ace95d83cd0764b6a5f771b1bcbe7267c3048012",
        commitment: "ade401d482f89102e9ba7f1c3bccacb860aa08530ab20be8d97f3a4f76f44f77",
        verification_code: "761157",
    },
    Case {
        name: "ipv6",
        address: "https://[2001:db8::1]:47821",
        tls_fingerprint: Some("ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8"),
        canonical: "https://[2001:0db8:0000:0000:0000:0000:0000:0001]:47821",
        host_nonce: "c0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedf",
        binding: "a79e264e195c97b70c5fa1541361eec3eeb385d5fc6a82d536b59b3480a185db",
        commitment: "39061d0b4675ed17f8d4f54b789923c083ecc3f135bee15f4af48d739878071f",
        verification_code: "884650",
    },
    Case {
        name: "leading_zeros",
        address: "https://studio.example.ts.net",
        tls_fingerprint: None,
        canonical: "https://studio.example.ts.net:443",
        host_nonce: "28554ffdaccebd7ecb9f313a72e272e27fe3f2c7b1d15b1c6a7df5a361769dd8",
        binding: "afaba39df2c10bf66020cbfac1cc10c6c69e40c2521c5ca3c1929c6a6cfb206c",
        commitment: "d55f878fdcdc84222479d9f42275e2f5d7842982f1da581fa11caa8e80376a03",
        verification_code: "020055",
    },
];

/// 位址與它的標準形式;`None` 是不能綁定、要停止配對的位址。
const ADDRESSES: [(&str, Option<&str>); 44] = [
    ("https://studio.example.ts.net", Some("https://studio.example.ts.net:443")),
    ("https://studio.example.ts.net/", Some("https://studio.example.ts.net:443")),
    ("https://studio.example.ts.net:443", Some("https://studio.example.ts.net:443")),
    ("https://studio.example.ts.net:0443", Some("https://studio.example.ts.net:443")),
    ("HTTPS://Studio.Example.TS.net:8443/", Some("https://studio.example.ts.net:8443")),
    ("https://studio", Some("https://studio:443")),
    ("https://xn--r8jz45g.jp", Some("https://xn--r8jz45g.jp:443")),
    ("https://203.0.113.5", Some("https://203.0.113.5:443")),
    ("https://203.0.113.5:47821/", Some("https://203.0.113.5:47821")),
    ("https://[2001:DB8::1]", Some("https://[2001:0db8:0000:0000:0000:0000:0000:0001]:443")),
    (
        "https://[2001:db8:0:0:0:0:0:1]:47821",
        Some("https://[2001:0db8:0000:0000:0000:0000:0000:0001]:47821"),
    ),
    ("https://[::ffff:203.0.113.5]", Some("https://[0000:0000:0000:0000:0000:ffff:cb00:7105]:443")),
    ("https://1a.example", Some("https://1a.example:443")),
    ("", None),
    ("https://", None),
    ("https://:443", None),
    ("http://studio.example.ts.net", None),
    ("studio.example.ts.net", None),
    (" https://studio.example.ts.net", None),
    ("https://studio.example.ts.net ", None),
    ("https://studio.example.ts.net//", None),
    ("https://studio.example.ts.net/pair", None),
    ("https://studio.example.ts.net?x=1", None),
    ("https://studio.example.ts.net#x", None),
    ("https://user@studio.example.ts.net", None),
    ("https://studio.example.ts.net:", None),
    ("https://studio.example.ts.net:0", None),
    ("https://studio.example.ts.net:65536", None),
    ("https://studio.example.ts.net:+443", None),
    ("https://studio.example.ts.net:443:443", None),
    ("https://studio.example.ts.net.", None),
    ("https://studio..example", None),
    ("https://-studio.example", None),
    ("https://my_studio.example", None),
    ("https://例え.jp", None),
    ("https://studio%2eexample", None),
    ("https://127.1", None),
    ("https://2130706433", None),
    ("https://0x7f000001", None),
    ("https://203.0.113.05", None),
    ("https://203.0.113.256", None),
    ("https://2001:db8::1", None),
    ("https://[fe80::1%25en0]", None),
    ("https://[2001:db8::1]443", None),
];

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/https-pairing-code/vectors.json")
}

fn fingerprint(case: &Case) -> Option<[u8; 32]> {
    case.tls_fingerprint.map(|text| URL_SAFE_NO_PAD.decode(text).unwrap().try_into().unwrap())
}

fn vectors() -> Value {
    let derivations: Vec<Value> = CASES
        .iter()
        .map(|case| {
            json!({
                "name": case.name,
                "address": case.address,
                "tls_fingerprint": case.tls_fingerprint,
                "canonical_address": case.canonical,
                "device_nonce": DEVICE_NONCE,
                "host_nonce": case.host_nonce,
                "binding": case.binding,
                "commitment": case.commitment,
                "verification_code": case.verification_code,
            })
        })
        .collect();
    let addresses: Vec<Value> = ADDRESSES
        .iter()
        .map(|(address, canonical)| json!({"address": address, "canonical_address": canonical}))
        .collect();
    json!({
        "description": "HTTPS 配對的驗證碼推導(ADR-0042):位址的標準形式、綁定值、承諾與驗證碼。說明見 README.md。",
        "derivations": derivations,
        "addresses": addresses,
    })
}

#[test]
fn the_vectors_file_holds_the_expected_values() {
    let path = fixture_path();
    if std::env::var_os("PURRDR_REGENERATE_VECTORS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{}\n", serde_json::to_string_pretty(&vectors()).unwrap())).unwrap();
    }
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(stored, vectors());
}

#[test]
fn both_implementations_agree_on_every_address() {
    for (address, canonical) in ADDRESSES {
        assert_eq!(canonical_address(address).as_deref(), canonical, "{address:?}");
        assert_eq!(https_app::canonical_address(address).as_deref(), canonical, "{address:?}");
        assert_eq!(AddressBinding::new(address, None).is_some(), canonical.is_some(), "{address:?}");
    }
}

#[test]
fn both_implementations_derive_the_expected_commitment_and_code() {
    let device_nonce = Nonce::from_hex(DEVICE_NONCE).unwrap();
    for case in &CASES {
        let name = case.name;
        assert_eq!(canonical_address(case.address).as_deref(), Some(case.canonical), "{name}");
        let host_nonce = Nonce::from_hex(case.host_nonce).unwrap();
        let binding = AddressBinding::new(case.address, fingerprint(case).as_ref()).unwrap();
        assert_eq!(serde_json::to_value(&binding).unwrap(), case.binding, "{name}");
        assert_eq!(serde_json::to_value(binding.commitment(&device_nonce)).unwrap(), case.commitment, "{name}");
        assert_eq!(binding.verification_code(&device_nonce, &host_nonce), case.verification_code, "{name}");

        let binding = https_app::context(case.address, case.tls_fingerprint).unwrap();
        let (device_nonce, host_nonce) = (nonce_from_hex(DEVICE_NONCE), nonce_from_hex(case.host_nonce));
        assert_eq!(binding, nonce_from_hex(case.binding), "{name}");
        assert_eq!(https_app::commitment(&binding, &device_nonce), case.commitment, "{name}");
        assert_eq!(
            https_app::verification_code(&binding, &device_nonce, &host_nonce),
            case.verification_code,
            "{name}"
        );
    }
}
