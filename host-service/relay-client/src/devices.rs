//! 主機上已配對裝置,與清除其中一台。移除這台裝置自己是 [`Connection::revoke`](crate::Connection::revoke),不在這裡。

use purrdr_protocol::{ClientMessage, DevicesList, DevicesRevoke, ErrorCode, PairedDevice as Wire, ServerMessage};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::host::Host;

/// 主機在配對時隨機產生的編號,可以存起來:改名不會變,重新配對就是新的一筆。只用來指出是哪一台,不能用來連線。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DeviceId(String);

impl DeviceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for DeviceId {
    fn from(text: String) -> Self {
        DeviceId(text)
    }
}

/// 一台已配對裝置。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PairedDevice {
    pub id: DeviceId,
    /// 裝置自己取的名稱,一行,已去掉控制字元。
    pub name: String,
    /// 是這台裝置。
    pub is_this_device: bool,
    pub is_read_only: bool,
    /// 配對的時間,UTC 的 RFC 3339。
    pub paired_at: String,
    pub last_connected: LastConnected,
    /// 現在以哪些方式連著,沒有連著是空的;主機太舊不知道時是 `None`。
    pub connected_by: Option<Vec<DeviceTransport>>,
    /// 當初以哪種方式配對;主機不能確定時是 `None`。
    pub paired_by: Option<DeviceTransport>,
}

/// 上一次連上主機的時間。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastConnected {
    /// 那次連線開始的時間,UTC 的 RFC 3339。
    At(String),
    Never,
    /// 主機太舊,沒有記。
    Unknown,
}

/// 裝置連到主機的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeviceTransport {
    Https,
    Ssh,
    Relay,
    /// 較新的主機才有的方式。
    Unrecognized,
}

impl DeviceTransport {
    fn of(text: &str) -> Self {
        match text {
            "https" => DeviceTransport::Https,
            "ssh" => DeviceTransport::Ssh,
            "relay" => DeviceTransport::Relay,
            _ => DeviceTransport::Unrecognized,
        }
    }
}

impl PairedDevice {
    fn of(wire: Wire, tells_last_connected: bool) -> Self {
        PairedDevice {
            id: DeviceId(wire.device_id),
            name: printable(&wire.name),
            is_this_device: wire.current,
            is_read_only: wire.read_only,
            paired_at: wire.paired_at,
            last_connected: match wire.last_connected_at {
                Some(at) => LastConnected::At(at),
                None if tells_last_connected => LastConnected::Never,
                None => LastConnected::Unknown,
            },
            connected_by: wire
                .connected_transports
                .map(|transports| transports.iter().map(|transport| DeviceTransport::of(transport)).collect()),
            paired_by: wire.authorized_transport.as_deref().map(DeviceTransport::of),
        }
    }
}

pub(crate) async fn list(host: &Host) -> Result<Vec<PairedDevice>, Error> {
    let ask = |request_id| ClientMessage::DevicesList(DevicesList { request_id });
    let ServerMessage::DevicesListResult(result) = host.read(Capability::PairedDevices, Error::HostTooOld, ask).await? else {
        return Err(Error::ConnectionFailed);
    };
    let tells_last_connected = host.greeting.supports(Capability::DeviceDetails);
    Ok(result
        .devices
        .into_iter()
        .map(|device| PairedDevice::of(device, tells_last_connected))
        .collect())
}

pub(crate) async fn remove(host: &Host, device: &PairedDevice) -> Result<(), Error> {
    host.may_write()?;
    host.require(Capability::PairedDevices)?;
    if device.is_this_device {
        return Err(Error::ThisDevice);
    }
    remove_by_id(host, &device.id).await
}

/// 主機上已經沒有它也是成功。
pub(crate) async fn remove_by_id(host: &Host, device: &DeviceId) -> Result<(), Error> {
    host.may_write()?;
    host.require(Capability::PairedDevices)?;
    let ask = |request_id| {
        ClientMessage::DevicesRevoke(DevicesRevoke {
            request_id,
            device_id: device.0.clone(),
        })
    };
    match host.request(ask).await? {
        ServerMessage::DevicesRevokeResult(_) => Ok(()),
        ServerMessage::ErrorMessage(error) if error.code == ErrorCode::DeviceUnknown => Ok(()),
        ServerMessage::ErrorMessage(error) if error.code == ErrorCode::InvalidMessage => Err(Error::ThisDevice),
        ServerMessage::ErrorMessage(error) => Err(Error::of_change(&error, Error::reason)),
        _ => Err(Error::OutcomeUnknown),
    }
}
