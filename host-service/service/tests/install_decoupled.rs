//! 安裝與 Tailscale 脫鉤(raychiutw/purrdr.host#418、ADR-0035):安裝不碰 Tailscale,舊安裝紀錄的 serve 移轉給 Tailscale 設定。

use crate::install_support;

use install_support::{FQDN, FakeSystem, ScriptedPrompter, TestHost, occupy_https_port, snapshot};

use purrdr_host_service::install::interactive::install_interactively;
use purrdr_host_service::install::settings::RequestedSettings;
use purrdr_host_service::install::{InstallCommand, InstallOptions, InstallPlatform, Installer};
use purrdr_host_service::tailscale::setup::TailscaleSetup;
use serde_json::{Value, json};

const PLATFORMS: [InstallPlatform; 3] = [InstallPlatform::MacOs, InstallPlatform::Linux, InstallPlatform::Windows];
const PORT: u16 = 47_820;

fn tailscale_commands(system: &FakeSystem) -> Vec<String> {
    system
        .commands
        .iter()
        .filter(|command| command.to_lowercase().contains("tailscale"))
        .cloned()
        .collect()
}

fn json_file(host: &TestHost, name: &str) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(host.service_directory().join(name)).ok()?).ok()
}

fn stopped_tailscale(host: &TestHost) -> FakeSystem {
    let mut system = FakeSystem::ready(&host.home.0);
    system.backend_state = "Stopped".into();
    system
}

/// 把剛裝好的主機改成「舊版安裝設好 serve」的樣子:舊紀錄欄位、`config.json` 的位址與 serve 設定。
fn make_legacy_serve_host(host: &TestHost, installer: &mut Installer<FakeSystem>) {
    let address = format!("https://{FQDN}");
    let mut record = json_file(host, "install.json").unwrap();
    record["https_port"] = json!(443);
    record["https_address"] = json!(address);
    record["serve_configured"] = json!(true);
    record["tailscale"] = json!(true);
    std::fs::write(host.service_directory().join("install.json"), record.to_string()).unwrap();
    let mut config = json_file(host, "config.json").unwrap();
    config["https_address"] = json!(address);
    std::fs::write(host.service_directory().join("config.json"), config.to_string()).unwrap();
    occupy_https_port(installer.system_mut(), 443, &format!("http://127.0.0.1:{PORT}"));
}

#[test]
fn install_succeeds_while_tailscale_is_stopped_and_never_runs_it() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), stopped_tailscale(&host));

        installer.install(&host.options(PORT)).unwrap();

        assert!(
            tailscale_commands(installer.system()).is_empty(),
            "{platform:?}: {:?}",
            installer.system().commands
        );
        assert!(installer.system().state.serve.is_empty(), "{platform:?}");
        assert_eq!(json_file(&host, "config.json").unwrap().get("https_address"), None, "{platform:?}");
    }
}

#[test]
fn install_succeeds_without_tailscale_installed_and_without_yes() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut system = FakeSystem::ready(&host.home.0);
        system.tailscale_program = None;
        let mut installer = Installer::new(host.environment(), system);

        installer.install(&host.options(PORT)).unwrap();

        assert!(tailscale_commands(installer.system()).is_empty(), "{platform:?}");
        assert!(host.service_directory().join("install.json").exists(), "{platform:?}");
    }
}

#[test]
fn interactive_install_has_no_tailscale_or_https_questions() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), stopped_tailscale(&host));
    // 自訂:本機埠、session、自動更新、PATH;回到選單後 Enter 安裝。
    let mut prompter = ScriptedPrompter::new(&["2", "48000", "work", "n", "", ""]);
    let options = InstallOptions {
        requested: RequestedSettings::default(),
        source_directory: host.downloads.0.clone(),
        ignored_options: Vec::new(),
    };

    install_interactively(&mut installer, options, &mut prompter).unwrap();

    assert_eq!(
        prompter.prompts[1..5],
        [
            "Local port [47820]: ",
            "herdr session [default]: ",
            "Auto update (Y/n): ",
            "Add to PATH (Y/n): "
        ]
    );
    let screen = prompter.transcript.to_lowercase();
    for unwanted in ["tailscale", "https", "certificate"] {
        assert!(!screen.contains(unwanted), "畫面不該提到 {unwanted}:\n{screen}");
    }
    assert!(prompter.unused().is_empty());
    assert!(tailscale_commands(installer.system()).is_empty());
}

#[test]
fn install_record_no_longer_holds_tailscale_fields() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    installer.install(&host.options(PORT)).unwrap();

    let record = json_file(&host, "install.json").unwrap();
    for field in ["tailscale", "https_port", "serve_configured", "https_address"] {
        assert_eq!(record.get(field), None, "{field}");
    }
}

#[test]
fn legacy_options_are_parsed_but_do_nothing_even_when_invalid() {
    let arguments = |text: &str| text.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
    let host = TestHost::new(InstallPlatform::Linux);
    for text in ["install --tailscale", "install --no-tailscale --https-port 8443", "install --https-port abc"] {
        let parsed = InstallCommand::parse(&arguments(text));
        assert!(matches!(parsed, Some(Ok(_))), "{text}: {parsed:?}");
    }
    let command = InstallCommand::parse(&arguments("install --tailscale --https-port 8443")).unwrap().unwrap();
    let variables = |name: &str| match name {
        "PURRDR_TAILSCALE" => Some("maybe".to_owned()),
        "PURRDR_HTTPS_PORT" => Some("abc".to_owned()),
        _ => None,
    };
    let requested = RequestedSettings::resolve(&command, variables).expect("不合法的舊環境變數不讓安裝失敗");
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    let options = InstallOptions {
        requested,
        source_directory: host.downloads.0.clone(),
        ignored_options: Vec::new(),
    };

    installer.install(&options).unwrap();

    assert!(tailscale_commands(installer.system()).is_empty());
    assert!(installer.system().state.serve.is_empty());
}

#[test]
fn reinstalling_a_host_with_legacy_serve_keeps_serve_and_address_and_hands_over_to_tailscale_setup() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(PORT)).unwrap();
        make_legacy_serve_host(&host, &mut installer);
        let serve_before = installer.system().state.serve.clone();

        installer.install(&host.options(PORT)).unwrap();

        assert_eq!(installer.system().state.serve, serve_before, "{platform:?}");
        assert!(tailscale_commands(installer.system()).is_empty(), "{platform:?}");
        assert_eq!(
            json_file(&host, "config.json").unwrap()["https_address"],
            format!("https://{FQDN}"),
            "{platform:?}"
        );
        let setup_record = json_file(&host, "tailscale.json").expect("Tailscale 設定的紀錄");
        assert_eq!(
            setup_record,
            json!({ "https_port": 443, "port": PORT, "https_address": format!("https://{FQDN}") }),
            "{platform:?}"
        );
        let record = json_file(&host, "install.json").unwrap();
        assert_eq!(record.get("serve_configured"), None, "{platform:?}");
        assert_eq!(record.get("https_port"), None, "{platform:?}");

        let mut setup = TailscaleSetup::new(
            platform,
            host.service_directory(),
            std::mem::replace(installer.system_mut(), FakeSystem::ready(&host.home.0)),
        );
        let outcome = setup.off().unwrap();
        assert!(outcome.serve_removed, "{platform:?}");
        assert!(setup.system().state.serve.is_empty(), "{platform:?}");
    }
}

#[test]
fn uninstall_removes_the_serve_of_a_legacy_install_record() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        let home_before = snapshot(&host.home.0);
        installer.install(&host.options(PORT)).unwrap();
        make_legacy_serve_host(&host, &mut installer);

        let uninstalled = installer.uninstall().unwrap();

        assert!(installer.system().state.serve.is_empty(), "{platform:?}");
        assert!(uninstalled.warnings.is_empty(), "{platform:?}: {:?}", uninstalled.warnings);
        assert_eq!(snapshot(&host.home.0), home_before, "{platform:?}");
    }
}

#[test]
fn uninstall_removes_the_serve_recorded_by_tailscale_setup() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
        installer.install(&host.options(PORT)).unwrap();
        occupy_https_port(installer.system_mut(), 8443, &format!("http://127.0.0.1:{PORT}"));
        let record = json!({ "https_port": 8443, "port": PORT, "https_address": format!("https://{FQDN}:8443") });
        std::fs::write(host.service_directory().join("tailscale.json"), record.to_string()).unwrap();

        let uninstalled = installer.uninstall().unwrap();

        assert!(installer.system().state.serve.is_empty(), "{platform:?}");
        assert!(uninstalled.warnings.is_empty(), "{platform:?}: {:?}", uninstalled.warnings);
    }
}

fn write_json_file(host: &TestHost, name: &str, value: &Value) {
    std::fs::write(host.service_directory().join(name), value.to_string()).unwrap();
}

#[test]
fn reinstalling_on_another_port_warns_that_the_tailscale_serve_still_points_to_the_old_port() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT)).unwrap();
    write_json_file(
        &host,
        "tailscale.json",
        &json!({ "https_port": 443, "port": PORT, "https_address": format!("https://{FQDN}") }),
    );

    let same_port = installer.install(&host.options(PORT)).unwrap();
    let new_port = installer.install(&host.options(PORT + 1)).unwrap();

    assert!(
        !same_port.warnings.iter().any(|warning| warning.contains("tailscale set")),
        "{:?}",
        same_port.warnings
    );
    assert!(
        new_port.warnings.iter().any(|warning| warning.contains("tailscale set")),
        "{:?}",
        new_port.warnings
    );
    assert!(tailscale_commands(installer.system()).is_empty());
}

#[test]
fn a_legacy_record_without_an_address_takes_the_address_from_config_json() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT)).unwrap();
    make_legacy_serve_host(&host, &mut installer);
    let mut record = json_file(&host, "install.json").unwrap();
    record.as_object_mut().unwrap().remove("https_address");
    write_json_file(&host, "install.json", &record);

    installer.install(&host.options(PORT)).unwrap();

    assert_eq!(json_file(&host, "tailscale.json").unwrap()["https_address"], format!("https://{FQDN}"));
}

#[test]
fn reinstalling_over_a_corrupt_config_json_fails_and_keeps_the_file() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(PORT)).unwrap();
    let corrupt = r#"{"https_address":"https://keep.example.com","#;
    std::fs::write(host.service_directory().join("config.json"), corrupt).unwrap();

    let error = installer.install(&host.options(PORT)).unwrap_err();

    assert!(error.to_string().contains("config.json"), "{error}");
    assert_eq!(std::fs::read_to_string(host.service_directory().join("config.json")).unwrap(), corrupt);
}
