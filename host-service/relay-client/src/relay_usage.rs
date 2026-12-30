//! 主機使用中繼的狀態與今天的用量。

use purrdr_protocol::{ClientMessage, RelayStatus, RelayStatusResult, ServerMessage};

use crate::capability::Capability;
use crate::error::Error;
use crate::host::Host;

/// Cloudflare 免費方案一天能進入一個帳號的中繼服務的訊息數:100,000 個 request,20 則訊息算一個。UTC 午夜重新計算。
pub const RELAY_DAILY_MESSAGES: u64 = 100_000 * 20;

/// 主機自己使用中繼的情形,不論這條連線是不是經過中繼。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HostRelay {
    pub state: HostRelayState,
    /// 中繼服務最近一次拒絕主機是因為今天的額度用完了。
    pub is_out_of_quota: bool,
    /// 現在經中繼連到這台主機的裝置數。
    pub connected_devices: u64,
    /// 主機沒有啟用中繼時是空的。
    pub usage: Option<RelayUsage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostRelayState {
    /// 沒有設定中繼。
    NotConfigured,
    /// 主機服務沒有啟用中繼。
    Disabled,
    Connecting,
    Connected,
    /// 連不上,過一陣子會再試。
    Unavailable,
}

/// 一台主機今天經中繼的訊息數。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RelayUsage {
    /// 算的是哪一天,UTC 的 `YYYY-MM-DD`;過了那一天就要重新讀。
    pub date: String,
    /// 裝置送給主機的。
    pub received: u64,
    /// 主機送出的。
    pub sent: u64,
}

impl RelayUsage {
    /// 算進額度的訊息數,兩個方向都進到中繼服務。額度是整個 Cloudflare 帳號共用的:用同一個中繼服務的主機要加起來,再和 [`RELAY_DAILY_MESSAGES`] 比。
    pub fn messages(&self) -> u64 {
        self.received.saturating_add(self.sent)
    }
}

pub(crate) async fn read(host: &Host) -> Result<HostRelay, Error> {
    let ask = |request_id| ClientMessage::RelayStatus(RelayStatus { request_id });
    match host.read(Capability::RelayUsage, Error::HostTooOld, ask).await? {
        ServerMessage::RelayStatusResult(status) => Ok(host_relay(status)),
        _ => Err(Error::ConnectionFailed),
    }
}

fn host_relay(status: RelayStatusResult) -> HostRelay {
    let count = |count: i64| u64::try_from(count).unwrap_or(0);
    HostRelay {
        state: match status.state.as_str() {
            "not_configured" => HostRelayState::NotConfigured,
            "disabled" => HostRelayState::Disabled,
            "connecting" => HostRelayState::Connecting,
            "connected" => HostRelayState::Connected,
            _ => HostRelayState::Unavailable,
        },
        is_out_of_quota: status.state != "connected" && status.last_error.as_deref() == Some("relay_quota_exhausted"),
        connected_devices: count(status.apps),
        usage: status
            .usage_date
            .zip(status.messages_received_today.zip(status.messages_sent_today))
            .map(|(date, (received, sent))| RelayUsage {
                date,
                received: count(received),
                sent: count(sent),
            }),
    }
}
