//! 安裝記下主機橋接要執行的絕對路徑(raychiutw/purrdr.host#119):app 以 SSH exec 直接呼叫，不經 shell 引號，
//! 所以路徑不能有空白;有空白時不給路徑並警告。

use crate::install_support;

use install_support::{FakeSystem, TempDirectory, TestHost, executable_names};

use purrdr_host_service::install::non_interactive::{install_without_prompting, success_json};
use purrdr_host_service::install::{InstallPlatform, Installer};

const PLATFORMS: [InstallPlatform; 3] = [InstallPlatform::MacOs, InstallPlatform::Linux, InstallPlatform::Windows];
const PORT: u16 = 47_820;

fn without_tailscale_installed(host: &TestHost) -> FakeSystem {
    let mut system = FakeSystem::ready(&host.home.0);
    system.tailscale_program = None;
    system
}

fn install_as_json(host: &TestHost) -> serde_json::Value {
    let mut installer = Installer::new(host.environment(), without_tailscale_installed(host));
    let installed = install_without_prompting(&mut installer, &host.options_without_tailscale(PORT), true, |_| {}).unwrap();
    success_json(&installed)
}

#[test]
fn install_reports_the_absolute_path_the_app_runs_over_ssh() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let expected = host.service_directory().join("bin").join(executable_names(platform)[0]);

        let json = install_as_json(&host);

        assert_eq!(json["bridge_executable"], expected.to_string_lossy().as_ref(), "{platform:?}");
        let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(host.service_directory().join("config.json")).unwrap()).unwrap();
        assert_eq!(config["bridge_executable"], expected.to_string_lossy().as_ref(), "{platform:?}");
    }
}

#[test]
fn windows_home_with_spaces_uses_the_8_3_short_path() {
    let mut host = TestHost::new(InstallPlatform::Windows);
    host.home = TempDirectory::new("home with space");
    let executable = host.service_directory().join("bin").join(executable_names(InstallPlatform::Windows)[0]);
    let short_path = std::path::PathBuf::from(r"C:\Users\HOMEWI~1\.purrdr\HOST-S~1\bin\PURRDR~1.EXE");
    let mut system = without_tailscale_installed(&host);
    system.short_paths.insert(executable, short_path.clone());
    let mut installer = Installer::new(host.environment(), system);

    let installed = install_without_prompting(&mut installer, &host.options_without_tailscale(PORT), true, |_| {}).unwrap();
    let json = success_json(&installed);

    assert_eq!(json["bridge_executable"], short_path.to_string_lossy().as_ref());
    let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(host.service_directory().join("config.json")).unwrap()).unwrap();
    assert_eq!(config["bridge_executable"], short_path.to_string_lossy().as_ref());
    assert!(!json["warnings"].to_string().contains("contains spaces"), "{}", json["warnings"]);
}

#[test]
fn home_with_spaces_has_no_bridge_executable_and_warns() {
    for platform in PLATFORMS {
        let mut host = TestHost::new(platform);
        host.home = TempDirectory::new("home with space");

        let json = install_as_json(&host);

        assert_eq!(json["bridge_executable"], serde_json::Value::Null, "{platform:?}");
        let warnings = json["warnings"].to_string();
        assert!(warnings.contains("contains spaces"), "{platform:?}: {warnings}");
    }
}
