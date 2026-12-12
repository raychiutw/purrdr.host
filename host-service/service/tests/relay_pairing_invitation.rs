//! `purrdr pair` 的配對連結與 QR(raychiutw/purrdr.host#255、#332、ADR-0030、ADR-0032):主機啟用中繼時多帶 `relay_key_hash`、`host_fingerprint`、`relay_url`、`pairing_app_key` 四個選填欄位;
//! 沒啟用時輸出與加這個功能之前逐字相同;舊 app 只取 address 與 code,照常配對。

use std::path::Path;
use std::time::SystemTime;

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::relay::{Pairing, PairingStore, RelayKey};
use qrcode::QrCode;
use qrcode::render::unicode::Dense1x2;
use sha2::{Digest, Sha256};

const ADDRESS: &str = "https://studio.example-tailnet.ts.net";
const ADDRESS_ENCODED: &str = "https%3A%2F%2Fstudio.example-tailnet.ts.net";
const KEY: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn run_pair(state_directory: &Path) -> String {
    let arguments = ["pair", "--address", ADDRESS, "--state-dir", &state_directory.to_string_lossy()].map(str::to_owned);
    management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now()).unwrap()
}

fn enable_relay(state_directory: &Path) {
    let pairing = Pairing {
        key: RelayKey::parse(KEY).unwrap(),
        relay_url: "https://relay.example".to_owned(),
    };
    PairingStore::new(state_directory).save(&pairing).unwrap();
}

fn link_of(output: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix("  Link:         "))
        .expect("有印出連結")
        .to_owned()
}

fn code_of(link: &str) -> String {
    link.split("&code=").nth(1).unwrap().split('&').next().unwrap().to_owned()
}

/// 加這個功能之前的輸出,照原本的格式重組(連結與 QR 只由位址與配對碼決定)。
fn legacy_output(code: &str) -> String {
    let invitation = format!("purrdr://pair?address={ADDRESS_ENCODED}&code={code}");
    let rendered = QrCode::new(invitation.as_bytes())
        .unwrap()
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    format!(
        "{rendered}\nScan with Purrdr (Add host → HTTPS), or enter manually:\n  Address:      {ADDRESS}\n  Pairing code: {code}  (full access; single use, expires in 5 minutes)\n  Link:         {invitation}\n"
    )
}

/// 舊 app 的取值方式:只認 address 與 code,其餘欄位不看。
fn legacy_app_extract(link: &str) -> (String, String) {
    let query = link.strip_prefix("purrdr://pair?").unwrap();
    let value = |name: &str| query.split('&').find_map(|pair| pair.strip_prefix(&format!("{name}="))).unwrap().to_owned();
    (value("address"), value("code"))
}

#[test]
fn without_relay_the_output_is_byte_for_byte_what_it_was() {
    let state = tempfile::tempdir().unwrap();

    let output = run_pair(state.path());

    let code = code_of(&link_of(&output));
    assert_eq!(output, legacy_output(&code));
    assert!(!output.contains("relay_key_hash") && !output.contains("host_fingerprint"));
}

#[test]
fn with_relay_the_link_and_qr_carry_the_key_hash_and_the_host_key_fingerprint() {
    let state = tempfile::tempdir().unwrap();
    enable_relay(state.path());
    // 主機服務啟動時就會建好身分金鑰;`pair` 只讀它(固定的測試金鑰,不依賴 pair 順手建立)。
    std::fs::write(
        state.path().join("host-identity.json"),
        format!(r#"{{"noise_secret":"{}","signing_seed":"{}"}}"#, "42".repeat(32), "17".repeat(32)),
    )
    .unwrap();

    let output = run_pair(state.path());

    let link = link_of(&output);
    let code = code_of(&link);
    let key_hash = hex(&Sha256::digest(unhex(KEY)));
    // 指紋:host-identity.json 的 Noise 私鑰對應公鑰(32 bytes)的 SHA-256。
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(state.path().join("host-identity.json")).unwrap()).unwrap();
    let secret: [u8; 32] = unhex(saved["noise_secret"].as_str().unwrap()).try_into().unwrap();
    let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(secret));
    let fingerprint = hex(&Sha256::digest(public.as_bytes()));
    // 配對用 app 金鑰每次隨機:取出來確認格式,雜湊進房間清單。
    let pairing_app_key = link.split("&pairing_app_key=").nth(1).expect("連結帶配對用 app 金鑰").to_owned();
    assert_eq!(pairing_app_key.len(), 64, "{link}");
    let expected = format!(
        "purrdr://pair?address={ADDRESS_ENCODED}&code={code}&relay_key_hash={key_hash}&host_fingerprint={fingerprint}&relay_url=https%3A%2F%2Frelay.example&pairing_app_key={pairing_app_key}"
    );
    assert_eq!(link, expected);
    let listed = purrdr_host_service::device_store::DeviceStore::new(state.path())
        .app_keys(SystemTime::now())
        .unwrap();
    assert!(listed.iter().any(|entry| entry.hash == hex(&Sha256::digest(unhex(&pairing_app_key)))));
    // QR 的內容就是這條連結。
    let qr = QrCode::new(expected.as_bytes())
        .unwrap()
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    assert!(output.starts_with(&format!("{qr}\n")), "QR 沒有帶中繼欄位");
    assert!(!output.contains(KEY), "輸出不能含金鑰");
}

#[test]
fn pair_never_creates_the_host_identity_and_says_so_when_the_relay_fields_are_left_out() {
    let state = tempfile::tempdir().unwrap();
    enable_relay(state.path());

    let output = run_pair(state.path());

    assert!(!state.path().join("host-identity.json").exists(), "`purrdr pair` 不能順手建立主機身分金鑰");
    let link = link_of(&output);
    assert!(!link.contains("relay_key_hash") && !link.contains("host_fingerprint") && !link.contains("pairing_app_key"));
    assert!(output.contains("Warning: relay"), "已設定中繼卻讀不到主機指紋,要讓使用者看得到:\n{output}");
}

#[test]
fn an_old_app_that_only_reads_address_and_code_still_gets_both() {
    let state = tempfile::tempdir().unwrap();
    let plain = link_of(&run_pair(state.path()));
    enable_relay(state.path());
    let relay = link_of(&run_pair(state.path()));

    let (address, code) = legacy_app_extract(&relay);

    assert_eq!(address, ADDRESS_ENCODED);
    assert_eq!(code.len(), 9);
    assert_eq!(legacy_app_extract(&plain).0, address);
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap())
        .collect()
}
