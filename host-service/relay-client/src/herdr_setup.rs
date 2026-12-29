//! 由主機安裝與啟動 herdr。herdr 的版本從 [`Connection::ades`](crate::Connection::ades) 看。

use std::time::Duration;

use purrdr_protocol::{self as protocol, ClientMessage, HerdrReadiness, ServerMessage};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::host::Host;

/// 主機回答前會問一次 herdr,herdr 不回應時要等到期。
const SETUP_TIMEOUT: Duration = Duration::from_secs(40);

/// 主機安裝與啟動 herdr 的進度,以及 herdr 現在能不能用。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HerdrSetup {
    pub phase: HerdrSetupPhase,
    /// 讀取當下的;使用者自己在主機上啟動的也看得到。
    pub herdr: HerdrState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HerdrSetupPhase {
    /// 主機服務啟動之後還沒有做過。
    Idle,
    /// 正在下載並執行 herdr 官方的安裝程式。
    Installing,
    Starting,
    Done,
    Failed {
        reason: HerdrSetupFailure,
        /// 安裝程式或 herdr 的輸出,可能有好幾行,只適合放在詳細資訊;唯讀裝置沒有。
        detail: Option<String>,
    },
    /// 較新的主機才有的階段。
    Unrecognized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HerdrSetupFailure {
    /// 下載不到安裝程式或 herdr。
    Network,
    /// 下載不完整,或校驗不符。
    Verification,
    PermissionDenied,
    /// 官方的安裝程式不支援主機的系統,主機不能代為安裝。
    SystemUnsupported,
    /// 裝好了,但啟動不了。
    NotStarted,
    /// 安裝太久。
    TimedOut,
    /// 其他原因;主機上另一個安裝還在進行,或已經有跑不起來的 herdr 也是這個。
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HerdrState {
    Ready,
    NotInstalled,
    /// 有安裝,沒有在執行。
    NotRunning,
    /// 主機判斷不出來,或是較新版本才有的狀態;不代表沒有安裝。
    Unknown,
}

fn setup(phase: protocol::HerdrSetupPhase, state: HerdrReadiness, failure: Option<protocol::HerdrSetupFailure>, detail: Option<String>) -> HerdrSetup {
    HerdrSetup {
        phase: match phase {
            protocol::HerdrSetupPhase::Idle => HerdrSetupPhase::Idle,
            protocol::HerdrSetupPhase::Installing => HerdrSetupPhase::Installing,
            protocol::HerdrSetupPhase::Starting => HerdrSetupPhase::Starting,
            protocol::HerdrSetupPhase::Done => HerdrSetupPhase::Done,
            protocol::HerdrSetupPhase::Failed => HerdrSetupPhase::Failed {
                reason: match failure {
                    Some(protocol::HerdrSetupFailure::Network) => HerdrSetupFailure::Network,
                    Some(protocol::HerdrSetupFailure::Verification) => HerdrSetupFailure::Verification,
                    Some(protocol::HerdrSetupFailure::Permission) => HerdrSetupFailure::PermissionDenied,
                    Some(protocol::HerdrSetupFailure::UnsupportedSystem) => HerdrSetupFailure::SystemUnsupported,
                    Some(protocol::HerdrSetupFailure::StartFailed) => HerdrSetupFailure::NotStarted,
                    Some(protocol::HerdrSetupFailure::Timeout) => HerdrSetupFailure::TimedOut,
                    Some(protocol::HerdrSetupFailure::Other | protocol::HerdrSetupFailure::Unrecognized) | None => HerdrSetupFailure::Other,
                },
                detail: detail.map(|text| text.lines().map(printable).collect::<Vec<_>>().join("\n")),
            },
            protocol::HerdrSetupPhase::Unrecognized => HerdrSetupPhase::Unrecognized,
        },
        herdr: match state {
            HerdrReadiness::Ready => HerdrState::Ready,
            HerdrReadiness::NotInstalled => HerdrState::NotInstalled,
            HerdrReadiness::NotRunning => HerdrState::NotRunning,
            HerdrReadiness::Unknown | HerdrReadiness::Unrecognized => HerdrState::Unknown,
        },
    }
}

pub(crate) async fn status(host: &Host) -> Result<HerdrSetup, Error> {
    let ask = |request_id| ClientMessage::HerdrSetupStatus(protocol::HerdrSetupStatus { request_id });
    match host.read_within(SETUP_TIMEOUT, Capability::HerdrSetup, Error::HostTooOld, ask).await? {
        ServerMessage::HerdrSetupStatusResult(now) => Ok(setup(now.phase, now.herdr_state, now.failure, now.detail)),
        _ => Err(Error::ConnectionFailed),
    }
}

pub(crate) async fn start(host: &Host) -> Result<HerdrSetup, Error> {
    let ask = |request_id| ClientMessage::HerdrSetup(protocol::HerdrSetup { request_id });
    match host.change(Capability::HerdrSetup, SETUP_TIMEOUT, Error::HostTooOld, ask).await? {
        ServerMessage::HerdrSetupResult(now) => Ok(setup(now.phase, now.herdr_state, now.failure, now.detail)),
        _ => Err(Error::OutcomeUnknown),
    }
}
