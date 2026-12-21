//! 安裝完成的下一步與舊選項提示(raychiutw/purrdr.host#419、ADR-0035)。

use crate::install_support;

use install_support::{FakeSystem, TestHost};
use purrdr_host_service::install::non_interactive::success_json;
use purrdr_host_service::install::settings::{IgnoredOption, ignored_options};
use purrdr_host_service::install::{InstallCommand, InstallPlatform, Installer};
use serde_json::json;

const PLATFORMS: [InstallPlatform; 3] = [InstallPlatform::MacOs, InstallPlatform::Linux, InstallPlatform::Windows];

fn install_command(https_port: Option<u16>, tailscale: Option<bool>) -> InstallCommand {
    InstallCommand::Install {
        port: None,
        herdr_session: None,
        https_port: https_port.map(Some),
        assume_yes: false,
        json: false,
        auto_update: None,
        add_to_path: None,
        tailscale,
    }
}

fn no_environment(_: &str) -> Option<String> {
    None
}

#[test]
fn legacy_arguments_are_listed_with_the_command_that_replaces_them() {
    let cases = [
        (install_command(None, Some(true)), "--tailscale", "tailscale set"),
        (install_command(None, Some(false)), "--no-tailscale", "tailscale set"),
        (install_command(Some(8443), None), "--https-port", "tailscale set --https-port 8443"),
    ];
    for (command, name, replacement) in cases {
        let ignored = ignored_options(&command, no_environment);

        assert_eq!(
            ignored,
            vec![IgnoredOption {
                name: name.into(),
                replacement: replacement.into()
            }],
            "{name}"
        );
    }
}

#[test]
fn legacy_environment_variables_are_listed_and_a_valid_https_port_is_carried_over() {
    let environment = |name: &str| match name {
        "PURRDR_TAILSCALE" => Some("0".to_owned()),
        "PURRDR_HTTPS_PORT" => Some("8443".to_owned()),
        _ => None,
    };

    let ignored = ignored_options(&install_command(None, None), environment);

    let names: Vec<_> = ignored.iter().map(|option| option.name.as_str()).collect();
    assert_eq!(names, ["PURRDR_TAILSCALE", "PURRDR_HTTPS_PORT"]);
    assert_eq!(ignored[1].replacement, "tailscale set --https-port 8443");
}

#[test]
fn an_invalid_legacy_https_port_variable_still_points_to_tailscale_set() {
    let environment = |name: &str| (name == "PURRDR_HTTPS_PORT").then(|| "abc".to_owned());

    let ignored = ignored_options(&install_command(None, None), environment);

    assert_eq!(ignored.len(), 1);
    assert_eq!(ignored[0].replacement, "tailscale set");
}

fn parsed_install(text: &str) -> InstallCommand {
    let arguments: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    match InstallCommand::parse(&arguments) {
        Some(Ok(command)) => command,
        other => panic!("{text}: {other:?}"),
    }
}

#[test]
fn an_invalid_legacy_https_port_argument_is_listed_like_the_variable() {
    let ignored = ignored_options(&parsed_install("install --https-port abc"), no_environment);

    assert_eq!(
        ignored,
        vec![IgnoredOption {
            name: "--https-port".into(),
            replacement: "tailscale set".into()
        }]
    );
}

#[test]
fn legacy_options_never_fail_the_parse_even_when_contradictory_or_valueless() {
    let contradictory = ignored_options(&parsed_install("install --tailscale --no-tailscale"), no_environment);
    let valueless = ignored_options(&parsed_install("install --https-port"), no_environment);

    let names = |ignored: &[IgnoredOption]| ignored.iter().map(|option| option.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&contradictory), ["--no-tailscale"]);
    assert_eq!(names(&valueless), ["--https-port"]);
}

#[test]
fn no_legacy_options_means_nothing_is_ignored() {
    assert!(ignored_options(&install_command(None, None), no_environment).is_empty());
    let blank = |name: &str| (name == "PURRDR_TAILSCALE").then(|| " ".to_owned());
    assert!(ignored_options(&install_command(None, None), blank).is_empty());
}

#[test]
fn the_completion_message_hints_at_each_ignored_option() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    let mut installed = installer.install(&host.options(47_820)).unwrap();
    installed.ignored_options = ignored_options(&install_command(Some(8443), Some(true)), no_environment);

    let message = installed.to_string();

    let installed_binary = host.service_directory().join("bin").join("purrdr-host-service");
    let command = installed_binary.display();
    assert!(message.contains("--tailscale was ignored"), "{message}");
    assert!(message.contains("--https-port was ignored"), "{message}");
    assert!(message.contains(&format!("{command} tailscale set --https-port 8443")), "{message}");
}

#[test]
fn without_legacy_options_the_message_has_no_ignored_hint() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    let message = installer.install(&host.options(47_820)).unwrap().to_string();

    assert!(!message.contains("ignored"), "{message}");
}

#[test]
fn json_marks_the_ignored_options() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    let mut installed = installer.install(&host.options(47_820)).unwrap();
    assert_eq!(success_json(&installed)["ignored_options"], json!([]));
    installed.ignored_options = ignored_options(&install_command(Some(8443), None), no_environment);

    let output = success_json(&installed);

    let installed_binary = host.service_directory().join("bin").join("purrdr-host-service");
    assert_eq!(
        output["ignored_options"],
        json!([{ "name": "--https-port", "replacement": format!("{} tailscale set --https-port 8443", installed_binary.display()) }])
    );
}

#[test]
fn the_completion_message_lists_relay_then_tailscale_then_pair_and_no_https_address() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

        let message = installer.install(&host.options(47_820)).unwrap().to_string();

        let relay = message.find(" relay set").unwrap_or_else(|| panic!("{platform:?}: {message}"));
        let tailscale = message.find(" tailscale set").unwrap_or_else(|| panic!("{platform:?}: {message}"));
        let pair = message.find(" pair").unwrap_or_else(|| panic!("{platform:?}: {message}"));
        assert!(relay < tailscale && tailscale < pair, "{platform:?}: {message}");
        assert!(!message.contains("HTTPS address"), "{platform:?}: {message}");
        assert!(!message.contains("ts.net"), "{platform:?}: {message}");
    }
}
