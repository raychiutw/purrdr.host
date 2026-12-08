//! 主機上的 `purrdr relay` 指令(raychiutw/purrdr.host#219):設定、查看與移除中繼配對金鑰，輸出不含金鑰。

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
    assert_eq!(stored.key.as_str(), KEY);

    let status = run("relay status", directory.path()).unwrap();
    assert!(status.contains("key hash") && status.contains("backend.example"));
    assert!(!status.contains(KEY), "status 不印金鑰:{status}");

    run("relay remove", directory.path()).unwrap();
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
    assert!(run("relay remove", directory.path()).unwrap().contains("No relay pairing"));

    let audit = std::fs::read_to_string(directory.path().join("logs/audit.log")).unwrap();
    assert!(audit.contains(r#""action":"set""#) && audit.contains(r#""action":"removed""#));
    assert!(!audit.contains(KEY));
}

#[test]
fn an_old_pairing_file_with_relay_endpoint_loads_and_is_not_rewritten() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("relay-pairing.json");
    // 舊檔:帶已移除的 relay_endpoint(連值不合格也要略過),也包含新檔不帶該欄位的情況。
    for old in [
        format!(r#"{{"key":"{KEY}","ticket_endpoint":"https://backend.example/t","relay_endpoint":"wss://relay.example"}}"#),
        format!(r#"{{"key":"{KEY}","ticket_endpoint":"https://backend.example/t","relay_endpoint":"https://old.example"}}"#),
        format!(r#"{{"key":"{KEY}","ticket_endpoint":"https://backend.example/t"}}"#),
    ] {
        std::fs::write(&file, &old).unwrap();
        let loaded = PairingStore::new(directory.path()).load().unwrap().expect("舊檔讀得到");
        assert_eq!(loaded.key.as_str(), KEY);
        assert_eq!(loaded.ticket_endpoint, "https://backend.example/t");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), old, "讀取不改寫舊檔");
    }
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
        assert_eq!(PairingStore::new(directory.path()).load().unwrap().unwrap().key.as_str(), KEY, "{stdin:?}");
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

#[test]
fn the_equals_form_of_the_key_argument_is_refused_without_echoing_it_too() {
    // `--key=<hex>` 不能掉進「unknown argument」把整個參數(含金鑰)印出來。
    let directory = tempfile::tempdir().unwrap();
    let error = run(&format!("relay set --key={KEY} {ENDPOINTS}"), directory.path()).unwrap_err();
    assert!(error.contains("--key-stdin"), "{error}");
    assert!(!error.contains(KEY), "{error}");
    assert!(PairingStore::new(directory.path()).load().unwrap().is_none());
}

#[test]
fn a_byte_order_mark_in_front_of_the_key_is_ignored() {
    // Windows 的記事本或 Get-Content 存出來的檔案開頭可能有 BOM:不能讓人看到「不是 64 個 hex」卻看不出原因。
    let directory = tempfile::tempdir().unwrap();
    run_with_stdin(&format!("relay set --key-stdin {ENDPOINTS}"), directory.path(), &format!("\u{feff}{KEY}\r\n")).unwrap();
    assert_eq!(PairingStore::new(directory.path()).load().unwrap().unwrap().key.as_str(), KEY);
}

#[test]
fn set_only_options_are_refused_where_they_would_be_silently_ignored() {
    let directory = tempfile::tempdir().unwrap();
    let set = format!("relay set --key-stdin {ENDPOINTS}");
    run_with_stdin(&set, directory.path(), &format!("{KEY}\n")).unwrap();
    for text in [
        "relay remove --key-stdin",
        "relay status --key-stdin",
        "relay status --ticket-endpoint https://b.example/t",
        "relay remove --relay-endpoint wss://r.example",
        "pair --key-stdin",
        "devices --ticket-endpoint https://b.example/t",
    ] {
        assert!(run(text, directory.path()).is_err(), "{text}");
    }
    assert!(PairingStore::new(directory.path()).load().unwrap().is_some(), "被拒絕的 remove 不能真的移除");
}
