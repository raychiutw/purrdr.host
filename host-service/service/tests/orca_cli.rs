use serde_json::json;

use crate::relay_set_cli::{run, text};
use crate::support::fake_orca::{TOKEN, pairing_link};

fn stored(home: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(home.join("state/orca-pairing.json")).ok()
}

#[test]
fn the_link_given_on_stdin_is_stored_for_the_owner_only_and_never_printed() {
    let home = tempfile::tempdir().unwrap();
    let output = run(&["orca", "connect"], &format!("{}\n", pairing_link(&json!({}))), home.path()).expect("要立刻結束");
    assert!(output.status.success(), "{}", text(&output.stderr));
    let printed = text(&output.stdout) + &text(&output.stderr);
    assert!(!printed.contains(TOKEN) && !printed.contains("orca://pair?code="), "輸出不能有連結");
    assert!(stored(home.path()).unwrap().contains(TOKEN));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.path().join("state/orca-pairing.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let status = run(&["orca", "status"], "", home.path()).expect("要立刻結束");
    assert!(text(&status.stdout).contains("has not reported a connection"), "{}", text(&status.stdout));
    assert!(!text(&status.stdout).contains(TOKEN));

    let disconnected = run(&["orca", "disconnect"], "", home.path()).expect("要立刻結束");
    assert!(disconnected.status.success());
    assert!(text(&disconnected.stdout).contains("orca pair revoke device-1"));
    assert_eq!(stored(home.path()), None);
}

#[test]
fn a_link_given_as_an_argument_is_refused_without_repeating_it() {
    let link = pairing_link(&json!({}));
    let with_equals = format!("--pairing-code={link}");
    for arguments in [
        vec!["orca", "connect", &link],
        vec!["orca", "connect", "--pairing-code", &link],
        vec!["orca", "connect", &with_equals],
        vec!["orca", &link],
    ] {
        let home = tempfile::tempdir().unwrap();
        let output = run(&arguments, "", home.path()).expect("被拒絕要立刻結束");
        assert!(!output.status.success());
        let printed = text(&output.stdout) + &text(&output.stderr);
        assert!(!printed.contains("orca://pair?code=") && !printed.contains(TOKEN), "輸出不能有連結");
        assert_eq!(stored(home.path()), None);
    }
}

#[test]
fn links_that_are_not_a_mobile_pairing_on_this_computer_are_refused_with_the_reason() {
    let truncated = pairing_link(&json!({}))[..200].to_owned();
    for (link, reason) in [
        (pairing_link(&json!({ "scope": "runtime" })), "not a mobile pairing"),
        (pairing_link(&json!({ "scope": null })), "not a mobile pairing"),
        (pairing_link(&json!({ "endpoint": "ws://192.168.1.20:6768" })), "only an Orca on this computer"),
        (
            pairing_link(&json!({ "endpoint": "ws://127.0.0.1.example.com:6768" })),
            "only an Orca on this computer",
        ),
        (
            pairing_link(&json!({ "endpoint": "ws://127.0.0.1:6768@example.com:80" })),
            "only an Orca on this computer",
        ),
        (pairing_link(&json!({ "endpoint": "wss://example.com" })), "only an Orca on this computer"),
        (pairing_link(&json!({ "v": 3 })), "version"),
        (pairing_link(&json!({ "publicKeyB64": "short" })), "damaged"),
        (pairing_link(&json!({ "deviceToken": "" })), "damaged"),
        (truncated, "damaged"),
        ("https://example.com".to_owned(), "not an Orca pairing link"),
        (String::new(), "no pairing link"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let output = run(&["orca", "connect"], &link, home.path()).expect("被拒絕要立刻結束");
        let stderr = text(&output.stderr);
        assert!(!output.status.success() && stderr.contains(reason), "應該說「{reason}」:{stderr}");
        assert!(!stderr.contains(TOKEN));
        assert_eq!(stored(home.path()), None);
    }
}

#[test]
fn loopback_addresses_are_accepted() {
    for endpoint in ["ws://127.0.0.1:6768", "ws://localhost:6768/", "ws://[::1]:6768"] {
        let link = pairing_link(&json!({ "endpoint": endpoint }));
        let pairing = purrdr_host_service::orca::Pairing::from_link(&link).unwrap();
        assert!(pairing.address.ip().is_loopback() && pairing.address.port() == 6768, "{endpoint}");
    }
}
