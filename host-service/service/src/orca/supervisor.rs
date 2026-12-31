use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::watch;
use tokio::time::Instant;

use super::calls::OrcaCalls;
use super::creation;
use super::creation::BOTS_LIST_TIMEOUT;
use super::installation::OrcaInstallation;
use super::link::{ConnectFailure, LinkTiming, OrcaFeatures, connect};
use super::pairing::{Pairing, PairingStore};
use super::published_status;
use crate::agent_source::SourcePresence;
use crate::protocol::{AdeSetup, AdeState};
use crate::service_log::ServiceLog;

const BOTS_MAX_AGE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct OrcaOptions {
    pub backoff_start: Duration,
    pub backoff_max: Duration,
    pub stable_after: Duration,
    pub refused_retry: Duration,
    pub poll: Duration,
    /// 開著的終端機對話多久看一次對話紀錄的 context。
    pub context_poll: Duration,
    /// 資料夾工作區的對話沒變時,隔多久再問一次 Bot 清單。
    pub bots_max_age: Duration,
    /// Bot 清單問多久沒回就放棄。
    pub bots_timeout: Duration,
    pub connect_timeout: Duration,
    pub ping_interval: Duration,
    pub silence_timeout: Duration,
    /// 預設是空的(當成沒有安裝),正式執行才帶入這台主機的位置。
    pub installation: OrcaInstallation,
}

impl Default for OrcaOptions {
    fn default() -> Self {
        OrcaOptions {
            backoff_start: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            stable_after: Duration::from_secs(10),
            refused_retry: Duration::from_secs(5 * 60),
            poll: Duration::from_secs(5),
            context_poll: Duration::from_secs(2),
            bots_max_age: BOTS_MAX_AGE,
            bots_timeout: BOTS_LIST_TIMEOUT,
            connect_timeout: Duration::from_secs(15),
            ping_interval: Duration::from_secs(15),
            silence_timeout: Duration::from_secs(45),
            installation: OrcaInstallation::default(),
        }
    }
}

impl OrcaOptions {
    fn link_timing(&self) -> LinkTiming {
        LinkTiming {
            connect_timeout: self.connect_timeout,
            ping_interval: self.ping_interval,
            silence_timeout: self.silence_timeout,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrcaState {
    NotConfigured,
    Connecting,
    Connected(OrcaFeatures),
    Failed(ConnectFailure),
}

#[derive(Clone)]
pub(super) struct OrcaConnection {
    pub state: OrcaState,
    pub calls: Option<OrcaCalls>,
    pub version: Option<String>,
}

#[derive(Clone)]
pub struct OrcaControl {
    connection: Arc<watch::Sender<OrcaConnection>>,
    installation: OrcaInstallation,
    context_poll: Duration,
    bots_max_age: Duration,
    bots_timeout: Duration,
}

impl OrcaControl {
    pub(super) fn bots_max_age(&self) -> Duration {
        self.bots_max_age
    }

    pub(super) fn bots_timeout(&self) -> Duration {
        self.bots_timeout
    }

    pub(super) fn context_poll(&self) -> Duration {
        self.context_poll
    }

    pub fn state(&self) -> OrcaState {
        self.connection.borrow().state
    }

    pub(super) fn is_configured(&self) -> bool {
        self.state() != OrcaState::NotConfigured
    }

    pub(super) async fn presence(self) -> SourcePresence {
        let OrcaConnection { state, calls, version } = self.connection.borrow().clone();
        let version = async {
            match version {
                Some(version) => Some(version),
                None => self.installation.version().await,
            }
        };
        let (version, kinds) = tokio::join!(version, creation::kinds(state, calls));
        let state = match state {
            OrcaState::NotConfigured => self.installation.state(),
            _ => AdeState::Unknown,
        };
        let (creates, cannot_create) = kinds;
        SourcePresence {
            creates,
            cannot_create,
            pairing_commands: self.installation.pairing_commands(),
            ..SourcePresence::new(state, version, AdeSetup::Manual)
        }
    }

    pub(super) fn connection(&self) -> watch::Receiver<OrcaConnection> {
        self.connection.subscribe()
    }

    fn set(&self, state: OrcaState, link: Option<(OrcaCalls, Option<String>)>) {
        let (calls, version) = link.unzip();
        self.connection.send_replace(OrcaConnection {
            state,
            calls,
            version: version.flatten(),
        });
    }
}

pub fn spawn(state_directory: &Path, options: OrcaOptions, log: ServiceLog) -> (OrcaControl, tokio::task::JoinHandle<()>) {
    published_status::clear(state_directory);
    let store = PairingStore::new(state_directory);
    let state = if matches!(store.load(), Ok(Some(_))) {
        OrcaState::Connecting
    } else {
        OrcaState::NotConfigured
    };
    let control = OrcaControl {
        connection: Arc::new(
            watch::channel(OrcaConnection {
                state,
                calls: None,
                version: None,
            })
            .0,
        ),
        installation: options.installation.clone(),
        context_poll: options.context_poll,
        bots_max_age: options.bots_max_age,
        bots_timeout: options.bots_timeout,
    };
    let supervisor = Supervisor {
        control: control.clone(),
        store,
        state_directory: state_directory.to_owned(),
        options,
        log,
    };
    (control, tokio::spawn(async move { supervisor.run().await }))
}

struct Supervisor {
    control: OrcaControl,
    store: PairingStore,
    state_directory: PathBuf,
    options: OrcaOptions,
    log: ServiceLog,
}

impl Supervisor {
    async fn run(self) {
        let mut warned_unreadable = false;
        loop {
            match self.store.load() {
                Ok(Some(pairing)) => {
                    warned_unreadable = false;
                    self.set(&pairing, OrcaState::Connecting, None);
                    tokio::select! {
                        () = self.keep_connected(&pairing) => {}
                        () = self.pairing_changed(Some(&pairing)) => {}
                    }
                }
                other => {
                    if other.is_err() && !std::mem::replace(&mut warned_unreadable, true) {
                        self.log.record("the Orca pairing file cannot be read; Orca is off");
                    }
                    self.control.set(OrcaState::NotConfigured, None);
                    published_status::clear(&self.state_directory);
                    self.pairing_changed(None).await;
                }
            }
        }
    }

    async fn keep_connected(&self, pairing: &Pairing) {
        let timing = self.options.link_timing();
        let mut delay = self.options.backoff_start;
        let mut logged = None;
        loop {
            let failure = match connect(pairing, timing).await {
                Ok(link) => {
                    self.set(pairing, OrcaState::Connected(link.features), Some((link.calls.clone(), link.version.clone())));
                    self.log.record("orca connected");
                    logged = None;
                    let connected_at = Instant::now();
                    link.serve_until_closed(timing).await;
                    self.log.record("orca disconnected");
                    if connected_at.elapsed() >= self.options.stable_after {
                        delay = self.options.backoff_start;
                    }
                    ConnectFailure::NotRunning
                }
                Err(failure) => {
                    if logged.replace(failure) != Some(failure) {
                        self.log.record(&format!("orca connection failed: {}", failure.code()));
                    }
                    failure
                }
            };
            self.set(pairing, OrcaState::Failed(failure), None);
            if failure == ConnectFailure::NotRunning {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(self.options.backoff_max);
            } else {
                tokio::time::sleep(self.options.refused_retry).await;
            }
        }
    }

    async fn pairing_changed(&self, current: Option<&Pairing>) {
        loop {
            tokio::time::sleep(self.options.poll).await;
            if self.store.load().is_ok_and(|latest| latest.as_ref() != current) {
                return;
            }
            if let Some(pairing) = current {
                self.publish(pairing);
            }
        }
    }

    fn set(&self, pairing: &Pairing, state: OrcaState, link: Option<(OrcaCalls, Option<String>)>) {
        self.control.set(state, link);
        self.publish(pairing);
    }

    fn publish(&self, pairing: &Pairing) {
        published_status::write(&self.state_directory, pairing, self.control.state(), SystemTime::now());
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        published_status::clear(&self.state_directory);
    }
}
