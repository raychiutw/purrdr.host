//! 已加入的裝置換一份經中繼連線的憑證。

use purrdr_protocol::{ClientMessage, RelayAccess as Ask, RelayAccessResult, ServerMessage};
use purrdr_relay_wire::pairing_wire::is_relay_url;

use crate::capability::Capability;
use crate::credentials::{Access, Credentials, RelayAccess};
use crate::error::Error;
use crate::handshake::key_from_hex;
use crate::host::{Host, REQUEST_TIMEOUT};

/// 主機一回答,這台裝置原本的 app 金鑰就失效了,所以問之前先確定有主機的指紋。
pub(crate) async fn issue(host: &Host, device_token: &str) -> Result<Credentials, Error> {
    host.may_write()?;
    if !host.greeting.supports(Capability::RelayCredentials) {
        host.require(Capability::RelayUsage)?;
        return Err(Error::RelayNotConfigured);
    }
    let host_fingerprint = host.greeting.host_fingerprint().ok_or(Error::ConnectionFailed)?;
    let ask = |request_id| ClientMessage::RelayAccess(Ask { request_id });
    let issued = match host.change(Capability::RelayCredentials, REQUEST_TIMEOUT, Error::HostBusy, ask).await? {
        ServerMessage::RelayAccessResult(issued) if issued.paired => issued,
        ServerMessage::RelayAccessResult(_) => return Err(Error::RelayNotConfigured),
        _ => return Err(Error::OutcomeUnknown),
    };
    let access = access(issued, host_fingerprint).ok_or(Error::OutcomeUnknown)?;
    Ok(Credentials {
        access: Access::Relay(access),
        device_token: device_token.to_owned(),
    })
}

fn access(issued: RelayAccessResult, host_fingerprint: String) -> Option<RelayAccess> {
    let access = RelayAccess {
        relay_url: issued.relay_url.filter(|address| is_relay_url(address))?,
        room: issued.room_id.filter(|room| key_from_hex(room).is_some())?,
        app_key: issued.app_key.filter(|key| key_from_hex(key).is_some())?,
        host_fingerprint,
    };
    Some(access)
}
