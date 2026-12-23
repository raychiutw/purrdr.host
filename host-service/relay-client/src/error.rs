/// 配對或連線沒有完成的原因。`Display` 是給使用者看的一句話,不含連結、金鑰或權杖。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// 不是配對連結、不完整,或主機沒有開中繼。
    InvalidLink,
    /// 連結過期或已經用過,或等核准的期限過了。
    LinkExpired,
    /// 主機端拒絕了這台裝置。
    Denied,
    /// 連上的主機不是連結指的那一台。
    HostMismatch,
    /// 主機已經移除這台裝置。
    DeviceRevoked,
    /// 中繼服務不認得這台裝置的金鑰;通常是主機移除了它,但無法確定。
    AccessRefused,
    /// 主機服務太舊,沒有這項功能。
    HostTooOld,
    /// 其他原因,連線沒有完成。
    ConnectionFailed,
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Error::InvalidLink => "This is not a complete Purrdr relay pairing link; run `purrdr pair` on the host and copy the whole link.",
            Error::LinkExpired => "The pairing link has expired or was already used; run `purrdr pair` on the host to get a new one.",
            Error::Denied => "The host denied this device.",
            Error::HostMismatch => "The host that answered is not the one in the pairing link, so nothing secret was sent to it.",
            Error::DeviceRevoked => "The host has removed this device; run `purrdr pair` on the host to pair again.",
            Error::AccessRefused => "The relay does not accept this device any more. The host has probably removed it, but this tool cannot tell for sure; run `purrdr devices` on the host to check.",
            Error::HostTooOld => "Purrdr on the host is too old for this; run `purrdr update` on the host and try again.",
            Error::ConnectionFailed => "Could not complete the connection to the host through the relay; check that the host is online and try again.",
        })
    }
}

impl std::error::Error for Error {}
