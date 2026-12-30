//! 在能以 SSH 登入的主機上看有沒有主機服務,安裝或移除它(ADR-0045)。安裝只用正式 Release 的一行安裝腳本,由它下載並核對檔案;
//! 移除交給主機服務自己照安裝紀錄還原。途中斷線時,主機上的指令可能還在跑,所以先看實際狀態,不再執行一次。Windows 主機只看得到狀態:
//! OpenSSH 會在指令結束時停掉它啟動的程式,裝好的主機服務也會被停掉。

use std::time::Duration;

use serde::Deserialize;
use tokio::time::{Instant, sleep};

use crate::chats::printable;
use crate::connector::Connector;
use crate::error::Error;
use crate::host_program::answer_in;
use crate::ssh::{SshPlace, SshReach};
use crate::ssh_command::{INSTALLING, NOT_FOUND};
use crate::ssh_destination::SshDestination;
use crate::ssh_host_key::SshHostKey;

/// 斷線之後一直看不到主機的狀態,或主機上的指令遲遲沒做完的上限。
const SETTLE_TIMEOUT: Duration = Duration::from_secs(90);
/// 裝好之後等主機服務起來的上限。
const START_TIMEOUT: Duration = Duration::from_secs(10);
const SETTLE_INTERVAL: Duration = Duration::from_secs(2);
const DETAIL_LINES: usize = 20;

/// [`Client::look_at_ssh_host`](crate::Client::look_at_ssh_host) 的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshLook {
    Found(SshHost),
    /// 主機金鑰沒見過,還沒登入;請使用者核對指紋。
    ConfirmHostKey(SshHostKey),
}

/// 登入過、看過狀態的主機。安裝與移除要拿著它,所以都在確認過主機金鑰之後。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SshHost {
    pub(crate) place: SshPlace,
    /// 看的時候的狀態;[`Client::look_at_ssh_host`](crate::Client::look_at_ssh_host) 重新看。
    pub service: HostServicePresence,
}

/// 主機上有沒有主機服務。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostServicePresence {
    NotInstalled,
    Installed(InstalledHostService),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct InstalledHostService {
    /// 主機服務沒有說時是空的。
    pub version: Option<String>,
    pub is_running: bool,
}

/// 要安裝哪一版;都來自 [`RELEASES`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostServiceRelease(Option<String>);

/// 正式的安裝來源。
pub const RELEASES: &str = "https://github.com/raychiutw/purrdr.host/releases";

impl HostServiceRelease {
    /// 最新的穩定版。
    pub fn latest_stable() -> Self {
        HostServiceRelease(None)
    }

    /// 指定的版本,例如 `0.30.0` 或測試版 `0.31.0-beta.1`;寫法不對是空的。裝了測試版,更新頻道仍是穩定版,要跟著測試版更新就連上之後用 [`Connection::set_update_channel`](crate::Connection::set_update_channel)。
    pub fn version(version: &str) -> Option<Self> {
        let is_number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        let (numbers, beta) = version.split_once("-beta.").map_or((version, None), |(numbers, beta)| (numbers, Some(beta)));
        let is_version = numbers.split('.').count() == 3 && numbers.split('.').all(is_number) && beta.is_none_or(is_number);
        is_version.then(|| HostServiceRelease(Some(version.to_owned())))
    }

    /// 指定的版本;最新的穩定版是空的。
    pub fn exact(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

/// 安裝或移除會動到主機使用者的什麼;先給使用者看,同意了再做。都不需要系統管理員。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostChange {
    /// 主機服務自己的資料夾:程式、設定與紀錄,包括和 Orca 的配對。
    ServiceFolder(String),
    /// 登入之後自動啟動,並馬上啟動。
    StartAtLogin,
    /// 每天自動更新;之後可以用 [`Connection::set_auto_update`](crate::Connection::set_auto_update) 關掉。
    AutomaticUpdates,
    /// 在 shell 設定檔(Windows 是使用者的環境變數)加上 `purrdr` 指令的路徑。
    CommandPath,
    /// herdr 設定檔裡顯示配對畫面的快捷鍵。
    HerdrShortcut,
    /// 配對過的裝置都要重新配對,包括經這台主機服務連線的其他裝置。
    PairedDevices,
    /// 主機服務在 Tailscale 上開的 HTTPS 位址。
    TailscaleAddress,
    /// 主機服務加進各 Agent 與 herdr 設定裡的其他東西還原成原來的樣子。
    AgentIntegrations,
}

impl SshHost {
    /// 能不能從這裡安裝與移除。Windows 主機不行,只看得到狀態;要到那台電腦上做。
    pub fn can_be_set_up(&self) -> bool {
        self.place.can_be_set_up()
    }

    /// 安裝會加上什麼。
    pub fn install_changes(&self) -> Vec<HostChange> {
        vec![
            self.folder(),
            HostChange::StartAtLogin,
            HostChange::AutomaticUpdates,
            HostChange::CommandPath,
            HostChange::HerdrShortcut,
        ]
    }

    /// 移除會拿掉什麼。只動安裝時加上的,其他的檔案不碰;herdr、Agent 與它們的聊天都留著。
    pub fn removal_changes(&self) -> Vec<HostChange> {
        vec![
            self.folder(),
            HostChange::StartAtLogin,
            HostChange::CommandPath,
            HostChange::HerdrShortcut,
            HostChange::PairedDevices,
            HostChange::TailscaleAddress,
            HostChange::AgentIntegrations,
        ]
    }

    fn folder(&self) -> HostChange {
        HostChange::ServiceFolder(self.place.service_folder().to_owned())
    }
}

/// 安裝進行到哪裡。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum InstallStage {
    /// 先看是不是已經裝了。
    Checking,
    /// 主機正在下載、核對並安裝;通常不到一分鐘。
    Installing,
    /// 途中斷線,正在看主機實際裝好了沒有。
    Reconnecting,
    /// 裝完了,確認它在執行。
    Confirming,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostInstall {
    /// `warnings` 是主機服務說的沒有做成的附加項目,用英文;途中斷線過就沒有。
    Installed { service: InstalledHostService, warnings: Vec<String> },
    /// 本來就裝了;什麼都沒做,要換版本用 [`Connection::update_host_service`](crate::Connection::update_host_service)。
    AlreadyInstalled(InstalledHostService),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostRemoval {
    /// `warnings` 是主機服務說的沒能還原的項目,用英文;途中斷線過就沒有。
    Removed { warnings: Vec<String> },
    /// 本來就沒有裝;什麼都沒做。
    WasNotInstalled,
}

/// 安裝或移除沒有完成的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HostSetupError {
    pub reason: Error,
    /// 主機上的指令說的原因,已去掉控制字元,可能有好幾行;用英文。
    pub detail: Option<String>,
}

impl From<Error> for HostSetupError {
    fn from(reason: Error) -> Self {
        HostSetupError { reason, detail: None }
    }
}

impl std::fmt::Display for HostSetupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.reason.fmt(formatter)
    }
}

impl std::error::Error for HostSetupError {}

/// 在主機上執行的固定指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostTask {
    Version,
    Install(HostServiceRelease),
    Uninstall,
}

/// 執行完的樣子;輸出包括錯誤訊息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskOutput {
    pub code: i32,
    pub text: String,
}

pub(crate) async fn look(connector: &dyn Connector, destination: &SshDestination) -> Result<SshLook, Error> {
    match connector.reach_ssh(destination.clone()).await? {
        SshReach::Confirm(host_key) => Ok(SshLook::ConfirmHostKey(host_key)),
        SshReach::Ready(place) => {
            let service = presence(connector, &place).await?;
            Ok(SshLook::Found(SshHost { place, service }))
        }
    }
}

async fn presence(connector: &dyn Connector, place: &SshPlace) -> Result<HostServicePresence, Error> {
    Ok(glance(connector, place).await?.presence)
}

struct Glance {
    presence: HostServicePresence,
    /// 有安裝正在主機上進行,看到的還會變。
    is_installing: bool,
}

async fn glance(connector: &dyn Connector, place: &SshPlace) -> Result<Glance, Error> {
    let TaskOutput { code, text } = connector.run_on_host(place.clone(), HostTask::Version).await?;
    let mut lines = text.lines().map(str::trim);
    let is_installing = lines.clone().any(|line| line == INSTALLING);
    let presence = match code {
        NOT_FOUND => HostServicePresence::NotInstalled,
        0 => HostServicePresence::Installed(InstalledHostService {
            version: lines.find_map(|line| line.strip_prefix("purrdr-host-service ")).map(printable),
            is_running: connector.runs_on_host(place.clone()).await?,
        }),
        _ => return Err(Error::ConnectionFailed),
    };
    Ok(Glance { presence, is_installing })
}

#[derive(Deserialize)]
struct Report {
    ok: bool,
    #[serde(default)]
    warnings: Vec<String>,
    error: Option<Failure>,
}

#[derive(Deserialize)]
struct Failure {
    kind: String,
    message: String,
}

pub(crate) async fn install(
    connector: &dyn Connector,
    host: &SshHost,
    release: &HostServiceRelease,
    mut progress: impl FnMut(InstallStage),
) -> Result<HostInstall, HostSetupError> {
    if !host.can_be_set_up() {
        return Err(Error::HostUnsupported.into());
    }
    progress(InstallStage::Checking);
    let before = glance(connector, &host.place).await?;
    if !before.is_installing
        && let HostServicePresence::Installed(service) = before.presence
    {
        return Ok(HostInstall::AlreadyInstalled(service));
    }
    progress(InstallStage::Installing);
    let (warnings, otherwise) = match connector.run_on_host(host.place.clone(), HostTask::Install(release.clone())).await {
        Ok(output) => match answer_in::<Report>(&output.text) {
            Some(report) if report.ok => (report.warnings.iter().map(|warning| printable(warning)).collect(), None),
            Some(report) => return Err(why_not_installed(report.error, &output.text)),
            None => match why_not_installed(None, &output.text) {
                unclear if unclear.reason == Error::InstallFailed => (Vec::new(), Some(unclear)),
                clear => return Err(clear),
            },
        },
        Err(reason) if never_logged_in(reason) => return Err(reason.into()),
        Err(reason) => {
            progress(InstallStage::Reconnecting);
            (Vec::new(), Some(reason.into()))
        }
    };
    progress(InstallStage::Confirming);
    match settled(connector, &host.place).await {
        Some(HostServicePresence::Installed(service)) => Ok(HostInstall::Installed { service, warnings }),
        Some(HostServicePresence::NotInstalled) => Err(otherwise.unwrap_or_else(|| Error::OutcomeUnknown.into())),
        None => Err(Error::OutcomeUnknown.into()),
    }
}

pub(crate) async fn remove(connector: &dyn Connector, host: &SshHost) -> Result<HostRemoval, HostSetupError> {
    if !host.can_be_set_up() {
        return Err(Error::HostUnsupported.into());
    }
    if presence(connector, &host.place).await? == HostServicePresence::NotInstalled {
        return Ok(HostRemoval::WasNotInstalled);
    }
    let warnings = match connector.run_on_host(host.place.clone(), HostTask::Uninstall).await {
        Ok(TaskOutput { code: 0 | NOT_FOUND, text }) => text.lines().filter_map(|line| line.trim().strip_prefix("warning: ")).map(printable).collect(),
        Ok(output) => {
            return Err(HostSetupError {
                reason: Error::RemovalFailed,
                detail: detail(&output.text),
            });
        }
        Err(reason) if never_logged_in(reason) => return Err(reason.into()),
        Err(_) => Vec::new(),
    };
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    loop {
        match presence(connector, &host.place).await {
            Ok(HostServicePresence::NotInstalled) => return Ok(HostRemoval::Removed { warnings }),
            Err(reason) if needs_the_user(reason) => return Err(Error::OutcomeUnknown.into()),
            _ if Instant::now() >= deadline => return Err(Error::OutcomeUnknown.into()),
            _ => sleep(SETTLE_INTERVAL).await,
        }
    }
}

/// 等主機上的安裝結束,裝好的再等它起來。一直看不出來是空的。
async fn settled(connector: &dyn Connector, place: &SshPlace) -> Option<HostServicePresence> {
    let began = Instant::now();
    let mut starting_since = None;
    loop {
        match glance(connector, place).await {
            Ok(Glance {
                presence,
                is_installing: false,
            }) => {
                let is_starting = matches!(&presence, HostServicePresence::Installed(service) if !service.is_running);
                if !is_starting || starting_since.get_or_insert_with(Instant::now).elapsed() >= START_TIMEOUT {
                    return Some(presence);
                }
            }
            Err(reason) if needs_the_user(reason) => return None,
            _ if began.elapsed() >= SETTLE_TIMEOUT => return None,
            _ => {}
        }
        sleep(SETTLE_INTERVAL).await;
    }
}

/// 登入之前就停了,指令沒有執行。
fn never_logged_in(reason: Error) -> bool {
    matches!(
        reason,
        Error::SshNotInstalled
            | Error::SshPasswordRequired
            | Error::SshKeyRefused
            | Error::SshHostKeyUnknown
            | Error::SshHostKeyChanged
            | Error::TailscaleOffline
    ) || needs_the_user(reason)
}

/// 使用者沒有登入 Tailscale 或不被允許;再看幾次也一樣,還會一直要使用者登入。
fn needs_the_user(reason: Error) -> bool {
    matches!(
        reason,
        Error::TailscaleSignInRequired | Error::TailscaleSignInTimedOut | Error::TailscaleNotAllowed
    )
}

/// 安裝程式自己說的種類;還沒執行到它時只有腳本的訊息。
fn why_not_installed(failure: Option<Failure>, output: &str) -> HostSetupError {
    let says = |any: &[&str]| any.iter().any(|text| output.contains(text));
    let (reason, text) = match &failure {
        Some(failure) => match failure.kind.as_str() {
            "autostart_failed" => (Error::AutostartFailed, failure.message.as_str()),
            "host_environment" => (Error::HostUnsupported, failure.message.as_str()),
            _ => (Error::InstallFailed, failure.message.as_str()),
        },
        None if says(&["unsupported system", "unsupported architecture"]) => (Error::HostUnsupported, output),
        None if says(&["checksum mismatch", "no checksum for"]) => (Error::InstallNotVerified, output),
        None if says(&["download failed"]) => (Error::InstallNotDownloaded, output),
        None => (Error::InstallFailed, output),
    };
    HostSetupError { reason, detail: detail(text) }
}

/// 最後幾行;前面可能是登入 shell 印的。
fn detail(text: &str) -> Option<String> {
    let lines: Vec<String> = text.lines().map(printable).filter(|line| !line.is_empty() && line != INSTALLING).collect();
    let last = &lines[lines.len().saturating_sub(DETAIL_LINES)..];
    (!last.is_empty()).then(|| last.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_versions_that_can_be_released_are_accepted() {
        for version in ["0.30.0", "1.2.3-beta.4"] {
            assert_eq!(HostServiceRelease::version(version).unwrap().exact(), Some(version));
        }
        for version in [
            "",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "v1.2.3",
            "1.2.3-beta.",
            "1.2.3-rc.1",
            "1.2.3'; rm -rf ~; '",
            "1.2.3\n",
        ] {
            assert_eq!(HostServiceRelease::version(version), None, "{version:?}");
        }
        assert_eq!(HostServiceRelease::latest_stable().exact(), None);
    }
}
