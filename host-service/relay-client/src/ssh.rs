//! 以系統的 `ssh` 登入主機,加入並連上那裡的主機服務(ADR-0045)。

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::connector::Wire;
use crate::credentials::Credentials;
use crate::error::Error;
use crate::host_program::{self, Finished, Launch};
use crate::host_setup::{HostTask, TaskOutput};
use crate::ssh_command::{self, Attempt, HostKeyRecord, Purpose, RemoteSystem};
use crate::ssh_destination::SshDestination;
use crate::ssh_host_key::{self, SshHostKey};

/// 慢的網路上下載主機服務的上限。
const INSTALL_PATIENCE: Duration = Duration::from_secs(600);
const TASK_PATIENCE: Duration = Duration::from_secs(120);

/// 怎麼使用這台電腦的 `ssh`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshSettings {
    program: PathBuf,
    known_hosts: PathBuf,
}

impl SshSettings {
    /// `known_hosts` 是 Purrdr 自己的檔案,記使用者在 Purrdr 裡確認過的主機金鑰;還沒有時會建立。使用者自己的 `known_hosts` 只讀不改。
    pub fn new(known_hosts: impl Into<PathBuf>) -> Self {
        SshSettings {
            program: PathBuf::from("ssh"),
            known_hosts: known_hosts.into(),
        }
    }

    /// 換掉 `ssh` 執行檔;不只是名稱時要給完整路徑。
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = program.into();
        self
    }

    pub(crate) async fn reach(&self, destination: &SshDestination) -> Result<SshReach, Error> {
        let reached = self.look(destination, HostKeyRecord::User).await?;
        let confirmed_before = std::fs::metadata(&self.known_hosts).is_ok_and(|file| file.len() > 0);
        if matches!(reached, SshReach::Confirm(_)) && confirmed_before {
            return self.look(destination, HostKeyRecord::Purrdr).await;
        }
        Ok(reached)
    }

    /// 金鑰在 `record` 裡就登入,看是哪種作業系統;不在就停在登入之前。
    async fn look(&self, destination: &SshDestination, record: HostKeyRecord) -> Result<SshReach, Error> {
        let launch = self.launch(destination, Purpose::Look(record), RemoteSystem::PROBE)?;
        let Finished { code, output, attempt } = host_program::finish(launch).await?;
        if let Some(code) = code.filter(|_| !Attempt::failed_itself(code)) {
            return Ok(SshReach::Ready(SshPlace {
                destination: destination.clone(),
                system: RemoteSystem::of_probe(code, &output),
                record,
            }));
        }
        match attempt.explain(code) {
            Error::SshHostKeyUnknown => {
                let (algorithm, fingerprint) = attempt.host_key().ok_or(Error::ConnectionFailed)?;
                Ok(SshReach::Confirm(SshHostKey::new(destination.clone(), algorithm, fingerprint)))
            }
            error => Err(error),
        }
    }

    /// 再拿一次主機的金鑰,是確認過的那一把才記下來;這一次不交出任何登入用的金鑰。
    pub(crate) async fn trust(&self, host_key: &SshHostKey) -> Result<(), Error> {
        let launch = self.launch(host_key.destination(), Purpose::Learn, "exit")?;
        let Finished { code, attempt, .. } = host_program::finish(launch).await?;
        let records = attempt.known_hosts();
        if records.trim().is_empty() {
            return Err(attempt.explain(code));
        }
        ssh_host_key::remember(host_key, &records, &self.known_hosts)
    }

    /// 換權杖不需要主機服務在執行,但沒在執行就連不上,所以先確認。
    pub(crate) async fn join(&self, place: &SshPlace, device_name: &str) -> Result<String, Error> {
        host_program::check(self.host_service(place, "bridge")?).await?;
        host_program::join(self.host_service(place, "ssh-pair")?, device_name).await
    }

    pub(crate) async fn open(&self, place: &SshPlace, device_token: &str) -> Result<Wire<String>, Error> {
        host_program::open(self.host_service(place, "bridge")?, device_token).await
    }

    pub(crate) async fn is_running(&self, place: &SshPlace) -> Result<bool, Error> {
        match host_program::check(self.host_service(place, "bridge")?).await {
            Ok(()) => Ok(true),
            Err(Error::HostNotRunning | Error::HostNotInstalled | Error::HostTooOld) => Ok(false),
            Err(reason) => Err(reason),
        }
    }

    pub(crate) async fn run(&self, place: &SshPlace, task: &HostTask) -> Result<TaskOutput, Error> {
        let patience = match task {
            HostTask::Install(_) => INSTALL_PATIENCE,
            HostTask::Version | HostTask::Uninstall => TASK_PATIENCE,
        };
        let task = place.system.task(task).ok_or(Error::HostUnsupported)?;
        let launch = self.launch(&place.destination, Purpose::LongTask(place.record), &task)?;
        let Finished { code, output, attempt } = host_program::finish(launch.waiting(patience)).await?;
        match code.filter(|_| !Attempt::failed_itself(code)) {
            Some(code) => Ok(TaskOutput { code, text: output }),
            None => Err(attempt.explain(code)),
        }
    }

    fn host_service(&self, place: &SshPlace, subcommand: &'static str) -> Result<Launch, Error> {
        self.launch(&place.destination, Purpose::Use(place.record), &place.system.host_service(subcommand))
    }

    fn launch(&self, destination: &SshDestination, purpose: Purpose, remote: &str) -> Result<Launch, Error> {
        ssh_command::launch(&self.program, &self.known_hosts, destination, purpose, remote)
    }
}

/// [`Client::join_ssh`](crate::Client::join_ssh) 的結果。
#[derive(Debug, Clone)]
pub enum SshJoin {
    Joined(Credentials),
    /// 主機金鑰沒見過,還沒登入;請使用者核對指紋。
    ConfirmHostKey(SshHostKey),
}

/// 登入主機看看的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshReach {
    /// 登入得了,可以加入。
    Ready(SshPlace),
    /// 主機金鑰沒見過,沒有登入。
    Confirm(SshHostKey),
}

/// 以 SSH 登入的主機。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshPlace {
    destination: SshDestination,
    system: RemoteSystem,
    record: HostKeyRecord,
}

impl SshPlace {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(destination: SshDestination) -> Self {
        SshPlace {
            destination,
            system: RemoteSystem::Unix,
            record: HostKeyRecord::User,
        }
    }

    pub fn destination(&self) -> &SshDestination {
        &self.destination
    }

    /// 主機服務的資料夾,照那個系統的寫法。
    pub(crate) fn can_be_set_up(&self) -> bool {
        self.system == RemoteSystem::Unix
    }

    pub(crate) fn service_folder(&self) -> &'static str {
        match self.system {
            RemoteSystem::Unix => "~/.purrdr/host-service",
            RemoteSystem::Windows => r"%USERPROFILE%\.purrdr\host-service",
        }
    }

    pub(crate) fn stored(&self) -> StoredSshPlace {
        StoredSshPlace {
            destination: self.destination.target().to_owned(),
            port: self.destination.port(),
            system: self.system,
            host_key: self.record,
        }
    }

    pub(crate) fn from_stored(stored: StoredSshPlace) -> Option<Self> {
        Some(SshPlace {
            destination: SshDestination::from_parts(&stored.destination, stored.port)?,
            system: stored.system,
            record: stored.host_key,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct StoredSshPlace {
    destination: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    system: RemoteSystem,
    host_key: HostKeyRecord,
}
