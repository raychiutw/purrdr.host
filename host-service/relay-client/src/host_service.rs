//! 主機服務自己的版本、更新、更新頻道與自動更新。herdr 的安裝與啟動在 [`crate::herdr_setup`]。

use std::time::Duration;

use purrdr_protocol::{
    self as protocol, ClientMessage, HostServiceChannel, HostServiceSetAutoUpdate, HostServiceSetChannel, HostServiceUpdateFailure, HostServiceUpdateOutcome,
    HostServiceUpdateRecordOutcome, ServerMessage,
};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::host::{Host, REQUEST_TIMEOUT};

/// 主機可能要去查最新的版本,它自己的上限是兩分鐘。
const RELEASE_TIMEOUT: Duration = Duration::from_secs(130);

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HostServiceStatus {
    /// 正在執行、回答這裡的版本。
    pub running: String,
    /// 主機上安裝好的版本;更新到一半、還沒重新啟動時比 `running` 新。
    pub installed: String,
    /// 更新頻道裡最新的版本;主機查不到時是空的,原因在 `latest_error`。
    pub latest: Option<String>,
    /// 查不到最新版本的原因,主機給的原文,只適合放在詳細資訊。
    pub latest_error: Option<String>,
    pub has_update: bool,
    /// 會在背景自動更新。
    pub auto_update: bool,
    /// 不認得的頻道是空的。
    pub channel: Option<UpdateChannel>,
    pub last_update: Option<LastUpdate>,
    /// 更新後起不來、已經換回舊版的版本;自動更新不再試它,要求更新時仍會再試。
    pub rolled_back: Option<String>,
    /// 主機上有 Agent 正在工作;更新不等它們。有幾個要看聊天列表。主機太舊沒有說時是空的。
    pub agents_working: Option<bool>,
    /// 更新還在進行,主機上手動執行的不算。主機太舊沒有說時是空的。
    pub is_updating: Option<bool>,
}

/// 上一次檢查或更新。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LastUpdate {
    /// UTC 的 RFC 3339。
    pub at: String,
    /// 主機給的一句話,失敗時有原因;原樣顯示,不要解讀。
    pub result: String,
    /// 這一筆結果的識別碼,重讀與重新連線都相同,每一筆都不同(更新開始與它的結果是兩筆);用來不重複通知。主機太舊沒有說時是空的。
    pub id: Option<String>,
    /// 主機太舊沒有說,或說的不認得時是空的。
    pub outcome: Option<UpdateOutcome>,
    /// 想更新到的版本;還沒查到或沒有要更新時是空的。
    pub to: Option<String>,
}

/// 上一次檢查或更新的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UpdateOutcome {
    /// 更新程序已經啟動,還沒有結果。
    Started,
    Updated,
    UpToDate,
    /// 有 Agent 在工作,延後到下次檢查。
    Deferred,
    /// 這個版本先前起不來,不再自動試。
    Skipped,
    /// 不認得的原因是空的。
    Failed(Option<UpdateFailure>),
}

/// 更新在哪一步失敗。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UpdateFailure {
    /// 查不到新版。
    Check,
    /// GitHub 限制查詢次數,過一陣子再試。
    RateLimited,
    Download,
    /// 下載的檔案不對,沒有安裝。
    Verify,
    Install,
    /// 新版起不來;換回了舊版時 [`HostServiceStatus::rolled_back`] 有它的版本。
    Start,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpdateChannel {
    /// 只收正式版。
    Stable,
    /// 也收 beta 版。
    Beta,
}

/// 要求更新的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostServiceUpdate {
    /// 沒有更新的版本;什麼都沒做。
    UpToDate,
    /// 開始了。主機服務會重新啟動,連線會中斷再自己接回;以 [`StartedUpdate::progress`] 看結果,不要再要求一次。
    Started(StartedUpdate),
}

/// 一次已經開始的更新。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StartedUpdate {
    running: String,
    /// 開始時安裝好的版本。
    pub from: String,
    /// 要更新到的版本。
    pub to: String,
    /// 開始時主機上有 Agent 正在工作;主機太舊沒有說時是空的。
    pub agents_working: Option<bool>,
}

/// 更新到哪裡了。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateProgress {
    /// 主機已經在執行別的版本;是哪一個看 [`HostServiceStatus::running`]。
    Updated,
    Underway,
    /// 結束了,仍是原來的版本。原因在 [`HostServiceStatus::last_update`]。
    Failed,
    /// 還是原來的版本,而主機太舊,說不出還在進行還是失敗了。
    NotConfirmed,
}

impl StartedUpdate {
    /// 以開始之後讀到的狀態判斷;主機服務重新啟動時會讀不到,重新連上後再讀。
    pub fn progress(&self, now: &HostServiceStatus) -> UpdateProgress {
        match now.is_updating {
            _ if now.running != self.running => UpdateProgress::Updated,
            Some(true) => UpdateProgress::Underway,
            Some(false) => UpdateProgress::Failed,
            None => UpdateProgress::NotConfirmed,
        }
    }
}

pub(crate) async fn status(host: &Host) -> Result<HostServiceStatus, Error> {
    let ask = |request_id| ClientMessage::HostServiceStatus(protocol::HostServiceStatus { request_id });
    let read = host.read_within(RELEASE_TIMEOUT, Capability::HostServiceUpdates, Error::HostTooOld, ask);
    let ServerMessage::HostServiceStatusResult(status) = read.await? else {
        return Err(Error::ConnectionFailed);
    };
    Ok(HostServiceStatus {
        running: host.greeting.host_service_version(),
        installed: status.installed_version,
        latest: status.latest_version,
        latest_error: status.latest_error.map(|reason| printable(&reason)),
        has_update: status.update_available,
        auto_update: status.auto_update,
        channel: match status.channel {
            Some(HostServiceChannel::Stable) | None => Some(UpdateChannel::Stable),
            Some(HostServiceChannel::Beta) => Some(UpdateChannel::Beta),
            Some(HostServiceChannel::Unrecognized) => None,
        },
        last_update: status.last_update.map(|last| LastUpdate {
            at: last.checked_at,
            result: printable(&last.result),
            id: last.id,
            outcome: last.outcome.and_then(|outcome| recorded(outcome, last.failure)),
            to: last.to_version,
        }),
        rolled_back: status.rolled_back,
        agents_working: status.agents_working,
        is_updating: status.updating,
    })
}

fn recorded(outcome: HostServiceUpdateRecordOutcome, failure: Option<HostServiceUpdateFailure>) -> Option<UpdateOutcome> {
    Some(match outcome {
        HostServiceUpdateRecordOutcome::Started => UpdateOutcome::Started,
        HostServiceUpdateRecordOutcome::Updated => UpdateOutcome::Updated,
        HostServiceUpdateRecordOutcome::UpToDate => UpdateOutcome::UpToDate,
        HostServiceUpdateRecordOutcome::Deferred => UpdateOutcome::Deferred,
        HostServiceUpdateRecordOutcome::Skipped => UpdateOutcome::Skipped,
        HostServiceUpdateRecordOutcome::Failed => UpdateOutcome::Failed(failure.and_then(failed_step)),
        HostServiceUpdateRecordOutcome::Unrecognized => return None,
    })
}

fn failed_step(failure: HostServiceUpdateFailure) -> Option<UpdateFailure> {
    Some(match failure {
        HostServiceUpdateFailure::CheckFailed => UpdateFailure::Check,
        HostServiceUpdateFailure::RateLimited => UpdateFailure::RateLimited,
        HostServiceUpdateFailure::DownloadFailed => UpdateFailure::Download,
        HostServiceUpdateFailure::VerifyFailed => UpdateFailure::Verify,
        HostServiceUpdateFailure::InstallFailed => UpdateFailure::Install,
        HostServiceUpdateFailure::StartFailed => UpdateFailure::Start,
        HostServiceUpdateFailure::Unrecognized => return None,
    })
}

pub(crate) async fn update(host: &Host) -> Result<HostServiceUpdate, Error> {
    let ask = |request_id| ClientMessage::HostServiceUpdate(protocol::HostServiceUpdate { request_id });
    let ServerMessage::HostServiceUpdateResult(update) = host.change(Capability::HostServiceUpdates, RELEASE_TIMEOUT, Error::HostTooOld, ask).await? else {
        return Err(Error::OutcomeUnknown);
    };
    match update.outcome {
        HostServiceUpdateOutcome::UpToDate => Ok(HostServiceUpdate::UpToDate),
        HostServiceUpdateOutcome::Started => Ok(HostServiceUpdate::Started(StartedUpdate {
            running: host.greeting.host_service_version(),
            from: update.from_version,
            to: update.to_version,
            agents_working: update.agents_working,
        })),
        HostServiceUpdateOutcome::Unrecognized => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn set_auto_update(host: &Host, enabled: bool) -> Result<(), Error> {
    let ask = |request_id| ClientMessage::HostServiceSetAutoUpdate(HostServiceSetAutoUpdate { request_id, enabled });
    match host.change(Capability::HostServiceUpdates, REQUEST_TIMEOUT, Error::HostTooOld, ask).await? {
        ServerMessage::HostServiceSetAutoUpdateResult(_) => Ok(()),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn set_channel(host: &Host, channel: UpdateChannel) -> Result<(), Error> {
    let channel = match channel {
        UpdateChannel::Stable => HostServiceChannel::Stable,
        UpdateChannel::Beta => HostServiceChannel::Beta,
    };
    let ask = |request_id| ClientMessage::HostServiceSetChannel(HostServiceSetChannel { request_id, channel });
    match host.change(Capability::UpdateChannels, REQUEST_TIMEOUT, Error::HostTooOld, ask).await? {
        ServerMessage::HostServiceSetChannelResult(_) => Ok(()),
        _ => Err(Error::OutcomeUnknown),
    }
}
