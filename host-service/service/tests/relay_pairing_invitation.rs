//! `purrdr pair` 的配對連結與 QR(raychiutw/purrdr.host#255、#332、ADR-0030、ADR-0032):主機啟用中繼時多帶 `relay_key_hash`、`host_fingerprint`、`relay_url`、`pairing_app_key` 四個選填欄位;
//! 沒啟用時輸出與加這個功能之前逐字相同;舊 app 只取 address 與 code,照常配對。

use crate::support::HANG_LIMIT;
use std::path::Path;
use std::time::SystemTime;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::relay::{Pairing, PairingStore, RelayKey};
use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};
use sha2::{Digest, Sha256};

const ADDRESS: &str = "https://studio.example-tailnet.ts.net";
const ADDRESS_ENCODED: &str = "https%3A%2F%2Fstudio.example-tailnet.ts.net";
const KEY: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn run_pair(state_directory: &Path) -> String {
    run_pair_at(state_directory, ADDRESS)
}

fn run_pair_at(state_directory: &Path, address: &str) -> String {
    crate::support::pair_first_device(state_directory);
    let arguments = ["pair", "--address", address, "--state-dir", &state_directory.to_string_lossy()].map(str::to_owned);
    management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now()).unwrap()
}

fn enable_relay(state_directory: &Path) {
    enable_relay_at(state_directory, "https://relay.example");
}

fn enable_relay_at(state_directory: &Path, relay_url: &str) {
    let pairing = Pairing {
        key: RelayKey::parse(KEY).unwrap(),
        relay_url: relay_url.to_owned(),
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
    let rendered = QrCode::with_error_correction_level(invitation.as_bytes(), EcLevel::L)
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
fn without_relay_only_the_approval_hint_is_added_to_the_output() {
    let state = tempfile::tempdir().unwrap();

    let output = run_pair(state.path());

    let code = code_of(&link_of(&output));
    let hint = "Approve the new device on a paired device. To approve it from this terminal, run `purrdr pair --wait` instead.\n";
    assert_eq!(output, legacy_output(&code) + hint);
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
    // 配對用 app 金鑰每次隨機:取出來確認格式(base64url,43 字元,解成 32 bytes),雜湊進房間清單。
    let compact_key = link.split("&ak=").nth(1).expect("連結帶配對用 app 金鑰").to_owned();
    assert_eq!(compact_key.len(), 43, "{link}");
    let pairing_app_key = hex(&URL_SAFE_NO_PAD.decode(&compact_key).unwrap());
    assert_eq!(pairing_app_key.len(), 64, "{link}");
    // 精簡格式(QR 變小):欄位名縮短、金鑰與指紋用 base64url、中繼網址省略 https://、address 的 `:` `/` 不編碼。
    let expected = format!(
        "purrdr://pair?address={ADDRESS}&code={code}&rk={}&hf={}&ru=relay.example&ak={compact_key}",
        URL_SAFE_NO_PAD.encode(unhex(&key_hash)),
        URL_SAFE_NO_PAD.encode(unhex(&fingerprint)),
    );
    assert_eq!(link, expected);
    let listed = purrdr_host_service::device_store::DeviceStore::new(state.path())
        .app_keys(SystemTime::now())
        .unwrap();
    assert!(listed.iter().any(|entry| entry.hash == hex(&Sha256::digest(unhex(&pairing_app_key)))));
    // QR 的內容就是這條連結。
    let qr = QrCode::with_error_correction_level(expected.as_bytes(), EcLevel::L)
        .unwrap()
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    assert!(output.starts_with(&format!("{qr}\n")), "QR 沒有帶中繼欄位");
    assert!(!output.contains(KEY), "輸出不能含金鑰");
}

/// 帶中繼欄位的 QR 要放得進常見的終端機視窗:舊格式連結約 400 位元組(version 16,44 列 × 89 欄)太大,頂端被切掉就掃不了。
/// 精簡格式約 260 位元組、糾錯等級 L,是 version 10(33 列 × 65 欄)。用實際長度的位址與中繼網址量。
#[test]
fn with_relay_the_qr_fits_in_a_typical_terminal_window() {
    let state = tempfile::tempdir().unwrap();
    enable_relay_at(state.path(), "https://purrdr-relay.lean-lean.workers.dev");
    std::fs::write(
        state.path().join("host-identity.json"),
        format!(r#"{{"noise_secret":"{}","signing_seed":"{}"}}"#, "42".repeat(32), "17".repeat(32)),
    )
    .unwrap();

    let output = run_pair_at(state.path(), "https://ray-mac-mini.tail2750c0.ts.net:9443");

    let qr_lines = output
        .lines()
        .take_while(|line| !line.starts_with("Scan with"))
        .filter(|line| !line.is_empty())
        .count();
    let qr_columns = output.lines().next().unwrap().chars().count();
    assert!(qr_lines <= 34, "QR 有 {qr_lines} 列,終端機視窗放不下");
    assert!(qr_columns <= 66, "QR 有 {qr_columns} 欄,終端機放不下");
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

fn write_identity(state_directory: &Path) {
    std::fs::write(
        state_directory.join("host-identity.json"),
        format!(r#"{{"noise_secret":"{}","signing_seed":"{}"}}"#, "42".repeat(32), "17".repeat(32)),
    )
    .unwrap();
}

fn published_list(hashes: &[String]) -> String {
    let keys: Vec<String> = hashes.iter().map(|hash| format!(r#"{{"hash":"{hash}","scope":"pairing"}}"#)).collect();
    format!(r#"{{"type":"app_keys","v":1,"keys":[{}]}}"#, keys.join(","))
}

#[test]
fn pair_waits_until_the_running_service_has_pushed_the_pairing_key_to_the_room() {
    let state = tempfile::tempdir().unwrap();
    enable_relay(state.path());
    write_identity(state.path());
    let published = state.path().join(purrdr_host_service::relay::published_keys::FILE);
    std::fs::write(&published, published_list(&[])).unwrap();
    let service = {
        let directory = state.path().to_owned();
        let published = published.clone();
        std::thread::spawn(move || {
            let store = purrdr_host_service::device_store::DeviceStore::new(&directory);
            let deadline = std::time::Instant::now() + HANG_LIMIT;
            while std::time::Instant::now() < deadline {
                let pairing_hashes: Vec<String> = store
                    .app_keys(SystemTime::now())
                    .unwrap()
                    .into_iter()
                    .filter(|entry| entry.scope == purrdr_host_service::device_store::AppKeyScope::Pairing)
                    .map(|entry| entry.hash)
                    .collect();
                if !pairing_hashes.is_empty() {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    std::fs::write(&published, published_list(&pairing_hashes)).unwrap();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        })
    };

    let output = run_pair(state.path());
    let pairing_app_key = crate::support::relay_app::pairing_app_key_of_link(&link_of(&output));
    let seen_by_the_room = std::fs::read_to_string(&published).unwrap();

    assert!(
        seen_by_the_room.contains(&hex(&Sha256::digest(unhex(&pairing_app_key)))),
        "QR 印出來時,配對用金鑰必須已經推到房間"
    );
    service.join().unwrap();
}

#[test]
fn pair_does_not_wait_when_no_service_is_connected_to_the_relay() {
    let state = tempfile::tempdir().unwrap();
    enable_relay(state.path());
    write_identity(state.path());

    let output = run_pair(state.path());

    // 若它仍去等金鑰,等不到會印出這句提醒。
    assert!(!output.contains("has not confirmed the pairing key"), "沒有連著中繼的服務不必等:\n{output}");
}

#[test]
fn waiting_for_a_published_key_gives_up_after_the_timeout() {
    use purrdr_host_service::relay::published_keys;
    use std::time::Duration;
    let state = tempfile::tempdir().unwrap();
    std::fs::write(state.path().join(published_keys::FILE), published_list(&[])).unwrap();

    assert!(!published_keys::wait_for(
        state.path(),
        "abc",
        Duration::from_millis(100),
        Duration::from_millis(10)
    ));
    std::fs::write(state.path().join(published_keys::FILE), published_list(&["abc".to_owned()])).unwrap();
    assert!(published_keys::wait_for(
        state.path(),
        "abc",
        Duration::from_millis(100),
        Duration::from_millis(10)
    ));
}
