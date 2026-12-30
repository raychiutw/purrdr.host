//! 查 herdr 有沒有新版,並由主機更新。

use std::time::Duration;

use purrdr_protocol::{self as protocol, ClientMessage, HerdrUpdateMethod, ServerMessage};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::host::Host;

/// 主機查版本清單與問 herdr 都有自己的期限。
const TIMEOUT: Duration = Duration::from_secs(40);

/// herdr 的版本,以及怎麼更新。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HerdrVersions {
    /// 執行檔的版本;讀不到時是空的。
    pub installed: Option<String>,
    /// 正在執行的 herdr 的版本。比 `installed` 舊時,重新啟動 herdr 才會全部換成新版;重新啟動會結束裡面的 Agent 與終端機。
    pub running: Option<String>,
    pub newest: NewestHerdr,
    pub way: HerdrUpdateWay,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum NewestHerdr {
    UpToDate,
    /// 有這個新版本。
    Newer(String),
    /// 主機查不到最新版本,或不知道裝的是不是比較舊;不代表已是最新。
    Unknown,
}

/// 怎麼更新 herdr。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HerdrUpdateWay {
    /// 以 [`Connection::update_herdr`](crate::Connection::update_herdr) 由主機更新,不會結束正在執行的 Agent 與終端機。
    ByHost,
    /// 主機不能代為更新;使用者自己在主機的終端機執行 `command`。
    ByCommand {
        /// 唯讀裝置拿到的,家目錄寫成 `~`。
        command: String,
        reason: HerdrByCommand,
    },
    NotInstalled,
    /// 主機判斷不出來,或是較新版本才有的方式。
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HerdrByCommand {
    Homebrew,
    Mise,
    /// 指令適用 `nix profile` 安裝的;在 flake 裡設定的要改 flake 的輸入。
    Nix,
    /// 主機服務寫不進安裝位置,指令會以管理員身分更新。
    NeedsPermission,
    /// 新版接不上正在執行的 herdr,要結束它、重新啟動才能用,裡面的 Agent 與終端機會一起結束;執行指令之前要先告訴使用者。
    /// 指令不一定會替使用者結束它:只換掉執行檔的話,重新啟動 herdr 之前主機上的終端機都打不開。
    SessionsMustStop,
}

/// 主機更新 herdr 的進度。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HerdrUpdateProgress {
    /// 主機服務啟動之後還沒有做過;主機服務重新啟動過的話,有沒有更新成功看 [`HerdrVersions::installed`]。
    Idle,
    Updating,
    /// `from` 與 `to` 相同時原本就是最新的。正在執行的 herdr 還是舊的。
    Done {
        from: Option<String>,
        to: Option<String>,
    },
    /// 原本的 herdr 還在。
    Failed {
        reason: HerdrUpdateFailure,
        /// herdr 的輸出,可能有好幾行,只適合放在詳細資訊;唯讀裝置沒有。
        detail: Option<String>,
        /// 使用者自己在主機的終端機更新的指令;沒有這種指令時是空的,唯讀裝置沒有。
        command: Option<String>,
    },
    /// 較新的主機才有的階段。
    Unrecognized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HerdrUpdateFailure {
    /// 查不到或下載不到新版本。
    Network,
    /// 下載不完整,或校驗不符。
    Verification,
    /// 主機寫不進 herdr 的安裝位置。
    PermissionDenied,
    /// 由套件管理工具安裝。
    PackageManager,
    /// 新版接不上正在執行的 herdr,要結束它、重新啟動才能用;沒有更新,什麼都沒有結束。
    SessionsMustStop,
    NotInstalled,
    TimedOut,
    /// 其他原因;主機上正在安裝、啟動或更新 herdr 也是這個。
    Other,
}

fn versions(check: protocol::HerdrUpdateCheckResult) -> HerdrVersions {
    let line = |text: String| printable(&text);
    let by_command = |reason, command: Option<String>| match command {
        Some(command) => HerdrUpdateWay::ByCommand {
            command: printable(&command),
            reason,
        },
        None => HerdrUpdateWay::Unknown,
    };
    HerdrVersions {
        installed: check.installed_version.map(line),
        running: check.running_version.map(line),
        newest: match (check.update_available, check.latest_version) {
            (Some(true), Some(latest)) => NewestHerdr::Newer(line(latest)),
            (Some(false), _) => NewestHerdr::UpToDate,
            _ => NewestHerdr::Unknown,
        },
        way: match check.method {
            HerdrUpdateMethod::ByPurrdr => HerdrUpdateWay::ByHost,
            HerdrUpdateMethod::Homebrew => by_command(HerdrByCommand::Homebrew, check.command),
            HerdrUpdateMethod::Mise => by_command(HerdrByCommand::Mise, check.command),
            HerdrUpdateMethod::Nix => by_command(HerdrByCommand::Nix, check.command),
            HerdrUpdateMethod::NeedsPermission => by_command(HerdrByCommand::NeedsPermission, check.command),
            HerdrUpdateMethod::SessionsMustStop => by_command(HerdrByCommand::SessionsMustStop, check.command),
            HerdrUpdateMethod::NotInstalled => HerdrUpdateWay::NotInstalled,
            HerdrUpdateMethod::Unknown | HerdrUpdateMethod::Unrecognized => HerdrUpdateWay::Unknown,
        },
    }
}

fn progress(
    phase: protocol::HerdrUpdatePhase,
    versions: (Option<String>, Option<String>),
    failure: Option<protocol::HerdrUpdateFailure>,
    (detail, command): (Option<String>, Option<String>),
) -> HerdrUpdateProgress {
    match phase {
        protocol::HerdrUpdatePhase::Idle => HerdrUpdateProgress::Idle,
        protocol::HerdrUpdatePhase::Updating => HerdrUpdateProgress::Updating,
        protocol::HerdrUpdatePhase::Done => HerdrUpdateProgress::Done {
            from: versions.0.map(|version| printable(&version)),
            to: versions.1.map(|version| printable(&version)),
        },
        protocol::HerdrUpdatePhase::Failed => HerdrUpdateProgress::Failed {
            reason: match failure {
                Some(protocol::HerdrUpdateFailure::Network) => HerdrUpdateFailure::Network,
                Some(protocol::HerdrUpdateFailure::Verification) => HerdrUpdateFailure::Verification,
                Some(protocol::HerdrUpdateFailure::Permission) => HerdrUpdateFailure::PermissionDenied,
                Some(protocol::HerdrUpdateFailure::PackageManager) => HerdrUpdateFailure::PackageManager,
                Some(protocol::HerdrUpdateFailure::SessionsMustStop) => HerdrUpdateFailure::SessionsMustStop,
                Some(protocol::HerdrUpdateFailure::NotInstalled) => HerdrUpdateFailure::NotInstalled,
                Some(protocol::HerdrUpdateFailure::Timeout) => HerdrUpdateFailure::TimedOut,
                Some(protocol::HerdrUpdateFailure::Other | protocol::HerdrUpdateFailure::Unrecognized) | None => HerdrUpdateFailure::Other,
            },
            detail: detail.map(|text| text.lines().map(printable).collect::<Vec<_>>().join("\n")),
            command: command.map(|command| printable(&command)),
        },
        protocol::HerdrUpdatePhase::Unrecognized => HerdrUpdateProgress::Unrecognized,
    }
}

pub(crate) async fn check(host: &Host) -> Result<HerdrVersions, Error> {
    let ask = |request_id| ClientMessage::HerdrUpdateCheck(protocol::HerdrUpdateCheck { request_id });
    match host.read_within(TIMEOUT, Capability::HerdrUpdate, Error::HostTooOld, ask).await? {
        ServerMessage::HerdrUpdateCheckResult(check) => Ok(versions(check)),
        _ => Err(Error::ConnectionFailed),
    }
}

pub(crate) async fn status(host: &Host) -> Result<HerdrUpdateProgress, Error> {
    let ask = |request_id| ClientMessage::HerdrUpdateStatus(protocol::HerdrUpdateStatus { request_id });
    match host.read_within(TIMEOUT, Capability::HerdrUpdate, Error::HostTooOld, ask).await? {
        ServerMessage::HerdrUpdateStatusResult(now) => Ok(progress(now.phase, (now.from_version, now.to_version), now.failure, (now.detail, now.command))),
        _ => Err(Error::ConnectionFailed),
    }
}

pub(crate) async fn start(host: &Host) -> Result<HerdrUpdateProgress, Error> {
    let ask = |request_id| ClientMessage::HerdrUpdate(protocol::HerdrUpdate { request_id });
    match host.change(Capability::HerdrUpdate, TIMEOUT, Error::HostTooOld, ask).await? {
        ServerMessage::HerdrUpdateResult(now) => Ok(progress(now.phase, (now.from_version, now.to_version), now.failure, (now.detail, now.command))),
        _ => Err(Error::OutcomeUnknown),
    }
}
