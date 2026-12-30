//! client 以 SSH 在主機上安裝與移除主機服務:假的 `ssh` 在本機執行遠端指令,跑的是真的 `install.sh`;
//! 下載由假的 `curl` 從暫存資料夾給,裡面的主機服務也是假的,不碰這台電腦的設定。

use std::fs;

use purrdr_relay_client::{
    Client, Error, HostChange, HostInstall, HostRemoval, HostServicePresence, HostServiceRelease, HostSetupError, InstallStage, SshDestination, SshHost,
    SshLook,
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::support::fake_ssh::{FINGERPRINT, FakeSsh};
use crate::support::relay_host::within;

/// 把要求的網址記下來,從 `$D/release` 給檔案。
const CURL: &str = r#"
while [ $# -gt 0 ]; do
  case $1 in
    -o) out=$2; shift ;;
    --proto | --connect-timeout) shift ;;
    -*) ;;
    *) url=$1 ;;
  esac
  shift
done
echo "$url" >> "$D/urls"
file=$D/release/${url##*/}
[ -f "$file" ] || { echo "curl: (22) The requested URL returned error: 404" >&2; exit 22; }
if [ -f "$D/curl_warning" ]; then cat "$D/curl_warning" >&2; fi
if [ -n "$out" ]; then cp "$file" "$out"; else cat "$file"; fi
"#;

/// 假的主機服務:`install` 把自己複製到家目錄並留下紀錄,其他子命令看那份紀錄。
const HOST_SERVICE: &str = r#"
home=$HOME/.purrdr/host-service
case $1 in
  install)
    echo "$*" >> "$D/installs"
    if [ -f "$D/install_failure" ]; then cat "$D/install_failure"; exit 1; fi
    [ -f "$D/slow" ] && sleep 3
    [ -f "$D/killed" ] && kill -9 $$
    mkdir -p "$home/bin" && cp "$0" "$home/bin/" && touch "$home/install.json"
    echo '{"ok":true,"warnings":["the herdr shortcut was not added"],"pair_command":"x"}' ;;
  --version) echo 'purrdr-host-service 0.30.0' ;;
  bridge)
    [ -f "$D/stopped" ] && exit 3
    printf 'HTTP/1.1 401 Unauthorized\r\n\r\n' ;;
  uninstall)
    echo uninstall >> "$D/uninstalls"
    if [ -f "$D/uninstall_failure" ]; then cat "$D/uninstall_failure" >&2; exit 1; fi
    echo 'warning: the Claude hooks were not restored' >&2
    rm -rf "$home"
    echo Uninstalled. ;;
esac
"#;

struct Machine {
    ssh: FakeSsh,
    client: Client,
    _state: TempDir,
}

impl Machine {
    /// 登入得了,還沒有主機服務。
    fn new() -> Machine {
        let state = tempfile::tempdir().unwrap();
        let ssh = FakeSsh::to_host_at(state.path());
        fs::remove_dir_all(ssh.path("home/.purrdr")).unwrap();
        ssh.write("home/.zshrc", "使用者自己的");
        fs::create_dir_all(ssh.path("release")).unwrap();
        ssh.script("bin/curl", CURL);
        ssh.script("purrdr-host-service", HOST_SERVICE);
        let scripts = concat!(env!("CARGO_MANIFEST_DIR"), "/../install/install.sh");
        fs::copy(scripts, ssh.path("release/install.sh")).unwrap();
        let machine = Machine {
            client: Client::with_ssh(None, ssh.settings()),
            ssh,
            _state: state,
        };
        machine.publish();
        machine
    }

    fn publish(&self) {
        let (system, architecture) = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", architecture) => ("apple-darwin", architecture),
            (_, architecture) => ("unknown-linux-musl", architecture),
        };
        let asset = format!("purrdr-host-service-{architecture}-{system}.tar.gz");
        let packed = std::process::Command::new("tar")
            .arg("-czf")
            .arg(self.ssh.path("release").join(&asset))
            .arg("-C")
            .arg(self.ssh.path(""))
            .arg("purrdr-host-service")
            .status();
        assert!(packed.unwrap().success());
        let sum: String = Sha256::digest(fs::read(self.ssh.path("release").join(&asset)).unwrap())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.ssh.write("release/SHA256SUMS", &format!("{sum}  {asset}\n"));
    }

    async fn look(&self) -> Result<SshLook, Error> {
        within(self.client.look_at_ssh_host(&SshDestination::parse("me@studio").unwrap())).await
    }

    async fn host(&self) -> SshHost {
        match self.look().await.unwrap() {
            SshLook::Found(host) => host,
            other => panic!("要登入得了:{other:?}"),
        }
    }

    async fn install(&self, host: &SshHost) -> (Result<HostInstall, HostSetupError>, Vec<InstallStage>) {
        let mut stages = Vec::new();
        let release = HostServiceRelease::latest_stable();
        let installed = within(self.client.install_host_service(host, &release, |stage| stages.push(stage))).await;
        (installed, stages)
    }

    fn installs(&self) -> usize {
        self.ssh.read("installs").lines().count()
    }
}

fn is_installed(presence: &HostServicePresence, running: bool) -> bool {
    matches!(presence, HostServicePresence::Installed(service) if service.version.as_deref() == Some("0.30.0") && service.is_running == running)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_official_release_is_installed_once_and_removed_again() {
    let machine = Machine::new();
    let host = machine.host().await;
    assert_eq!(host.service, HostServicePresence::NotInstalled);
    assert_eq!(host.install_changes()[0], HostChange::ServiceFolder("~/.purrdr/host-service".to_owned()));
    assert!(!host.install_changes().contains(&HostChange::PairedDevices) && host.removal_changes().contains(&HostChange::PairedDevices));
    assert_eq!(machine.ssh.read("urls"), "", "看的時候什麼都不下載");

    let (installed, stages) = machine.install(&host).await;
    let HostInstall::Installed { service, warnings } = installed.unwrap() else {
        panic!("要裝得起來")
    };
    assert_eq!((service.version.as_deref(), service.is_running), (Some("0.30.0"), true));
    assert_eq!(warnings, ["the herdr shortcut was not added"]);
    assert_eq!(stages, [InstallStage::Checking, InstallStage::Installing, InstallStage::Confirming]);
    assert_eq!(machine.ssh.read("installs"), "install --yes --json\n");
    let urls = machine.ssh.read("urls");
    assert_eq!(urls.lines().count(), 3);
    for url in urls.lines() {
        assert!(url.starts_with("https://github.com/raychiutw/purrdr.host/releases/latest/download/"), "{url}");
    }

    let (again, _) = machine.install(&host).await;
    assert!(matches!(again, Ok(HostInstall::AlreadyInstalled(_))), "{again:?}");
    assert_eq!(machine.installs(), 1);

    machine.ssh.write("stopped", "");
    let host = machine.host().await;
    assert!(is_installed(&host.service, false), "{host:?}");
    let removed = within(machine.client.remove_host_service(&host)).await.unwrap();
    let warnings = vec!["the Claude hooks were not restored".to_owned()];
    assert_eq!(removed, HostRemoval::Removed { warnings });
    assert_eq!(machine.host().await.service, HostServicePresence::NotInstalled);
    assert_eq!(machine.ssh.read("home/.zshrc"), "使用者自己的");
    let again = within(machine.client.remove_host_service(&host)).await.unwrap();
    assert_eq!(again, HostRemoval::WasNotInstalled);
    assert_eq!(machine.ssh.read("uninstalls").lines().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chosen_version_is_the_one_that_is_downloaded() {
    let machine = Machine::new();
    let release = HostServiceRelease::version("0.31.0-beta.2").unwrap();
    let host = machine.host().await;
    within(machine.client.install_host_service(&host, &release, |_| ())).await.unwrap();
    let urls = machine.ssh.read("urls");
    assert_eq!(
        urls.lines()
            .filter(|url| url.contains("/releases/download/host-service-v0.31.0-beta.2/"))
            .count(),
        2,
        "{urls}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn each_reason_nothing_was_installed_is_told_apart() {
    let machine = Machine::new();
    let host = machine.host().await;
    let reason = async || {
        let (installed, _) = machine.install(&host).await;
        let error = installed.unwrap_err();
        (error.reason, error.detail.unwrap_or_default())
    };

    let sums = machine.ssh.read("release/SHA256SUMS");
    machine.ssh.write("release/SHA256SUMS", &sums.replace(&sums[..8], "00000000"));
    let (why, detail) = reason().await;
    assert_eq!(why, Error::InstallNotVerified);
    assert!(detail.contains("checksum mismatch"), "{detail}");
    machine.ssh.remove("release/SHA256SUMS");
    assert_eq!(reason().await.0, Error::InstallNotDownloaded);
    machine.ssh.remove("release/install.sh");
    let (why, detail) = reason().await;
    assert_eq!(why, Error::InstallNotDownloaded);
    assert!(detail.contains("404"), "{detail}");
    assert_eq!(machine.installs(), 0, "都還沒執行到安裝");

    let machine = Machine::new();
    let host = machine.host().await;
    for (kind, expected) in [
        ("autostart_failed", Error::AutostartFailed),
        ("host_environment", Error::HostUnsupported),
        ("io_error", Error::InstallFailed),
    ] {
        let failure = format!(r#"{{"ok":false,"error":{{"kind":"{kind}","message":"Could not do it.\nNext: do it"}}}}"#);
        machine.ssh.write("install_failure", &failure);
        let (installed, _) = machine.install(&host).await;
        let error = installed.unwrap_err();
        assert_eq!((error.reason, error.detail.as_deref()), (expected, Some("Could not do it.\nNext: do it")));
    }
    machine.ssh.remove("install_failure");

    machine.ssh.write("refused", "me@studio: Permission denied (publickey,password).");
    assert_eq!(machine.look().await.unwrap_err(), Error::SshPasswordRequired);
    let (installed, _) = machine.install(&host).await;
    assert_eq!(installed.unwrap_err().reason, Error::SshPasswordRequired);
    machine.ssh.remove("refused");

    let (installed, _) = machine.install(&host).await;
    installed.unwrap();
    machine.ssh.write("uninstall_failure", "cannot delete");
    let error = within(machine.client.remove_host_service(&host)).await.unwrap_err();
    assert_eq!((error.reason, error.detail.as_deref()), (Error::RemovalFailed, Some("cannot delete")));
    assert!(is_installed(&machine.host().await.service, true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_host_key_is_confirmed_before_anything_runs_there() {
    let machine = Machine::new();
    let host = machine.host().await;
    let logins = machine.ssh.logins();
    machine.ssh.is_new_to_the_user();
    let SshLook::ConfirmHostKey(host_key) = machine.look().await.unwrap() else {
        panic!("要先確認")
    };
    assert_eq!(host_key.fingerprint(), FINGERPRINT);
    let (installed, _) = machine.install(&host).await;
    assert_eq!(installed.unwrap_err().reason, Error::SshHostKeyUnknown);
    assert_eq!(machine.ssh.logins(), logins);

    within(machine.client.trust_ssh_host_key(&host_key)).await.unwrap();
    let host = machine.host().await;
    let (installed, _) = machine.install(&host).await;
    assert!(matches!(installed, Ok(HostInstall::Installed { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_lost_while_installing_is_followed_by_a_look_and_not_by_another_install() {
    let machine = Machine::new();
    let host = machine.host().await;
    machine.ssh.write("cut", "");
    machine.ssh.write("slow", "");

    let (sender, reconnecting) = tokio::sync::oneshot::channel();
    let mut sender = Some(sender);
    let release = HostServiceRelease::latest_stable();
    let left = machine.client.install_host_service(&host, &release, |stage| {
        if stage == InstallStage::Reconnecting {
            sender.take().unwrap().send(()).unwrap();
        }
    });
    within(async {
        tokio::select! {
            installed = left => panic!("主機上的安裝還沒做完:{installed:?}"),
            reconnecting = reconnecting => reconnecting.unwrap(),
        }
    })
    .await;
    assert_eq!(machine.host().await.service, HostServicePresence::NotInstalled, "還在裝");

    let (installed, _) = machine.install(&host).await;
    let Ok(HostInstall::Installed { service, .. }) = installed else {
        panic!("主機上的安裝做完了:{installed:?}")
    };
    assert!(service.is_running);
    assert_eq!(machine.installs(), 1);
    assert!(!machine.ssh.path("home/.purrdr-installing").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_host_did_decides_when_the_installer_does_not_say() {
    let machine = Machine::new();
    let host = machine.host().await;
    machine.ssh.write("killed", "");
    let (installed, _) = machine.install(&host).await;
    assert_eq!(installed.unwrap_err().reason, Error::InstallFailed);
    machine.ssh.remove("killed");

    machine.ssh.write("stopped", "");
    let (installed, _) = machine.install(&host).await;
    let Ok(HostInstall::Installed { service, warnings }) = installed else {
        panic!("裝好了,只是沒有起來:{installed:?}")
    };
    assert_eq!((service.is_running, warnings.len()), (false, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_environment_of_the_host_does_not_change_what_is_installed() {
    let machine = Machine::new();
    let host = machine.host().await;
    machine.ssh.write(
        "environment",
        "export PURRDR_HOST_SERVICE_VERSION=0.1.0 PURRDR_HOST_SERVICE_DOWNLOAD_URL=https://example.test\n",
    );
    let (installed, _) = machine.install(&host).await;
    installed.unwrap();
    let urls = machine.ssh.read("urls");
    assert!(
        urls.lines()
            .all(|url| url.starts_with("https://github.com/raychiutw/purrdr.host/releases/latest/download/")),
        "{urls}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn what_curl_warns_about_is_not_run_as_part_of_the_installer() {
    let machine = Machine::new();
    let host = machine.host().await;
    machine.ssh.write("curl_warning", "Warning: ignoring a line of ~/.curlrc (unknown option)\n");

    let (installed, _) = machine.install(&host).await;

    assert!(matches!(installed, Ok(HostInstall::Installed { .. })), "{installed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_installs_that_start_together_only_install_once() {
    let machine = Machine::new();
    let host = machine.host().await;
    machine.ssh.write("slow", "");
    // 兩邊都在對方留下記號之前看過。
    machine.ssh.script(
        "bin/find",
        "found=$(/usr/bin/find \"$@\")\nsleep 1\nif [ -n \"$found\" ]; then echo \"$found\"; fi\n",
    );

    let ((first, _), (second, _)) = tokio::join!(machine.install(&host), machine.install(&host));

    for installed in [first, second] {
        assert!(
            matches!(installed, Ok(HostInstall::Installed { .. } | HostInstall::AlreadyInstalled(_))),
            "{installed:?}"
        );
    }
    assert_eq!(machine.installs(), 1);
    assert!(!machine.ssh.path("home/.purrdr-installing").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mark_left_by_an_install_that_is_gone_does_not_block_the_next() {
    let machine = Machine::new();
    let host = machine.host().await;
    let mut gone = std::process::Command::new("true").spawn().unwrap();
    gone.wait().unwrap();
    machine.ssh.write("home/.purrdr-installing", &format!("{}\n", gone.id()));

    let (installed, _) = machine.install(&host).await;

    assert!(matches!(installed, Ok(HostInstall::Installed { .. })), "{installed:?}");
    assert!(!machine.ssh.path("home/.purrdr-installing").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_windows_host_is_only_looked_at() {
    let machine = Machine::new();
    machine.ssh.is_windows("exit 1\n");
    let host = machine.host().await;
    assert_eq!((&host.service, host.can_be_set_up()), (&HostServicePresence::NotInstalled, false));
    let (installed, _) = machine.install(&host).await;
    assert_eq!(installed.unwrap_err().reason, Error::HostUnsupported);

    let program = std::fs::read_to_string(machine.ssh.path("purrdr-host-service")).unwrap();
    std::fs::create_dir_all(machine.ssh.path("home/.purrdr/host-service/bin")).unwrap();
    machine.ssh.script("home/.purrdr/host-service/bin/purrdr-host-service", &program);
    let host = machine.host().await;
    assert!(is_installed(&host.service, true), "{host:?}");
    let removed = within(machine.client.remove_host_service(&host)).await;
    assert_eq!(removed.unwrap_err().reason, Error::HostUnsupported);
    assert_eq!((machine.installs(), machine.ssh.read("uninstalls").as_str()), (0, ""));
}

#[tokio::test(flavor = "multi_thread")]
async fn looking_installing_and_removing_wait_for_a_tailscale_sign_in() {
    let mut machine = Machine::new();
    let (settings, mut sign_ins) = machine.ssh.settings().with_tailscale_sign_ins();
    machine.client = Client::with_ssh(None, settings);
    machine.ssh.wants_a_tailscale_sign_in();
    let (host, _) = tokio::join!(machine.host(), within(machine.ssh.sign_in(&mut sign_ins)));

    machine.ssh.remove("signed_in");
    machine.ssh.wants_a_tailscale_sign_in_only_for("install.sh");
    let (refused, ()) = tokio::join!(machine.install(&host), async { drop(within(sign_ins.next()).await.unwrap()) });
    let (installed, stages) = refused;
    assert_eq!(installed.unwrap_err().reason, Error::TailscaleSignInRequired);
    assert_eq!(
        (stages.last(), machine.installs()),
        (Some(&InstallStage::Installing), 0),
        "沒有登入就沒有執行,不必再看結果"
    );

    let ((installed, _), _) = tokio::join!(machine.install(&host), within(machine.ssh.sign_in(&mut sign_ins)));
    assert!(matches!(installed, Ok(HostInstall::Installed { .. })), "{installed:?}");
    assert_eq!(machine.installs(), 1);

    machine.ssh.remove("signed_in");
    machine.ssh.wants_a_tailscale_sign_in_only_for("uninstall");
    let (removed, _) = tokio::join!(within(machine.client.remove_host_service(&host)), within(machine.ssh.sign_in(&mut sign_ins)));
    assert!(matches!(removed, Ok(HostRemoval::Removed { .. })), "{removed:?}");
}
