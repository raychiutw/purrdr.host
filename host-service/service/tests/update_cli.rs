//! `update`、`update --check`、`version` 指令(raychiutw/purrdr.host#6):暫存家目錄加本機假 Release 伺服器，不改系統。

use crate::install_support;
use crate::support::HANG_LIMIT;

use std::process::{Child, Command, Output, Stdio};
use std::sync::{PoisonError, RwLock};

use install_support::release::FakeReleaseServer;
use install_support::{TempDirectory, snapshot};
use purrdr_host_service::install::InstallPlatform;

const BUILT: &str = env!("CARGO_PKG_VERSION");
const NEWER: &str = "99.0.0";

/// 這次建置的主機服務;交叉編譯到別台執行時以 `PURRDR_HOST_SERVICE_EXE` 指定。
fn host_service_executable() -> std::path::PathBuf {
    std::env::var_os("PURRDR_HOST_SERVICE_EXE").map_or_else(|| env!("CARGO_BIN_EXE_purrdr-host-service").into(), Into::into)
}

/// 複製執行檔時拿寫鎖、啟動子程序時拿讀鎖：子程序在 exec 前會帶著複製中的寫入 fd,
/// 被複製的那份此時執行會失敗(Linux 的 ETXTBSY)。
static COPYING_EXECUTABLE: RwLock<()> = RwLock::new(());

fn spawn(command: &mut Command) -> Child {
    let _no_copy_in_progress = COPYING_EXECUTABLE.read().unwrap_or_else(PoisonError::into_inner);
    command.spawn().unwrap()
}

/// 以暫存家目錄、指向假 Release 伺服器執行主機服務的執行檔(stdin 是空的)。
fn run(home: &TempDirectory, release_url: &str, arguments: &[&str]) -> Output {
    spawn(
        Command::new(host_service_executable())
            .args(arguments)
            .env("HOME", &home.0)
            .env("USERPROFILE", &home.0)
            .env_remove("XDG_CONFIG_HOME")
            .env("PURRDR_HOST_SERVICE_RELEASE_URL", release_url)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .wait_with_output()
    .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace('\r', "")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace('\r', "")
}

/// 家目錄裡裝好這次建置的主機服務(只放執行檔與安裝紀錄，沒有登記自動啟動)。
fn installed_home() -> TempDirectory {
    let home = TempDirectory::new("update-cli");
    let bin = home.0.join(".purrdr/host-service/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let name = if cfg!(windows) { "purrdr-host-service.exe" } else { "purrdr-host-service" };
    {
        let _no_spawning = COPYING_EXECUTABLE.write().unwrap_or_else(PoisonError::into_inner);
        std::fs::copy(host_service_executable(), bin.join(name)).unwrap();
    }
    let record = r#"{"port":47999,"herdr_session":null,"https_port":443,"https_address":"https://studio.tail1234.ts.net","serve_configured":true,"created_directories":[]}"#;
    std::fs::write(home.0.join(".purrdr/host-service/install.json"), record).unwrap();
    home
}

fn release(version: &str) -> FakeReleaseServer {
    let server = FakeReleaseServer::start();
    server.publish(InstallPlatform::current(), version, &[("purrdr-host-service", "unused".to_owned())]);
    server
}

fn unreachable_url() -> String {
    let server = FakeReleaseServer::start();
    let url = server.url();
    drop(server);
    url
}

#[test]
fn version_shows_installed_and_newer_latest_version() {
    let home = installed_home();
    let server = release(NEWER);

    let output = run(&home, &server.url(), &["version"]);

    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains(&format!("installed: {BUILT}\n")), "{text}");
    assert!(text.contains(&format!("latest: {NEWER} (update available, run: ")), "{text}");
    assert!(text.contains(" update)"), "{text}");
}

#[test]
fn version_says_up_to_date_and_not_installed() {
    let server = release(BUILT);
    let installed = installed_home();
    let empty = TempDirectory::new("update-cli-empty");

    let up_to_date = stdout(&run(&installed, &server.url(), &["version"]));
    let not_installed = run(&empty, &server.url(), &["version"]);

    assert!(up_to_date.contains(&format!("latest: {BUILT} (up to date)")), "{up_to_date}");
    assert!(not_installed.status.success(), "{not_installed:?}");
    assert!(stdout(&not_installed).contains("installed: not installed\n"), "{not_installed:?}");
    assert_eq!(std::fs::read_dir(&empty.0).unwrap().count(), 0);
}

#[test]
fn version_without_network_still_shows_installed_version() {
    let home = installed_home();

    let output = run(&home, &unreachable_url(), &["version"]);

    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains(&format!("installed: {BUILT}\n")), "{text}");
    assert!(text.contains("latest: unknown ("), "{text}");
}

#[test]
fn update_check_reports_newer_version_without_changing_anything() {
    let home = installed_home();
    let server = release(NEWER);
    let before = snapshot(&home.0);

    let output = run(&home, &server.url(), &["update", "--check"]);

    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains(&format!("Update available: {BUILT} -> {NEWER}\n")), "{text}");
    assert!(text.contains("To update, run: "), "{text}");
    assert_eq!(snapshot(&home.0), before);
    assert_eq!(server.requests(), ["/releases/latest"]);
}

#[test]
fn update_when_up_to_date_changes_nothing() {
    let home = installed_home();
    let server = release(BUILT);
    let before = snapshot(&home.0);

    for arguments in [&["update", "--check"][..], &["update", "--yes"]] {
        let output = run(&home, &server.url(), arguments);

        assert!(output.status.success(), "{output:?}");
        assert!(stdout(&output).contains(&format!("Up to date: {BUILT}")), "{output:?}");
    }
    let mut after = snapshot(&home.0);
    let recorded = [
        ".purrdr/host-service/update.json",
        ".purrdr/host-service/update.lock",
        ".purrdr/host-service/logs/",
        ".purrdr/host-service/logs/update.log",
    ];
    after.retain(|path, _| !recorded.contains(&path.as_str()));
    assert_eq!(after, before, "只多了更新結果的紀錄");
}

#[test]
fn update_asks_first_and_cancels_without_an_answer() {
    let home = installed_home();
    let server = release(NEWER);
    let before = snapshot(&home.0);

    let output = run(&home, &server.url(), &["update"]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        stdout(&output).contains(&format!("Update the host service from {BUILT} to {NEWER}?")),
        "{output:?}"
    );
    assert!(stderr(&output).contains("Update cancelled; nothing was changed."), "{output:?}");
    assert_eq!(snapshot(&home.0), before);
    assert_eq!(server.requests(), ["/releases/latest"], "沒同意就不下載");
}

#[test]
fn update_errors_end_with_next_step() {
    let empty = TempDirectory::new("update-cli-empty");
    let server = release(NEWER);
    let installed = installed_home();

    let not_installed = run(&empty, &server.url(), &["update", "--yes"]);
    let offline = run(&installed, &unreachable_url(), &["update", "--check"]);

    for output in [&not_installed, &offline] {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(stderr(output).contains("\nNext: "), "{output:?}");
    }
    assert!(stderr(&not_installed).contains("not installed"), "{not_installed:?}");
    assert!(stderr(&offline).contains("update --check"), "重跑指令要帶原本的選項：{offline:?}");
    assert_eq!(std::fs::read_dir(&empty.0).unwrap().count(), 0);
}

#[test]
fn an_update_the_app_started_ends_with_its_reason_when_the_latest_version_cannot_be_read() {
    let home = installed_home();
    let record = home.0.join(".purrdr/host-service/update.json");
    let started = r#"{"checked_at":"2026-07-01T00:00:00Z","result":"update to 9.9.9 started","launch_reserved_at":"2026-07-01T00:00:00Z"}"#;
    std::fs::write(&record, started).unwrap();
    let read = || serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&record).unwrap()).unwrap();

    let checked = run(&home, &unreachable_url(), &["update", "--check"]);
    let after_check = read();
    let updated = run(&home, &unreachable_url(), &["update", "--yes"]);
    let after_update = read();

    assert_eq!((checked.status.code(), updated.status.code()), (Some(1), Some(1)), "{updated:?}");
    assert_eq!(after_check["result"], "update to 9.9.9 started", "--check 不記");
    assert!(after_update["result"].as_str().unwrap().starts_with("update failed: "), "{after_update}");
    assert!(after_update.get("launch_reserved_at").is_none(), "{after_update}");
}

#[test]
fn version_shows_auto_update_and_the_last_check() {
    let home = installed_home();
    let server = release(BUILT);

    let before_any_check = stdout(&run(&home, &server.url(), &["version"]));
    run(&home, &server.url(), &["update", "--yes"]);
    let after_update_command = stdout(&run(&home, &server.url(), &["version"]));

    assert!(before_any_check.contains("auto update: on\n"), "{before_any_check}");
    assert!(before_any_check.contains("last check: never\n"), "{before_any_check}");
    assert!(after_update_command.contains(&format!(", up to date ({BUILT})\n")), "{after_update_command}");
    assert!(after_update_command.contains("last check: 20"), "時間是 RFC 3339:{after_update_command}");
}

#[test]
fn auto_update_off_and_on_change_the_setting() {
    let home = installed_home();
    let server = release(BUILT);

    let off = run(&home, &server.url(), &["auto-update", "off"]);
    let version_when_off = stdout(&run(&home, &server.url(), &["version"]));
    let on = run(&home, &server.url(), &["auto-update", "on"]);

    assert!(off.status.success(), "{off:?}");
    assert!(stdout(&off).contains("Auto update is off."), "{off:?}");
    assert!(version_when_off.contains("auto update: off\n"), "{version_when_off}");
    assert!(stdout(&on).contains("Auto update is on."), "{on:?}");
    let record = std::fs::read_to_string(home.0.join(".purrdr/host-service/install.json")).unwrap();
    assert!(record.contains("\"auto_update\": true"), "{record}");
}

#[test]
fn auto_update_without_install_says_how_to_install() {
    let empty = TempDirectory::new("update-cli-empty");

    let output = run(&empty, &unreachable_url(), &["auto-update", "off"]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(stderr(&output).contains("not installed"), "{output:?}");
    assert!(stderr(&output).contains("\nNext: "), "{output:?}");
    assert_eq!(std::fs::read_dir(&empty.0).unwrap().count(), 0);
}

#[test]
fn running_service_tells_the_updater_its_version() {
    let state = TempDirectory::new("running-marker");
    let mut service = spawn(
        Command::new(host_service_executable())
            .args(["--port", "0", "--state-dir"])
            .arg(&state.0)
            .env("HERDR_SOCKET_PATH", "purrdr-running-marker-missing-socket")
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
    let marker_file = state.0.join("running.json");
    let deadline = std::time::Instant::now() + HANG_LIMIT;
    while !marker_file.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let marker = std::fs::read_to_string(&marker_file);
    let _ = service.kill();
    let _ = service.wait();

    let marker: serde_json::Value = serde_json::from_str(&marker.expect("服務啟動後要寫 running.json")).unwrap();
    assert_eq!(marker["version"], BUILT);
    assert_eq!(marker["pid"], service.id());
    let port = marker["port"].as_u64().unwrap();
    assert!(port > 0, "{marker}");
    assert!(marker["started_at_ms"].as_u64().unwrap() > 0, "{marker}");
}

fn record_channel(home: &TempDirectory) -> Option<String> {
    let record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(home.0.join(".purrdr/host-service/install.json")).unwrap()).unwrap();
    record["channel"].as_str().map(str::to_owned)
}

fn beta_release() -> FakeReleaseServer {
    let server = FakeReleaseServer::start();
    let executables = [("purrdr-host-service", "unused".to_owned())];
    server.publish_listed(InstallPlatform::current(), BUILT, false, &executables);
    server.publish_listed(InstallPlatform::current(), &format!("{NEWER}-beta.1"), true, &executables);
    server
}

#[test]
fn version_and_status_show_the_channel_and_an_old_record_is_stable() {
    let home = installed_home();
    let server = release(BUILT);

    let text = stdout(&run(&home, &server.url(), &["version"]));

    assert!(text.contains("channel: stable\n"), "{text}");
    assert_eq!(record_channel(&home), None, "舊紀錄沒有 channel 欄位，不會被讀取動作改寫");
}

#[test]
fn update_check_with_a_channel_looks_at_it_without_changing_the_setting() {
    let home = installed_home();
    let server = beta_release();

    let output = run(&home, &server.url(), &["update", "--check", "--channel", "beta"]);

    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout(&output).contains(&format!("Update available: {BUILT} -> {NEWER}-beta.1")),
        "{}",
        stdout(&output)
    );
    assert_eq!(record_channel(&home), None);
}

#[test]
fn update_with_a_channel_saves_it_before_updating() {
    let home = installed_home();
    let server = beta_release();

    let output = run(&home, &server.url(), &["update", "--channel", "beta", "--yes"]);

    assert_eq!(record_channel(&home).as_deref(), Some("beta"), "{}\n{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).contains("Update channel: beta."), "{}", stdout(&output));
    let shown = stdout(&run(&home, &server.url(), &["version"]));
    assert!(shown.contains("channel: beta\n"), "{shown}");
}

#[test]
fn staying_on_a_newer_version_after_switching_to_stable_points_to_the_downgrade_option() {
    let home = installed_home();
    let server = release("0.0.1");

    let output = run(&home, &server.url(), &["update", "--channel", "stable"]);

    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("stays until a release catches up"), "{text}");
    assert!(text.contains("--channel stable --allow-downgrade"), "{text}");
}
