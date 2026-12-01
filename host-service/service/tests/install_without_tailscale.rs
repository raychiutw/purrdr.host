//! 略過 Tailscale 的安裝(raychiutw/purrdr.host#127):只走 SSH 的主機也裝得起來，解除安裝完整還原。

mod install_support;

use install_support::{FQDN, FakeSystem, TestHost, snapshot};

use purrdr_host_service::install::{InstallPlatform, Installer};

const PLATFORMS: [InstallPlatform; 3] = [InstallPlatform::MacOs, InstallPlatform::Linux, InstallPlatform::Windows];
const PORT: u16 = 47_820;

fn without_tailscale_installed(host: &TestHost) -> FakeSystem {
    let mut system = FakeSystem::ready(&host.home.0);
    system.tailscale_program = None;
    system
}

fn tailscale_commands(system: &FakeSystem) -> Vec<String> {
    system.commands.iter().filter(|command| command.to_lowercase().contains("tailscale")).cloned().collect()
}

#[test]
fn installs_without_tailscale_and_never_runs_it() {
    for platform in PLATFORMS {
        let host = TestHost::new(platform);
        let mut installer = Installer::new(host.environment(), without_tailscale_installed(&host));

        let installed = installer.install(&host.options_without_tailscale(PORT), |_| true).unwrap();

        assert_eq!(installed.https_address, None, "{platform:?}");
        assert!(host.service_directory().join("install.json").exists(), "{platform:?}");
        assert!(tailscale_commands(installer.system()).is_empty(), "{platform:?}: {:?}", installer.system().commands);
        assert!(installer.system().state.serve.is_empty(), "{platform:?}");
    }
}
