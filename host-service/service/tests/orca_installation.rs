use std::path::Path;
use std::time::{Duration, SystemTime};

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::orca::{OrcaInstallation, OrcaOptions};
use purrdr_host_service::protocol::AdeState;
use serde_json::{Value, json};

use crate::support::fake_orca::{Behavior, FakeOrca};
use crate::support::{self, HANG_LIMIT, TestClient, TestHostService};

pub(crate) fn create(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "").unwrap();
}

#[cfg(unix)]
fn write_script(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

pub(crate) fn on_a_host(os: &str, root: &Path) -> OrcaInstallation {
    let under = |directory: &str| Some(root.join(directory).to_string_lossy().into_owned());
    OrcaInstallation::at(os, root, |name| match name {
        "HOME" => under("home"),
        "LOCALAPPDATA" => under("local"),
        "APPDATA" => under("roaming"),
        "PROGRAMDATA" => under("shared"),
        _ => None,
    })
}

#[test]
fn it_is_found_where_each_installer_puts_it() {
    for (os, file, absent) in [
        ("macos", "Applications/Orca.app/Contents/Resources/bin/orca", AdeState::NotInstalled),
        ("macos", "home/Applications/Orca.app/Contents/Resources/bin/orca", AdeState::NotInstalled),
        ("linux", "usr/bin/orca-ide", AdeState::Unknown),
        ("linux", "home/.local/bin/orca-ide", AdeState::Unknown),
        ("windows", "local/Programs/orca/resources/bin/orca.exe", AdeState::NotInstalled),
        ("windows", "roaming/Microsoft/Windows/Start Menu/Programs/Orca.lnk", AdeState::NotInstalled),
        ("windows", "shared/Microsoft/Windows/Start Menu/Programs/Orca.lnk", AdeState::NotInstalled),
    ] {
        let host = tempfile::tempdir().unwrap();
        let installation = on_a_host(os, host.path());
        assert_eq!(installation.state(), absent, "{file}");

        create(&host.path().join(file));
        assert_eq!(installation.state(), AdeState::NotPaired, "{file}");

        std::fs::remove_file(host.path().join(file)).unwrap();
        assert_eq!(installation.state(), absent, "{file}");
    }
}

#[test]
fn other_programs_called_orca_are_not_it() {
    let host = tempfile::tempdir().unwrap();
    // GNOME 的螢幕報讀器與 Plotly 的 Orca。
    create(&host.path().join("usr/bin/orca"));
    create(&host.path().join("Applications/orca.app/Contents/MacOS/orca"));
    assert_eq!(on_a_host("linux", host.path()).state(), AdeState::Unknown);
    assert_eq!(on_a_host("macos", host.path()).state(), AdeState::NotInstalled);
}

#[cfg(unix)]
#[tokio::test]
async fn the_version_follows_an_update() {
    let host = tempfile::tempdir().unwrap();
    let installation = on_a_host("linux", host.path());
    assert_eq!(installation.version().await, None);
    // 同 AppImage:指令檔不變,實際的程式在別的檔案。
    write_script(
        &host.path().join("usr/bin/orca-ide"),
        "#!/bin/sh\n[ \"$1\" = --version ] && cat \"$(dirname \"$0\")/installed\"\n",
    );
    for version in ["1.4.324", "1.4.325"] {
        std::fs::write(host.path().join("usr/bin/installed"), version).unwrap();
        assert_eq!(installation.version().await.as_deref(), Some(version));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_version_is_read_even_when_something_keeps_the_output_open() {
    let host = tempfile::tempdir().unwrap();
    write_script(&host.path().join("usr/bin/orca-ide"), "#!/bin/sh\necho 1.4.324\nsleep 30 &\n");
    assert_eq!(on_a_host("linux", host.path()).version().await.as_deref(), Some("1.4.324"));
}

pub(crate) fn orca_command(service: &TestHostService, action: &str, input: &str) {
    let arguments = ["orca", action, "--state-dir", &service.state_path.to_string_lossy()].map(str::to_owned);
    management::run_with_input(
        &arguments,
        Platform::current(),
        &SocketEnvironment::default(),
        SystemTime::now(),
        &mut input.as_bytes(),
    )
    .unwrap();
}

async fn orca_until(client: &mut TestClient, condition: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    loop {
        let reply = client.request(json!({"type": "ade.status", "request_id": "ade"})).await;
        let orca = reply["ades"][1].clone();
        if condition(&orca) || tokio::time::Instant::now() >= deadline {
            assert!(condition(&orca), "Orca 沒有變成預期的狀態:{reply}");
            return orca;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn its_state_follows_pairing_disconnecting_and_uninstalling() {
    let mut orca = FakeOrca::start().await;
    let computer = tempfile::tempdir().unwrap();
    let app = computer.path().join("Applications/Orca.app/Contents/Resources/bin/orca");
    create(&app);
    let herdr = support::FakeHerdr::start(vec![("ping", support::recorded("ping.ndjson"))]).await;
    let options = OrcaOptions {
        poll: Duration::from_millis(20),
        backoff_start: Duration::from_millis(40),
        installation: on_a_host("macos", computer.path()),
        ..OrcaOptions::default()
    };
    let service = support::start_service_with_orca(herdr.socket.clone(), options).await;
    let mut client = TestClient::connect(&service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0"});
    let welcome = client.request(hello).await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("ade_status")));

    let unpaired = orca_until(&mut client, |orca| !orca.is_null()).await;
    assert_eq!(
        unpaired,
        json!({"id": "orca", "name": "Orca", "state": "not_paired", "setup": "manual",
            "pairing_commands": {"create_link": "orca pair --mobile --address 127.0.0.1", "connect": "purrdr orca connect"}})
    );
    assert!(orca.dials().is_empty(), "只看有沒有安裝,不連線");

    orca.behave(Behavior::GoesSilent);
    orca_command(&service, "connect", &orca.link());
    // 已經設定、還沒有結果:不能說成還沒配對。
    let unsure = orca_until(&mut client, |orca| orca["state"] == "unknown").await;
    assert_eq!(unsure.get("pairing_commands"), None);
    orca_command(&service, "disconnect", "");
    orca_until(&mut client, |orca| orca["state"] == "not_paired").await;

    orca.behave(Behavior::Normal);
    orca_command(&service, "connect", &orca.link());
    let paired = orca_until(&mut client, |orca| orca["state"] == "available").await;
    assert_eq!(paired["version"], "1.4.319", "用連線上回報的版本");
    assert_eq!(paired.get("pairing_commands"), None);

    orca.stop().await;
    orca_until(&mut client, |orca| orca["state"] == "not_running").await;

    orca_command(&service, "disconnect", "");
    orca_until(&mut client, |orca| orca["state"] == "not_paired").await;
    std::fs::remove_file(app).unwrap();
    let absent = orca_until(&mut client, |orca| orca["state"] == "not_installed").await;
    assert_eq!(absent.get("pairing_commands"), None);
}

#[tokio::test]
async fn a_pairing_orca_no_longer_accepts_is_made_again_with_the_same_commands() {
    let orca = FakeOrca::start().await;
    let computer = tempfile::tempdir().unwrap();
    let herdr = support::FakeHerdr::start(vec![("ping", support::recorded("ping.ndjson"))]).await;
    let options = OrcaOptions {
        poll: Duration::from_millis(20),
        backoff_start: Duration::from_millis(40),
        installation: on_a_host("linux", computer.path()),
        ..OrcaOptions::default()
    };
    let service = support::start_service_with_orca(herdr.socket.clone(), options).await;
    let mut client = TestClient::connect(&service).await;
    client
        .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0"}))
        .await;
    orca_command(&service, "connect", &orca.link());
    orca_until(&mut client, |orca| orca["state"] == "available").await;

    orca.revoke();
    let rejected = orca_until(&mut client, |orca| orca["state"] == "reconnect_required").await;

    assert_eq!(
        rejected["pairing_commands"],
        json!({"create_link": "orca-ide pair --mobile --address 127.0.0.1", "connect": "purrdr orca connect"})
    );
}

#[tokio::test]
async fn the_pairing_command_is_named_as_on_the_system_of_the_host() {
    for (os, file, command) in [
        ("macos", "Applications/Orca.app/Contents/Resources/bin/orca", Some("orca")),
        ("windows", "local/Programs/orca/resources/bin/orca.exe", Some("orca")),
        ("windows", "roaming/Microsoft/Windows/Start Menu/Programs/Orca.lnk", Some("orca")),
        ("linux", "usr/bin/orca-ide", Some("orca-ide")),
        ("freebsd", "usr/bin/orca-ide", None),
    ] {
        let computer = tempfile::tempdir().unwrap();
        create(&computer.path().join(file));
        let herdr = support::FakeHerdr::start(vec![("ping", support::recorded("ping.ndjson"))]).await;
        let options = OrcaOptions {
            installation: on_a_host(os, computer.path()),
            ..OrcaOptions::default()
        };
        let service = support::start_service_with_orca(herdr.socket.clone(), options).await;
        let mut client = TestClient::connect(&service).await;
        client
            .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0"}))
            .await;

        let orca = orca_until(&mut client, |orca| orca["state"] == "not_paired").await;

        let expected = command.map(|name| json!({"create_link": format!("{name} pair --mobile --address 127.0.0.1"), "connect": "purrdr orca connect"}));
        assert_eq!(orca.get("pairing_commands"), expected.as_ref(), "{os}");
    }
}
