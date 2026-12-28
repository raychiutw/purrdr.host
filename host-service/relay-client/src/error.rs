use purrdr_protocol::{ErrorCode, ErrorMessage, HerdrReadiness};

/// 配對、連線或請求沒有完成的原因。`Display` 是給使用者看的說明與下一步,不含連結、金鑰或權杖;不能確定的原因就說不確定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// 不是配對連結、不完整,或沒有這裡能用的連線方式。
    InvalidLink,
    /// 主機說連結過期或用過了,或等核准的期限過了。
    LinkExpired,
    /// 中繼服務不接受連結裡的金鑰;通常是過期或用過,但中繼服務不說原因。
    LinkRefused,
    /// 主機端拒絕了這台裝置。
    Denied,
    /// 主機上現在沒有人能核准。
    NoApprover,
    /// 連上的主機不是連結指的那一台。
    HostMismatch,
    /// 主機服務太舊,還不支援雙方各自算驗證碼(ADR-0043)。
    HostUpdateRequired,
    /// 中繼服務說主機沒有連著它。
    HostOffline,
    /// 連不上中繼服務;可能是網路擋住,無法確定。
    RelayUnreachable,
    /// 連到中繼服務了,但它現在不能服務。
    RelayBusy,
    /// 同時經中繼連著這台主機的裝置已滿。
    DeviceLimit,
    /// 主機已經移除這台裝置。
    DeviceRevoked,
    /// 中繼服務不認得這台裝置的金鑰;通常是主機移除了它,但無法確定。
    AccessRefused,
    /// 不是 `ssh` 的目的地,或帶了不支援的選項。
    InvalidSshDestination,
    /// 這台電腦上找不到 `ssh`。
    SshNotInstalled,
    /// `ssh` 連不到主機或跳板機。
    SshUnreachable,
    /// `ssh` 沒有主機接受的金鑰,只剩輸入密碼這類互動的登入方式。
    SshPasswordRequired,
    /// 主機不接受 `ssh` 的金鑰,也沒有別的登入方式。
    SshKeyRefused,
    /// 沒有這台主機的金鑰紀錄;要重新加入並核對指紋。
    SshHostKeyUnknown,
    /// 主機的金鑰和之前的不同,或已經作廢;沒有登入。
    SshHostKeyChanged,
    /// 主機服務太舊,沒有這項功能。
    HostTooOld,
    /// 主機上沒有安裝主機服務。
    HostNotInstalled,
    /// 主機上的主機服務沒有在執行。
    HostNotRunning,
    /// 這不是可以用的 HTTPS 位址。
    InvalidAddress,
    /// 連不到這個 HTTPS 位址,或回應的不是主機服務。
    HostUnreachable,
    /// 系統不信任這個 HTTPS 位址的憑證;什麼都沒送出。
    CertificateUntrusted,
    /// HTTPS 位址的公鑰和記住的指紋不同:主機換了金鑰,或回應的是別台;什麼都沒送出。
    CertificateChanged,
    /// 主機不接受自己輸入的配對碼:打錯、過期、用過了,或主機上沒有人能核准。
    PairingCodeRefused,
    /// 主機公布的 HTTPS 位址裡沒有連線用的這一個,驗證碼會對不上。
    AddressNotPublished,
    /// 兩邊沒有共同支援的版本。
    VersionUnsupported,
    /// 主機上沒有安裝 herdr。
    HerdrMissing,
    /// 主機上的 herdr 沒有在執行。
    HerdrStopped,
    /// 主機問不到 herdr,原因不明。
    HerdrFailed,
    /// 主機上還沒有這個對話的內容,或主機讀不了它。
    ConversationUnavailable,
    /// 這台裝置配對成唯讀。
    ReadOnly,
    /// 主機上的聊天已經不是看到的那一個了;什麼都沒做。
    ChatChanged,
    /// Agent 正在等使用者回答;什麼都沒做。
    NeedsAnswer,
    /// 主機不接受這個回答:文字太長、不能換行,或跟題目對不上;請求還在等。
    InvalidAnswer,
    /// 這個終端機已經結束;要重新開啟。
    TerminalClosed,
    /// 主機忙,或暫時做不到。
    HostBusy,
    /// 會改變主機的請求送出了,但不知道主機做了沒有;不可直接重送。
    OutcomeUnknown,
    /// 其他原因,連線沒有完成。
    ConnectionFailed,
}

impl Error {
    /// 主機以錯誤回應時的原因。
    pub(crate) fn of_host(answer: &ErrorMessage) -> Self {
        match answer.code {
            ErrorCode::DeviceTokenInvalid | ErrorCode::DeviceTokenRevoked => Error::DeviceRevoked,
            ErrorCode::ProtocolVersionUnsupported => Error::VersionUnsupported,
            ErrorCode::InvalidMessage => Error::HostTooOld,
            ErrorCode::HerdrUnavailable => match answer.herdr_state {
                Some(HerdrReadiness::NotInstalled) => Error::HerdrMissing,
                Some(HerdrReadiness::NotRunning) => Error::HerdrStopped,
                _ => Error::HerdrFailed,
            },
            ErrorCode::ReadOnlyDevice => Error::ReadOnly,
            ErrorCode::PaneChanged => Error::ChatChanged,
            ErrorCode::RequestInterrupted => Error::OutcomeUnknown,
            ErrorCode::HerdrError if matches!(answer.herdr_code.as_deref(), Some("agent_blocked" | "agent_input_pending")) => Error::NeedsAnswer,
            ErrorCode::HerdrError | ErrorCode::HerdrCapabilityMissing => Error::HerdrFailed,
            ErrorCode::TranscriptNotAllowed
            | ErrorCode::TranscriptUnsupported
            | ErrorCode::TranscriptAbsent
            | ErrorCode::TranscriptUnreadable
            | ErrorCode::TranscriptAmbiguous
            | ErrorCode::TranscriptCompressed
            | ErrorCode::TranscriptTooLarge => Error::ConversationUnavailable,
            ErrorCode::InternalError => Error::HostBusy,
            _ => Error::ConnectionFailed,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Error::InvalidLink => {
                "This is not a complete Purrdr pairing link, or it has no way to connect that can be used here; run `purrdr pair` on the host and copy the whole link."
            },
            Error::LinkExpired => "The pairing link has expired or was already used; run `purrdr pair` on the host to get a new one.",
            Error::LinkRefused => {
                "The relay did not accept this pairing link. It has probably expired or was already used, but the relay does not say why; run `purrdr pair` on the host to get a new one."
            }
            Error::Denied => "The host denied this device; run `purrdr pair` on the host again if that was a mistake.",
            Error::NoApprover => "Nobody can approve this device right now; run `purrdr pair` on the host, keep it running, and use the new link.",
            Error::HostMismatch => {
                "The host that answered is not the one in the pairing link, so nothing secret was sent to it; run `purrdr pair` on your host and use the new link."
            }
            Error::HostUpdateRequired => {
                "The host service is too old for this client to pair with, so pairing stopped; run `purrdr update` on the host, then get a new link with `purrdr pair`."
            }
            Error::HostOffline => "The host is not connected to the relay; check that it is on, awake, online and running Purrdr, then try again.",
            Error::RelayUnreachable => {
                "Could not reach the relay. This network may be blocking it, but that is not certain; try another network, such as a phone hotspot."
            }
            Error::RelayBusy => "The relay was reached but cannot serve this right now; it may be too busy. Wait a few minutes and try again.",
            Error::DeviceLimit => {
                "Too many devices are connected to this host through the relay; close Purrdr on one of them, wait a moment and try again."
            }
            Error::DeviceRevoked => "The host has removed this device; run `purrdr pair` on the host to pair again.",
            Error::AccessRefused => {
                "The relay does not accept this device any more. The host has probably removed it, but that is not certain; run `purrdr devices` on the host to check."
            }
            Error::InvalidSshDestination => {
                "This is not an SSH destination; enter what you type after `ssh` in a terminal, such as `me@host` or `me@host -p 2222`, without other options."
            }
            Error::SshNotInstalled => "This computer has no `ssh` command; install OpenSSH, then try again.",
            Error::SshUnreachable => {
                "`ssh` could not reach the host; check the address, the network and any jump host, and that connecting with `ssh` in a terminal works."
            }
            Error::SshPasswordRequired => {
                "The host asked `ssh` for a password or another interactive login, which Purrdr does not use; set up an SSH key for this host so that `ssh` in a terminal connects without asking, then try again."
            }
            Error::SshKeyRefused => {
                "The host did not accept this computer's SSH keys; make sure the right key is loaded (`ssh-add`) and allowed on the host, then try again."
            }
            Error::SshHostKeyUnknown => "There is no record of this host's SSH key on this computer any more; add the host again and check its fingerprint.",
            Error::SshHostKeyChanged => {
                "The host's SSH key is not the one recorded before, so Purrdr did not log in. It may be a different computer; check with whoever runs the host before connecting again."
            }
            Error::HostTooOld => "Purrdr on the host is too old for this; run `purrdr update` on the host and try again.",
            Error::HostNotInstalled => "Purrdr is not installed on the host; install it there, then try again.",
            Error::HostNotRunning => "Purrdr on the host is not running; run `purrdr status` there to see why, then try again.",
            Error::InvalidAddress => "This is not a complete address; enter a name or an IP address, with the port if it has one, like `192.168.1.20:47821`.",
            Error::HostUnreachable => {
                "Nothing at this address answered as a Purrdr host; check the address and the port, that the host is on, and that this computer can reach its network."
            }
            Error::CertificateUntrusted => {
                "This computer does not trust the certificate at this address, so nothing was sent to it; copy a new link from `purrdr pair` on the host, or check the certificate there."
            }
            Error::CertificateChanged => {
                "The key at this address is not the one this device knows, so nothing was sent to it. The host may have a new key; run `purrdr pair` on the host to pair again."
            }
            Error::PairingCodeRefused => {
                "The host did not accept this pairing code. It may be mistyped, expired or already used; run `purrdr pair` on the host, keep it running, and use the code it shows."
            }
            Error::AddressNotPublished => {
                "This address reaches the host, but the host does not list it; use an address that `purrdr https status` shows on the host, with a new pairing code."
            }
            Error::VersionUnsupported => {
                "Purrdr on the host and this tool have no version in common; update both, starting with `purrdr update` on the host."
            }
            Error::HerdrMissing => "herdr is not installed on the host; install it there, then try again.",
            Error::HerdrStopped => "herdr is not running on the host; start it there and try again.",
            Error::HerdrFailed => "Purrdr on the host could not get an answer from herdr; check on the host that herdr is running, then try again.",
            Error::ConversationUnavailable => "There is nothing to show for this chat yet, or the host cannot read its conversation.",
            Error::ReadOnly => "This device was paired as read-only; pair it again without `--read-only` to make changes.",
            Error::ChatChanged => "The chat on the host is not the one that was shown any more, so nothing was done; look at it again first.",
            Error::NeedsAnswer => "The agent is waiting for an answer, so nothing was sent; answer it first.",
            Error::InvalidAnswer => "The host did not accept this answer; shorten the text, keep it on one line, and answer every question.",
            Error::TerminalClosed => "This terminal has ended; open it again to keep using it.",
            Error::HostBusy => "The host is busy or cannot do this right now; wait a minute and try again.",
            Error::OutcomeUnknown => {
                "The connection was lost before the host confirmed the change, so it may or may not have happened; check on the host before trying again."
            }
            Error::ConnectionFailed => {
                "Could not complete the connection to the host, and the cause is not known; check that the host is online and try again."
            }
        })
    }
}

impl std::error::Error for Error {}
