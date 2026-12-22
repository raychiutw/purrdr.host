//! 狀態檢查指令：回報主機服務、tailscale serve、herdr 的狀態(#62)。

use crate::install_support;
use crate::support;

use install_support::{FQDN, FakeSystem, TestHost, occupy_https_port, reserved_port};
use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_host_service::herdr_socket::SocketEnvironment;
use purrdr_host_service::install::{HerdrStatus, HostStatus, InstallPlatform, Installer, ServeStatus};
use support::{FakeHerdr, recorded};

const PLATFORMS: [InstallPlatform; 3] = [InstallPlatform::MacOs, InstallPlatform::Linux, InstallPlatform::Windows];

fn socket_environment_at(path: &str) -> SocketEnvironment {
    SocketEnvironment {
        socket_path: Some(path.into()),
        ..SocketEnvironment::default()
    }
}

/// 沒有人在聽的狀態:埠探測由測試注入(回 false),並確認探測的就是回報的埠。
/// `reserved_port()` 是 bind 後立刻放掉的埠,別的程序可能在中間佔走,所以不能靠真實探測(#236)。
async fn status_while_nobody_listens(installer: &mut Installer<FakeSystem>, socket: &SocketEnvironment) -> HostStatus {
    let probed = std::sync::Mutex::new(Vec::new());
    let status = installer
        .status_with_probe(socket, |port| {
            probed.lock().unwrap().push(port);
            std::future::ready(false)
        })
        .await;
    assert_eq!(*probed.lock().unwrap(), [status.port]);
    status
}

#[tokio::test]
async fn status_before_install_reports_nothing_installed() {
    // 沒有安裝紀錄就看預設埠;那個埠是這台機器的(開發機上正式的主機服務就在聽)。
    // 埠探測由測試注入,不依賴真實埠的狀態,所以不會因別的程序佔用或釋放而時有時無(#236)。
    for listening in [false, true] {
        let host = TestHost::new(InstallPlatform::current());
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        let probed = std::sync::Mutex::new(Vec::new());

        let status = installer
            .status_with_probe(&socket_environment_at("purrdr-status-test-missing-socket"), |port| {
                probed.lock().unwrap().push(port);
                std::future::ready(listening)
            })
            .await;

        assert!(!status.installed);
        assert!(!status.autostart_registered);
        assert_eq!(status.port, purrdr_host_service::DEFAULT_PORT);
        assert_eq!(*probed.lock().unwrap(), [purrdr_host_service::DEFAULT_PORT]);
        assert_eq!(status.listening, listening);
        assert_eq!(status.serve, None);
    }
}

#[tokio::test]
async fn status_after_install_reports_autostart_and_no_tailscale_serve_on_every_platform() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let port = reserved_port();
        // 能執行(`--version` 成功)的檔案才算裝了 herdr。
        let executable = env!("CARGO_BIN_EXE_purrdr-host-service").into();
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0)).with_herdr_cli(HerdrCli::at_path(executable, Vec::new()));
        installer.install(&host.options(port)).unwrap();

        let status = status_while_nobody_listens(&mut installer, &socket_environment_at("purrdr-status-test-missing-socket")).await;

        assert!(status.installed, "{platform:?}");
        assert!(status.autostart_registered, "{platform:?}");
        assert_eq!(status.auto_update, Some(true), "{platform:?}");
        assert!(status.to_string().contains("  auto update: on\n"), "{status}");
        assert!(!status.listening, "{platform:?}");
        assert_eq!(status.port, port, "{platform:?}");
        assert_eq!(status.https_address, None, "{platform:?}");
        assert_eq!(status.serve, None, "{platform:?}");
        assert!(!status.to_string().contains("tailscale serve"), "{platform:?}: {status}");
        assert!(matches!(status.herdr, HerdrStatus::NotRunning(_)), "{platform:?}: {:?}", status.herdr);
    }
}

#[tokio::test]
async fn status_tells_where_the_logs_are_on_every_platform() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(reserved_port())).unwrap();

        let status = status_while_nobody_listens(&mut installer, &socket_environment_at("purrdr-status-test-missing-socket")).await;

        let logs = host.service_directory().join("logs");
        assert!(status.to_string().contains(&format!("  logs: {}\n", logs.display())), "{platform:?}: {status}");
    }
}

#[tokio::test]
async fn status_reports_running_service_and_herdr() {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let host = TestHost::new(InstallPlatform::current());
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(listener.local_addr().unwrap().port())).unwrap();

    let status = installer.status(&socket_environment_at(herdr.socket.path())).await;

    assert!(status.listening);
    assert_eq!(status.herdr, HerdrStatus::Running { version: "0.9.5".into() });
    let report = status.to_string();
    assert!(report.contains("herdr: running (0.9.5)"), "{report}");
    assert!(!report.contains("HTTPS address"), "{report}");
}

#[tokio::test]
async fn status_flags_serve_pointing_somewhere_else() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(reserved_port())).unwrap();
    let mut system = FakeSystem::ready(&host.home.0);
    system
        .state
        .serve
        .insert(format!("{FQDN}:443"), [("/".to_owned(), "http://127.0.0.1:3000".to_owned())].into());
    let record = serde_json::json!({ "https_port": 443, "port": 47_820, "https_address": format!("https://{FQDN}") });
    std::fs::write(host.service_directory().join("tailscale.json"), record.to_string()).unwrap();
    let mut installer = Installer::new(host.environment(), system);

    let status = status_while_nobody_listens(&mut installer, &socket_environment_at("purrdr-status-test-missing-socket")).await;

    assert_eq!(status.serve, Some(ServeStatus::Other("/ -> http://127.0.0.1:3000".into())));
}

#[tokio::test]
async fn status_without_a_tailscale_setup_never_runs_tailscale() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(reserved_port())).unwrap();

        status_while_nobody_listens(&mut installer, &socket_environment_at("purrdr-status-test-missing-socket")).await;

        let ran_tailscale: Vec<_> = installer
            .system()
            .commands
            .iter()
            .filter(|command| command.to_lowercase().contains("tailscale"))
            .collect();
        assert!(ran_tailscale.is_empty(), "{platform:?}: {ran_tailscale:?}");
    }
}

#[tokio::test]
async fn status_reports_the_https_port_of_the_tailscale_setup() {
    let host = TestHost::new(InstallPlatform::Linux);
    let port = reserved_port();
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(port)).unwrap();
    let record = serde_json::json!({ "https_port": 8443, "port": port, "https_address": format!("https://{FQDN}:8443") });
    std::fs::write(host.service_directory().join("tailscale.json"), record.to_string()).unwrap();
    occupy_https_port(installer.system_mut(), 8443, &format!("http://127.0.0.1:{port}"));

    let status = status_while_nobody_listens(&mut installer, &socket_environment_at("purrdr-status-test-missing-socket")).await;

    assert_eq!(status.https_port, 8443);
    assert_eq!(status.serve, Some(ServeStatus::Configured(format!("http://127.0.0.1:{port}"))));
    let report = status.to_string();
    assert!(report.contains(&format!("HTTPS address: https://{FQDN}:8443")), "{report}");
    assert!(report.contains(&format!("tailscale serve: HTTPS 8443 -> http://127.0.0.1:{port}")), "{report}");
}

#[tokio::test]
async fn status_reports_the_windows_watchdog_only_where_it_exists() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(reserved_port())).unwrap();

        let status = status_while_nobody_listens(&mut installer, &socket_environment_at("purrdr-status-test-missing-socket")).await;

        // 只登記了、看門狗沒有真的在跑(沒有 watchdog.json):不能說有看門狗在監看。
        let report = status.to_string();
        assert_eq!(
            report.contains("  auto restart: watchdog not running"),
            platform == InstallPlatform::Windows,
            "{platform:?}: {status}"
        );
        assert!(!report.contains("watchdog running"), "{platform:?}: {status}");
    }
}

#[tokio::test]
async fn status_follows_the_watchdog_state_file() {
    use purrdr_host_service::supervisor::{WatchdogRecord, WatchdogState, write_watchdog};
    let host = TestHost::new(InstallPlatform::Windows);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(reserved_port())).unwrap();
    let now = purrdr_host_service::running_service::unix_millis(std::time::SystemTime::now());
    let socket = socket_environment_at("purrdr-status-test-missing-socket");
    let record = |state| WatchdogRecord {
        pid: std::process::id(),
        state,
        started_at_ms: now,
    };

    write_watchdog(&host.service_directory(), &record(WatchdogState::Running)).unwrap();
    let running = status_while_nobody_listens(&mut installer, &socket).await.to_string();
    write_watchdog(&host.service_directory(), &record(WatchdogState::GaveUp)).unwrap();
    let gave_up = status_while_nobody_listens(&mut installer, &socket).await.to_string();

    assert!(running.contains("  auto restart: watchdog running"), "{running}");
    assert!(gave_up.contains("  auto restart: watchdog gave up"), "{gave_up}");
}

/// `purrdr status` 與連線用同一個判斷:沒裝、裝了沒跑、查不出來各自分開。
#[tokio::test]
async fn status_tells_whether_herdr_is_installed() {
    let platform = InstallPlatform::current();
    let name = if cfg!(windows) { "herdr.exe" } else { "herdr" };
    let directory = tempfile::tempdir().unwrap();
    let cli = HerdrCli::at_path(directory.path().join(name), Vec::new());
    for (installed, expected, line) in [(false, "NotInstalled", "herdr: not installed"), (true, "NotRunning", "herdr: not running")] {
        if installed {
            // 能執行(`--version` 成功)才算裝了。
            std::fs::copy(env!("CARGO_BIN_EXE_purrdr-host-service"), directory.path().join(name)).unwrap();
        }
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0)).with_herdr_cli(cli.clone());

        let status = status_while_nobody_listens(&mut installer, &socket_environment_at("purrdr-status-test-missing-socket")).await;

        assert!(format!("{:?}", status.herdr).starts_with(expected), "{:?}", status.herdr);
        assert!(status.to_string().contains(line), "{status}");
    }
}
