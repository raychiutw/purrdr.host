//! `purrdr tailscale set|off|status`(raychiutw/purrdr.host#417、ADR-0035):以安裝用的假系統驗證三平台的行為。

use crate::install_support;

use std::time::SystemTime;

use install_support::{FQDN, FakeSystem, TestHost, occupy_https_port, snapshot};
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::install::{InstallPlatform, Installer, ServeStatus};
use purrdr_host_service::management;
use purrdr_host_service::tailscale::command::{TailscaleCommand, error_json, status_json};
use purrdr_host_service::tailscale::setup::{Consent, SetRequest, StatusReport, TailscaleSetup};
use purrdr_host_service::tailscale::{OwnServe, SkippedHttpsPort, Tailscale, TailscaleError};

const PLATFORMS: [InstallPlatform; 3] = [InstallPlatform::MacOs, InstallPlatform::Linux, InstallPlatform::Windows];
const DEFAULT_LOCAL_TARGET: &str = "http://127.0.0.1:47820";

fn setup_for(host: &TestHost) -> TailscaleSetup<FakeSystem> {
    TailscaleSetup::new(host.platform, host.service_directory(), FakeSystem::ready(&host.home.0))
}

fn request(https_port: Option<u16>, consent: Consent) -> SetRequest {
    SetRequest { https_port, consent }
}

fn agreed(https_port: Option<u16>) -> SetRequest {
    request(https_port, Consent::Agreed)
}

fn never_asked(_: &str) -> bool {
    panic!("不該詢問");
}

fn serve_commands(system: &FakeSystem) -> Vec<String> {
    system.commands.iter().filter(|command| command.contains("--bg")).cloned().collect()
}

fn config_address(host: &TestHost) -> Option<String> {
    let text = std::fs::read_to_string(host.service_directory().join("config.json")).ok()?;
    serde_json::from_str::<serde_json::Value>(&text).ok()?["https_address"]
        .as_str()
        .map(str::to_owned)
}

fn proxy_to(target: &str) -> std::collections::BTreeMap<String, String> {
    [("/".to_owned(), target.to_owned())].into()
}

#[test]
fn set_serves_on_443_and_writes_the_https_address_and_its_own_record() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut setup = setup_for(&host);

        let outcome = setup.set(&agreed(None), never_asked).unwrap();

        assert_eq!(outcome.https_address, format!("https://{FQDN}"), "{platform:?}");
        assert_eq!(
            setup.system().state.serve[&format!("{FQDN}:443")],
            proxy_to(DEFAULT_LOCAL_TARGET),
            "{platform:?}"
        );
        assert_eq!(config_address(&host), Some(format!("https://{FQDN}")), "{platform:?}");
        assert!(host.service_directory().join("tailscale.json").is_file(), "{platform:?}");
    }
}

#[test]
fn set_keeps_other_settings_in_config_json() {
    let host = TestHost::new(InstallPlatform::Linux);
    std::fs::create_dir_all(host.service_directory()).unwrap();
    std::fs::write(host.service_directory().join("config.json"), r#"{"bridge_executable":"/opt/purrdr"}"#).unwrap();
    let mut setup = setup_for(&host);

    setup.set(&agreed(None), never_asked).unwrap();

    let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(host.service_directory().join("config.json")).unwrap()).unwrap();
    assert_eq!(config["bridge_executable"], "/opt/purrdr");
    assert_eq!(config["https_address"], format!("https://{FQDN}"));
}

#[test]
fn set_serves_to_the_port_the_host_service_was_installed_on() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(47_999)).unwrap();
    let mut setup = TailscaleSetup::new(host.platform, host.service_directory(), FakeSystem::ready(&host.home.0));

    setup.set(&agreed(None), never_asked).unwrap();

    assert_eq!(setup.system().state.serve[&format!("{FQDN}:443")], proxy_to("http://127.0.0.1:47999"));
}

#[test]
fn set_fails_with_a_clear_reason_and_changes_nothing_when_tailscale_is_not_ready() {
    type Break = fn(&mut FakeSystem);
    type Expected = fn(&TailscaleError) -> bool;
    let breakages: [(&str, Break, Expected); 4] = [
        (
            "tailscale_missing",
            |system| system.tailscale_program = None,
            |error| matches!(error, TailscaleError::Missing),
        ),
        (
            "tailscale_not_running",
            |system| system.backend_state = "Stopped".into(),
            |error| matches!(error, TailscaleError::NotRunning(state) if state == "Stopped"),
        ),
        (
            "magic_dns_disabled",
            |system| system.magic_dns = false,
            |error| matches!(error, TailscaleError::MagicDnsDisabled),
        ),
        (
            "https_certificates_disabled",
            |system| system.https_certificates = false,
            |error| matches!(error, TailscaleError::HttpsCertificatesDisabled),
        ),
    ];
    for platform in PLATFORMS {
        for (kind, break_it, expected) in breakages {
            let host = TestHost::new(platform);
            let mut setup = setup_for(&host);
            break_it(setup.system_mut());

            let error = setup.set(&agreed(None), never_asked).unwrap_err();

            assert!(expected(&error), "{platform:?} {kind}: {error:?}");
            assert_eq!(error.kind(), kind);
            assert!(error.explain("purrdr tailscale set").contains("Next:"), "{kind}");
            assert!(snapshot(&host.home.0).is_empty(), "{platform:?} {kind}");
            assert!(setup.system().state.serve.is_empty(), "{platform:?} {kind}");
        }
    }
}

#[test]
fn set_without_a_terminal_and_without_yes_asks_for_consent_and_changes_nothing() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut setup = setup_for(&host);

        let error = setup.set(&request(None, Consent::Unavailable), never_asked).unwrap_err();

        assert!(
            matches!(&error, TailscaleError::ConsentRequired { notice } if notice.contains("Certificate Transparency")),
            "{platform:?}: {error:?}"
        );
        assert!(error.explain("purrdr tailscale set --yes").contains("--yes"));
        assert!(snapshot(&host.home.0).is_empty(), "{platform:?}");
        assert!(setup.system().state.serve.is_empty(), "{platform:?}");
    }
}

#[test]
fn set_on_a_terminal_shows_the_notice_and_a_refusal_changes_nothing() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);
    let mut shown = Vec::new();

    let error = setup
        .set(&request(None, Consent::Ask), |notice| {
            shown.push(notice.to_owned());
            false
        })
        .unwrap_err();

    assert_eq!(error, TailscaleError::Declined);
    assert!(shown[0].contains(FQDN), "{shown:?}");
    assert!(snapshot(&host.home.0).is_empty());
    assert!(setup.system().state.serve.is_empty());
}

#[test]
fn set_does_not_ask_again_for_the_same_host_name() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);
    setup.set(&agreed(None), never_asked).unwrap();

    setup.set(&request(None, Consent::Unavailable), never_asked).unwrap();
}

#[test]
fn set_on_a_taken_https_port_fails_suggests_another_and_leaves_the_existing_serve() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut setup = setup_for(&host);
        occupy_https_port(setup.system_mut(), 8443, "http://127.0.0.1:3000");
        let system_before = setup.system().state.clone();

        let error = setup.set(&agreed(Some(8443)), never_asked).unwrap_err();

        assert_eq!(
            error,
            TailscaleError::ServePortTaken {
                https_port: 8443,
                handlers: "/ -> http://127.0.0.1:3000".into(),
                available: Some(443),
            },
            "{platform:?}"
        );
        assert_eq!(error.kind(), "https_port_taken");
        assert!(
            error
                .explain("purrdr tailscale set --https-port 8443")
                .contains("purrdr tailscale set --https-port 443")
        );
        assert_eq!(setup.system().state, system_before, "{platform:?}");
        assert!(snapshot(&host.home.0).is_empty(), "{platform:?}");
    }
}

#[test]
fn set_on_a_taken_default_port_also_fails_and_suggests_the_next_free_one() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);
    occupy_https_port(setup.system_mut(), 443, "http://127.0.0.1:3000");

    let error = setup.set(&agreed(None), never_asked).unwrap_err();

    assert!(
        matches!(
            error,
            TailscaleError::ServePortTaken {
                https_port: 443,
                available: Some(8443),
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn set_without_a_port_reuses_the_port_of_the_last_setup_and_does_not_serve_twice() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);
    setup.set(&agreed(Some(8443)), never_asked).unwrap();

    let outcome = setup.set(&agreed(None), never_asked).unwrap();

    assert_eq!(outcome.https_port, 8443);
    assert_eq!(outcome.https_address, format!("https://{FQDN}:8443"));
    assert_eq!(serve_commands(setup.system()).len(), 1, "{:?}", setup.system().commands);
}

#[test]
fn set_on_another_port_removes_the_serve_of_the_previous_port() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);
    setup.set(&agreed(Some(8443)), never_asked).unwrap();

    let outcome = setup.set(&agreed(Some(9443)), never_asked).unwrap();

    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    assert!(setup.system().state.serve.contains_key(&format!("{FQDN}:9443")));
    assert!(!setup.system().state.serve.contains_key(&format!("{FQDN}:8443")));
    assert_eq!(config_address(&host), Some(format!("https://{FQDN}:9443")));
}

#[test]
fn off_removes_its_own_serve_and_clears_the_address_but_not_other_serves() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut setup = setup_for(&host);
        occupy_https_port(setup.system_mut(), 8443, "http://127.0.0.1:3000");
        setup.set(&agreed(None), never_asked).unwrap();

        let outcome = setup.off().unwrap();

        assert!(outcome.was_set && outcome.serve_removed && outcome.address_cleared, "{platform:?}: {outcome:?}");
        assert!(!setup.system().state.serve.contains_key(&format!("{FQDN}:443")), "{platform:?}");
        assert!(setup.system().state.serve.contains_key(&format!("{FQDN}:8443")), "{platform:?}");
        assert_eq!(config_address(&host), None, "{platform:?}");
        assert!(!host.service_directory().join("tailscale.json").exists(), "{platform:?}");
    }
}

#[test]
fn off_keeps_an_https_address_the_user_changed() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);
    setup.set(&agreed(None), never_asked).unwrap();
    std::fs::write(host.service_directory().join("config.json"), r#"{"https_address":"https://my.example.com"}"#).unwrap();

    let outcome = setup.off().unwrap();

    assert!(outcome.serve_removed && !outcome.address_cleared, "{outcome:?}");
    assert_eq!(config_address(&host), Some("https://my.example.com".into()));
}

#[test]
fn off_leaves_a_serve_that_now_points_somewhere_else() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);
    setup.set(&agreed(None), never_asked).unwrap();
    occupy_https_port(setup.system_mut(), 443, "http://127.0.0.1:3000");

    let outcome = setup.off().unwrap();

    assert!(!outcome.serve_removed);
    assert_eq!(outcome.serve_left.as_deref(), Some("/ -> http://127.0.0.1:3000"));
    assert_eq!(setup.system().state.serve[&format!("{FQDN}:443")], proxy_to("http://127.0.0.1:3000"));
}

#[test]
fn off_while_tailscale_is_not_running_says_to_start_it_and_keeps_the_record_and_address() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);
    setup.set(&agreed(None), never_asked).unwrap();
    setup.system_mut().backend_state = "Stopped".into();

    let error = setup.off().unwrap_err();

    assert!(matches!(&error, TailscaleError::NotRunning(state) if state == "Stopped"), "{error:?}");
    let next_step = error.explain("purrdr tailscale off");
    assert!(next_step.contains("Next:") && next_step.contains("purrdr tailscale off"), "{next_step}");
    assert!(host.service_directory().join("tailscale.json").exists());
    assert_eq!(config_address(&host), Some(format!("https://{FQDN}")));
    assert!(setup.system().state.serve.contains_key(&format!("{FQDN}:443")));
}

#[test]
fn off_when_nothing_was_set_does_nothing() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);

    let outcome = setup.off().unwrap();

    assert!(!outcome.was_set);
    assert!(setup.system().commands.is_empty());
}

#[test]
fn off_takes_over_the_serve_a_legacy_install_record_set() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    installer.install(&host.options(47_820)).unwrap();
    let record_file = host.service_directory().join("install.json");
    let mut record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&record_file).unwrap()).unwrap();
    record["https_port"] = 443.into();
    record["https_address"] = format!("https://{FQDN}").into();
    record["serve_configured"] = true.into();
    std::fs::write(&record_file, record.to_string()).unwrap();
    let config_file = host.service_directory().join("config.json");
    let mut config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&config_file).unwrap()).unwrap();
    config["https_address"] = format!("https://{FQDN}").into();
    std::fs::write(&config_file, config.to_string()).unwrap();
    occupy_https_port(installer.system_mut(), 443, DEFAULT_LOCAL_TARGET);
    let mut setup = TailscaleSetup::new(host.platform, host.service_directory(), installer.into_system());

    let outcome = setup.off().unwrap();

    assert!(outcome.serve_removed && outcome.address_cleared, "{outcome:?}");
    assert!(setup.system().state.serve.is_empty());
    assert_eq!(config_address(&host), None);
}

#[test]
fn status_reports_not_set_without_running_tailscale() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);

    assert_eq!(setup.status().unwrap(), StatusReport::NotSet);
    assert!(setup.system().commands.is_empty());
    assert_eq!(status_json(&StatusReport::NotSet)["state"], "not_set");
}

#[test]
fn status_reports_configured_not_configured_and_taken() {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut setup = setup_for(&host);
    setup.set(&agreed(None), never_asked).unwrap();
    let address = format!("https://{FQDN}");

    let configured = setup.status().unwrap();
    assert_eq!(
        configured,
        StatusReport::Set {
            https_address: address.clone(),
            https_port: 443,
            serve: ServeStatus::Configured(DEFAULT_LOCAL_TARGET.into())
        }
    );
    assert_eq!(status_json(&configured)["state"], "configured");

    setup.system_mut().state.serve.clear();
    let not_configured = setup.status().unwrap();
    assert!(matches!(
        &not_configured,
        StatusReport::Set {
            serve: ServeStatus::NotConfigured,
            ..
        }
    ));
    assert_eq!(status_json(&not_configured)["state"], "not_configured");

    occupy_https_port(setup.system_mut(), 443, "http://127.0.0.1:3000");
    let taken = setup.status().unwrap();
    assert!(matches!(
        &taken,
        StatusReport::Set {
            serve: ServeStatus::Other(_),
            ..
        }
    ));
    assert_eq!(status_json(&taken)["state"], "taken");
}

#[test]
fn error_json_uses_the_install_error_kind_names() {
    let output = error_json(&TailscaleError::MagicDnsDisabled, "purrdr tailscale set");

    assert_eq!(output["ok"], false);
    assert_eq!(output["error"]["kind"], "magic_dns_disabled");
    assert!(output["error"]["message"].as_str().unwrap().contains("Next:"));
}

#[test]
fn the_pairing_qr_carries_the_address_after_set() {
    let host = TestHost::new(InstallPlatform::current());
    let mut setup = setup_for(&host);
    setup.set(&agreed(None), never_asked).unwrap();
    let arguments = vec![
        "pair".to_owned(),
        "--state-dir".to_owned(),
        host.service_directory().to_string_lossy().into_owned(),
    ];

    let output = management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now()).unwrap();

    assert!(output.contains(&format!("https://{FQDN}")), "{output}");
}

#[test]
fn parses_the_command_line() {
    let parse = |text: &str| TailscaleCommand::parse(&text.split_whitespace().map(str::to_owned).collect::<Vec<_>>());

    assert_eq!(
        parse("set --https-port 8443 --yes --json").unwrap(),
        TailscaleCommand::Set {
            https_port: Some(8443),
            assume_yes: true,
            json: true,
            state_directory: None
        }
    );
    assert!(matches!(parse("off --json").unwrap(), TailscaleCommand::Off { json: true, .. }));
    assert!(matches!(parse("status").unwrap(), TailscaleCommand::Status { json: false, .. }));
    for invalid in [
        "",
        "frobnicate",
        "set --https-port",
        "set --https-port abc",
        "set --https-port 0",
        "off --yes",
        "status --https-port 443",
    ] {
        assert!(matches!(parse(invalid), Err(TailscaleError::InvalidArguments(_))), "{invalid}");
    }
}

/// 真的執行檔:指令要進到 Tailscale 設定(不是被當成啟動服務)。沒有設定時 `status` 不執行 tailscale。
#[test]
fn the_real_binary_reports_not_set() {
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .args(["tailscale", "status", "--state-dir"])
        .arg(home.path().join("state"))
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()
        .unwrap();

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("not set up"));
}

#[test]
fn set_with_serve_denied_fails_with_the_operator_hint_and_changes_nothing() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut setup = setup_for(&host);
        setup.system_mut().serve_denied = true;

        let error = setup.set(&agreed(None), never_asked).unwrap_err();

        assert_eq!(error, TailscaleError::ServeFailed { https_port: 443 }, "{platform:?}");
        assert!(
            error.explain("purrdr tailscale set").contains("sudo tailscale set --operator=$USER"),
            "{platform:?}"
        );
        assert!(snapshot(&host.home.0).is_empty(), "{platform:?}");
        assert!(setup.system().state.serve.is_empty(), "{platform:?}");
    }
}

#[test]
fn macos_set_finds_the_tailscale_cli_inside_the_app_when_not_on_path() {
    let host = TestHost::new(InstallPlatform::MacOs);
    let mut setup = setup_for(&host);
    setup.system_mut().tailscale_program = Some("/Applications/Tailscale.app/Contents/MacOS/Tailscale".into());

    setup.set(&agreed(None), never_asked).unwrap();

    assert!(setup.system().state.serve.contains_key(&format!("{FQDN}:443")));
}

fn skipped(port: u16, target: &str) -> SkippedHttpsPort {
    SkippedHttpsPort {
        port,
        handlers: format!("/ -> {target}"),
    }
}

fn suggestion_with(taken: &[(u16, &str)], own: Option<OwnServe>) -> purrdr_host_service::tailscale::HttpsPortSuggestion {
    let host = TestHost::new(InstallPlatform::Linux);
    let mut system = FakeSystem::ready(&host.home.0);
    for (https_port, target) in taken {
        occupy_https_port(&mut system, *https_port, target);
    }
    let tailscale = Tailscale::locate(&mut system, InstallPlatform::Linux).unwrap();
    tailscale.suggest_https_port(&mut system, 47_820, own).unwrap()
}

#[test]
fn suggestion_skips_taken_candidates_and_names_who_uses_them() {
    let suggestion = suggestion_with(&[(443, "http://127.0.0.1:8080"), (8443, "http://127.0.0.1:8765")], None);

    assert_eq!(suggestion.port, Some(9443));
    assert_eq!(
        suggestion.skipped,
        [skipped(443, "http://127.0.0.1:8080"), skipped(8443, "http://127.0.0.1:8765")]
    );
}

#[test]
fn suggestion_reaches_the_last_candidate_and_reports_none_when_all_are_taken() {
    let taken = |ports: &[u16]| ports.iter().map(|port| (*port, "http://127.0.0.1:3000")).collect::<Vec<_>>();

    let last_free = suggestion_with(&taken(&[443, 8443, 9443, 10_000]), None);
    assert_eq!(last_free.port, Some(10_443));
    assert_eq!(last_free.skipped.len(), 4);

    let none_free = suggestion_with(&taken(&[443, 8443, 9443, 10_000, 10_443]), None);
    assert_eq!(none_free.port, None);
    assert_eq!(none_free.skipped.len(), 5);
}

#[test]
fn suggestion_keeps_the_port_this_host_service_already_uses_without_skips() {
    let own = OwnServe {
        https_port: 9443,
        port: 47_820,
    };

    let suggestion = suggestion_with(&[(443, "http://127.0.0.1:8080"), (9443, DEFAULT_LOCAL_TARGET)], Some(own));

    assert_eq!(suggestion.port, Some(9443));
    assert!(suggestion.skipped.is_empty(), "{:?}", suggestion.skipped);
}

#[test]
fn suggestion_treats_a_port_already_serving_this_service_as_available() {
    let suggestion = suggestion_with(&[(443, DEFAULT_LOCAL_TARGET)], None);

    assert_eq!(suggestion.port, Some(443));
    assert!(suggestion.skipped.is_empty());
}

#[test]
fn each_failure_says_what_happened_and_ends_with_the_command_to_run_next() {
    const RERUN: &str = "purrdr tailscale set --yes";
    let cases: Vec<(TailscaleError, &[&str])> = vec![
        (TailscaleError::Missing, &["Tailscale is not installed", "https://tailscale.com/download"]),
        (
            TailscaleError::NotRunning("NeedsLogin".into()),
            &["not connected (state: NeedsLogin)", "tailscale up"],
        ),
        (TailscaleError::MagicDnsDisabled, &["MagicDNS is off", "https://login.tailscale.com/admin/dns"]),
        (
            TailscaleError::HttpsCertificatesDisabled,
            &["HTTPS Certificates are off", "Enable HTTPS", "https://login.tailscale.com/admin/dns"],
        ),
        (
            TailscaleError::ServeFailed { https_port: 8443 },
            &["tailscale serve --bg --https=8443", "sudo tailscale set --operator=$USER"],
        ),
        (TailscaleError::Failed("serve status --json failed: boom".into()), &["boom", "tailscale status"]),
        (TailscaleError::Io("permission denied".into()), &["permission denied"]),
    ];
    for (error, expected) in cases {
        let message = error.explain(RERUN);

        for part in expected {
            assert!(message.contains(part), "缺少 {part:?}:\n{message}");
        }
        let next = message.lines().skip_while(|line| !line.starts_with("Next:")).collect::<Vec<_>>().join("\n");
        assert!(next.contains(RERUN), "{error:?} 的下一步沒有重跑指令:\n{message}");
    }
}

#[test]
fn taken_https_port_lists_who_uses_it_and_offers_the_rerun_on_a_free_port() {
    let error = TailscaleError::ServePortTaken {
        https_port: 443,
        handlers: "/ -> http://127.0.0.1:8765".into(),
        available: Some(8443),
    };

    let message = error.explain("purrdr tailscale set");

    for part in [
        "tailscale serve already uses HTTPS 443",
        "/ -> http://127.0.0.1:8765",
        "purrdr tailscale set --https-port 8443",
        "tailscale serve --https=443 off",
    ] {
        assert!(message.contains(part), "缺少 {part:?}:\n{message}");
    }
}

#[test]
fn taken_https_port_with_no_free_candidate_asks_for_a_port_of_your_choice() {
    let error = TailscaleError::ServePortTaken {
        https_port: 443,
        handlers: "/ -> http://127.0.0.1:3000".into(),
        available: None,
    };

    let message = error.explain("purrdr tailscale set");

    assert!(
        message.contains("tailscale serve status") && message.contains("purrdr tailscale set --https-port <port>"),
        "{message}"
    );
}

#[test]
fn consent_required_says_nothing_changed_and_ends_with_the_rerun_that_agrees() {
    let error = TailscaleError::ConsentRequired {
        notice: "the hostname becomes public".into(),
    };

    let message = error.explain("purrdr tailscale set --yes");

    assert!(
        message.contains("the hostname becomes public") && message.contains("nothing was changed"),
        "{message}"
    );
    assert!(message.trim_end().ends_with("purrdr tailscale set --yes"), "{message}");
}
