//! 主機上每個工具(herdr 與其他來源)的狀態與版本。有哪些工具與順序都由主機說。

use purrdr_protocol::{Ade, AdeState, AdeStatus, ClientMessage, ServerMessage};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::host::Host;
use crate::other_sources::SourceId;

/// 主機支援的一個工具;沒有安裝的也列。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Tool {
    /// herdr 是 `herdr`;其他的和 [`ChatSource::id`](crate::ChatSource::id) 相同。
    pub id: SourceId,
    /// 顯示名稱。
    pub name: String,
    pub state: ToolState,
    /// 能用時是正在執行的版本,否則是已安裝的;主機不知道時是空的。
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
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

impl ToolState {
    fn of(state: AdeState) -> Self {
        match state {
            AdeState::Available => ToolState::Available,
            AdeState::NotRunning => ToolState::NotRunning,
            AdeState::ReconnectRequired => ToolState::ReconnectRequired,
            AdeState::UnsupportedVersion => ToolState::UnsupportedVersion,
            AdeState::NotPaired => ToolState::NotPaired,
            AdeState::NotInstalled => ToolState::NotInstalled,
            AdeState::Unknown | AdeState::Unrecognized => ToolState::Unknown,
        }
    }
}

pub(crate) async fn list(host: &Host) -> Result<Vec<Tool>, Error> {
    let status = |request_id| ClientMessage::AdeStatus(AdeStatus { request_id });
    match host.read(Capability::Tools, Error::HostTooOld, status).await {
        Ok(ServerMessage::AdeStatusResult(status)) => Ok(status.ades.into_iter().map(tool).collect()),
        Ok(_) | Err(Error::ConnectionFailed) if host.trouble.get().is_none() => Err(Error::HostBusy),
        Ok(_) => Err(Error::ConnectionFailed),
        Err(error) => Err(error),
    }
}

fn tool(ade: Ade) -> Tool {
    Tool {
        id: SourceId::from(ade.id),
        name: printable(&ade.name),
        state: ToolState::of(ade.state),
        version: ade.version.map(|version| printable(&version)).filter(|version| !version.is_empty()),
    }
}
