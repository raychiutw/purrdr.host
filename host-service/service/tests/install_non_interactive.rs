//! 沒辦法詢問時的安裝與 `--json`(raychiutw/purrdr.host#84)。詢問條件是純函式，安裝用假系統。

use crate::install_support;

use install_support::{FakeSystem, TestHost};

use purrdr_host_service::install::non_interactive::{asks_questions, failure_json, install_without_prompting, success_json};
use purrdr_host_service::install::settings::Source;
use purrdr_host_service::install::{InstallError, InstallPlatform, Installer};

fn no_environment(_: &str) -> Option<String> {
    None
}

#[test]
fn asks_only_with_a_terminal_and_nothing_that_says_not_to() {
    assert!(asks_questions(false, false, no_environment, true, true));
    // 沒有終端機:stdin 或 stdout 任一不是。
    assert!(!asks_questions(false, false, no_environment, false, true));
    assert!(!asks_questions(false, false, no_environment, true, false));
    // --yes(含 PURRDR_YES=1,呼叫端已併入)與 --json。
    assert!(!asks_questions(true, false, no_environment, true, true));
    assert!(!asks_questions(false, true, no_environment, true, true));
    // CI 環境變數。
    assert!(!asks_questions(false, false, |name| (name == "CI").then(|| "true".to_owned()), true, true));
}

#[test]
fn an_unset_or_false_ci_variable_does_not_stop_the_questions() {
    for value in ["", "0", "false"] {
        let environment = |name: &str| (name == "CI").then(|| value.to_owned());
        assert!(asks_questions(false, false, environment, true, true), "CI={value:?}");
    }
}

#[test]
fn does_not_detect_ai_agents() {
    let environment = |name: &str| (name == "CLAUDECODE").then(|| "1".to_owned());
    assert!(asks_questions(false, false, environment, true, true));
}

#[test]
fn first_install_without_yes_goes_ahead_because_there_is_nothing_to_agree_to() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));

    let installed = install_without_prompting(&mut installer, &host.options(47_820));

    assert!(installed.is_ok(), "{installed:?}");
}

#[test]
fn settings_summary_lists_every_final_value_with_its_source() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    let installed = installer.install(&host.options(47_820)).unwrap();

    let summary = installed.settings_summary();

    for expected in [
        "Local port: 47820 (argument)",
        "herdr session: default (default)",
        "Auto update: on (default)",
        "Add to PATH: yes (default)",
    ] {
        assert!(summary.contains(expected), "缺少 {expected}:\n{summary}");
    }
    assert!(!summary.contains("Tailscale") && !summary.contains("HTTPS"), "{summary}");
}

#[test]
fn success_json_has_settings_with_sources_warnings_and_pair_command() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    let installed = installer.install(&host.options(47_820)).unwrap();

    let json = success_json(&installed);

    assert_eq!(json["ok"], true);
    assert_eq!(json.get("https_address"), None);
    assert_eq!(json["settings"]["port"], serde_json::json!({ "value": 47_820, "source": "argument" }));
    assert_eq!(json["settings"]["herdr_session"], serde_json::json!({ "value": null, "source": "default" }));
    assert_eq!(json["settings"]["auto_update"], serde_json::json!({ "value": true, "source": "default" }));
    assert_eq!(json["settings"]["add_to_path"], serde_json::json!({ "value": true, "source": "default" }));
    assert!(json["warnings"].is_array());
    assert!(json["pair_command"].as_str().unwrap().ends_with(" pair"), "{json}");
}

#[test]
fn failure_json_has_the_error_and_the_rerun_command() {
    let error = InstallError::Autostart("systemctl failed".into());

    let json = failure_json(&error, "purrdr install --json", None);

    assert_eq!(json["ok"], false);
    assert_eq!(json["error"]["kind"], "autostart_failed");
    assert!(json["error"]["message"].as_str().unwrap().contains("systemctl failed"), "{json}");
    assert_eq!(json["rerun_command"], "purrdr install --json");
}

#[test]
fn a_failed_install_still_knows_the_settings_it_resolved() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut system = FakeSystem::ready(&host.home.0);
    system.autostart_fails = true;
    let mut installer = Installer::new(host.environment(), system);

    let error = install_without_prompting(&mut installer, &host.options(47_820)).unwrap_err();

    assert!(matches!(error, InstallError::Autostart(_)), "{error:?}");
    let settings = installer.attempted_settings().expect("中途停止也要有解析到的設定");
    assert_eq!((settings.port.value, settings.port.source), (47_820, Source::Argument));
    assert!(settings.summary().contains("Local port: 47820 (argument)"));
}

#[test]
fn failure_json_carries_the_settings_when_there_are_any() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut system = FakeSystem::ready(&host.home.0);
    system.autostart_fails = true;
    let mut installer = Installer::new(host.environment(), system);
    let error = install_without_prompting(&mut installer, &host.options(47_820)).unwrap_err();

    let json = failure_json(&error, "purrdr install --yes", installer.attempted_settings());

    assert_eq!(json["settings"]["port"], serde_json::json!({ "value": 47_820, "source": "argument" }));
    assert!(failure_json(&error, "x", None).get("settings").is_none());
}
