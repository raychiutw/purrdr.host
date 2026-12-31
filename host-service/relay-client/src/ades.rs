//! 主機上每個 ADE(herdr 與 Orca 等執行 Agent 的工具)的狀態、版本與能新增什麼。有哪些與順序都由主機說。

use std::sync::atomic::Ordering;

use purrdr_protocol::{self as protocol, AdeCannotCreate, AdeCannotCreateReason, AdeCreatableKind, AdeStatus, ClientMessage, ServerMessage};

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
    /// 要使用者在主機上配對時的指令;不需要配對、主機不知道或主機太舊時是空的,不要自己組。
    pub pairing_commands: Option<PairingCommands>,
}

/// 配對一個 ADE 的兩個步驟,原樣顯示給使用者在主機的終端機執行。不含配對連結、密碼或金鑰。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PairingCommands {
    /// 產生配對連結;那個連結等同密碼。
    pub create_link: String,
    /// 把連結交給主機服務;執行後才貼上連結。
    pub connect: String,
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

/// 一個 ADE 現在能新增什麼,以及還不能用時怎麼讓它可以用。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AdeCreation {
    pub ade: Ade,
    /// 照主機建議的順序,只有這個版本認得的;不能用的 ADE 是空的,原因是 [`Ade::state`]。
    pub creates: Vec<CreatableKind>,
    /// 這個 ADE 有,但現在不能新增的。
    pub cannot_create: Vec<CannotCreate>,
    pub setup: AdeSetup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CreatableKind {
    /// 在資料夾或 Workspace 開新的聊天。
    Chat,
    /// 在專案開新的 Agent 對話,也可以加入專案。
    Project,
    /// 固定的助手。
    Bot,
    /// 多個 Bot 的群組。
    BotGroup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct CannotCreate {
    pub kind: CreatableKind,
    pub reason: CannotCreateReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CannotCreateReason {
    /// 使用者在那個 ADE 關閉了這項功能。
    TurnedOff,
    /// 那個 ADE 的版本太舊。
    Outdated,
    /// 主機這次問不到,或是較新版本才有的原因。
    Unknown,
}

/// 怎麼讓一個 ADE 可以用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AdeSetup {
    /// 已經可以用。
    NotNeeded,
    /// 由主機服務安裝並啟動:[`Connection::set_up_herdr`](crate::Connection::set_up_herdr)。
    ByPurrdr,
    /// 使用者自己在主機上安裝、啟動或配對。
    Manual,
    /// 主機沒說,或是較新版本才有的方式。
    Unknown,
}

impl CreatableKind {
    fn of(kind: AdeCreatableKind) -> Option<Self> {
        match kind {
            AdeCreatableKind::Chat => Some(CreatableKind::Chat),
            AdeCreatableKind::Project => Some(CreatableKind::Project),
            AdeCreatableKind::Bot => Some(CreatableKind::Bot),
            AdeCreatableKind::BotGroup => Some(CreatableKind::BotGroup),
            AdeCreatableKind::Unrecognized => None,
        }
    }
}

impl CannotCreate {
    fn of(refused: AdeCannotCreate) -> Option<Self> {
        let reason = match refused.reason {
            AdeCannotCreateReason::TurnedOff => CannotCreateReason::TurnedOff,
            AdeCannotCreateReason::Outdated => CannotCreateReason::Outdated,
            AdeCannotCreateReason::Unknown | AdeCannotCreateReason::Unrecognized => CannotCreateReason::Unknown,
        };
        CreatableKind::of(refused.kind).map(|kind| CannotCreate { kind, reason })
    }
}

impl AdeSetup {
    fn of(setup: Option<protocol::AdeSetup>) -> Self {
        match setup {
            Some(protocol::AdeSetup::NotNeeded) => AdeSetup::NotNeeded,
            Some(protocol::AdeSetup::ByPurrdr) => AdeSetup::ByPurrdr,
            Some(protocol::AdeSetup::Manual) => AdeSetup::Manual,
            Some(protocol::AdeSetup::Unrecognized) | None => AdeSetup::Unknown,
        }
    }
}

pub(crate) async fn list(host: &Host) -> Result<Vec<Ade>, Error> {
    Ok(status(host, Capability::Ades).await?.into_iter().map(of).collect())
}

pub(crate) async fn creations(host: &Host) -> Result<Vec<AdeCreation>, Error> {
    Ok(status(host, Capability::Creations).await?.into_iter().map(creation_of).collect())
}

async fn status(host: &Host, capability: Capability) -> Result<Vec<protocol::Ade>, Error> {
    let status = |request_id| ClientMessage::AdeStatus(AdeStatus { request_id });
    let heard = || host.heard.load(Ordering::Relaxed);
    let before = heard();
    let listed = host.read(capability, Error::HostTooOld, status).await;
    let connected = host.trouble.get().is_none();
    match listed {
        Ok(ServerMessage::AdeStatusResult(status)) => Ok(status.ades),
        Ok(_) => Err(Error::HostBusy),
        Err(Error::ConnectionFailed) if connected && heard() != before => Err(Error::HostBusy),
        Err(Error::HostBusy) if !connected => Err(Error::ConnectionFailed),
        Err(error) => Err(error),
    }
}

fn creation_of(mut ade: protocol::Ade) -> AdeCreation {
    let creates = ade.creates.take().unwrap_or_default();
    let cannot_create = ade.cannot_create.take().unwrap_or_default();
    AdeCreation {
        creates: creates.into_iter().filter_map(CreatableKind::of).collect(),
        cannot_create: cannot_create.into_iter().filter_map(CannotCreate::of).collect(),
        setup: AdeSetup::of(ade.setup),
        ade: of(ade),
    }
}

fn of(ade: protocol::Ade) -> Ade {
    Ade {
        id: SourceId::from(ade.id),
        name: printable(&ade.name),
        state: AdeState::of(ade.state),
        version: ade.version.map(|version| printable(&version)).filter(|version| !version.is_empty()),
        pairing_commands: ade.pairing_commands.map(|commands| PairingCommands {
            create_link: commands.create_link,
            connect: commands.connect,
        }),
    }
}
