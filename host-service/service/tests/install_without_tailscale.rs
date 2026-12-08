//! 略過 Tailscale 的安裝(raychiutw/purrdr.host#127):只走 SSH 的主機也裝得起來，解除安裝完整還原。

use crate::install_support;

use install_support::{FQDN, FakeSystem, ScriptedPrompter, TestHost, snapshot};

use purrdr_host_service::install::interactive::install_interactively;
use purrdr_host_service::install::non_interactive::{install_without_prompting, success_json};
use purrdr_host_service::install::settings::{RequestedSettings, Source};
use purrdr_host_service::install::{InstallCommand, InstallError, InstallPlatform, InstallQuestion, Installer, rerun_install_command};

const PLATFORMS: [InstallPlatform; 3] = [InstallPlatform::MacOs, InstallPlatform::Linux, InstallPlatform::Windows];
const PORT: u16 = 47_820;

fn without_tailscale_installed(host: &TestHost) -> FakeSystem {
    let mut system = FakeSystem::ready(&host.home.0);
    system.tailscale_program = None;
    system
}

fn tailscale_commands(system: &FakeSystem) -> Vec<String> {
    system
        .commands
        .iter()
        .filter(|command| command.to_lowercase().contains("tailscale"))
        .cloned()
        .collect()
}

#[test]
fn installs_without_tailscale_and_never_runs_it() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), without_tailscale_installed(&host));

        let installed = installer.install(&host.options_without_tailscale(PORT), |_| true).unwrap();

        assert_eq!(installed.https_address, None, "{platform:?}");
        assert!(host.service_directory().join("install.json").exists(), "{platform:?}");
        assert!(
            tailscale_commands(installer.system()).is_empty(),
            "{platform:?}: {:?}",
            installer.system().commands
        );
        assert!(installer.system().state.serve.is_empty(), "{platform:?}");
    }
}

#[test]
fn first_install_without_yes_stops_before_writing_anything() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), without_tailscale_installed(&host));
        let system_before = installer.system().state.clone();

        let error = install_without_prompting(&mut installer, &host.options_without_tailscale(PORT), false, |_| {}).unwrap_err();

        assert!(
            matches!(&error, InstallError::ConsentRequired { notice } if notice.contains("SSH")),
            "{platform:?}: {error:?}"
        );
        assert!(snapshot(&host.home.0).is_empty(), "{platform:?}");
        assert_eq!(installer.system().state, system_before, "{platform:?}");
    }
}

#[test]
fn first_install_with_yes_agrees_to_the_changes_and_reports_a_readable_result() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), without_tailscale_installed(&host));
    let mut asked = Vec::new();

    let installed = install_without_prompting(&mut installer, &host.options_without_tailscale(PORT), true, |question| {
        asked.push(question.clone())
    })
    .unwrap();
    let json = success_json(&installed);

    assert_eq!(asked, vec![InstallQuestion::InstallWithoutTailscale]);
    assert_eq!(json["ok"], true);
    assert_eq!(json["https_address"], serde_json::Value::Null);
    assert_eq!(json["settings"]["tailscale"], serde_json::json!({ "value": false, "source": "argument" }));
}

#[test]
fn uninstall_restores_home_and_system_exactly() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut system = without_tailscale_installed(&host);
        system.state.run_values.insert("OtherApp".into(), "other.exe".into());
        std::fs::create_dir_all(host.home.0.join(".purrdr/push-device")).unwrap();
        std::fs::write(host.home.0.join(".purrdr/push-device/pairing"), "secret").unwrap();
        let home_before = snapshot(&host.home.0);
        let system_before = system.state.clone();
        let mut installer = Installer::new(host.environment(), system);
        installer.install(&host.options_without_tailscale(PORT), |_| true).unwrap();

        let uninstalled = installer.uninstall().unwrap();

        assert_eq!(snapshot(&host.home.0), home_before, "{platform:?}");
        assert_eq!(installer.system().state, system_before, "{platform:?}");
        assert!(uninstalled.warnings.is_empty(), "{platform:?}: {:?}", uninstalled.warnings);
        assert!(tailscale_commands(installer.system()).is_empty(), "{platform:?}");
    }
}

#[test]
fn installing_again_keeps_skipping_tailscale_without_asking() {
    let host = TestHost::new(InstallPlatform::MacOs);
    let mut installer = Installer::new(host.environment(), without_tailscale_installed(&host));
    installer.install(&host.options_without_tailscale(PORT), |_| true).unwrap();

    let installed = install_without_prompting(&mut installer, &host.options(PORT), false, |_| {}).unwrap();

    assert_eq!(installed.https_address, None);
    assert_eq!(
        (installed.settings.tailscale.value, installed.settings.tailscale.source),
        (false, Source::Previous)
    );
}

#[test]
fn switching_an_installed_host_to_skip_tailscale_closes_its_https_port() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let system = FakeSystem::ready(&host.home.0);
        let system_before = system.state.clone();
        let mut installer = Installer::new(host.environment(), system);
        installer.install(&host.options(PORT), |_| true).unwrap();
        assert!(installer.system().state.serve.contains_key(&format!("{FQDN}:443")));

        let installed = installer.install(&host.options_without_tailscale(PORT), |_| true).unwrap();

        assert_eq!(installed.https_address, None, "{platform:?}");
        // 在 Windows 上模擬 macOS／Linux 時另有「建不了 symlink」的警告，與這裡驗的關閉 HTTPS 無關。
        assert!(
            !installed.warnings.iter().any(|warning| warning.contains("tailscale")),
            "{platform:?}: {:?}",
            installed.warnings
        );
        assert!(installer.system().state.serve.is_empty(), "{platform:?}");
        installer.uninstall().unwrap();
        assert_eq!(installer.system().state, system_before, "{platform:?}");
    }
}

#[test]
fn completion_message_points_to_ssh_instead_of_an_https_address() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), without_tailscale_installed(&host));

    let message = installer.install(&host.options_without_tailscale(PORT), |_| true).unwrap().to_string();

    assert!(message.contains("over SSH"), "{message}");
    assert!(!message.contains("HTTPS address"), "{message}");
    assert!(message.contains("Change later"), "{message}");
}

#[test]
fn interactive_summary_says_tailscale_is_skipped_and_enter_installs() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), without_tailscale_installed(&host));
    let mut prompter = ScriptedPrompter::new(&[""]);

    let installed = install_interactively(&mut installer, host.options_without_tailscale(PORT), &mut prompter).unwrap();

    let screen = &prompter.transcript;
    assert!(screen.contains("Tailscale: skipped"), "{screen}");
    assert!(!screen.contains("HTTPS port"), "{screen}");
    assert_eq!(installed.https_address, None);
    assert!(prompter.unused().is_empty());
}

fn arguments(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

#[test]
fn no_tailscale_option_and_variable_are_read_and_kept_in_the_rerun_command() {
    let Some(Ok(command)) = InstallCommand::parse(&arguments("install --no-tailscale --json")) else {
        panic!("無法解析");
    };
    assert!(matches!(command, InstallCommand::Install { tailscale: Some(false), .. }), "{command:?}");
    assert_eq!(
        InstallCommand::parse(&arguments("install --tailscale --no-tailscale")),
        Some(Err("conflicting options: --tailscale and --no-tailscale".to_owned()))
    );
    assert!(rerun_install_command("purrdr install", &command.agreeing(), InstallPlatform::Linux).contains("--no-tailscale"));

    let from_variable = RequestedSettings::resolve(&InstallCommand::parse(&arguments("install")).unwrap().unwrap(), |name| {
        (name == "PURRDR_TAILSCALE").then(|| "0".to_owned())
    })
    .unwrap();
    assert_eq!(
        from_variable.tailscale.map(|setting| (setting.value, setting.source)),
        Some((false, Source::Environment))
    );
}
