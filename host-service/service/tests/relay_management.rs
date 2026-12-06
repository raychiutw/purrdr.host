//! 主機上的 `purrdr relay` 指令(raychiutw/purrdr.host#219):設定、查看與移除中繼配對，輸出不含金鑰。

use std::path::Path;
use std::time::SystemTime;

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::relay::PairingStore;

const KEY: &str = "ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56ef56";

fn run(text: &str, state_directory: &Path) -> Result<String, String> {
    let mut arguments: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    arguments.extend(["--state-dir".to_owned(), state_directory.to_string_lossy().into_owned()]);
    management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now())
}

#[test]
fn relay_set_status_and_remove() {
    let directory = tempfile::tempdir().unwrap();
    assert!(run("relay status", directory.path()).unwrap().contains("No relay pairing"));

    let set = run(
        &format!("relay set --key {KEY} --ticket-endpoint https://backend.example/v1/relay/host-ticket --relay-endpoint wss://relay.example"),
        directory.path(),
    )
    .unwrap();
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
    run(
        &format!("relay set --key {KEY} --ticket-endpoint https://b.example/t --relay-endpoint wss://r.example"),
        directory.path(),
    )
    .unwrap();
    let mode = std::fs::metadata(directory.path().join("relay-pairing.json")).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "只有本人可讀:{mode:o}");
}

#[test]
fn relay_set_rejects_invalid_values_and_missing_arguments() {
    let directory = tempfile::tempdir().unwrap();
    for text in [
        "relay set --key short --ticket-endpoint https://b.example/t --relay-endpoint wss://r.example".to_owned(),
        format!("relay set --key {KEY} --ticket-endpoint http://b.example/t --relay-endpoint wss://r.example"),
        format!("relay set --key {KEY}"),
        "relay".to_owned(),
        "relay frobnicate".to_owned(),
    ] {
        assert!(run(&text, directory.path()).is_err(), "{text}");
    }
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
}
