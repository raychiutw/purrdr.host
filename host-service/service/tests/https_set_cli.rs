//! 以真實的執行檔跑 `purrdr https set <位址>`(raychiutw/purrdr.host#421、ADR-0036):
//! 位址格式檢查、金鑰與紀錄、寫入 HTTPS 位址、私鑰檔權限。

use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const BINARY: &str = env!("CARGO_BIN_EXE_purrdr-host-service");

/// 家目錄與狀態資料夾都指到暫存資料夾:萬一誤啟動服務也不碰真的家目錄。
fn run(arguments: &[&str], home: &Path) -> Output {
    Command::new(BINARY)
        .args(arguments)
        .args(["--state-dir", &home.join("state").to_string_lossy()])
        .env("HOME", home)
        .env("USERPROFILE", home)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn state(home: &Path) -> std::path::PathBuf {
    home.join("state")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn config(home: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(state(home).join("config.json")).unwrap()).unwrap()
}

fn record(home: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(state(home).join("https.json")).unwrap()).unwrap()
}

fn files_in_state(home: &Path) -> Vec<String> {
    std::fs::read_dir(state(home))
        .map(|entries| entries.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default()
}

#[test]
fn set_writes_the_address_a_record_with_the_default_port_and_a_key() {
    let home = tempfile::tempdir().unwrap();

    let output = run(&["https", "set", "https://203.0.113.5:47821"], home.path());

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(config(home.path())["https_address"], "https://203.0.113.5:47821");
    let record = record(home.path());
    assert_eq!(record["listen_port"], 47821);
    assert_eq!(record["mode"], "listener");
    assert_eq!(record["https_address"], "https://203.0.113.5:47821", "舊版的 off 以它比對 config.json");
    let fingerprint = purrdr_host_service::https::tls_fingerprint(&state(home.path())).unwrap().expect("有 TLS 指紋");
    assert_eq!(fingerprint.len(), 43, "SHA-256 的 base64url(無填充)");
    let printed = text(&output.stdout);
    assert!(printed.contains(&fingerprint), "{printed}");
    assert!(printed.contains("47821"), "要提醒開哪個埠:{printed}");
}

#[test]
fn set_without_a_scheme_means_https_and_keeps_the_other_config_fields() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(state(home.path())).unwrap();
    std::fs::write(state(home.path()).join("config.json"), json!({"other": 7}).to_string()).unwrap();

    let output = run(&["https", "set", "host.example.com:8443"], home.path());

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(config(home.path())["https_address"], "https://host.example.com:8443");
    assert_eq!(config(home.path())["other"], 7);
}

#[test]
fn set_accepts_a_bracketed_ipv6_address_with_a_port() {
    let home = tempfile::tempdir().unwrap();

    let output = run(&["https", "set", "https://[2001:db8::1]:8443"], home.path());

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(config(home.path())["https_address"], "https://[2001:db8::1]:8443");
}

#[test]
fn an_address_with_another_scheme_is_rejected_with_a_message_that_asks_for_https() {
    for address in ["http://host.example.com", "HTTP://host.example.com:8080", "wss://host.example.com"] {
        let home = tempfile::tempdir().unwrap();

        let output = run(&["https", "set", address], home.path());

        assert!(!output.status.success(), "{address:?} 應該失敗");
        assert!(
            text(&output.stderr).contains("only https:// is supported"),
            "{address:?}:{}",
            text(&output.stderr)
        );
    }
}

#[test]
fn a_badly_formed_address_fails_and_changes_nothing() {
    for address in [
        "http://host.example.com",
        "ftp://host.example.com",
        "https://host.example.com/path",
        "https://host.example.com/",
        "https://host.example.com?x=1",
        "https://host.example.com#frag",
        "https://host.example.com:0",
        "https://host.example.com:70000",
        "https://host.example.com:abc",
        "https://user@host.example.com",
        "https://",
        "https://bad host",
        "https://::1",
        "https://[::1",
        "",
    ] {
        let home = tempfile::tempdir().unwrap();

        let output = run(&["https", "set", address], home.path());

        assert!(!output.status.success(), "{address:?} 應該失敗");
        assert!(!text(&output.stderr).is_empty(), "{address:?} 要有說明");
        assert!(
            files_in_state(home.path()).is_empty(),
            "{address:?} 不該改任何東西:{:?}",
            files_in_state(home.path())
        );
    }
}

#[test]
fn setting_again_keeps_the_key_and_a_failed_set_keeps_the_previous_address() {
    let home = tempfile::tempdir().unwrap();
    run(&["https", "set", "https://203.0.113.5"], home.path());
    let first = purrdr_host_service::https::tls_fingerprint(&state(home.path())).unwrap();

    let failed = run(&["https", "set", "http://nope"], home.path());
    assert!(!failed.status.success());
    assert_eq!(config(home.path())["https_address"], "https://203.0.113.5");

    run(&["https", "set", "https://198.51.100.7:9000"], home.path());
    run(&["https", "remove", "https://203.0.113.5"], home.path());
    assert_eq!(config(home.path())["https_address"], "https://198.51.100.7:9000");
    assert_eq!(
        purrdr_host_service::https::tls_fingerprint(&state(home.path())).unwrap(),
        first,
        "換位址不換金鑰"
    );
}

#[cfg(unix)]
#[test]
fn the_private_key_file_is_readable_only_by_the_owner() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    run(&["https", "set", "https://203.0.113.5"], home.path());

    let keys: Vec<_> = files_in_state(home.path()).into_iter().filter(|name| name.contains("key")).collect();

    assert!(!keys.is_empty(), "要有私鑰檔");
    for key in keys {
        let mode = std::fs::metadata(state(home.path()).join(&key)).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{key} 權限是 {mode:o}");
    }
}

fn fingerprint_of_state(home: &Path) -> Option<String> {
    purrdr_host_service::https::tls_fingerprint(&state(home)).unwrap()
}

#[test]
fn set_with_a_listen_port_listens_there_while_the_address_stays_what_the_user_typed() {
    let home = tempfile::tempdir().unwrap();

    let output = run(&["https", "set", "https://203.0.113.5:443", "--listen-port", "9443"], home.path());

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(record(home.path())["listen_port"], 9443);
    assert_eq!(config(home.path())["https_address"], "https://203.0.113.5:443");
    let printed = text(&output.stdout);
    assert!(printed.contains("9443") && !printed.contains("47821"), "要提醒開的是 9443:{printed}");
}

#[test]
fn set_rejects_a_bad_listen_port() {
    for port in ["0", "70000", "abc"] {
        let home = tempfile::tempdir().unwrap();

        let output = run(&["https", "set", "https://203.0.113.5", "--listen-port", port], home.path());

        assert!(!output.status.success(), "{port}");
        assert!(files_in_state(home.path()).is_empty(), "{port}");
    }
}

#[test]
fn set_with_public_ca_stores_only_the_address_and_creates_no_key() {
    let home = tempfile::tempdir().unwrap();

    let output = run(&["https", "set", "https://host.example.com", "--public-ca"], home.path());

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(config(home.path())["https_address"], "https://host.example.com");
    assert_eq!(record(home.path())["mode"], "public_ca");
    assert!(record(home.path()).get("listen_port").is_none(), "不開監聽就不記埠");
    assert!(!files_in_state(home.path()).iter().any(|name| name.contains("key")), "不需要私鑰");
    assert_eq!(fingerprint_of_state(home.path()), None, "QR 不帶指紋");
    assert!(!text(&output.stdout).to_lowercase().contains("firewall"), "不開監聽就不必提醒開埠");
}

#[test]
fn public_ca_and_listen_port_cannot_be_combined() {
    let home = tempfile::tempdir().unwrap();

    let output = run(
        &["https", "set", "https://host.example.com", "--public-ca", "--listen-port", "9000"],
        home.path(),
    );

    assert!(!output.status.success());
    assert!(files_in_state(home.path()).is_empty());
}

#[test]
fn off_removes_the_record_and_clears_the_address_it_wrote() {
    let home = tempfile::tempdir().unwrap();
    run(&["https", "set", "https://203.0.113.5"], home.path());

    let output = run(&["https", "off"], home.path());

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(!state(home.path()).join("https.json").exists(), "不再監聽");
    assert!(config(home.path()).get("https_address").is_none());
    assert_eq!(fingerprint_of_state(home.path()), None);
}

#[test]
fn off_keeps_an_address_that_someone_else_changed() {
    let home = tempfile::tempdir().unwrap();
    run(&["https", "set", "https://203.0.113.5"], home.path());
    let mut changed = config(home.path());
    changed["https_address"] = json!("https://host.tailnet.ts.net");
    std::fs::write(state(home.path()).join("config.json"), changed.to_string()).unwrap();

    let output = run(&["https", "off"], home.path());

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(!state(home.path()).join("https.json").exists());
    assert_eq!(config(home.path())["https_address"], "https://host.tailnet.ts.net");
}

#[test]
fn off_also_clears_a_public_ca_address_and_is_harmless_when_nothing_is_set() {
    let home = tempfile::tempdir().unwrap();
    run(&["https", "set", "https://host.example.com", "--public-ca"], home.path());

    assert!(run(&["https", "off"], home.path()).status.success());
    assert!(config(home.path()).get("https_address").is_none());

    let again = run(&["https", "off"], home.path());
    assert!(again.status.success(), "{}", text(&again.stderr));
}

#[test]
fn setting_again_after_off_keeps_the_same_fingerprint() {
    let home = tempfile::tempdir().unwrap();
    run(&["https", "set", "https://203.0.113.5"], home.path());
    let before = fingerprint_of_state(home.path());
    run(&["https", "off"], home.path());

    run(&["https", "set", "https://203.0.113.5"], home.path());

    assert_eq!(fingerprint_of_state(home.path()), before);
}

#[test]
fn status_reports_not_configured() {
    let home = tempfile::tempdir().unwrap();

    let output = run(&["https", "status"], home.path());

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("not configured"), "{}", text(&output.stdout));
}

#[test]
fn status_reports_address_port_fingerprint_and_whether_it_is_listening() {
    let home = tempfile::tempdir().unwrap();
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port().to_string();
    run(&["https", "set", "https://203.0.113.5:443", "--listen-port", &port], home.path());
    let fingerprint = fingerprint_of_state(home.path()).unwrap();

    let listening = text(&run(&["https", "status"], home.path()).stdout);
    drop(occupied);
    let not_listening = text(&run(&["https", "status"], home.path()).stdout);

    for printed in [&listening, &not_listening] {
        assert!(
            printed.contains("https://203.0.113.5:443") && printed.contains(&port) && printed.contains(&fingerprint),
            "{printed}"
        );
    }
    assert!(listening.contains("Listening:      yes"), "{listening}");
    assert!(not_listening.contains("Listening:      no"), "{not_listening}");
}

#[test]
fn status_reports_public_ca_without_a_fingerprint() {
    let home = tempfile::tempdir().unwrap();
    run(&["https", "set", "https://host.example.com", "--public-ca"], home.path());

    let printed = text(&run(&["https", "status"], home.path()).stdout);

    assert!(printed.contains("https://host.example.com") && printed.contains("public CA"), "{printed}");
    assert!(!printed.contains("Listening:      yes"), "{printed}");
}

#[test]
fn rotate_changes_the_fingerprint_and_says_devices_must_pair_again() {
    let home = tempfile::tempdir().unwrap();
    run(&["https", "set", "https://203.0.113.5"], home.path());
    let before = fingerprint_of_state(home.path()).unwrap();

    let output = run(&["https", "rotate"], home.path());

    assert!(output.status.success(), "{}", text(&output.stderr));
    let after = fingerprint_of_state(home.path()).unwrap();
    assert_ne!(after, before);
    let printed = text(&output.stdout);
    assert!(
        printed.contains(&after) && printed.contains("pair again: run `purrdr pair --wait`"),
        "{printed}"
    );
}

#[test]
fn rotate_needs_a_listening_setup() {
    let home = tempfile::tempdir().unwrap();
    assert!(!run(&["https", "rotate"], home.path()).status.success());

    run(&["https", "set", "https://host.example.com", "--public-ca"], home.path());
    assert!(!run(&["https", "rotate"], home.path()).status.success());
}

#[test]
fn set_without_an_address_outside_a_terminal_explains_the_usage_and_changes_nothing() {
    let home = tempfile::tempdir().unwrap();

    let output = run(&["https", "set"], home.path());

    assert!(!output.status.success());
    let message = text(&output.stderr);
    assert!(message.contains("the address is missing"), "{message}");
    assert!(message.contains("usage: purrdr https set [<host or IP>[:<port>]]"), "{message}");
    assert!(files_in_state(home.path()).is_empty());
}
