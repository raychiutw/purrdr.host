//! 主機上的 `purrdr relay` 指令(raychiutw/purrdr.host#219):設定、查看與移除中繼配對，輸出不含金鑰。

use std::path::Path;
use std::time::SystemTime;

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::relay::PairingStore;

const KEY: &str = "ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56";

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

const ENDPOINTS: &str = "--ticket-endpoint https://backend.example/v1/relay/host-ticket --relay-endpoint wss://relay.example";

#[test]
fn relay_set_status_and_remove() {
    let directory = tempfile::tempdir().unwrap();
    assert!(run("relay status", directory.path()).unwrap().contains("No relay pairing"));

    let set = run_with_stdin(&format!("relay set --key-stdin {ENDPOINTS}"), directory.path(), &format!("{KEY}\n")).unwrap();
    assert!(!set.contains(KEY));
    let stored = PairingStore::new(directory.path()).load().unwrap().expect("存下配對");
    assert_eq!(stored.key, KEY);

    let status = run("relay status", directory.path()).unwrap();
    assert!(status.contains("key hash") && status.contains("wss://relay.example"));
    assert!(!status.contains(KEY), "status 不印金鑰:{status}");

    run("relay remove", directory.path()).unwrap();
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
    assert!(run("relay remove", directory.path()).unwrap().contains("No relay pairing"));

    let audit = std::fs::read_to_string(directory.path().join("logs/audit.log")).unwrap();
    assert!(audit.contains(r#""action":"set""#) && audit.contains(r#""action":"removed""#));
    assert!(!audit.contains(KEY));
}

#[cfg(unix)]
#[test]
fn the_pairing_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    run_with_stdin(
        "relay set --key-stdin --ticket-endpoint https://b.example/t --relay-endpoint wss://r.example",
        directory.path(),
        &format!("{KEY}\n"),
    )
    .unwrap();
    let mode = std::fs::metadata(directory.path().join("relay-pairing.json")).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "只有本人可讀:{mode:o}");
}

#[test]
fn relay_set_rejects_invalid_values_and_missing_arguments() {
    let directory = tempfile::tempdir().unwrap();
    let endpoints = "--ticket-endpoint https://b.example/t --relay-endpoint wss://r.example";
    for (text, stdin) in [
        (format!("relay set --key-stdin {endpoints}"), "short\n".to_owned()),
        (
            "relay set --key-stdin --ticket-endpoint http://b.example/t --relay-endpoint wss://r.example".to_owned(),
            format!("{KEY}\n"),
        ),
        ("relay set --key-stdin".to_owned(), format!("{KEY}\n")),
        (format!("relay set {endpoints}"), format!("{KEY}\n")),
        ("relay".to_owned(), String::new()),
        ("relay frobnicate".to_owned(), String::new()),
    ] {
        assert!(run_with_stdin(&text, directory.path(), &stdin).is_err(), "{text}");
    }
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
}

#[test]
fn the_key_is_read_from_stdin_and_surrounding_whitespace_is_ignored() {
    let directory = tempfile::tempdir().unwrap();
    for stdin in [
        KEY.to_owned(),
        format!("{KEY}\n"),
        format!("  {KEY}\r\n"),
        format!("{KEY}\nignored second line\n"),
    ] {
        run_with_stdin(&format!("relay set --key-stdin {ENDPOINTS}"), directory.path(), &stdin).unwrap();
        assert_eq!(PairingStore::new(directory.path()).load().unwrap().unwrap().key, KEY, "{stdin:?}");
        PairingStore::new(directory.path()).remove().unwrap();
    }
}

#[test]
fn an_empty_stdin_or_a_bad_key_is_refused_without_echoing_what_was_given() {
    let directory = tempfile::tempdir().unwrap();
    let wrong = "not-a-valid-key-SECRET-VALUE";
    for stdin in ["", "\n", wrong] {
        let error = run_with_stdin(&format!("relay set --key-stdin {ENDPOINTS}"), directory.path(), stdin).unwrap_err();
        assert!(!error.contains("SECRET-VALUE") && !error.contains(KEY), "{error}");
    }
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
}

#[test]
fn a_key_given_as_a_command_line_argument_is_refused_and_never_echoed() {
    // 命令列參數會出現在行程清單與 shell 歷史:不收,而且錯誤訊息不能把那個值印出來。
    let directory = tempfile::tempdir().unwrap();
    let error = run(&format!("relay set --key {KEY} {ENDPOINTS}"), directory.path()).unwrap_err();
    assert!(error.contains("--key-stdin"), "要告訴使用者改用什麼:{error}");
    assert!(!error.contains(KEY), "{error}");
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none(), "被拒絕就不能寫入");
}

#[test]
fn the_usage_text_points_to_stdin_not_a_key_argument() {
    let usage = run("relay", tempfile::tempdir().unwrap().path()).unwrap_err();
    assert!(usage.contains("--key-stdin"), "{usage}");
    assert!(!usage.contains("--key <"), "{usage}");
}
