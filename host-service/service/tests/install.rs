//! 主機服務的安裝、自動啟動與解除安裝(#62、ADR-0010):暫存家目錄加上假系統，三平台流程都在每個 CI 平台跑。

use crate::install_support;

use install_support::{FQDN, FakeSystem, LAUNCH_AGENT_LABEL, RUN_VALUE, SYSTEMD_UNIT, TestHost, executable_names, snapshot};
use sha2::Digest;
use std::time::SystemTime;

#[cfg(unix)]
use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::install::settings::{Source, Sourced};
use purrdr_host_service::install::{InstallError, InstallPlatform, Installer};
use purrdr_host_service::management;
use purrdr_host_service::state_directory::default_state_directory;

const PORT: u16 = 47_820;
const PLATFORMS: [InstallPlatform; 3] = [InstallPlatform::MacOs, InstallPlatform::Linux, InstallPlatform::Windows];

#[test]
fn macos_install_starts_launch_agent_without_touching_tailscale() {
    let host = TestHost::new(InstallPlatform::MacOs);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT)).unwrap();

    let system = installer.system();
    assert!(system.state.launchd_loaded.contains(LAUNCH_AGENT_LABEL));
    assert!(system.state.serve.is_empty());
    let plist = std::fs::read_to_string(host.home.0.join(format!("Library/LaunchAgents/{LAUNCH_AGENT_LABEL}.plist"))).unwrap();
    let installed_binary = host.service_directory().join("bin").join("purrdr-host-service");
    assert!(plist.contains(&format!("<string>{}</string>", installed_binary.display())), "{plist}");
    assert!(plist.contains("<key>RunAtLoad</key>"));
    assert_eq!(std::fs::read_to_string(&installed_binary).unwrap(), "binary purrdr-host-service");
    let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(host.service_directory().join("config.json")).unwrap()).unwrap();
    assert_eq!(config.get("https_address"), None);
}

#[test]
fn linux_install_enables_systemd_user_unit_started_at_login() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT)).unwrap();

    let system = installer.system();
    assert!(system.state.systemd_enabled.contains(SYSTEMD_UNIT));
    assert!(system.state.systemd_active.contains(SYSTEMD_UNIT));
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

    installer.install(&host.options(PORT)).unwrap();

    let plist = std::fs::read_to_string(host.home.0.join(format!("Library/LaunchAgents/{LAUNCH_AGENT_LABEL}.plist"))).unwrap();
    assert!(!plist.contains("StandardOutPath"), "{plist}");
    assert!(!plist.contains("StandardErrorPath"), "{plist}");
}

#[test]
fn linux_unit_discards_output_instead_of_filling_the_journal_with_a_second_copy_of_the_log() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT)).unwrap();

    let unit = std::fs::read_to_string(host.home.0.join(".config/systemd/user").join(SYSTEMD_UNIT)).unwrap();
    assert!(unit.contains("StandardOutput=null\n"), "{unit}");
    assert!(unit.contains("StandardError=null\n"), "{unit}");
}

#[test]
fn install_creates_the_logs_folder_and_uninstall_removes_it_with_what_the_service_wrote() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(PORT)).unwrap();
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
        installer.install(&host.options(PORT)).unwrap();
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

    installer.install(&host.options(PORT)).unwrap();

    assert!(host.home.0.join("xdg/systemd/user").join(SYSTEMD_UNIT).is_file());
    assert!(!host.home.0.join(".config").exists());
}

#[test]
fn windows_install_registers_windowless_executable_at_logon_and_starts_it() {
    let host = TestHost::new(InstallPlatform::Windows);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT)).unwrap();

    let background = host.service_directory().join("bin").join("purrdr-host-service-background.exe");
    let system = installer.system();
    assert_eq!(system.state.run_values[RUN_VALUE], format!("\"{}\" --port 47820", background.display()));
    assert_eq!(
        system.state.background_processes,
        vec![vec![background.display().to_string(), "--port".into(), "47820".into()]]
    );
    assert!(host.service_directory().join("bin/purrdr-host-service.exe").is_file());
}

#[test]
fn windows_stopping_the_service_clears_running_json_so_the_restart_is_not_reported_as_a_crash() {
    let host = TestHost::new(InstallPlatform::Windows);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT)).unwrap();
    let marker = host.service_directory().join("running.json");

    // 重新安裝會先以 taskkill /F 停掉舊的服務;它寫不出關閉紀錄,所以停止的人要清掉 running.json。
    std::fs::write(&marker, r#"{"version":"0.17.0","port":47820,"pid":4242,"started_at_ms":1795860000000}"#).unwrap();
    installer.install(&host.options(PORT)).unwrap();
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
    installer.install(&host.options(PORT)).unwrap();
    installer.install(&host.options(PORT)).unwrap();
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
    installer.install(&host.options(PORT)).unwrap();
    // 標記的位置被資料夾佔住,寫不進去:此時 taskkill 會讓看門狗把舊服務拉回來,所以不能繼續。
    std::fs::create_dir(host.service_directory().join("stop-requested")).unwrap();
    installer.system_mut().commands.clear();

    assert!(installer.install(&host.options(PORT)).is_err());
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
    installer.install(&host.options(PORT)).unwrap();
    std::fs::write(
        host.service_directory().join("running.json"),
        r#"{"version":"0.17.0","port":47820,"pid":4242,"started_at_ms":1795860000000}"#,
    )
    .unwrap();
    installer.system_mut().lingering_checks = 3;

    installer.install(&host.options(PORT)).unwrap();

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
    installer.install(&host.options(PORT)).unwrap();
    let mut environment = host.environment();
    environment.current_executable = host.service_directory().join("bin/purrdr-host-service.exe");
    let mut installer = Installer::new(environment, FakeSystem::ready(&host.home.0));

    installer.uninstall().unwrap();

    assert_eq!(installer.system().deferred_removals, vec![host.service_directory()]);
    assert_eq!(snapshot(&host.home.0), home_before);
}

#[test]
fn failure_after_changes_rolls_everything_back() {
    type Breaks = fn(&mut FakeSystem);
    let cases: [Breaks; 1] = [|system| system.autostart_fails = true];
    for platform in PLATFORMS {
        for breaks in cases {
            let host = TestHost::new(platform);
            let mut system = FakeSystem::ready(&host.home.0);
            existing_files_and_settings(&host, &mut system);
            breaks(&mut system);
            let home_before = snapshot(&host.home.0);
            let system_before = system.state.clone();
            let mut installer = Installer::new(host.environment(), system);

            let result = installer.install(&host.options(PORT));

            let error = result.unwrap_err();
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
        installer.install(&host.options(PORT)).unwrap();
        let devices = host.service_directory().join("devices.json");
        std::fs::write(&devices, "{}").unwrap();
        std::fs::write(host.downloads.0.join(executable_names(platform)[0]), "binary v2").unwrap();

        installer.install(&host.options(47_821)).unwrap();

        assert_eq!(std::fs::read_to_string(&devices).unwrap(), "{}", "{platform:?}");
        let installed = host.service_directory().join("bin").join(executable_names(platform)[0]);
        assert_eq!(std::fs::read_to_string(installed).unwrap(), "binary v2");
        let state = &installer.system().state;
        assert!(state.background_processes.len() <= 1, "{platform:?}: {:?}", state.background_processes);
        installer.uninstall().unwrap();
        assert_eq!(snapshot(&host.home.0), home_before, "{platform:?}");
    }
}

#[test]
fn uninstalling_removes_the_orca_pairing_and_says_how_to_revoke_it() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let home_before = snapshot(&host.home.0);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(PORT)).unwrap();
        let link = crate::support::fake_orca::pairing_link(&serde_json::json!({}));
        let pairing = purrdr_host_service::orca::Pairing::from_link(&link).unwrap();
        purrdr_host_service::orca::PairingStore::new(&host.service_directory()).save(&pairing).unwrap();

        let uninstalled = installer.uninstall().unwrap();

        assert_eq!(snapshot(&host.home.0), home_before, "{platform:?}");
        let warnings = uninstalled.warnings.join("\n");
        assert!(warnings.contains("orca pair revoke device-1"), "{platform:?}: {warnings}");
        assert!(!warnings.contains(crate::support::fake_orca::TOKEN), "{platform:?}");
    }
}

#[cfg(windows)]
#[test]
fn installing_again_replaces_an_executable_that_is_open_like_a_running_one() {
    use std::os::windows::fs::OpenOptionsExt;

    let host = TestHost::new(InstallPlatform::Windows);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT)).unwrap();
    let name = executable_names(InstallPlatform::Windows)[0];
    let installed = host.service_directory().join("bin").join(name);
    // 只允許別人讀與改名(同執行中的 exe):不能寫入。
    let _running = std::fs::OpenOptions::new().read(true).share_mode(0x1 | 0x4).open(&installed).unwrap();
    std::fs::write(host.downloads.0.join(name), "binary v2").unwrap();

    installer.install(&host.options(47_821)).unwrap();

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
    installer.install(&host.options(PORT)).unwrap();

    installer.install(&host.options(PORT)).unwrap();

    assert!(installer.system().state.launchd_loaded.contains(LAUNCH_AGENT_LABEL));
}

#[test]
fn installing_again_from_the_installed_copy_keeps_the_executables() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(PORT)).unwrap();
        let mut options = host.options(PORT);
        options.source_directory = host.service_directory().join("bin");

        installer.install(&options).unwrap();

        for name in executable_names(platform) {
            let installed = host.service_directory().join("bin").join(name);
            assert_eq!(std::fs::read_to_string(installed).unwrap(), format!("binary {name}"), "{platform:?}");
        }
    }
}

#[test]
fn pairing_uses_the_configured_address_and_uninstall_removes_paired_devices() {
    let host = TestHost::new(InstallPlatform::current());
    let home_before = snapshot(&host.home.0);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT)).unwrap();
    let config_file = host.service_directory().join("config.json");
    let mut config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&config_file).unwrap()).unwrap();
    config["https_address"] = "https://studio.example.test".into();
    std::fs::write(&config_file, config.to_string()).unwrap();
    crate::support::pair_first_device(&host.service_directory());
    let pair = ["pair", "--state-dir"]
        .map(str::to_owned)
        .into_iter()
        .chain([host.service_directory().display().to_string()]);

    let output = management::run(&pair.collect::<Vec<_>>(), Platform::current(), &SocketEnvironment::default(), SystemTime::now()).unwrap();

    assert_eq!(default_state_directory(&host.home.0), host.service_directory());
    assert!(output.contains("https://studio.example.test"), "{output}");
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
            installer.install(&host.options(PORT)).unwrap();

            let uninstalled = installer.uninstall().unwrap();

            assert_eq!(snapshot(&host.home.0), home_before, "家目錄({platform:?}, prepare = {prepare})");
            assert_eq!(installer.system().state, system_before, "系統設定({platform:?}, prepare = {prepare})");
            assert!(uninstalled.warnings.is_empty(), "{:?}", uninstalled.warnings);
        }
    }
}

fn record(host: &TestHost) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(host.service_directory().join("install.json")).unwrap()).unwrap()
}

#[test]
fn auto_update_is_on_by_default_off_with_the_option_and_kept_when_installing_again() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT)).unwrap();
    let default = record(&host)["auto_update"].clone();
    let mut without_auto_update = host.options(PORT);
    without_auto_update.requested.auto_update = Some(Sourced {
        value: false,
        source: Source::Argument,
    });
    installer.install(&without_auto_update).unwrap();
    let with_option = record(&host)["auto_update"].clone();
    installer.install(&host.options(PORT)).unwrap();

    assert_eq!(default, true);
    assert_eq!(with_option, false);
    assert_eq!(record(&host)["auto_update"], false, "再次安裝沿用上次的選擇");
}

#[test]
fn auto_update_can_be_switched_and_records_without_it_mean_on() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    assert_eq!(installer.set_auto_update(false), Err(InstallError::NotInstalled));
    installer.install(&host.options(PORT)).unwrap();

    installer.set_auto_update(false).unwrap();
    let off = record(&host)["auto_update"].clone();
    installer.set_auto_update(true).unwrap();
    let on = record(&host)["auto_update"].clone();
    let mut from_0_5_0 = record(&host);
    from_0_5_0.as_object_mut().unwrap().remove("auto_update");
    std::fs::write(host.service_directory().join("install.json"), from_0_5_0.to_string()).unwrap();
    installer.install(&host.options(PORT)).unwrap();

    assert_eq!((off, on), (serde_json::json!(false), serde_json::json!(true)));
    assert_eq!(record(&host)["auto_update"], true);
}

#[test]
fn uninstall_restores_the_antigravity_status_line_that_points_at_the_installed_executable() {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT)).unwrap();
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
    installer.install(&host.options(PORT)).unwrap();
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
    installer.install(&host.options(PORT)).unwrap();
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
    installer.install(&host.options(PORT)).unwrap();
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
    installer.install(&host.options(PORT)).unwrap();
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

#[test]
fn settings_changed_at_the_same_time_are_both_kept() {
    use purrdr_host_service::update::Channel;
    let host = TestHost::new(InstallPlatform::Linux);
    let installer = || Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer().install(&host.options(PORT)).unwrap();

    for round in 0..100 {
        let (enabled, channel, expected) = if round % 2 == 0 {
            (false, Channel::Beta, "beta")
        } else {
            (true, Channel::Stable, "stable")
        };
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut installer = installer();
                barrier.wait();
                installer.set_auto_update(enabled).unwrap();
            });
            scope.spawn(|| {
                let mut installer = installer();
                barrier.wait();
                installer.set_channel(channel).unwrap();
            });
        });

        let record = record(&host);
        assert_eq!(
            (&record["auto_update"], &record["channel"]),
            (&enabled.into(), &expected.into()),
            "round {round}"
        );
    }
    installer().uninstall().unwrap();
    assert!(!host.service_directory().exists());
}

#[test]
fn installing_on_linux_warns_when_the_service_stops_at_logout() {
    let warnings = |platform, linger| {
        let host = TestHost::new(platform);
        let mut system = FakeSystem::ready(&host.home.0);
        system.linger = linger;
        Installer::new(host.environment(), system)
            .install(&host.options(PORT))
            .unwrap()
            .warnings
            .join("\n")
    };

    let stops = warnings(InstallPlatform::Linux, Some(false));

    assert!(stops.contains("stops when you log out") && stops.contains("loginctl enable-linger"), "{stops}");
    for (platform, linger) in [
        (InstallPlatform::Linux, Some(true)),
        (InstallPlatform::Linux, None),
        (InstallPlatform::MacOs, Some(false)),
        (InstallPlatform::Windows, Some(false)),
    ] {
        assert!(!warnings(platform, linger).contains("linger"), "{platform:?} {linger:?}");
    }
}

/// 假的 herdr:claude 的整合與推播外掛裝著,移除後就不見;每次呼叫記在 `calls`。
#[cfg(unix)]
fn herdr_with_what_purrdr_installed(directory: &std::path::Path) -> HerdrCli {
    use std::os::unix::fs::PermissionsExt;
    let program = directory.join("herdr");
    let script = format!(
        r#"#!/bin/sh
cd '{}' || exit 1
echo "$*" >> calls
case "$*" in
  "integration status")
    for agent in claude codex; do
      if [ -e "removed-$agent" ]; then echo "$agent: not installed (/h/$agent)"; else echo "$agent: current (v11) (/h/$agent)"; fi
    done ;;
  "integration uninstall claude") touch removed-claude ;;
  *"plugin list --plugin purrdr.push --json") echo '{{"result":{{"plugins":[{{"plugin_id":"purrdr.push","version":"0.12.0"}}]}}}}' ;;
  "plugin uninstall purrdr.push") touch removed-plugin ;;
  *) echo "unexpected: $*" >&2; exit 1 ;;
esac
"#,
        directory.display()
    );
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    HerdrCli::at_path(program, Vec::new())
}

#[cfg(unix)]
#[tokio::test]
async fn uninstall_undoes_the_agent_integrations_the_codex_title_and_the_push_plugin_it_added() {
    let host = TestHost::new(InstallPlatform::Linux);
    let tools = install_support::TempDirectory::new("herdr");
    let codex_home = host.home.0.join("codex");
    let mut environment = host.environment();
    environment.codex_home = Some(codex_home.clone());
    let mut installer = Installer::new(environment, FakeSystem::ready(&host.home.0)).with_herdr_cli(herdr_with_what_purrdr_installed(&tools.0));
    installer.install(&host.options(PORT)).unwrap();
    let record = |feature: &str, journal: serde_json::Value| {
        let directory = host.home.0.join(".purrdr").join(feature);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("journal.json"), journal.to_string()).unwrap();
        directory
    };
    let integrations = record(
        "agent-integration",
        serde_json::json!({"version": 1, "entries": [{"agent": "claude", "before_state": "not_installed"}, {"agent": "codex", "before_state": "current"}]}),
    );
    let title = record(
        "codex-pane-title",
        serde_json::json!({"version": 1, "entries": [{"agent": "codex", "before_state": "not_enabled"}]}),
    );
    let plugin = record("push-plugin", serde_json::json!({"version": 1, "entries": []}));
    std::fs::create_dir_all(&codex_home).unwrap();
    let config = codex_home.join("config.toml");
    std::fs::write(&config, "[tui]\nterminal_title = [\"spinner\", \"thread-id\"]\n").unwrap();

    let uninstalled = installer.uninstall().unwrap();

    assert!(uninstalled.warnings.is_empty(), "{:?}", uninstalled.warnings);
    assert!(tools.0.join("removed-claude").exists(), "Purrdr 裝的整合要移除");
    let calls = std::fs::read_to_string(tools.0.join("calls")).unwrap();
    assert!(!calls.contains("uninstall codex"), "使用者自己裝的不動:{calls}");
    assert!(tools.0.join("removed-plugin").exists());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "[tui]\nterminal_title = [\"spinner\"]\n");
    for directory in [integrations, title, plugin] {
        assert!(!directory.exists(), "{}", directory.display());
    }
}

#[cfg(unix)]
#[test]
fn uninstall_does_not_run_herdr_when_purrdr_added_nothing_to_it() {
    let host = TestHost::new(InstallPlatform::Linux);
    let tools = install_support::TempDirectory::new("herdr");
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0)).with_herdr_cli(herdr_with_what_purrdr_installed(&tools.0));
    installer.install(&host.options(PORT)).unwrap();

    let uninstalled = installer.uninstall().unwrap();

    assert!(uninstalled.warnings.is_empty(), "{:?}", uninstalled.warnings);
    assert!(!tools.0.join("calls").exists());
}

#[cfg(unix)]
#[test]
fn uninstall_says_what_herdr_could_not_undo() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer =
        Installer::new(host.environment(), FakeSystem::ready(&host.home.0)).with_herdr_cli(HerdrCli::at_path(host.home.0.join("no-herdr"), Vec::new()));
    installer.install(&host.options(PORT)).unwrap();
    for (feature, entries) in [
        ("agent-integration", serde_json::json!([{"agent": "claude", "before_state": "not_installed"}])),
        ("push-plugin", serde_json::json!([])),
    ] {
        let directory = host.home.0.join(".purrdr").join(feature);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("journal.json"),
            serde_json::json!({"version": 1, "entries": entries}).to_string(),
        )
        .unwrap();
    }

    let warnings = installer.uninstall().unwrap().warnings.join("\n");

    assert!(warnings.contains("herdr agent integration was not removed"), "{warnings}");
    assert!(warnings.contains("push plugin was not removed"), "{warnings}");
}
