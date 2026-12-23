use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tokio::time::Instant;

use super::link::{ConnectFailure, LinkTiming, OrcaFeatures, connect};
use super::pairing::{Pairing, PairingStore};
use super::published_status;
use crate::service_log::ServiceLog;

#[derive(Debug, Clone)]
pub struct OrcaOptions {
    pub backoff_start: Duration,
    pub backoff_max: Duration,
    pub stable_after: Duration,
    pub refused_retry: Duration,
    pub poll: Duration,
    pub connect_timeout: Duration,
    pub ping_interval: Duration,
    pub silence_timeout: Duration,
}

impl Default for OrcaOptions {
    fn default() -> Self {
        OrcaOptions {
            backoff_start: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            stable_after: Duration::from_secs(10),
            refused_retry: Duration::from_secs(5 * 60),
            poll: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(15),
            ping_interval: Duration::from_secs(15),
            silence_timeout: Duration::from_secs(45),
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
pub struct OrcaControl {
    state: Arc<Mutex<OrcaState>>,
}

impl OrcaControl {
    pub fn state(&self) -> OrcaState {
        *self.state.lock().expect("未中毒")
    }
}

pub fn spawn(state_directory: &Path, options: OrcaOptions, log: ServiceLog) -> (OrcaControl, tokio::task::JoinHandle<()>) {
    published_status::clear(state_directory);
    let control = OrcaControl {
        state: Arc::new(Mutex::new(OrcaState::NotConfigured)),
    };
    let supervisor = Supervisor {
        control: control.clone(),
        store: PairingStore::new(state_directory),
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
                    self.set(&pairing, OrcaState::Connecting);
                    tokio::select! {
                        () = self.keep_connected(&pairing) => {}
                        () = self.pairing_changed(Some(&pairing)) => {}
                    }
                }
                other => {
                    if other.is_err() && !std::mem::replace(&mut warned_unreadable, true) {
                        self.log.record("the Orca pairing file cannot be read; Orca is off");
                    }
                    *self.control.state.lock().expect("未中毒") = OrcaState::NotConfigured;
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
                    self.set(pairing, OrcaState::Connected(link.features));
                    self.log.record("orca connected");
                    logged = None;
                    let connected_at = Instant::now();
                    link.wait_until_closed(timing).await;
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
            self.set(pairing, OrcaState::Failed(failure));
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

    fn set(&self, pairing: &Pairing, state: OrcaState) {
        *self.control.state.lock().expect("未中毒") = state;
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
