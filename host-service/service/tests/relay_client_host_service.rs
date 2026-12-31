//! 以 client 查看、更新與設定主機服務,並要主機安裝與啟動 herdr。對面是行程內真的主機服務,更新程序與 herdr 的安裝程式是替身。

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::herdr_cli::{HerdrCli, HerdrSearch};
use purrdr_host_service::herdr_setup::{FetchError, HerdrSetupOptions, InstallerSource};
use purrdr_host_service::herdr_socket::{HerdrSocket, Platform};
use purrdr_host_service::remote_management::{HostServiceManagement, HostServiceState, ServiceManagement};
use purrdr_host_service::update::{Channel, FailedStep, RecordedOutcome, UpdateCheck, UpdateDetails, UpdateError, UpdateLaunch, UpdateRecord};
use purrdr_relay_client::{
    Error, HerdrSetup, HerdrSetupFailure, HerdrSetupPhase, HerdrState, HostServiceUpdate, UpdateChannel, UpdateFailure, UpdateOutcome, UpdateProgress,
};

use crate::relay_client_operations::herdr_with;
use crate::support::relay_host::{RelayHost, Way, within};
use crate::support::{FakeHerdr, no_herdr_installer, recorded, unique_socket};

/// 安裝好的主機服務;更新程序由測試收尾。
#[derive(Clone)]
struct Installed(Arc<Mutex<HostServiceState>>);

impl Installed {
    fn new() -> Self {
        Installed(Arc::new(Mutex::new(HostServiceState {
            check: UpdateCheck {
                installed: Some("0.5.0".parse().unwrap()),
                latest: Ok("0.5.1".parse().unwrap()),
                auto_update: Some(true),
                last_result: None,
                channel: Channel::Stable,
            },
            rolled_back: None,
            updating: false,
        })))
    }

    fn state(&self) -> MutexGuard<'_, HostServiceState> {
        self.0.lock().unwrap()
    }

    fn update_fails(&self) {
        let mut state = self.state();
        state.updating = false;
        state.rolled_back = Some("0.5.1".parse().unwrap());
        state.check.last_result = Some(UpdateRecord {
            checked_at: SystemTime::UNIX_EPOCH,
            result: "update failed: 0.5.1 did not start".to_owned(),
            details: Some(UpdateDetails {
                id: "a1".to_owned(),
                outcome: RecordedOutcome::Failed(FailedStep::Start),
                to_version: Some("0.5.1".to_owned()),
                installed: Some("0.5.0".to_owned()),
            }),
        });
    }
}

impl HostServiceManagement for Installed {
    fn status(&self) -> Result<HostServiceState, UpdateError> {
        Ok(self.state().clone())
    }

    fn update_now(&self) -> Result<UpdateLaunch, UpdateError> {
        let mut state = self.state();
        let (installed, latest) = state.check.versions()?;
        if !state.check.update_available() {
            return Ok(UpdateLaunch::UpToDate { installed, latest });
        }
        if std::mem::replace(&mut state.updating, true) {
            return Err(UpdateError::InProgress);
        }
        Ok(UpdateLaunch::Started { from: installed, to: latest })
    }

    fn set_auto_update(&self, enabled: bool) -> Result<(), UpdateError> {
        self.state().check.auto_update = Some(enabled);
        Ok(())
    }

    fn set_channel(&self, channel: Channel) -> Result<(), UpdateError> {
        self.state().check.channel = channel;
        Ok(())
    }
}

async fn managed() -> (RelayHost, Installed) {
    let installed = Installed::new();
    let management = installed.clone();
    let configure = move |config| HostServiceConfig {
        service_management: Some(ServiceManagement::new(management.clone())),
        ..config
    };
    let host = RelayHost::start_with(herdr_with(&[("w1:p1", "working")]).await, configure).await;
    (host, installed)
}

async fn an_update_is_followed_across_the_restart_and_is_asked_for_only_once(way: Way) {
    let (host, installed) = managed().await;
    let connection = host.connect(way).await;

    let before = within(connection.host_service()).await.unwrap();
    assert_eq!(before.running, env!("CARGO_PKG_VERSION"));
    assert_eq!((before.installed.as_str(), before.latest.as_deref()), ("0.5.0", Some("0.5.1")));
    assert!(before.has_update && before.auto_update);
    assert_eq!((before.agents_working, before.is_updating), (Some(true), Some(false)));

    let HostServiceUpdate::Started(update) = within(connection.update_host_service()).await.unwrap() else {
        panic!("有新的版本")
    };
    assert_eq!(
        (update.from.as_str(), update.to.as_str(), update.agents_working),
        ("0.5.0", "0.5.1", Some(true))
    );
    assert_eq!(within(connection.update_host_service()).await, Err(Error::UpdateInProgress));
    let host = host.restart().await;
    let during = within(connection.host_service()).await.unwrap();
    assert_eq!(update.progress(&during), UpdateProgress::Underway);

    installed.update_fails();
    let after = within(connection.host_service()).await.unwrap();
    assert_eq!(update.progress(&after), UpdateProgress::Failed);
    assert_eq!(after.rolled_back.as_deref(), Some("0.5.1"));
    let last = after.last_update.unwrap();
    assert_eq!(
        (last.at.as_str(), last.result.as_str()),
        ("1970-01-01T00:00:00Z", "update failed: 0.5.1 did not start")
    );
    assert_eq!(last.outcome, Some(UpdateOutcome::Failed(Some(UpdateFailure::Start))));
    assert_eq!((last.id.as_deref(), last.to.as_deref()), (Some("a1"), Some("0.5.1")));

    installed.state().check.latest = Ok("0.5.0".parse().unwrap());
    assert_eq!(within(connection.update_host_service()).await, Ok(HostServiceUpdate::UpToDate));
    drop(host);
}

async fn the_channel_and_automatic_updates_are_set_and_a_failed_check_tells_why(way: Way) {
    let (host, installed) = managed().await;
    let connection = host.connect(way).await;

    within(connection.set_update_channel(UpdateChannel::Beta)).await.unwrap();
    within(connection.set_auto_update(false)).await.unwrap();
    installed.state().check.latest = Err(UpdateError::Network("no route".to_owned()));
    let status = within(connection.host_service()).await.unwrap();
    assert_eq!((status.channel, status.auto_update), (Some(UpdateChannel::Beta), false));
    assert_eq!((status.latest, status.has_update), (None, false));
    assert!(status.latest_error.unwrap().contains("no route"));
    assert_eq!(within(connection.update_host_service()).await, Err(Error::UpdateFailed));

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.host_service()).await.unwrap().installed, "0.5.0");
    assert_eq!(within(watcher.update_host_service()).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.set_auto_update(true)).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.set_update_channel(UpdateChannel::Stable)).await, Err(Error::ReadOnly));
    assert_eq!(installed.state().check.channel, Channel::Beta);
}

async fn a_host_service_that_was_not_installed_cannot_be_managed(way: Way) {
    let host = RelayHost::start(herdr_with(&[]).await).await;
    let connection = host.connect(way).await;
    assert_eq!(within(connection.host_service()).await, Err(Error::HostNotManaged));
    assert_eq!(within(connection.update_host_service()).await, Err(Error::HostNotManaged));
}

/// 下載停在這裡,直到測試放掉另一端;然後下載失敗。
#[derive(Debug, Clone, Default)]
struct HeldDownload(Arc<Mutex<Option<Receiver<()>>>>);

impl InstallerSource for HeldDownload {
    fn fetch(&self, _platform: Platform) -> Result<Vec<u8>, FetchError> {
        if let Some(held) = self.0.lock().unwrap().take() {
            let _ = held.recv();
        }
        Err(FetchError::Network("no route".to_owned()))
    }
}

/// 主機上沒有 herdr:這個 socket 沒有人在聽,也找不到執行檔。
async fn without_herdr(installer: HeldDownload) -> (RelayHost, HerdrSocket, tempfile::TempDir) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().to_str().unwrap().to_owned();
    let socket = unique_socket();
    let missing = socket.clone();
    let configure = move |config| HostServiceConfig {
        herdr_socket: missing.clone(),
        herdr_cli: HerdrCli::searching(HerdrSearch {
            path: None,
            home: Some(path.clone()),
            local_app_data: Some(path.clone()),
        }),
        herdr_setup: HerdrSetupOptions {
            installer: Arc::new(installer.clone()),
            home: Some(path.clone().into()),
            ..no_herdr_installer()
        },
        ..config
    };
    (RelayHost::start_with(herdr_with(&[]).await, configure).await, socket, home)
}

async fn installing_herdr_goes_on_while_disconnected_and_tells_why_it_failed(way: Way) {
    let (held, until) = channel();
    let download = HeldDownload(Arc::new(Mutex::new(Some(until))));
    let (host, _socket, _home) = without_herdr(download).await;
    let connection = host.connect(way).await;
    let idle = within(connection.herdr_setup()).await.unwrap();
    assert_eq!((idle.phase, idle.herdr), (HerdrSetupPhase::Idle, HerdrState::NotInstalled));

    assert_eq!(within(connection.set_up_herdr()).await.unwrap().phase, HerdrSetupPhase::Installing);
    host.drop_client().await;
    assert_eq!(within(connection.herdr_setup()).await.unwrap().phase, HerdrSetupPhase::Installing);
    drop(held);

    let failed = within(async {
        loop {
            let now = connection.herdr_setup().await.unwrap();
            if now.phase != HerdrSetupPhase::Installing {
                return now;
            }
        }
    });
    let HerdrSetup {
        phase: HerdrSetupPhase::Failed { reason, detail },
        herdr,
        ..
    } = failed.await
    else {
        panic!("下載不到")
    };
    assert_eq!((reason, herdr), (HerdrSetupFailure::Network, HerdrState::NotInstalled));
    assert!(detail.unwrap().contains("no route"));

    let watcher = host.connect_read_only(way).await;
    let seen = within(watcher.herdr_setup()).await.unwrap().phase;
    assert_eq!(
        seen,
        HerdrSetupPhase::Failed {
            reason: HerdrSetupFailure::Network,
            detail: None
        }
    );
    assert_eq!(within(watcher.set_up_herdr()).await, Err(Error::ReadOnly));
}

async fn a_herdr_that_is_already_running_needs_nothing(way: Way) {
    let (host, socket, _home) = without_herdr(HeldDownload::default()).await;
    let connection = host.connect(way).await;
    let _herdr = FakeHerdr::start_at(socket, vec![("ping", recorded("ping.ndjson"), std::time::Duration::ZERO)]).await;
    let done = within(async {
        loop {
            let now = connection.set_up_herdr().await.unwrap();
            if now.phase != HerdrSetupPhase::Starting {
                return now;
            }
        }
    });
    let done = done.await;
    assert_eq!((done.phase, done.herdr), (HerdrSetupPhase::Done, HerdrState::Ready));
}

crate::each_way! {
    an_update_is_followed_across_the_restart_and_is_asked_for_only_once
    the_channel_and_automatic_updates_are_set_and_a_failed_check_tells_why
    a_host_service_that_was_not_installed_cannot_be_managed
    installing_herdr_goes_on_while_disconnected_and_tells_why_it_failed
    a_herdr_that_is_already_running_needs_nothing
}

#[cfg(unix)]
mod herdr_versions {
    use std::time::Duration;

    use purrdr_host_service::HostServiceConfig;
    use purrdr_host_service::herdr_setup::HerdrSetupOptions;
    use purrdr_relay_client::{Error, HerdrByCommand, HerdrUpdateFailure, HerdrUpdateProgress, HerdrUpdateWay, NewestHerdr};

    use crate::herdr_setup::{Host, write_executable};
    use crate::herdr_update::{RELEASED, REPLACES_ITSELF, herdr};
    use crate::relay_client_operations::herdr_with;
    use crate::support::relay_host::{RelayHost, Way, within};
    use crate::support::{FakeReleases, no_herdr_installer};

    async fn with_herdr(computer: &Host, released: bool) -> RelayHost {
        let (cli, home) = (computer.cli(), computer.home.path().to_owned());
        let configure = move |config| HostServiceConfig {
            herdr_cli: cli.clone(),
            herdr_setup: HerdrSetupOptions {
                releases: std::sync::Arc::new(if released { RELEASED } else { FakeReleases::default() }),
                home: Some(home.clone()),
                ..no_herdr_installer()
            },
            ..config
        };
        RelayHost::start_with(herdr_with(&[]).await, configure).await
    }

    async fn finished(connection: &purrdr_relay_client::Connection) -> HerdrUpdateProgress {
        within(async {
            loop {
                let now = connection.herdr_update().await.unwrap();
                if now != HerdrUpdateProgress::Updating {
                    return now;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
    }

    async fn herdr_is_updated_once_even_when_the_connection_drops(way: Way) {
        let computer = Host::new();
        let go = computer.path("go");
        let held = format!("while [ ! -f '{}' ]; do sleep 0.02; done\n{REPLACES_ITSELF}", go.display());
        write_executable(&computer.herdr_path(), &herdr("0.9.4", &held));
        let host = with_herdr(&computer, true).await;
        let connection = host.connect(way).await;

        let before = within(connection.herdr_versions()).await.unwrap();
        assert_eq!((before.installed.as_deref(), before.running.as_deref()), (Some("0.9.4"), Some("0.9.5")));
        assert_eq!((before.newest, before.way), (NewestHerdr::Newer("0.9.5".to_owned()), HerdrUpdateWay::ByHost));
        assert_eq!(within(connection.herdr_update()).await, Ok(HerdrUpdateProgress::Idle));

        assert_eq!(within(connection.update_herdr()).await, Ok(HerdrUpdateProgress::Updating));
        host.drop_client().await;
        assert_eq!(within(connection.herdr_update()).await, Ok(HerdrUpdateProgress::Updating));
        std::fs::write(go, "").unwrap();

        let done = HerdrUpdateProgress::Done {
            from: Some("0.9.4".to_owned()),
            to: Some("0.9.5".to_owned()),
        };
        assert_eq!(finished(&connection).await, done);
        assert_eq!(within(connection.herdr_versions()).await.unwrap().newest, NewestHerdr::UpToDate);
        let ran = std::fs::read_to_string(computer.path("ran")).unwrap();
        assert_eq!(ran.lines().count(), 1, "{ran}");
    }

    async fn an_update_is_not_begun_while_the_newest_version_is_unknown(way: Way) {
        let computer = Host::new();
        write_executable(&computer.herdr_path(), &herdr("0.9.4", REPLACES_ITSELF));
        let host = with_herdr(&computer, false).await;
        let connection = host.connect(way).await;
        assert_eq!(within(connection.herdr_versions()).await.unwrap().newest, NewestHerdr::Unknown);

        within(connection.update_herdr()).await.unwrap();
        let HerdrUpdateProgress::Failed { reason, .. } = finished(&connection).await else {
            panic!("說不出接不接得上時不更新");
        };
        assert_eq!(reason, HerdrUpdateFailure::Network);
        assert!(!computer.path("ran").exists());
    }

    async fn an_update_tells_why_it_failed_and_a_watcher_cannot_start_one(way: Way) {
        let computer = Host::new();
        write_executable(
            &computer.herdr_path(),
            &herdr("0.9.4", "echo 'update failed: download failed'; echo again; exit 1"),
        );
        let host = with_herdr(&computer, true).await;
        let connection = host.connect(way).await;
        within(connection.update_herdr()).await.unwrap();
        let failed = |detail| HerdrUpdateProgress::Failed {
            reason: HerdrUpdateFailure::Network,
            detail,
            command: None,
        };
        let detail = Some("update failed: download failed\nagain".to_owned());
        assert_eq!(finished(&connection).await, failed(detail));

        let watcher = host.connect_read_only(way).await;
        assert_eq!(within(watcher.herdr_update()).await, Ok(failed(None)));
        assert_eq!(within(watcher.update_herdr()).await, Err(Error::ReadOnly));
    }

    async fn a_herdr_from_homebrew_comes_with_the_command(way: Way) {
        let computer = Host::new();
        let kept = computer.path("Cellar/herdr/0.9.4/bin/herdr");
        write_executable(&kept, &herdr("0.9.4", REPLACES_ITSELF));
        std::fs::create_dir_all(computer.herdr_path().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&kept, computer.herdr_path()).unwrap();
        let host = with_herdr(&computer, true).await;
        let connection = host.connect(way).await;

        let by_homebrew = HerdrUpdateWay::ByCommand {
            command: "brew update && brew upgrade herdr".to_owned(),
            reason: HerdrByCommand::Homebrew,
        };
        assert_eq!(within(connection.herdr_versions()).await.unwrap().way, by_homebrew);
        let Ok(HerdrUpdateProgress::Failed { reason, command, .. }) = within(connection.update_herdr()).await else {
            panic!("套件管理工具安裝的不由主機更新");
        };
        assert_eq!(reason, HerdrUpdateFailure::PackageManager);
        assert_eq!(command.as_deref(), Some("brew update && brew upgrade herdr"));
        assert_eq!(within(connection.herdr_update()).await, Ok(HerdrUpdateProgress::Idle));
    }

    crate::each_way! {
        herdr_is_updated_once_even_when_the_connection_drops
        an_update_is_not_begun_while_the_newest_version_is_unknown
        an_update_tells_why_it_failed_and_a_watcher_cannot_start_one
        a_herdr_from_homebrew_comes_with_the_command
    }
}
