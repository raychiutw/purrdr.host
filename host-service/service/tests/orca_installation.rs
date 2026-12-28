use std::path::Path;
use std::time::{Duration, SystemTime};

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::orca::{OrcaInstallation, OrcaOptions};
use serde_json::{Value, json};

use crate::support::fake_orca::FakeOrca;
use crate::support::{self, HANG_LIMIT, TestClient, TestHostService};

fn create(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "").unwrap();
}

fn on_a_host(platform: Platform, root: &Path) -> OrcaInstallation {
    let under = |directory: &str| Some(root.join(directory).to_string_lossy().into_owned());
    OrcaInstallation::at(platform, root, |name| match name {
        "HOME" => under("home"),
        "LOCALAPPDATA" => under("local"),
        "APPDATA" => under("roaming"),
        "PROGRAMDATA" => under("shared"),
        _ => None,
    })
}

#[test]
fn it_is_found_where_each_installer_puts_it() {
    for (platform, file) in [
        (Platform::Unix, "Applications/Orca.app/Contents/Resources/bin/orca"),
        (Platform::Unix, "home/Applications/Orca.app/Contents/Resources/bin/orca"),
        (Platform::Unix, "usr/bin/orca-ide"),
        (Platform::Unix, "home/.local/bin/orca-ide"),
        (Platform::Windows, "local/Programs/orca/resources/bin/orca.exe"),
        (Platform::Windows, "roaming/Microsoft/Windows/Start Menu/Programs/Orca.lnk"),
        (Platform::Windows, "shared/Microsoft/Windows/Start Menu/Programs/Orca.lnk"),
    ] {
        let host = tempfile::tempdir().unwrap();
        let installation = on_a_host(platform, host.path());
        assert!(!installation.is_present(), "{file}");

        create(&host.path().join(file));
        assert!(installation.is_present(), "{file}");

        std::fs::remove_file(host.path().join(file)).unwrap();
        assert!(!installation.is_present(), "{file}");
    }
}

#[test]
fn other_programs_called_orca_are_not_it() {
    let host = tempfile::tempdir().unwrap();
    // GNOME 的螢幕報讀器與 Plotly 的 Orca。
    create(&host.path().join("usr/bin/orca"));
    create(&host.path().join("Applications/orca.app/Contents/MacOS/orca"));
    assert!(!on_a_host(Platform::Unix, host.path()).is_present());
}

#[test]
fn a_host_without_these_variables_is_simply_not_found() {
    let host = tempfile::tempdir().unwrap();
    for platform in [Platform::Unix, Platform::Windows] {
        assert!(!OrcaInstallation::at(platform, host.path(), |_| None).is_present());
    }
}

fn orca_command(service: &TestHostService, action: &str, input: &str) {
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

async fn list_until(client: &mut TestClient, condition: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    loop {
        let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
        if condition(&list) || tokio::time::Instant::now() >= deadline {
            assert!(condition(&list), "清單沒有變成預期的樣子:{list}");
            return list;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn connecting_and_disconnecting_an_installed_orca_changes_what_the_app_is_offered() {
    let orca = FakeOrca::start().await;
    let computer = tempfile::tempdir().unwrap();
    create(&computer.path().join("usr/bin/orca-ide"));
    let herdr = support::FakeHerdr::start(vec![
        ("ping", support::recorded("ping.ndjson")),
        ("session.snapshot", support::recorded("session.snapshot.ndjson")),
        ("events.subscribe", support::recorded("events.subscribe.started.ndjson")),
    ])
    .await;
    let options = OrcaOptions {
        poll: Duration::from_millis(20),
        installation: on_a_host(Platform::Unix, computer.path()),
        ..OrcaOptions::default()
    };
    let service = support::start_service_with_orca(herdr.socket.clone(), options).await;
    let mut client = TestClient::connect(&service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_agent_sources": true});
    assert_eq!(client.request(hello).await["type"], "welcome");

    let offered = list_until(&mut client, |list| list.get("connectable_sources").is_some()).await;
    assert_eq!(offered["connectable_sources"], json!([{"id": "orca", "name": "Orca"}]));
    assert!(orca.dials().is_empty(), "只看有沒有安裝,不連線");

    orca_command(&service, "connect", &orca.link());
    let connected = list_until(&mut client, |list| list["agent_sources"][0]["state"] == "available").await;
    assert_eq!(connected.get("connectable_sources"), None);

    orca_command(&service, "disconnect", "");
    let disconnected = list_until(&mut client, |list| list.get("connectable_sources").is_some()).await;
    assert_eq!(disconnected.get("agent_sources"), None);

    std::fs::remove_file(computer.path().join("usr/bin/orca-ide")).unwrap();
    list_until(&mut client, |list| list.get("connectable_sources").is_none()).await;
}
