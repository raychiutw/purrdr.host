//! 互動安裝：安裝前摘要、選單與自訂(#83)。詢問介面用假回答，系統用假 tailscale。

use crate::install_support;

use install_support::{FakeSystem, ScriptedPrompter, TestHost, snapshot};

use purrdr_host_service::install::interactive::install_interactively;
use purrdr_host_service::install::settings::{RequestedSettings, Source};
use purrdr_host_service::install::{InstallError, InstallOptions, InstallPlatform, Installer};

fn defaults(host: &TestHost) -> InstallOptions {
    InstallOptions {
        requested: RequestedSettings::default(),
        source_directory: host.downloads.0.clone(),
        ignored_options: Vec::new(),
    }
}

fn host_with(platform: InstallPlatform) -> (TestHost, Installer<FakeSystem>) {
    let host = TestHost::new(platform);
    let installer = Installer::new(host.environment(), FakeSystem::ready(&host.home.0));
    (host, installer)
}

#[test]
fn enter_installs_with_the_suggested_settings_after_showing_everything_that_will_happen() {
    let (host, mut installer) = host_with(InstallPlatform::Linux);
    let mut prompter = ScriptedPrompter::new(&[""]);

    installer.system_mut().backend_state = "Stopped".into();
    install_interactively(&mut installer, defaults(&host), &mut prompter).unwrap();

    let screen = &prompter.transcript;
    for expected in [
        "Local port: 47820",
        "herdr session: default",
        "Auto update: on",
        "Add to PATH: yes",
        "1) Install with these settings (default)",
        "2) Customize",
        "3) Cancel",
    ] {
        assert!(screen.contains(expected), "摘要缺少 {expected:?}:\n{screen}");
    }
    assert!(installer.system().state.serve.is_empty());
    assert!(prompter.unused().is_empty());
}

#[test]
fn cancel_changes_nothing() {
    let (host, mut installer) = host_with(InstallPlatform::Linux);
    let system_before = installer.system().state.clone();
    let mut prompter = ScriptedPrompter::new(&["3"]);

    let error = install_interactively(&mut installer, defaults(&host), &mut prompter).unwrap_err();

    assert_eq!(error, InstallError::Declined);
    assert!(snapshot(&host.home.0).is_empty());
    assert_eq!(installer.system().state, system_before);
}

#[test]
fn closed_input_cancels_and_an_unknown_menu_choice_asks_again() {
    let (host, mut installer) = host_with(InstallPlatform::Linux);
    let mut prompter = ScriptedPrompter::new(&["9", "x"]);

    let error = install_interactively(&mut installer, defaults(&host), &mut prompter).unwrap_err();

    assert_eq!(error, InstallError::Declined);
    assert_eq!(prompter.prompts.len(), 3, "{:?}", prompter.prompts);
    assert!(snapshot(&host.home.0).is_empty());
}

#[test]
fn customizing_asks_each_setting_with_its_default_and_blank_keeps_the_default() {
    let (host, mut installer) = host_with(InstallPlatform::Linux);
    // 2 自訂:本機埠、session、自動更新、PATH;回到選單後 Enter 安裝。
    let mut prompter = ScriptedPrompter::new(&["2", "48000", "work", "n", "", ""]);

    let installed = install_interactively(&mut installer, defaults(&host), &mut prompter).unwrap();

    assert_eq!(
        prompter.prompts[1..5],
        [
            "Local port [47820]: ",
            "herdr session [default]: ",
            "Auto update (Y/n): ",
            "Add to PATH (Y/n): "
        ]
    );
    let settings = installed.settings;
    assert_eq!((settings.port.value, settings.port.source), (48_000, Source::Prompt));
    assert_eq!(settings.herdr_session.value.as_deref(), Some("work"));
    assert!(!settings.auto_update.value);
    assert!(settings.add_to_path.value);
    // 自訂後回到摘要，新的值出現在第二份摘要裡。
    assert!(prompter.transcript.matches("Local port: 48000").count() == 1, "{}", prompter.transcript);
}

#[test]
fn customizing_rejects_bad_local_ports_and_asks_again() {
    let (host, mut installer) = host_with(InstallPlatform::Windows);
    let mut prompter = ScriptedPrompter::new(&["2", "abc", "70000", "0", "47821", "", "", "", ""]);

    let installed = install_interactively(&mut installer, defaults(&host), &mut prompter).unwrap();

    let screen = &prompter.transcript;
    assert!(screen.contains("not a port number"), "{screen}");
    assert!(!screen.contains("0-65535"), "本機埠也不接受 0:{screen}");
    assert_eq!(installed.settings.port.value, 47_821);
    assert!(prompter.unused().is_empty());
}

#[test]
fn installing_again_offers_to_keep_the_current_settings() {
    let (host, mut installer) = host_with(InstallPlatform::Linux);
    install_interactively(&mut installer, defaults(&host), &mut ScriptedPrompter::new(&["2", "48000", "", "", "", "", ""])).unwrap();
    let mut prompter = ScriptedPrompter::new(&[""]);

    let installed = install_interactively(&mut installer, defaults(&host), &mut prompter).unwrap();

    let screen = &prompter.transcript;
    assert!(screen.contains("1) Keep current settings (default)"), "{screen}");
    assert!(!screen.contains("Install with these settings"), "{screen}");
    assert!(screen.contains("Local port: 48000"), "{screen}");
    assert_eq!(installed.settings.port.value, 48_000);
}
