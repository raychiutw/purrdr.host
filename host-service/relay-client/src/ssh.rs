//! 以系統的 `ssh` 登入主機,加入並連上那裡的主機服務(ADR-0045)。

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::connector::Wire;
use crate::credentials::Credentials;
use crate::deadline::Deadline;
use crate::error::Error;
use crate::host_program::{self, Finished, Launch};
use crate::host_setup::{HostTask, TaskOutput};
use crate::local_files;
use crate::ssh_command::{self, HostKeyRecord, Purpose, RemoteSystem};
use crate::ssh_destination::SshDestination;
use crate::ssh_host_key::{self, SshHostKey};
use crate::tailscale_sign_in::{self, Asking, Caller, Prompts, TailscaleSignIns};
use crate::traffic::TrafficCounter;

/// 慢的網路上下載主機服務的上限。
const INSTALL_PATIENCE: Duration = Duration::from_secs(600);
const TASK_PATIENCE: Duration = Duration::from_secs(120);

/// 怎麼使用這台電腦的 `ssh`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshSettings {
    program: PathBuf,
    known_hosts: PathBuf,
    sign_ins: Option<Prompts>,
}

impl SshSettings {
    /// `known_hosts` 是 Purrdr 自己的檔案,記使用者在 Purrdr 裡確認過的主機金鑰;還沒有時會建立。使用者自己的 `known_hosts` 只讀不改。
    pub fn new(known_hosts: impl Into<PathBuf>) -> Self {
        SshSettings {
            program: PathBuf::from("ssh"),
            known_hosts: known_hosts.into(),
            sign_ins: None,
        }
    }

    /// 換掉 `ssh` 執行檔;不只是名稱時要給完整路徑。
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = program.into();
        self
    }

    /// 主機的 Tailscale SSH 要使用者先在瀏覽器登入時,交給回傳的 [`TailscaleSignIns`],並放寬那次操作的時限;登入完自動繼續。
    /// 沒有設定時,需要登入的操作馬上以 [`Error::TailscaleSignInRequired`] 結束。加入、連線與自動重連、看主機、安裝與移除都適用;
    /// 確認主機金鑰不必登入。tailnet 把重新登入的間隔設成每次都要時,一個動作可能要登入好幾次。
    pub fn with_tailscale_sign_ins(mut self) -> (Self, TailscaleSignIns) {
        let (prompts, sign_ins) = tailscale_sign_in::prompts();
        self.sign_ins = Some(prompts);
        (self, sign_ins)
    }

    /// 刪除使用者確認過的 `destination` 的主機金鑰,之後再連要重新確認;沒有紀錄也算完成。只改 [`SshSettings::new`] 指定的檔案。
    /// `still_used` 是其他還在用的目的地:寫法不同也可能是同一台主機(例如只有帳號不同),有一個共用同一份紀錄就留著。
    /// 不連線,但要執行 `ssh` 看這個目的地現在的設定,紀錄是照設定裡的位址記的;設定改過的話,照舊位址記的找不到。
    /// 檔案讀寫不了是 [`Error::LocalFile`],任何錯誤都是什麼都沒刪。開始寫之後放掉 future 也會寫完。
    pub async fn forget_host_key(&self, destination: &SshDestination, still_used: &[SshDestination]) -> Result<(), Error> {
        if !self.known_hosts.try_exists().map_err(local_files::failed)? {
            return Ok(());
        }
        let name = self.recorded_name(destination).await?;
        for used in still_used {
            if self.recorded_name(used).await?.eq_ignore_ascii_case(&name) {
                return Ok(());
            }
        }
        let file = self.known_hosts.clone();
        local_files::blocking(move || ssh_host_key::forget(&name, &file)).await
    }

    /// `ssh` 在 `known_hosts` 裡怎麼寫這個目的地。
    async fn recorded_name(&self, destination: &SshDestination) -> Result<String, Error> {
        let Finished { outcome, output, .. } = host_program::finish(self.launch(destination, Purpose::Describe, "exit")?).await?;
        if outcome? != 0 {
            return Err(Error::ConnectionFailed);
        }
        let setting = |name: &str| {
            output
                .lines()
                .find_map(|line| line.split_once(' ').filter(|(key, _)| *key == name).map(|(_, value)| value.trim()))
        };
        if let Some(alias) = setting("hostkeyalias") {
            return Ok(alias.to_owned());
        }
        let (host, port) = setting("hostname").zip(setting("port")).ok_or(Error::ConnectionFailed)?;
        Ok(if port == "22" { host.to_owned() } else { format!("[{host}]:{port}") })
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
        let Finished { outcome, output, attempt } = host_program::finish(launch).await?;
        match outcome {
            Ok(code) => Ok(SshReach::Ready(SshPlace {
                destination: destination.clone(),
                system: RemoteSystem::of_probe(code, &output),
                record,
            })),
            Err(Error::SshHostKeyUnknown) => {
                let (algorithm, fingerprint) = attempt.host_key().ok_or(Error::ConnectionFailed)?;
                Ok(SshReach::Confirm(SshHostKey::new(destination.clone(), algorithm, fingerprint)))
            }
            Err(error) => Err(error),
        }
    }

    /// 再拿一次主機的金鑰,是確認過的那一把才記下來;這一次不交出任何登入用的金鑰,也不要使用者登入。
    pub(crate) async fn trust(&self, host_key: &SshHostKey) -> Result<(), Error> {
        let launch = self.launch(host_key.destination(), Purpose::Learn, "exit")?;
        let Finished { outcome, attempt, .. } = host_program::finish(launch).await?;
        let records = attempt.known_hosts();
        if records.trim().is_empty() {
            return Err(outcome.err().unwrap_or(Error::ConnectionFailed));
        }
        ssh_host_key::remember(host_key, &records, &self.known_hosts)
    }

    /// 換權杖不需要主機服務在執行,但沒在執行就連不上,所以先確認。
    pub(crate) async fn join(&self, place: &SshPlace, device_name: &str, caller: Caller) -> Result<String, Error> {
        host_program::check(self.host_service(place, "bridge")?.on_behalf_of(caller.clone())).await?;
        host_program::join(self.host_service(place, "ssh-pair")?.on_behalf_of(caller), device_name).await
    }

    pub(crate) async fn open(&self, place: &SshPlace, device_token: &str, deadline: Deadline, traffic: TrafficCounter) -> Result<Wire<String>, Error> {
        host_program::open(self.host_service(place, "bridge")?.until(deadline), device_token, traffic).await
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
        let Finished { outcome, output, .. } = host_program::finish(launch.waiting(patience)).await?;
        Ok(TaskOutput { code: outcome?, text: output })
    }

    fn host_service(&self, place: &SshPlace, subcommand: &'static str) -> Result<Launch, Error> {
        self.launch(&place.destination, Purpose::Use(place.record), &place.system.host_service(subcommand))
    }

    fn launch(&self, destination: &SshDestination, purpose: Purpose, remote: &str) -> Result<Launch, Error> {
        let asking = Asking {
            destination: destination.clone(),
            prompts: self.sign_ins.clone().filter(|_| !matches!(purpose, Purpose::Learn | Purpose::Describe)),
            caller: None,
        };
        ssh_command::launch(&self.program, &self.known_hosts, asking, purpose, remote)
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

    pub(crate) fn can_be_set_up(&self) -> bool {
        self.system == RemoteSystem::Unix
    }

    /// 主機服務的資料夾,照那個系統的寫法。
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
