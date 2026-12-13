//! 主機上的 `purrdr relay` 指令(raychiutw/purrdr.host#219、#331):以設定碼設定、查看與移除中繼，輸出不含金鑰。

use std::path::Path;
use std::time::SystemTime;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::relay::PairingStore;
use sha2::{Digest, Sha256};

const KEY: &str = "ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56";
const RELAY_URL: &str = "https://purrdr-relay.example.workers.dev";

/// 依 ADR-0032 組設定碼:`purrdr-relay-v1:` + base64url(金鑰 ∥ 網址 ∥ SHA-256(金鑰 ∥ 網址)前 4 bytes)。
fn setup_code(key_hex: &str, url: &str) -> String {
    let mut signed: Vec<u8> = (0..32)
        .map(|index| u8::from_str_radix(&key_hex[index * 2..index * 2 + 2], 16).unwrap())
        .collect();
    signed.extend_from_slice(url.as_bytes());
    let checksum = Sha256::digest(&signed);
    signed.extend_from_slice(&checksum[..4]);
    format!("purrdr-relay-v1:{}", URL_SAFE_NO_PAD.encode(signed))
}

fn run(text: &str, state_directory: &Path) -> Result<String, String> {
    run_with_stdin(text, state_directory, "")
}

fn run_with_stdin(text: &str, state_directory: &Path, stdin: &str) -> Result<String, String> {
    let mut arguments: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    arguments.extend(["--state-dir".to_owned(), state_directory.to_string_lossy().into_owned()]);
    management::run_with_input(
        &arguments,
        Platform::current(),
        &SocketEnvironment::default(),
        SystemTime::now(),
        &mut std::io::Cursor::new(stdin.as_bytes().to_vec()),
    )
}

fn set(stdin: &str, state_directory: &Path) -> Result<String, String> {
    run_with_stdin("relay set", state_directory, stdin)
}

#[test]
fn relay_set_status_and_remove() {
    let directory = tempfile::tempdir().unwrap();
    assert!(run("relay status", directory.path()).unwrap().contains("No relay pairing"));

    let output = set(&format!("{}\n", setup_code(KEY, RELAY_URL)), directory.path()).unwrap();
    assert!(!output.contains(KEY));
    let stored = PairingStore::new(directory.path()).load().unwrap().expect("存下配對");
    assert_eq!(stored.key.as_str(), KEY);
    assert_eq!(stored.relay_url, RELAY_URL);

    let status = run("relay status", directory.path()).unwrap();
    assert!(status.contains("key hash") && status.contains(RELAY_URL));
    assert!(!status.contains(KEY), "status 不印金鑰:{status}");

    run("relay remove", directory.path()).unwrap();
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
    assert!(run("relay remove", directory.path()).unwrap().contains("No relay pairing"));

    let audit = std::fs::read_to_string(directory.path().join("logs/audit.log")).unwrap();
    assert!(audit.contains(r#""action":"set""#) && audit.contains(r#""action":"removed""#));
    assert!(!audit.contains(KEY) && !audit.contains(RELAY_URL));
}

#[test]
fn the_setup_code_tolerates_whitespace_padding_and_a_byte_order_mark() {
    let directory = tempfile::tempdir().unwrap();
    let code = setup_code(KEY, RELAY_URL);
    for stdin in [
        code.clone(),
        format!("{code}\n"),
        format!("  {code}\r\n"),
        format!("\u{feff}{code}\r\n"),
        format!("{code}\nignored second line\n"),
        format!("{code}==\n"),
    ] {
        set(&stdin, directory.path()).unwrap_or_else(|error| panic!("{stdin:?}: {error}"));
        let stored = PairingStore::new(directory.path()).load().unwrap().unwrap();
        assert_eq!((stored.key.as_str(), stored.relay_url.as_str()), (KEY, RELAY_URL), "{stdin:?}");
        PairingStore::new(directory.path()).remove().unwrap();
    }
}

#[test]
fn a_port_in_the_relay_url_is_kept() {
    let directory = tempfile::tempdir().unwrap();
    set(&setup_code(KEY, "https://relay.example:8443"), directory.path()).unwrap();
    assert_eq!(
        PairingStore::new(directory.path()).load().unwrap().unwrap().relay_url,
        "https://relay.example:8443"
    );
}

#[test]
fn bad_setup_codes_are_refused_with_a_fixed_reason_and_nothing_is_stored() {
    let directory = tempfile::tempdir().unwrap();
    let valid = setup_code(KEY, RELAY_URL);
    let payload = valid.strip_prefix("purrdr-relay-v1:").unwrap();
    let flipped_checksum = {
        let mut bytes = URL_SAFE_NO_PAD.decode(payload).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        format!("purrdr-relay-v1:{}", URL_SAFE_NO_PAD.encode(bytes))
    };
    let cases = [
        ("", "no setup code"),
        ("\n", "no setup code"),
        (KEY, "not a Purrdr relay setup code"),
        ("Purrdr-Relay-V1:AAAA", "not a Purrdr relay setup code"),
        ("purrdr-relay-v2:AAAA", "newer"),
        ("purrdr-relay-v10:AAAA", "newer"),
        ("purrdr-relay-v1:@@@@", "damaged"),
        ("purrdr-relay-v1:AAAA", "damaged"),
        (&valid[..valid.len() - 8], "checksum"),
        (&flipped_checksum, "checksum"),
        (&setup_code(KEY, "http://relay.example"), "relay service address"),
        (&setup_code(KEY, "https://relay.example/path"), "relay service address"),
        (&setup_code(KEY, "https://user:pw@relay.example"), "relay service address"),
        (&setup_code(KEY, "wss://relay.example"), "relay service address"),
    ];
    for (stdin, reason) in cases {
        let error = set(stdin, directory.path()).unwrap_err();
        assert!(error.contains(reason), "{stdin:?}: {error}");
        assert!(
            !error.contains(KEY) && !error.contains(payload) && !error.contains(RELAY_URL),
            "訊息不含設定碼內容:{error}"
        );
        assert!(PairingStore::new(directory.path()).load().unwrap().is_none(), "{stdin:?}");
    }
    assert!(!directory.path().join("relay-pairing.json").exists());
}

#[test]
fn the_old_options_and_a_code_argument_are_refused_without_storing_or_echoing_anything() {
    let directory = tempfile::tempdir().unwrap();
    let code = setup_code(KEY, RELAY_URL);
    for text in [
        "relay set --key-stdin --ticket-endpoint https://backend.example/t".to_owned(),
        "relay set --key-stdin".to_owned(),
        "relay set --ticket-endpoint https://backend.example/t".to_owned(),
        format!("relay set --key {KEY}"),
        format!("relay set --key={KEY}"),
        format!("relay set --setup-code {code}"),
        format!("relay set --setup-code={code}"),
    ] {
        let error = run_with_stdin(&text, directory.path(), &format!("{code}\n")).unwrap_err();
        assert!(error.contains("setup code"), "要說明改用設定碼:{error}");
        assert!(!error.contains(KEY) && !error.contains(&code) && !error.contains("backend.example"), "{error}");
    }
    let error = run_with_stdin(&format!("relay set {code}"), directory.path(), &format!("{code}\n")).unwrap_err();
    assert!(error.contains("setup code") && !error.contains(&code), "{error}");
    assert!(!directory.path().join("relay-pairing.json").exists(), "被拒絕就不能寫入");
}

#[test]
fn the_usage_text_no_longer_mentions_the_old_options() {
    let usage = run("relay", tempfile::tempdir().unwrap().path()).unwrap_err();
    assert!(usage.contains("relay set|remove|status"), "{usage}");
    assert!(!usage.contains("--key-stdin") && !usage.contains("--ticket-endpoint"), "{usage}");
}

#[test]
fn an_old_format_file_is_ignored_and_status_asks_for_a_new_setup_code() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("relay-pairing.json");
    let old = format!(r#"{{"key":"{KEY}","ticket_endpoint":"https://backend.example/t"}}"#);
    std::fs::write(&file, &old).unwrap();

    assert!(PairingStore::new(directory.path()).load().unwrap().is_none(), "舊格式視為沒有設定");
    let status = run("relay status", directory.path()).unwrap();
    assert!(status.contains("old format") && status.contains("relay set"), "{status}");
    assert!(!status.contains(KEY) && !status.contains("backend.example"), "{status}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), old, "讀取不改寫舊檔");

    set(&setup_code(KEY, RELAY_URL), directory.path()).unwrap();
    assert_eq!(
        PairingStore::new(directory.path()).load().unwrap().unwrap().relay_url,
        RELAY_URL,
        "設定碼設定後取代舊檔"
    );
}

#[test]
fn a_malformed_pairing_file_is_an_error_not_a_pairing() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("relay-pairing.json"), b"{not json").unwrap();
    assert!(PairingStore::new(directory.path()).load().is_err());
    assert!(run("relay status", directory.path()).is_err());
}

#[cfg(unix)]
#[test]
fn the_pairing_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    set(&setup_code(KEY, RELAY_URL), directory.path()).unwrap();
    let mode = std::fs::metadata(directory.path().join("relay-pairing.json")).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "只有本人可讀:{mode:o}");
}

#[test]
fn set_only_options_are_refused_on_other_commands() {
    let directory = tempfile::tempdir().unwrap();
    set(&setup_code(KEY, RELAY_URL), directory.path()).unwrap();
    for text in [
        "relay remove --key-stdin",
        "relay status --ticket-endpoint https://b.example/t",
        "pair --key-stdin",
        "relay frobnicate",
        "relay",
    ] {
        assert!(run(text, directory.path()).is_err(), "{text}");
    }
    assert!(PairingStore::new(directory.path()).load().unwrap().is_some(), "被拒絕的 remove 不能真的移除");
}
