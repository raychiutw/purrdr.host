//! 主機上每個 ADE(herdr 與 Orca 等執行 Agent 的工具)的狀態與版本。有哪些與順序都由主機說。

use std::sync::atomic::Ordering;

use purrdr_protocol::{self as protocol, AdeStatus, ClientMessage, ServerMessage};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::host::Host;
use crate::other_sources::SourceId;

/// 主機支援的一個 ADE;沒有安裝的也列。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Ade {
    /// herdr 是 `herdr`;其他的和 [`ChatSource::id`](crate::ChatSource::id) 相同。
    pub id: SourceId,
    /// 顯示名稱。
    pub name: String,
    pub state: AdeState,
    /// 能用時是正在執行的版本,否則是已安裝的;主機不知道時是空的。
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AdeState {
    Available,
    /// 有安裝,沒有啟動。
    NotRunning,
    /// 配對失效了,要在主機上重新連接。
    ReconnectRequired,
    /// 版本不支援。
    UnsupportedVersion,
    /// 有安裝,還沒配對。
    NotPaired,
    /// 確定沒有安裝。
    NotInstalled,
    /// 主機判斷不出來,或是較新版本才有的狀態;不代表沒有安裝。
    Unknown,
}

impl AdeState {
    fn of(state: protocol::AdeState) -> Self {
        match state {
            protocol::AdeState::Available => AdeState::Available,
            protocol::AdeState::NotRunning => AdeState::NotRunning,
            protocol::AdeState::ReconnectRequired => AdeState::ReconnectRequired,
            protocol::AdeState::UnsupportedVersion => AdeState::UnsupportedVersion,
            protocol::AdeState::NotPaired => AdeState::NotPaired,
            protocol::AdeState::NotInstalled => AdeState::NotInstalled,
            protocol::AdeState::Unknown | protocol::AdeState::Unrecognized => AdeState::Unknown,
        }
    }
}

pub(crate) async fn list(host: &Host) -> Result<Vec<Ade>, Error> {
    let status = |request_id| ClientMessage::AdeStatus(AdeStatus { request_id });
    let heard = || host.heard.load(Ordering::Relaxed);
    let before = heard();
    let listed = host.read(Capability::Ades, Error::HostTooOld, status).await;
    let connected = host.trouble.get().is_none();
    match listed {
        Ok(ServerMessage::AdeStatusResult(status)) => Ok(status.ades.into_iter().map(of).collect()),
        Ok(_) => Err(Error::HostBusy),
        Err(Error::ConnectionFailed) if connected && heard() != before => Err(Error::HostBusy),
        Err(Error::HostBusy) if !connected => Err(Error::ConnectionFailed),
        Err(error) => Err(error),
    }
}

fn of(ade: protocol::Ade) -> Ade {
    Ade {
        id: SourceId::from(ade.id),
        name: printable(&ade.name),
        state: AdeState::of(ade.state),
        version: ade.version.map(|version| printable(&version)).filter(|version| !version.is_empty()),
    }
}
