//! 安裝失敗與成功時給使用者看的訊息(raychiutw/purrdr.ios#218):發生什麼、為什麼、下一步的完整指令。

use crate::install_support;

use install_support::{FakeSystem, TestHost};
use purrdr_host_service::install::{InstallCommand, InstallError, InstallPlatform, Installer, rerun_install_command};

const RERUN: &str = "curl -fsSL https://example.test/install.sh | sh -s -- --yes";

fn assert_contains_all(message: &str, expected: &[&str]) {
    for part in expected {
        assert!(message.contains(part), "缺少 {part:?}:\n{message}");
    }
}

#[test]
fn each_failure_says_what_happened_and_ends_with_the_command_to_run_next() {
    let cases: Vec<(InstallError, &[&str])> = vec![
        (
            InstallError::Autostart("systemctl --user enable failed: Failed to connect to bus".into()),
            &["start at login", "Failed to connect to bus"],
        ),
        (InstallError::Io("permission denied".into()), &["permission denied"]),
    ];
    for (error, expected) in cases {
        let message = error.explain(RERUN);

        assert_contains_all(&message, expected);
        let next = message.lines().skip_while(|line| !line.starts_with("Next:")).collect::<Vec<_>>().join("\n");
        assert!(next.contains(RERUN), "{error:?} 的下一步沒有重跑指令:\n{message}");
    }
}

#[test]
fn rerun_command_repeats_every_given_option_including_the_https_port() {
    let command = InstallCommand::Install {
        port: Some(47_999),
        herdr_session: Some("work".into()),
        https_port: Some(8443),
        assume_yes: true,
        json: false,
        auto_update: Some(false),
        add_to_path: Some(false),
        tailscale: None,
    };

    let rerun = rerun_install_command("curl -fsSL https://example.test/install.sh | sh -s --", &command, InstallPlatform::Linux);

    assert_eq!(
        rerun,
        "curl -fsSL https://example.test/install.sh | sh -s -- --port 47999 --session work --yes --no-auto-update --no-path --https-port 8443"
    );
}

#[test]
fn rerun_command_repeats_the_switches_that_turn_settings_on() {
    let command = InstallCommand::Install {
        port: None,
        herdr_session: None,
        https_port: None,
        assume_yes: false,
        json: false,
        auto_update: Some(true),
        add_to_path: Some(true),
        tailscale: None,
    };

    let rerun = rerun_install_command("sh -s --", &command, InstallPlatform::Linux);

    assert_eq!(rerun, "sh -s -- --auto-update --path");
}

#[test]
fn rerun_command_quotes_a_session_name_for_the_shell_that_runs_it() {
    let command = |session: &str| InstallCommand::Install {
        port: None,
        herdr_session: Some(session.into()),
        https_port: None,
        assume_yes: false,
        json: false,
        auto_update: None,
        add_to_path: None,
        tailscale: None,
    };

    let posix = rerun_install_command("sh -s --", &command("my work; rm -rf ~"), InstallPlatform::MacOs);
    let posix_quote = rerun_install_command("sh -s --", &command("it's"), InstallPlatform::Linux);
    let windows = rerun_install_command("& $install", &command("it's $(boom)"), InstallPlatform::Windows);

    assert_eq!(posix, "sh -s -- --session 'my work; rm -rf ~'");
    assert_eq!(posix_quote, r"sh -s -- --session 'it'\''s'");
    assert_eq!(windows, "& $install --session 'it''s $(boom)'");
}

#[test]
fn success_shows_how_to_pair_and_no_https_address() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    let installed = installer.install(&host.options(47_820)).unwrap();

    let installed_binary = host.service_directory().join("bin").join("purrdr-host-service");
    let message = installed.to_string();
    assert_contains_all(&message, &[&format!("{} pair", installed_binary.display())]);
    assert!(!message.contains("HTTPS address"), "{message}");
}

const OPTIONS_URL: &str = "https://raychiutw.github.io/purrdr/host-service/#install-options";
const LLMS_URL: &str = "https://raychiutw.github.io/purrdr/host-service/llms.txt";

#[test]
fn success_lists_how_to_change_settings_later_with_the_help_links() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    let installed = installer.install(&host.options(47_820)).unwrap();

    let message = installed.to_string();
    assert_contains_all(
        &message,
        &[
            "Change later:",
            "auto-update on|off",
            " install --",
            "paired devices are kept",
            OPTIONS_URL,
            LLMS_URL,
        ],
    );
    // 配對步驟仍在「Change later」之前。
    assert!(message.find("To pair a device").unwrap() < message.find("Change later:").unwrap(), "{message}");
}

#[test]
fn rerun_command_keeps_json_before_the_https_port() {
    let command = InstallCommand::Install {
        port: None,
        herdr_session: None,
        https_port: Some(8443),
        assume_yes: true,
        json: true,
        auto_update: None,
        add_to_path: None,
        tailscale: None,
    };

    let rerun = rerun_install_command("purrdr install", &command, InstallPlatform::Linux);

    assert_eq!(rerun, "purrdr install --yes --json --https-port 8443");
}
