//! client 加入這台電腦的主機服務:真的執行檔(`ssh-pair`、`bridge`)接到行程內的主機服務;資料都在暫存資料夾。

use crate::support;

use purrdr_host_service::running_service;
use purrdr_relay_client::{Client, ConnectionMethod, Credentials, Error, ThisComputer};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

async fn host() -> RelayHost {
    RelayHost::start(
        FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn this_computer_is_ready_not_running_or_not_installed() {
    let host = host().await;
    let client = host.client_on_this_computer();
    assert_eq!(within(client.this_computer()).await, ThisComputer::Ready);
    assert!(!host.log().contains("unauthorized"), "偵測不算一次被拒絕的連線:{}", host.log());

    running_service::remove(&host.service.state_path);
    assert_eq!(within(client.this_computer()).await, ThisComputer::NotRunning);
    assert_eq!(within(client.join_this_computer("Laptop")).await.err(), Some(Error::HostNotRunning));

    let nothing = Client::with_installation(host.installation(host.service.state_path.join("nothing-here")));
    assert_eq!(within(nothing.this_computer()).await, ThisComputer::NotInstalled);
    assert_eq!(within(nothing.join_this_computer("Laptop")).await.err(), Some(Error::HostNotInstalled));
    assert_eq!(names(&host), Vec::<String>::new(), "沒加入成功就沒有留下裝置");
}

fn names(host: &RelayHost) -> Vec<String> {
    let devices = host.service.store().devices().unwrap();
    let here = devices
        .into_iter()
        .filter(|device| device.revoked_at.is_none() && device.name.starts_with("Laptop"));
    here.map(|device| device.name).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn joining_gives_credentials_that_connect_until_the_device_is_removed() {
    let host = host().await;
    let client = host.client_on_this_computer();
    let joined = within(client.join_this_computer("Laptop")).await.unwrap();
    assert_eq!(joined.method(), ConnectionMethod::ThisComputer);
    assert_eq!(names(&host), ["Laptop"]);

    let stored = Credentials::from_secret_string(&joined.to_secret_string()).unwrap();
    let connection = within(client.connect(&stored)).await.unwrap();
    assert!(!within(connection.chats()).await.unwrap().is_empty());
    within(connection.revoke()).await.unwrap();

    assert_eq!(names(&host), Vec::<String>::new());
    assert_eq!(within(client.connect(&joined)).await.err(), Some(Error::DeviceRevoked));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_can_be_removed_without_a_connection() {
    let host = host().await;
    let client = host.client_on_this_computer();
    let joined = within(client.join_this_computer("Laptop")).await.unwrap();

    within(client.revoke(&joined)).await.unwrap();

    assert_eq!(names(&host), Vec::<String>::new());
    within(client.revoke(&joined)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn both_ways_to_the_same_host_tell_the_same_host_id() {
    let host = host().await;
    let through_relay = host.connect(Way::Relay).await;
    let on_this_computer = host.connect(Way::ThisComputer).await;

    let id = on_this_computer.host_id().expect("連上後有主機 ID");

    assert_eq!(through_relay.host_id(), Some(id));
}

#[cfg(unix)]
mod with_a_wrapped_program {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    use super::*;

    /// 記下每次執行的程序與參數,再換成真的主機服務。
    fn wrapped(directory: &Path) -> (PathBuf, PathBuf) {
        let (program, runs) = (directory.join("wrapped"), directory.join("runs"));
        let real = env!("CARGO_BIN_EXE_purrdr-host-service");
        let script = format!("#!/bin/sh\necho \"$$ $*\" >> '{}'\nexec '{real}' \"$@\"\n", runs.display());
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        (program, runs)
    }

    fn is_running(pid: &str) -> bool {
        Command::new("kill").args(["-0", pid]).output().unwrap().status.success()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secrets_stay_out_of_the_arguments_and_no_program_is_left_behind() {
        let host = host().await;
        let directory = tempfile::tempdir().unwrap();
        let (program, runs) = wrapped(directory.path());
        let client = Client::with_installation(host.installation(program));

        let joined = within(client.join_this_computer("Laptop of Someone")).await.unwrap();
        let connection = within(client.connect(&joined)).await.unwrap();
        let runs = std::fs::read_to_string(runs).unwrap();
        assert!(runs.contains(" ssh-pair ") && runs.contains(" bridge "), "{runs}");
        for secret in [joined.device_token(), "Laptop of Someone"] {
            assert!(!runs.contains(secret), "{runs}");
        }

        drop(connection);
        within(async {
            for pid in runs.lines().filter_map(|run| run.split(' ').next()) {
                while is_running(pid) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        })
        .await;
    }
}
