//! 主機服務的安裝、自動啟動與解除安裝(#62、ADR-0010):暫存家目錄加上假系統，三平台流程都在每個 CI 平台跑。

use crate::install_support;

use install_support::{FQDN, FakeSystem, LAUNCH_AGENT_LABEL, RUN_VALUE, SYSTEMD_UNIT, TestHost, executable_names, occupy_https_port, snapshot};
use sha2::Digest;
use std::time::SystemTime;

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::install::settings::{Source, Sourced};
use purrdr_host_service::install::{InstallError, InstallPlatform, InstallQuestion, Installer, SkippedHttpsPort};
use purrdr_host_service::management;
use purrdr_host_service::state_directory::default_state_directory;

const PORT: u16 = 47_820;
const PLATFORMS: [InstallPlatform; 3] = [InstallPlatform::MacOs, InstallPlatform::Linux, InstallPlatform::Windows];

#[test]
fn macos_install_starts_launch_agent_and_serves_https_through_tailscale() {
    let host = TestHost::new(InstallPlatform::MacOs);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    let installed = installer.install(&host.options(PORT), |_| true).unwrap();

    assert_eq!(installed.https_address, Some(format!("https://{FQDN}")));
    let system = installer.system();
    assert!(system.state.launchd_loaded.contains(LAUNCH_AGENT_LABEL));
    assert_eq!(system.state.serve[&format!("{FQDN}:443")]["/"], "http://127.0.0.1:47820");
    let plist = std::fs::read_to_string(host.home.0.join(format!("Library/LaunchAgents/{LAUNCH_AGENT_LABEL}.plist"))).unwrap();
    let installed_binary = host.service_directory().join("bin").join("purrdr-host-service");
    assert!(plist.contains(&format!("<string>{}</string>", installed_binary.display())), "{plist}");
    assert!(plist.contains("<key>RunAtLoad</key>"));
    assert_eq!(std::fs::read_to_string(&installed_binary).unwrap(), "binary purrdr-host-service");
    let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(host.service_directory().join("config.json")).unwrap()).unwrap();
    assert_eq!(config["https_address"], format!("https://{FQDN}"));
}

#[test]
fn linux_install_enables_systemd_user_unit_started_at_login() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT), |_| true).unwrap();

    let system = installer.system();
    assert!(system.state.systemd_enabled.contains(SYSTEMD_UNIT));
    assert!(system.state.systemd_active.contains(SYSTEMD_UNIT));
    assert_eq!(system.state.serve[&format!("{FQDN}:443")]["/"], "http://127.0.0.1:47820");
    let unit = std::fs::read_to_string(host.home.0.join(".config/systemd/user").join(SYSTEMD_UNIT)).unwrap();
    // systemd 引號內的反斜線要跳脫(只有在 Windows CI 跑 Linux 流程時路徑才會有反斜線)。
    let installed_binary = host.service_directory().join("bin").join("purrdr-host-service");
    let quoted_binary = installed_binary.display().to_string().replace('\\', "\\\\");
    assert!(unit.contains(&format!("ExecStart=\"{quoted_binary}\" --port 47820")), "{unit}");
    assert!(unit.contains("WantedBy=default.target"), "{unit}");
}

#[test]
fn macos_launch_agent_does_not_redirect_output_because_the_service_writes_its_own_log() {
    let host = TestHost::new(InstallPlatform::MacOs);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT), |_| true).unwrap();

    let plist = std::fs::read_to_string(host.home.0.join(format!("Library/LaunchAgents/{LAUNCH_AGENT_LABEL}.plist"))).unwrap();
    assert!(!plist.contains("StandardOutPath"), "{plist}");
    assert!(!plist.contains("StandardErrorPath"), "{plist}");
}

#[test]
fn linux_unit_discards_output_instead_of_filling_the_journal_with_a_second_copy_of_the_log() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT), |_| true).unwrap();

    let unit = std::fs::read_to_string(host.home.0.join(".config/systemd/user").join(SYSTEMD_UNIT)).unwrap();
    assert!(unit.contains("StandardOutput=null\n"), "{unit}");
    assert!(unit.contains("StandardError=null\n"), "{unit}");
}

#[test]
fn install_creates_the_logs_folder_and_uninstall_removes_it_with_what_the_service_wrote() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(PORT), |_| true).unwrap();
        let logs = host.service_directory().join("logs");
        assert!(logs.is_dir(), "{platform:?}");
        std::fs::write(logs.join("host-service.log"), "started\n").unwrap();
        std::fs::write(logs.join("host-service.log.1"), "older\n").unwrap();

        installer.uninstall().unwrap();

        assert!(!host.service_directory().exists(), "{platform:?}");
    }
}

#[test]
fn uninstall_removes_the_event_journal_and_its_settings() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(PORT), |_| true).unwrap();
        let journal = host.service_directory().join("journal");
        std::fs::create_dir_all(&journal).unwrap();
        std::fs::write(journal.join("journal-id"), "0123456789abcdef0123456789abcdef").unwrap();
        std::fs::write(journal.join("0123456789abcdef0123456789abcdef.jsonl"), "{\"seq\":1}\n").unwrap();
        std::fs::write(host.service_directory().join("journal-settings.json"), r#"{"retention":"forever"}"#).unwrap();

        installer.uninstall().unwrap();

        assert!(!host.service_directory().exists(), "{platform:?}");
    }
}

#[test]
fn linux_unit_goes_to_xdg_config_home_when_set() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut environment = host.environment();
    environment.xdg_config_home = Some(host.home.0.join("xdg"));
    let mut system = FakeSystem::ready(&host.home.0);
    system.systemd_user_directory = host.home.0.join("xdg/systemd/user");
    let mut installer = Installer::new(environment, system);

    installer.install(&host.options(PORT), |_| true).unwrap();

    assert!(host.home.0.join("xdg/systemd/user").join(SYSTEMD_UNIT).is_file());
    assert!(!host.home.0.join(".config").exists());
}

#[test]
fn windows_install_registers_windowless_executable_at_logon_and_starts_it() {
    let host = TestHost::new(InstallPlatform::Windows);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT), |_| true).unwrap();

    let background = host.service_directory().join("bin").join("purrdr-host-service-background.exe");
    let system = installer.system();
    assert_eq!(system.state.run_values[RUN_VALUE], format!("\"{}\" --port 47820", background.display()));
    assert_eq!(
        system.state.background_processes,
        vec![vec![background.display().to_string(), "--port".into(), "47820".into()]]
    );
    assert_eq!(system.state.serve[&format!("{FQDN}:443")]["/"], "http://127.0.0.1:47820");
    assert!(host.service_directory().join("bin/purrdr-host-service.exe").is_file());
}

#[test]
fn windows_stopping_the_service_clears_running_json_so_the_restart_is_not_reported_as_a_crash() {
    let host = TestHost::new(InstallPlatform::Windows);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    let marker = host.service_directory().join("running.json");

    // 重新安裝會先以 taskkill /F 停掉舊的服務;它寫不出關閉紀錄,所以停止的人要清掉 running.json。
    std::fs::write(&marker, r#"{"version":"0.17.0","port":47820,"pid":4242,"started_at_ms":1795860000000}"#).unwrap();
    installer.install(&host.options(PORT), |_| true).unwrap();
    assert!(!marker.exists(), "重新安裝停掉服務後 running.json 應被清掉");

    std::fs::write(&marker, r#"{"version":"0.17.0","port":47820,"pid":4242,"started_at_ms":1795860000000}"#).unwrap();
    installer.uninstall().unwrap();
    assert!(!marker.exists());
}

#[test]
fn windows_stops_ask_the_watchdog_not_to_restart_and_start_clears_the_request() {
    let host = TestHost::new(InstallPlatform::Windows);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    let marker = host.service_directory().join("stop-requested");

    // 重新安裝:先要求看門狗別重啟再 taskkill,啟動新的之後標記清掉(否則新看門狗一出生就被要求停止)。
    installer.install(&host.options(PORT), |_| true).unwrap();
    installer.install(&host.options(PORT), |_| true).unwrap();
    assert_eq!(
        installer.system().stop_marker_at_taskkill,
        vec![true],
        "重新安裝停掉舊服務的 taskkill 當下標記已存在"
    );
    assert!(!marker.exists(), "重新安裝啟動新服務後標記要清掉");

    // uninstall:先取消登記(刪 Run 值)再停服務,停止當下標記已存在。
    installer.uninstall().unwrap();
    let commands = &installer.system().commands;
    let delete = commands.iter().rposition(|command| command.starts_with("reg delete")).unwrap();
    let kill = commands.iter().rposition(|command| command.starts_with("taskkill")).unwrap();
    assert!(delete < kill, "uninstall 要先取消登記再停服務:{commands:?}");
    assert_eq!(installer.system().stop_marker_at_taskkill.last(), Some(&true));
}

#[test]
fn windows_stop_that_cannot_leave_the_marker_does_not_kill_the_service() {
    let host = TestHost::new(InstallPlatform::Windows);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    // 標記的位置被資料夾佔住,寫不進去:此時 taskkill 會讓看門狗把舊服務拉回來,所以不能繼續。
    std::fs::create_dir(host.service_directory().join("stop-requested")).unwrap();
    installer.system_mut().commands.clear();

    assert!(installer.install(&host.options(PORT), |_| true).is_err());
    assert!(installer.uninstall().is_err());

    assert!(
        installer.system().commands.iter().all(|command| !command.starts_with("taskkill")),
        "{:?}",
        installer.system().commands
    );
}

#[test]
fn windows_stop_waits_for_the_old_service_to_exit_before_clearing_the_marker() {
    let host = TestHost::new(InstallPlatform::Windows);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    let marker = host.service_directory().join("stop-requested");
    installer.install(&host.options(PORT), |_| true).unwrap();
    std::fs::write(
        host.service_directory().join("running.json"),
        r#"{"version":"0.17.0","port":47820,"pid":4242,"started_at_ms":1795860000000}"#,
    )
    .unwrap();
    installer.system_mut().lingering_checks = 3;

    installer.install(&host.options(PORT), |_| true).unwrap();

    let checks = &installer.system().process_checks;
    assert_eq!(checks.len(), 4, "舊服務還活著的 3 次加上確認消失的 1 次:{checks:?}");
    assert!(
        checks.iter().all(|(pid, marker_present)| *pid == 4242 && *marker_present),
        "等的期間標記要還在:{checks:?}"
    );
    assert!(!marker.exists());
}

#[test]
fn windows_uninstall_from_installed_copy_removes_files_after_it_exits() {
    let host = TestHost::new(InstallPlatform::Windows);
    let home_before = snapshot(&host.home.0);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    let mut environment = host.environment();
    environment.current_executable = host.service_directory().join("bin/purrdr-host-service.exe");
    let mut installer = Installer::new(environment, FakeSystem::ready(&host.home.0));

    installer.uninstall().unwrap();

    assert_eq!(installer.system().deferred_removals, vec![host.service_directory()]);
    assert_eq!(snapshot(&host.home.0), home_before);
}

#[test]
fn missing_prerequisites_fail_with_actionable_message_and_change_nothing() {
    type Breaks = fn(&mut FakeSystem);
    let cases: [(Breaks, InstallError, &[&str]); 4] = [
        (
            |system| system.tailscale_program = None,
            InstallError::TailscaleMissing,
            &["https://tailscale.com/download"],
        ),
        (
            |system| system.backend_state = "NeedsLogin".into(),
            InstallError::TailscaleNotRunning("NeedsLogin".into()),
            &["tailscale up"],
        ),
        (
            |system| system.magic_dns = false,
            InstallError::MagicDnsDisabled,
            &["MagicDNS", "https://login.tailscale.com/admin/dns"],
        ),
        (
            |system| system.https_certificates = false,
            InstallError::HttpsCertificatesDisabled,
            &["HTTPS Certificates", "https://login.tailscale.com/admin/dns"],
        ),
    ];
    for platform in PLATFORMS {
        for (breaks, expected, hints) in &cases {
            let host = TestHost::new(platform);
            let mut system = FakeSystem::ready(&host.home.0);
            breaks(&mut system);
            let system_before = system.state.clone();
            let mut installer = Installer::new(host.environment(), system);

            let error = installer.install(&host.options(PORT), |_| true).unwrap_err();

            assert_eq!(&error, expected);
            for hint in *hints {
                assert!(error.to_string().contains(hint), "{platform:?}: {error} 缺少 {hint}");
            }
            assert!(snapshot(&host.home.0).is_empty(), "{platform:?}: {expected:?}");
            assert_eq!(installer.system().state, system_before);
        }
    }
}

#[test]
fn macos_finds_tailscale_cli_inside_the_app_when_not_on_path() {
    let host = TestHost::new(InstallPlatform::MacOs);
    let mut system = FakeSystem::ready(&host.home.0);
    system.tailscale_program = Some("/Applications/Tailscale.app/Contents/MacOS/Tailscale".into());
    let mut installer = Installer::new(host.environment(), system);

    installer.install(&host.options(PORT), |_| true).unwrap();

    assert!(installer.system().state.serve.contains_key(&format!("{FQDN}:443")));
}

#[test]
fn install_warns_that_host_name_enters_certificate_transparency_and_stops_when_declined() {
    let host = TestHost::new(InstallPlatform::Linux);
    let system = FakeSystem::ready(&host.home.0);
    let system_before = system.state.clone();
    let mut installer = Installer::new(host.environment(), system);
    let mut notice = String::new();

    let error = installer
        .install(&host.options(PORT), |question| {
            notice = question.to_string();
            false
        })
        .unwrap_err();

    assert_eq!(error, InstallError::Declined);
    assert!(notice.contains(FQDN), "{notice}");
    assert!(notice.contains("Certificate Transparency"), "{notice}");
    assert!(snapshot(&host.home.0).is_empty());
    assert_eq!(installer.system().state, system_before);
}

#[test]
fn taken_443_asks_to_use_8443_and_declining_changes_nothing() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut system = FakeSystem::ready(&host.home.0);
        occupy_https_port(&mut system, 443, "http://127.0.0.1:8765");
        let system_before = system.state.clone();
        let mut installer = Installer::new(host.environment(), system);
        let mut questions = Vec::new();

        let error = installer
            .install(&host.options(PORT), |question| {
                questions.push(question.clone());
                false
            })
            .unwrap_err();

        assert_eq!(
            questions,
            [InstallQuestion::UseAnotherHttpsPort {
                taken_port: 443,
                handlers: "/ -> http://127.0.0.1:8765".into(),
                alternative: 8443,
                skipped: vec![skipped(443, "http://127.0.0.1:8765")],
            }],
            "{platform:?}"
        );
        assert_eq!(
            error,
            InstallError::ServePortTaken {
                https_port: 443,
                handlers: "/ -> http://127.0.0.1:8765".into(),
                available: Some(8443)
            }
        );
        assert!(snapshot(&host.home.0).is_empty(), "{platform:?}");
        assert_eq!(installer.system().state, system_before);
    }
}

#[test]
fn taken_443_moves_to_the_first_free_https_port_when_accepted() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut system = FakeSystem::ready(&host.home.0);
        occupy_https_port(&mut system, 443, "http://127.0.0.1:8765");
        occupy_https_port(&mut system, 8443, "http://127.0.0.1:3000");
        let mut installer = Installer::new(host.environment(), system);

        let installed = installer.install(&host.options(PORT), |_| true).unwrap();

        assert_eq!(installed.https_address, Some(format!("https://{FQDN}:9443")), "{platform:?}");
        let serve = &installer.system().state.serve;
        assert_eq!(serve[&format!("{FQDN}:443")]["/"], "http://127.0.0.1:8765");
        assert_eq!(serve[&format!("{FQDN}:8443")]["/"], "http://127.0.0.1:3000");
        assert_eq!(serve[&format!("{FQDN}:9443")]["/"], "http://127.0.0.1:47820");
    }
}

#[test]
fn no_free_https_port_fails_without_asking_or_changing_anything() {
    let host = TestHost::new(InstallPlatform::Windows);
    let mut system = FakeSystem::ready(&host.home.0);
    for https_port in [443, 8443, 9443, 10_000, 10_443] {
        occupy_https_port(&mut system, https_port, "http://127.0.0.1:3000");
    }
    let system_before = system.state.clone();
    let mut installer = Installer::new(host.environment(), system);
    let mut asked_to_move = false;

    let error = installer
        .install(&host.options(PORT), |question| {
            asked_to_move |= matches!(question, InstallQuestion::UseAnotherHttpsPort { .. });
            true
        })
        .unwrap_err();

    assert!(!asked_to_move);
    assert!(
        matches!(
            error,
            InstallError::ServePortTaken {
                https_port: 443,
                available: None,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(snapshot(&host.home.0).is_empty());
    assert_eq!(installer.system().state, system_before);
}

#[test]
fn taken_https_port_given_explicitly_is_not_replaced_by_another_port() {
    let host = TestHost::new(InstallPlatform::MacOs);
    let mut system = FakeSystem::ready(&host.home.0);
    occupy_https_port(&mut system, 8443, "http://127.0.0.1:3000");
    let system_before = system.state.clone();
    let mut installer = Installer::new(host.environment(), system);

    let error = installer.install(&host.options_on_https_port(PORT, 8443), |_| true).unwrap_err();

    assert_eq!(
        error,
        InstallError::ServePortTaken {
            https_port: 8443,
            handlers: "/ -> http://127.0.0.1:3000".into(),
            available: Some(443)
        }
    );
    assert_eq!(installer.system().state, system_before);
}

#[test]
fn failure_after_changes_rolls_everything_back() {
    type Breaks = fn(&mut FakeSystem);
    let cases: [Breaks; 2] = [|system| system.serve_denied = true, |system| system.autostart_fails = true];
    for platform in PLATFORMS {
        for breaks in cases {
            let host = TestHost::new(platform);
            let mut system = FakeSystem::ready(&host.home.0);
            existing_files_and_settings(&host, &mut system);
            breaks(&mut system);
            let home_before = snapshot(&host.home.0);
            let system_before = system.state.clone();
            let mut installer = Installer::new(host.environment(), system);

            let result = installer.install(&host.options(PORT), |_| true);

            let error = result.unwrap_err();
            if platform == InstallPlatform::Linux && matches!(error, InstallError::ServeFailed { .. }) {
                assert!(error.to_string().contains("sudo tailscale set --operator=$USER"), "{error}");
            }
            assert_eq!(snapshot(&host.home.0), home_before, "{platform:?}: {error:?}");
            assert_eq!(installer.system().state, system_before, "{platform:?}: {error:?}");
        }
    }
}

#[test]
fn installing_again_updates_in_place_and_keeps_paired_devices() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let home_before = snapshot(&host.home.0);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(PORT), |_| true).unwrap();
        let devices = host.service_directory().join("devices.json");
        std::fs::write(&devices, "{}").unwrap();
        std::fs::write(host.downloads.0.join(executable_names(platform)[0]), "binary v2").unwrap();

        installer.install(&host.options(47_821), |_| true).unwrap();

        assert_eq!(std::fs::read_to_string(&devices).unwrap(), "{}", "{platform:?}");
        let installed = host.service_directory().join("bin").join(executable_names(platform)[0]);
        assert_eq!(std::fs::read_to_string(installed).unwrap(), "binary v2");
        let state = &installer.system().state;
        assert_eq!(state.serve[&format!("{FQDN}:443")]["/"], "http://127.0.0.1:47821");
        assert!(state.background_processes.len() <= 1, "{platform:?}: {:?}", state.background_processes);
        installer.uninstall().unwrap();
        assert_eq!(snapshot(&host.home.0), home_before, "{platform:?}");
        assert!(installer.system().state.serve.is_empty(), "{platform:?}");
    }
}

#[cfg(windows)]
#[test]
fn installing_again_replaces_an_executable_that_is_open_like_a_running_one() {
    use std::os::windows::fs::OpenOptionsExt;

    let host = TestHost::new(InstallPlatform::Windows);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    let name = executable_names(InstallPlatform::Windows)[0];
    let installed = host.service_directory().join("bin").join(name);
    // 只允許別人讀與改名(同執行中的 exe):不能寫入。
    let _running = std::fs::OpenOptions::new().read(true).share_mode(0x1 | 0x4).open(&installed).unwrap();
    std::fs::write(host.downloads.0.join(name), "binary v2").unwrap();

    installer.install(&host.options(47_821), |_| true).unwrap();

    assert_eq!(std::fs::read_to_string(&installed).unwrap(), "binary v2");
}

/// raychiutw/purrdr.host#51:bootout 是非同步的，舊 job 還沒卸載完就 bootstrap 會回 error 5，服務因此停住。
/// 重新安裝要等 job 卸載完再登記。
#[test]
fn macos_installing_again_waits_for_launchd_to_unload_the_old_job() {
    let host = TestHost::new(InstallPlatform::MacOs);
    let mut system = FakeSystem::ready(&host.home.0);
    system.bootout_lag = 3;
    let mut installer = Installer::new(host.environment(), system);
    installer.install(&host.options(PORT), |_| true).unwrap();

    installer.install(&host.options(PORT), |_| true).unwrap();

    assert!(installer.system().state.launchd_loaded.contains(LAUNCH_AGENT_LABEL));
}

#[test]
fn installing_again_from_the_installed_copy_keeps_the_executables() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(PORT), |_| true).unwrap();
        let mut options = host.options(PORT);
        options.source_directory = host.service_directory().join("bin");

        installer.install(&options, |_| true).unwrap();

        for name in executable_names(platform) {
            let installed = host.service_directory().join("bin").join(name);
            assert_eq!(std::fs::read_to_string(installed).unwrap(), format!("binary {name}"), "{platform:?}");
        }
    }
}

#[test]
fn pairing_uses_installed_address_and_uninstall_removes_paired_devices() {
    let host = TestHost::new(InstallPlatform::current());
    let home_before = snapshot(&host.home.0);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    let pair = ["pair", "--state-dir"]
        .map(str::to_owned)
        .into_iter()
        .chain([host.service_directory().display().to_string()]);

    let output = management::run(&pair.collect::<Vec<_>>(), Platform::current(), &SocketEnvironment::default(), SystemTime::now()).unwrap();

    assert_eq!(default_state_directory(&host.home.0), host.service_directory());
    assert!(output.contains(&format!("https://{FQDN}")), "{output}");
    installer.uninstall().unwrap();
    assert_eq!(snapshot(&host.home.0), home_before);
}

/// 安裝前就有的東西：其他 Purrdr 功能的檔案、別的自動啟動項目、其他埠的 `tailscale serve`。
fn existing_files_and_settings(host: &TestHost, system: &mut FakeSystem) {
    let push = host.home.0.join(".purrdr/push-device/pairing");
    std::fs::create_dir_all(push.parent().unwrap()).unwrap();
    std::fs::write(push, "secret").unwrap();
    std::fs::create_dir_all(host.home.0.join("Library/LaunchAgents")).unwrap();
    std::fs::write(host.home.0.join("Library/LaunchAgents/other.plist"), "other").unwrap();
    std::fs::create_dir_all(host.home.0.join(".config/systemd/user/default.target.wants")).unwrap();
    std::fs::write(host.home.0.join(".config/systemd/user/default.target.wants/other.service"), "other").unwrap();
    system.state.systemd_enabled.insert("other.service".into());
    system.state.run_values.insert("OtherApp".into(), "other.exe".into());
    system
        .state
        .serve
        .insert(format!("{FQDN}:8443"), [("/".to_owned(), "http://127.0.0.1:3000".to_owned())].into());
}

#[test]
fn uninstall_restores_home_and_system_settings_exactly() {
    for platform in PLATFORMS {
        for prepare in [false, true] {
            let host = TestHost::new(platform);
            let mut system = FakeSystem::ready(&host.home.0);
            if prepare {
                existing_files_and_settings(&host, &mut system);
            }
            let home_before = snapshot(&host.home.0);
            let system_before = system.state.clone();
            let mut installer = Installer::new(host.environment(), system);
            installer.install(&host.options(PORT), |_| true).unwrap();

            let uninstalled = installer.uninstall().unwrap();

            assert_eq!(snapshot(&host.home.0), home_before, "家目錄({platform:?}, prepare = {prepare})");
            assert_eq!(installer.system().state, system_before, "系統設定({platform:?}, prepare = {prepare})");
            assert!(uninstalled.warnings.is_empty(), "{:?}", uninstalled.warnings);
        }
    }
}

#[test]
fn https_port_option_serves_beside_another_tool_and_uninstall_closes_only_that_port() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut system = FakeSystem::ready(&host.home.0);
        occupy_https_port(&mut system, 443, "http://127.0.0.1:8765");
        let system_before = system.state.clone();
        let mut installer = Installer::new(host.environment(), system);

        let installed = installer.install(&host.options_on_https_port(PORT, 8443), |_| true).unwrap();

        assert_eq!(installed.https_address, Some(format!("https://{FQDN}:8443")), "{platform:?}");
        let serve = &installer.system().state.serve;
        assert_eq!(serve[&format!("{FQDN}:443")]["/"], "http://127.0.0.1:8765", "{platform:?}");
        assert_eq!(serve[&format!("{FQDN}:8443")]["/"], "http://127.0.0.1:47820", "{platform:?}");
        let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(host.service_directory().join("config.json")).unwrap()).unwrap();
        assert_eq!(config["https_address"], format!("https://{FQDN}:8443"));

        installer.uninstall().unwrap();

        assert_eq!(installer.system().state.serve, system_before.serve, "{platform:?}");
    }
}

#[test]
fn installing_again_keeps_the_saved_https_port() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options_on_https_port(PORT, 8443), |_| true).unwrap();

        let updated = installer.install(&host.options(PORT), |_| true).unwrap();

        assert_eq!(updated.https_address, Some(format!("https://{FQDN}:8443")), "{platform:?}");
        let serve = &installer.system().state.serve;
        assert_eq!(serve.keys().collect::<Vec<_>>(), [&format!("{FQDN}:8443")], "{platform:?}");
    }
}

#[test]
fn moving_to_another_https_port_closes_the_old_one() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();

    installer.install(&host.options_on_https_port(PORT, 10_000), |_| true).unwrap();

    let serve = &installer.system().state.serve;
    assert_eq!(serve.keys().collect::<Vec<_>>(), [&format!("{FQDN}:10000")]);
    installer.uninstall().unwrap();
    assert!(installer.system().state.serve.is_empty());
}

#[test]
fn record_from_0_2_0_without_https_port_means_443() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    let record_file = host.service_directory().join("install.json");
    let mut record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    record.as_object_mut().unwrap().remove("https_port");
    std::fs::write(&record_file, record.to_string()).unwrap();

    installer.uninstall().unwrap();

    assert!(installer.system().state.serve.is_empty());
}

#[test]
fn pairing_link_keeps_the_https_port() {
    let host = TestHost::new(InstallPlatform::current());
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options_on_https_port(PORT, 8443), |_| true).unwrap();
    let pair = ["pair", "--state-dir"]
        .map(str::to_owned)
        .into_iter()
        .chain([host.service_directory().display().to_string()]);

    let output = management::run(&pair.collect::<Vec<_>>(), Platform::current(), &SocketEnvironment::default(), SystemTime::now()).unwrap();

    assert!(output.contains(&format!("Address:      https://{FQDN}:8443")), "{output}");
    assert!(
        output.contains("purrdr://pair?address=https%3A%2F%2Fstudio.tail1234.ts.net%3A8443&code="),
        "{output}"
    );
}

fn record(host: &TestHost) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(host.service_directory().join("install.json")).unwrap()).unwrap()
}

#[test]
fn auto_update_is_on_by_default_off_with_the_option_and_kept_when_installing_again() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT), |_| true).unwrap();
    let default = record(&host)["auto_update"].clone();
    let mut without_auto_update = host.options(PORT);
    without_auto_update.requested.auto_update = Some(Sourced {
        value: false,
        source: Source::Argument,
    });
    installer.install(&without_auto_update, |_| true).unwrap();
    let with_option = record(&host)["auto_update"].clone();
    installer.install(&host.options(PORT), |_| true).unwrap();

    assert_eq!(default, true);
    assert_eq!(with_option, false);
    assert_eq!(record(&host)["auto_update"], false, "再次安裝沿用上次的選擇");
}

#[test]
fn auto_update_can_be_switched_and_records_without_it_mean_on() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    assert_eq!(installer.set_auto_update(false), Err(InstallError::NotInstalled));
    installer.install(&host.options(PORT), |_| true).unwrap();

    installer.set_auto_update(false).unwrap();
    let off = record(&host)["auto_update"].clone();
    installer.set_auto_update(true).unwrap();
    let on = record(&host)["auto_update"].clone();
    let mut from_0_5_0 = record(&host);
    from_0_5_0.as_object_mut().unwrap().remove("auto_update");
    std::fs::write(host.service_directory().join("install.json"), from_0_5_0.to_string()).unwrap();
    installer.install(&host.options(PORT), |_| true).unwrap();

    assert_eq!((off, on), (serde_json::json!(false), serde_json::json!(true)));
    assert_eq!(record(&host)["auto_update"], true);
}

fn skipped(port: u16, target: &str) -> SkippedHttpsPort {
    SkippedHttpsPort {
        port,
        handlers: format!("/ -> {target}"),
    }
}

#[test]
fn suggestion_skips_taken_candidates_and_names_who_uses_them() {
    let host = TestHost::new(InstallPlatform::MacOs);
    let mut system = FakeSystem::ready(&host.home.0);
    occupy_https_port(&mut system, 443, "http://127.0.0.1:8080");
    occupy_https_port(&mut system, 8443, "http://127.0.0.1:8765");
    let mut installer = Installer::new(host.environment(), system);

    let suggestion = installer.suggest_https_port(PORT).unwrap();

    assert_eq!(suggestion.port, Some(9443));
    assert_eq!(
        suggestion.skipped,
        [skipped(443, "http://127.0.0.1:8080"), skipped(8443, "http://127.0.0.1:8765")]
    );
}

#[test]
fn suggestion_reaches_the_last_candidate_and_reports_none_when_all_are_taken() {
    let host = TestHost::new(InstallPlatform::Linux);
    let suggest = |taken: &[u16]| {
        let mut system = FakeSystem::ready(&host.home.0);
        for https_port in taken {
            occupy_https_port(&mut system, *https_port, "http://127.0.0.1:3000");
        }
        Installer::new(host.environment(), system).suggest_https_port(PORT).unwrap()
    };

    let last_free = suggest(&[443, 8443, 9443, 10_000]);
    assert_eq!(last_free.port, Some(10_443));
    assert_eq!(last_free.skipped.len(), 4);

    let none_free = suggest(&[443, 8443, 9443, 10_000, 10_443]);
    assert_eq!(none_free.port, None);
    assert_eq!(none_free.skipped.len(), 5);
}

#[test]
fn suggestion_keeps_the_port_this_host_service_already_uses_without_skips() {
    let host = TestHost::new(InstallPlatform::MacOs);
    let mut system = FakeSystem::ready(&host.home.0);
    occupy_https_port(&mut system, 443, "http://127.0.0.1:8080");
    let mut installer = Installer::new(host.environment(), system);
    installer.install(&host.options_on_https_port(PORT, 9443), |_| true).unwrap();

    let suggestion = installer.suggest_https_port(PORT).unwrap();

    assert_eq!(suggestion.port, Some(9443));
    assert!(suggestion.skipped.is_empty(), "{:?}", suggestion.skipped);
}

#[test]
fn suggestion_treats_a_port_already_serving_this_service_as_available() {
    let host = TestHost::new(InstallPlatform::Windows);
    let mut system = FakeSystem::ready(&host.home.0);
    occupy_https_port(&mut system, 443, &format!("http://127.0.0.1:{PORT}"));
    let mut installer = Installer::new(host.environment(), system);

    let suggestion = installer.suggest_https_port(PORT).unwrap();

    assert_eq!(suggestion.port, Some(443));
    assert!(suggestion.skipped.is_empty());
}

#[test]
fn installing_again_on_the_same_host_name_does_not_repeat_the_certificate_notice() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    let mut first = 0;
    installer
        .install(&host.options(PORT), |question| {
            first += usize::from(matches!(question, InstallQuestion::CertificateTransparency { .. }));
            true
        })
        .unwrap();
    let mut again = 0;

    installer
        .install(&host.options(PORT), |question| {
            again += usize::from(matches!(question, InstallQuestion::CertificateTransparency { .. }));
            true
        })
        .unwrap();

    assert_eq!((first, again), (1, 0));
}

#[test]
fn uninstall_restores_the_antigravity_status_line_that_points_at_the_installed_executable() {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    let original = "{\"theme\": \"dark\"}
";
    let installed = "{\"statusLine\": {\"command\": \"~/.purrdr/host-service/bin/purrdr-host-service antigravity-statusline\"}, \"theme\": \"dark\"}
";
    let settings = host.home.0.join(".gemini/antigravity-cli/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, installed).unwrap();
    let digest: String = Sha256::digest(installed.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
    let journal = serde_json::json!({"version": 1, "entries": [{
        "path": ".gemini/antigravity-cli/settings.json",
        "original": base64::engine::general_purpose::STANDARD.encode(original),
        "installedDigest": digest
    }]});
    std::fs::create_dir_all(host.home.0.join(".purrdr/antigravity-usage")).unwrap();
    std::fs::write(host.home.0.join(".purrdr/antigravity-usage/journal.json"), journal.to_string()).unwrap();

    let uninstalled = installer.uninstall().unwrap();

    assert!(uninstalled.warnings.is_empty(), "{:?}", uninstalled.warnings);
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), original);
    assert!(!host.home.0.join(".purrdr/antigravity-usage").exists());
}

#[test]
fn uninstall_restores_the_claude_hooks_that_point_at_the_installed_executable() {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    let original = "{\"theme\": \"dark\"}\n";
    let installed = "{\"hooks\": {\"Stop\": [{\"hooks\": [{\"command\": \"[ -x ~/.purrdr/host-service/bin/purrdr-host-service ] && ~/.purrdr/host-service/bin/purrdr-host-service claude-hook; exit 0\", \"type\": \"command\"}]}]}, \"theme\": \"dark\"}\n";
    let settings = host.home.0.join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, installed).unwrap();
    let digest: String = Sha256::digest(installed.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
    let journal = serde_json::json!({"version": 1, "entries": [{
        "path": ".claude/settings.json",
        "original": base64::engine::general_purpose::STANDARD.encode(original),
        "installedDigest": digest
    }]});
    std::fs::create_dir_all(host.home.0.join(".purrdr/claude-hooks")).unwrap();
    std::fs::write(host.home.0.join(".purrdr/claude-hooks/journal.json"), journal.to_string()).unwrap();

    let uninstalled = installer.uninstall().unwrap();

    assert!(uninstalled.warnings.is_empty(), "{:?}", uninstalled.warnings);
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), original);
    assert!(!host.home.0.join(".purrdr/claude-hooks").exists());
}

#[test]
fn uninstall_removes_the_theme_reference_folder() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    std::fs::create_dir_all(host.home.0.join(".purrdr/theme")).unwrap();
    std::fs::write(host.home.0.join(".purrdr/theme/README.md"), "# Purrdr host theme\n").unwrap();

    let uninstalled = installer.uninstall().unwrap();

    assert!(uninstalled.warnings.is_empty(), "{:?}", uninstalled.warnings);
    assert!(!host.home.0.join(".purrdr/theme").exists());
}

#[cfg(windows)]
#[test]
fn uninstall_removes_the_codex_launcher_profile_block_it_installed() {
    const PROFILE: &str = "Documents/PowerShell/Microsoft.PowerShell_profile.ps1";
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    let block = "# >>> Purrdr Codex launcher >>>\r\n# test block\r\n# <<< Purrdr Codex launcher <<<\r\n";
    let profile = host.home.0.join(PROFILE);
    std::fs::create_dir_all(profile.parent().unwrap()).unwrap();
    std::fs::write(&profile, block).unwrap();
    let digest: String = sha2::Sha256::digest(block.replace('\r', "").as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    std::fs::create_dir_all(host.home.0.join(".purrdr/codex-launcher")).unwrap();
    let journal = serde_json::json!({
        "version": 1,
        "entries": [{"path": PROFILE, "installedDigest": digest, "createdFile": true}],
        "createdDirectories": ["Documents", "Documents/PowerShell"]
    });
    std::fs::write(host.home.0.join(".purrdr/codex-launcher/journal.json"), journal.to_string()).unwrap();

    let uninstalled = installer.uninstall().unwrap();

    assert!(uninstalled.warnings.is_empty(), "{:?}", uninstalled.warnings);
    assert!(!profile.exists(), "自己建立的 profile 空了就刪掉");
    assert!(!host.home.0.join(".purrdr/codex-launcher").exists());
}

#[cfg(unix)]
#[test]
fn uninstall_removes_the_codex_launcher_it_installed() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT), |_| true).unwrap();
    let launcher = host.home.0.join(".local/bin/codex");
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    std::fs::write(&launcher, "#!/bin/sh\n").unwrap();
    let digest: String = sha2::Sha256::digest(b"#!/bin/sh\n").iter().map(|byte| format!("{byte:02x}")).collect();
    std::fs::create_dir_all(host.home.0.join(".purrdr/codex-launcher")).unwrap();
    let journal =
        serde_json::json!({"version": 1, "entries": [{"path": ".local/bin/codex", "installedDigest": digest}], "createdDirectories": [".local", ".local/bin"]});
    std::fs::write(host.home.0.join(".purrdr/codex-launcher/journal.json"), journal.to_string()).unwrap();

    let uninstalled = installer.uninstall().unwrap();

    assert!(uninstalled.warnings.is_empty(), "{:?}", uninstalled.warnings);
    assert!(!launcher.exists());
    assert!(!host.home.0.join(".purrdr/codex-launcher").exists());
}
