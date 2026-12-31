use purrdr_protocol::{ErrorCode, ErrorMessage, ErrorReason, HerdrReadiness};

use crate::capability::ReleaseVersion;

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
    /// 主機的 Tailscale SSH 要使用者先在瀏覽器登入,但沒有人處理([`SshSettings::with_tailscale_sign_ins`](crate::SshSettings::with_tailscale_sign_ins))或使用者取消了。
    TailscaleSignInRequired,
    /// 等使用者在瀏覽器登入 Tailscale,等到期限過了。
    TailscaleSignInTimedOut,
    /// 主機的 Tailscale SSH 不讓這個帳號登入,或存取規則不允許。
    TailscaleNotAllowed,
    /// 連不到主機的 Tailscale 位址;通常是這台電腦的 Tailscale 沒有開啟,也可能是主機不在線上,`ssh` 分不出來。
    TailscaleOffline,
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
    /// herdr 拒絕了,原因是這裡不認得的。
    HerdrRefused,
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
    /// 這台裝置開著的登入 Shell 已經到上限;沒有開新的。
    ShellLimit,
    /// 這個登入 Shell 已經結束,或不是這台裝置開的。
    ShellGone,
    /// 這項功能不能經中繼使用;什麼都沒送。
    NotThroughRelay,
    /// 主機沒有設定中繼,或它的主機服務沒有啟用中繼;什麼都沒做。是哪一種看 [`Connection::relay`](crate::Connection::relay)。
    RelayNotConfigured,
    /// 名稱是空白、太長或含有不能用的字元;什麼都沒做。
    InvalidName,
    /// 不是主機上的完整路徑;什麼都沒做。
    InvalidFolder,
    /// 主機上沒有這個資料夾;什麼都沒做。
    FolderNotFound,
    /// 主機不知道 Agent 在哪個資料夾工作。
    FolderUnknown,
    /// 主機不讓裝置看這個資料夾。
    FolderNotAllowed,
    /// 主機讀不了這個資料夾,通常是沒有權限。
    FolderUnreadable,
    /// Workspace 已經不在主機上;什麼都沒做。
    WorkspaceGone,
    /// Tab 已經不在主機上;什麼都沒做。
    TabGone,
    /// 同一個 repo 的其他 worktree 還開著,關掉這個 Workspace 或它的最後一個 Tab 會連它們一起關;什麼都沒做。
    WorktreesOpen,
    /// Pane 已經不在主機上;什麼都沒做。
    PaneGone,
    /// 主機上的 herdr 不會啟動這種 Agent;什麼都沒做。
    AgentUnsupported,
    /// Pane 裡已經有 Agent 或別的程式在執行;什麼都沒做。
    PaneBusy,
    /// 主機上已經有同名的 Agent;什麼都沒做。
    AgentNameTaken,
    /// 分支名稱是空白、太長或含有不能用的字元;什麼都沒做。
    InvalidBranch,
    /// Workspace 或聊天的資料夾不在 Git 專案裡;什麼都沒做。
    NotGitProject,
    /// 主機上的 git 沒有建立 worktree,例如資料夾已經存在,或分支正在別的 worktree 使用。
    WorktreeRefused,
    /// 主機上沒有安裝 git,所以沒有建立 worktree。看改過的檔案與差異不需要 git。
    GitNotInstalled,
    /// 主機上已經沒有這個 session 的對話紀錄;什麼都沒做。
    SessionGone,
    /// 主機拿不到這種 Agent 的模型與推理強度清單:沒有安裝、沒有登入,或不支援這種 Agent。
    OptionsUnavailable,
    /// 主機的清單裡沒有選的模型、推理強度或權限模式;什麼都沒做。
    OptionNotOffered,
    /// 已經有同名的 Bot 或工作區;什麼都沒建立。
    NameTaken,
    /// 使用者在那個工具裡關閉了這項功能;什麼都沒建立。
    FeatureTurnedOff,
    /// 這種 Agent 現在不能用聊天畫面開,例如沒有登入;可以改用命令列。
    ChatOpeningUnavailable,
    /// 專案設定成每次都問要不要執行 setup,不能從這裡新增工作區;什麼都沒建立。可以用現有的工作區。
    SetupChoiceRequired,
    /// 專案已經不在那個工具裡;什麼都沒建立。
    ProjectGone,
    /// Bot 已經不在那個工具裡;什麼都沒建立。
    BotGone,
    /// Agent 還在啟動,或停在啟動時的問題;什麼都沒送出。
    AgentNotReady,
    /// 主機上的 herdr 太舊,沒有這項功能;什麼都沒做。
    HerdrTooOld {
        /// 至少要更新到哪一版;主機說不出來時是空的。
        needs: Option<ReleaseVersion>,
    },
    /// 這個聊天做不到:沒有這項[能力](crate::Ability),或不在 herdr 的 Pane 裡;什麼都沒做。
    ActionUnsupported,
    /// 這個聊天所在的工具這次不接受,例如正在等別的回答;什麼都沒做。
    ActionRefused,
    /// 這個聊天所在的工具現在不能用:沒有啟動、要重新連接,或版本不支援。
    SourceUnavailable,
    /// 對話紀錄裡已經沒有這段工具輸出,或它被改過。
    OutputGone,
    /// 主機上找不到這種 Agent 的程式或設定。
    AgentNotInstalled,
    /// 這種 Agent 在主機上沒有以有方案的帳號登入。
    AgentNotSignedIn,
    /// 主機讀不到這種 Agent 的方案用量。
    UsageUnsupported,
    /// 主機上沒有開啟這種 Agent 的整合,所以沒有用量。
    UsageNotEnabled,
    /// 主機問不到用量,也沒有同一個帳號上次的值;較舊的主機判斷不出這段對話用的是哪個帳號時也是。
    UsageUnavailable,
    /// 主機判斷不出這段對話用的是哪個帳號,所以不說用量;再試也一樣,除非對話又有新的內容。
    UsageAccountUnknown,
    /// 主機上的設定檔或主機自己的紀錄壞了,主機不敢用它。
    HostSettingsBroken,
    /// 附件或檔案沒有傳完,或主機存不下來;主機上沒有留下它,附件也沒有送給 Agent。可以重新上傳。
    UploadFailed,
    /// 檔案超過 [`FILE_LIMIT`](crate::FILE_LIMIT)。
    FileTooLarge {
        /// 實際幾 bytes;主機較舊而沒有說時是空的。
        size: Option<u64>,
    },
    /// 主機上沒有這個檔案或資料夾。
    FileNotFound,
    /// 主機不讓裝置讀這個檔案。
    FileNotAllowed,
    /// 主機讀不了這個檔案,通常是沒有權限。
    FileUnreadable,
    /// 路徑是資料夾或裝置,不是檔案。
    NotAFile,
    /// 查詢之後檔案被改過;重新查詢再讀。
    FileChanged,
    /// 那裡已經有同名的檔案或資料夾;沒有覆蓋。
    FileExists,
    /// 路徑不是資料夾。
    NotAFolder,
    /// 要取代的同名項目一個是檔案、一個是資料夾;什麼都沒做。
    DifferentKind,
    /// 要被取代的資料夾裡有主機保護的項目;什麼都沒做。
    HoldsProtected,
    /// 主機的磁碟滿了,或帳號的配額用完;這一項沒有做。
    HostDiskFull,
    /// 主機上有別的程式正在用;這一項沒有做。
    FileInUse,
    /// 不是 UTF-8 的文字檔;只能下載。
    NotText,
    /// 主機上的檔案或要存的內容超過 [`TEXT_LIMIT`](crate::TEXT_LIMIT);什麼都沒寫。
    TextTooLarge {
        /// 同 [`Error::FileTooLarge`] 的 `size`。
        size: Option<u64>,
    },
    /// 不在允許的根目錄裡,就是根目錄本身,或要把資料夾放進它自己裡面。
    OutsideAllowedRoots,
    /// 主機沒有權限動這個項目,或裡面有主機保護的檔案。刪除資料夾時,裡面可能已經少了一部分。
    FileAccessDenied,
    /// 檔案超過這種連線方式的上限([`DIRECT_TRANSFER_LIMIT`](crate::DIRECT_TRANSFER_LIMIT)、[`RELAY_TRANSFER_LIMIT`](crate::RELAY_TRANSFER_LIMIT));什麼都沒傳。
    TransferTooLarge {
        /// 同 [`Error::FileTooLarge`] 的 `size`。
        size: Option<u64>,
    },
    /// 經中繼要傳超過 [`RELAY_CONFIRMATION`](crate::RELAY_CONFIRMATION) 的檔案,還沒問過使用者;什麼都沒傳。
    RelayQuotaUnconfirmed,
    /// 這台電腦上的檔案或資料夾讀不了或寫不進去,例如沒有權限、磁碟滿了或已經不在。
    LocalFile,
    /// 主機沒有算完裡面有多少;什麼都沒刪。
    NotCounted,
    /// 要清除的是這台裝置自己;什麼都沒做,要移除就用 [`Connection::revoke`](crate::Connection::revoke)。
    ThisDevice,
    /// 執行中的主機服務不是安裝好的那一份,不能從這裡更新或設定。
    HostNotManaged,
    /// 主機服務已經在更新;什麼都沒做。
    UpdateInProgress,
    /// 主機查不到最新的版本、啟動不了更新,或存不了設定;什麼都沒改。
    UpdateFailed,
    /// 主機的作業系統或處理器不能從這裡安裝與移除主機服務(目前包括 Windows),或缺少安裝需要的環境;什麼都沒改。
    HostUnsupported,
    /// 主機下載不到主機服務:連不到 GitHub、沒有 `curl`,或沒有這個版本;什麼都沒裝。
    InstallNotDownloaded,
    /// 主機下載的檔案和公布的雜湊值不同;什麼都沒裝。
    InstallNotVerified,
    /// 主機設定不了登入後自動啟動;已經還原,沒有裝。
    AutostartFailed,
    /// 主機上的安裝程式因為其他原因停下;看過了,主機上沒有裝。
    InstallFailed,
    /// 主機服務移除不了,可能還在。
    RemovalFailed,
    /// 註記已經換成別的,已經在別處處理掉,或不能這樣處理;什麼都沒改,重新讀取。
    NoteGone,
    /// Claude Code 外掛同時在改註記,或主機寫不進外掛的檔案;可以再試。
    NotesChanged,
    /// 主機上外掛存註記的檔案壞了,不改它。
    NotesUnreadable,
    /// 主機忙,或暫時做不到。
    HostBusy,
    /// 會改變主機的請求送出了,但不知道主機做了沒有;操作沒有說可以再送的,不可直接重送。
    /// 請求確定沒有送到 herdr 時不是這個,而是 [`Error::HerdrStopped`] 這類原因。較舊的主機說不出有沒有送到,建立、啟動、改名與關閉遇到 herdr 停止時一律是這個;重新讀取 [`Connection::workspaces`](crate::Connection::workspaces) 會說原因。
    OutcomeUnknown,
    /// 這則訊息太久以前就建立了,主機可能已經不記得它,再送 Agent 可能會收到兩次;什麼都沒送。
    MessageExpired,
    /// 其他原因,連線沒有完成。
    ConnectionFailed,
}

impl Error {
    /// 主機連不上 herdr 時的原因。
    pub(crate) fn of_herdr(state: Option<HerdrReadiness>) -> Self {
        match state {
            Some(HerdrReadiness::NotInstalled) => Error::HerdrMissing,
            Some(HerdrReadiness::NotRunning) => Error::HerdrStopped,
            _ => Error::HerdrFailed,
        }
    }

    /// 等核准時以這個原因結束,就表示主機上沒有留下這台裝置。
    pub(crate) fn settles_pairing(&self) -> bool {
        matches!(self, Error::Denied | Error::LinkExpired | Error::DeviceRevoked)
    }

    /// 主機以錯誤回應時的原因。
    pub(crate) fn of_host(answer: &ErrorMessage) -> Self {
        match answer.code {
            ErrorCode::DeviceTokenInvalid | ErrorCode::DeviceTokenRevoked => Error::DeviceRevoked,
            ErrorCode::ProtocolVersionUnsupported => Error::VersionUnsupported,
            ErrorCode::InvalidMessage => Error::HostTooOld,
            ErrorCode::HerdrUnavailable => Error::of_herdr(answer.herdr_state),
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
            ErrorCode::AgentSourceUnavailable => Error::SourceUnavailable,
            ErrorCode::AgentActionUnsupported => Error::ActionUnsupported,
            ErrorCode::AgentActionRefused => Error::ActionRefused,
            _ => Error::ConnectionFailed,
        }
    }

    /// 主機檔案管理的原因;不是它的錯誤碼時是空的。
    pub(crate) fn of_file_management(code: ErrorCode) -> Option<Self> {
        Some(match code {
            ErrorCode::FilesOutOfScope => Error::OutsideAllowedRoots,
            ErrorCode::FilesNotFound => Error::FileNotFound,
            ErrorCode::FilesAlreadyExists => Error::FileExists,
            ErrorCode::FilesPermissionDenied => Error::FileAccessDenied,
            ErrorCode::FilesNotFile => Error::NotAFile,
            ErrorCode::FilesNotDirectory => Error::NotAFolder,
            ErrorCode::FilesKindMismatch => Error::DifferentKind,
            ErrorCode::FilesProtected => Error::HoldsProtected,
            ErrorCode::FilesDiskFull => Error::HostDiskFull,
            ErrorCode::FilesInUse => Error::FileInUse,
            ErrorCode::FilesNotUtf8 => Error::NotText,
            ErrorCode::FilesTooLarge => Error::FileTooLarge { size: None },
            ErrorCode::FilesVersionMismatch => Error::FileChanged,
            ErrorCode::FilesUnsupported => Error::HostTooOld,
            _ => return None,
        })
    }

    /// 主機在錯誤碼之外說的更明確的原因。
    pub(crate) fn told(reason: Option<ErrorReason>) -> Option<Self> {
        match reason? {
            ErrorReason::NameNotAllowed => Some(Error::InvalidName),
            ErrorReason::GitNotInstalled => Some(Error::GitNotInstalled),
            ErrorReason::Unrecognized => None,
        }
    }

    /// 同 [`Error::of_host`],但分得更細。
    pub(crate) fn reason(answer: &ErrorMessage) -> Self {
        if let Some(told) = Error::told(answer.reason) {
            return told;
        }
        match (answer.code, answer.herdr_code.as_deref()) {
            (ErrorCode::HerdrCapabilityMissing, _) => Error::HerdrTooOld {
                needs: answer.minimum_herdr_version.as_deref().and_then(ReleaseVersion::of),
            },
            (ErrorCode::DirectoryNotFound, _) => Error::FolderNotFound,
            (ErrorCode::DirectoryNotAllowed | ErrorCode::CwdNotAllowed, _) => Error::FolderNotAllowed,
            (ErrorCode::DirectoryUnreadable, _) => Error::FolderUnreadable,
            (ErrorCode::LaunchOptionsUnsupported, _) => Error::OptionsUnavailable,
            (ErrorCode::ValueNotOffered | ErrorCode::BypassPermissionsDisabled, _) => Error::OptionNotOffered,
            (ErrorCode::ShellLimitReached, _) => Error::ShellLimit,
            (ErrorCode::ShellNotFound, _) => Error::ShellGone,
            (ErrorCode::FilesTooLarge, _) => Error::FileTooLarge {
                size: answer.file_size.and_then(|size| u64::try_from(size).ok()),
            },
            (ErrorCode::UploadTooLarge, _) => Error::FileTooLarge { size: None },
            (ErrorCode::FileChanged, _) => Error::FileChanged,
            (ErrorCode::YouShouldKnowConflict, _) => Error::NotesChanged,
            (ErrorCode::YouShouldKnowNoteChanged | ErrorCode::YouShouldKnowNotFound, _) => Error::NoteGone,
            (ErrorCode::YouShouldKnowInvalidStore, _) => Error::NotesUnreadable,
            (ErrorCode::HostServiceNotInstalled, _) => Error::HostNotManaged,
            (ErrorCode::UpdateInProgress, _) => Error::UpdateInProgress,
            (ErrorCode::UpdateFailed, _) => Error::UpdateFailed,
            (ErrorCode::NotGitRepository, _) => Error::NotGitProject,
            (ErrorCode::TranscriptAbsent, _) => Error::SessionGone,
            (ErrorCode::ClaudeCliNotFound | ErrorCode::CodexNotFound, _) => Error::AgentNotInstalled,
            (ErrorCode::ClaudeNotSignedIn | ErrorCode::CodexNotSignedIn, _) => Error::AgentNotSignedIn,
            (ErrorCode::HostWriteFailed, _) => Error::HostSettingsBroken,
            (ErrorCode::ClaudeUsageFailed | ErrorCode::CodexFailed, _) => Error::UsageUnavailable,
            (ErrorCode::HerdrError, Some(code)) => match code {
                "workspace_not_found" => Error::WorkspaceGone,
                "tab_not_found" => Error::TabGone,
                "pane_not_found" | "agent_pane_not_found" => Error::PaneGone,
                "workspace_group_close_required" | "confirmation_required" => Error::WorktreesOpen,
                "unsupported_agent_kind" => Error::AgentUnsupported,
                "agent_pane_busy" => Error::PaneBusy,
                "agent_name_taken" => Error::AgentNameTaken,
                "agent_not_ready" => Error::AgentNotReady,
                "not_git_worktree" => Error::NotGitProject,
                "worktree_create_failed" => Error::WorktreeRefused,
                _ => match Error::of_host(answer) {
                    Error::HerdrFailed => Error::HerdrRefused,
                    error => error,
                },
            },
            (code, _) => Error::of_file_management(code).unwrap_or_else(|| Error::of_host(answer)),
        }
    }

    /// 主機對會改變它的請求回了錯誤時的原因:可能已經送到 herdr 就是結果不明,確定沒有就說原因;主機沒有說時由 `unstated` 判斷。
    pub(crate) fn of_change(answer: &ErrorMessage, unstated: impl FnOnce(&ErrorMessage) -> Self) -> Self {
        match answer.may_have_reached_herdr {
            Some(true) => Error::OutcomeUnknown,
            Some(false) if answer.code == ErrorCode::HerdrError && answer.herdr_code.is_none() => Error::of_herdr(answer.herdr_state),
            Some(false) => Error::reason(answer),
            None => unstated(answer),
        }
    }

    /// 主機沒有說有沒有送到 herdr 時,對會改變主機的請求回了這個錯誤,herdr 仍可能做了。herdr 已停止或沒安裝在這裡算沒做,送訊息照這個顯示原因;`Host::try_change` 另外把它們也當成可能做了。
    pub(crate) fn leaves_doubt(answer: &ErrorMessage) -> bool {
        match answer.code {
            ErrorCode::HerdrUnavailable => !matches!(answer.herdr_state, Some(HerdrReadiness::NotInstalled | HerdrReadiness::NotRunning)),
            ErrorCode::HerdrError => matches!(answer.herdr_code.as_deref(), None | Some("timeout")),
            _ => false,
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
            Error::TailscaleSignInRequired => "The host uses Tailscale SSH and wants you to sign in to Tailscale first; try again and finish signing in in the browser.",
            Error::TailscaleSignInTimedOut => "Signing in to Tailscale took too long; try again and finish signing in in the browser.",
            Error::TailscaleNotAllowed => {
                "Tailscale does not allow this account to use SSH on this host; check that you signed in with the right account and that the SSH access rules of your tailnet allow this host and user."
            }
            Error::TailscaleOffline => {
                "The Tailscale address of the host could not be reached; check that Tailscale is turned on and signed in on this computer, and that the host is online."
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
            Error::HerdrRefused => "herdr on the host refused this for a reason Purrdr does not know; look at the host, or update Purrdr here, then try again.",
            Error::HerdrFailed => "Purrdr on the host could not get an answer from herdr; check on the host that herdr is running, then try again.",
            Error::ConversationUnavailable => "There is nothing to show for this chat yet, or the host cannot read its conversation.",
            Error::ReadOnly => "This device was paired as read-only; pair it again without `--read-only` to make changes.",
            Error::ChatChanged => "The chat on the host is not the one that was shown any more, so nothing was done; look at it again first.",
            Error::NeedsAnswer => "The agent is waiting for an answer, so nothing was sent; answer it first.",
            Error::InvalidAnswer => "The host did not accept this answer; shorten the text, keep it on one line, and answer every question.",
            Error::TerminalClosed => "This terminal has ended; open it again to keep using it.",
            Error::ShellLimit => "This device already has as many shells open on the host as it allows, so no new one was opened; end one of them first.",
            Error::ShellGone => "This shell has ended; open a new one.",
            Error::NotThroughRelay => "This does not work through the relay, so nothing was sent; connect to the host directly over HTTPS or SSH.",
            Error::RelayNotConfigured => "The relay is not set up on this host, so nothing was done; set it up on the host and try again.",
            Error::InvalidName => "This name cannot be used, so nothing was done; enter a shorter name on one line; names of files and folders cannot contain slashes.",
            Error::InvalidFolder => "This is not a full path on the host, so nothing was done; enter the whole path, starting from the top folder.",
            Error::FolderNotFound => "The host does not have this folder, so nothing was done; check the path or choose another folder.",
            Error::FolderUnknown => "The host does not know which folder this agent works in; wait for the agent to start, or check it in the terminal.",
            Error::FolderNotAllowed => "The host does not show this folder to devices; choose another folder.",
            Error::FolderUnreadable => "The host cannot read this folder; check its permissions there, or choose another folder.",
            Error::WorkspaceGone => "This workspace is no longer on the host, so nothing was done; choose another one.",
            Error::TabGone => "This tab is no longer on the host, so nothing was done.",
            Error::WorktreesOpen => {
                "Other worktrees of the same repository are still open, so nothing was closed; close them first, or leave this workspace open."
            }
            Error::PaneGone => "This pane is no longer on the host, so nothing was done.",
            Error::AgentUnsupported => "herdr on the host cannot start this agent, so nothing was done; choose another one, or update herdr there.",
            Error::PaneBusy => "Something is already running in this pane, so nothing was started; look at its terminal first.",
            Error::AgentNameTaken => "herdr already has an agent with this name, so nothing was started; close that one, or start in a new tab.",
            Error::InvalidBranch => "This branch name cannot be used, so nothing was done; enter a shorter one without spaces or special characters.",
            Error::NotGitProject => "This folder is not in a Git repository, so nothing was done; choose another workspace or chat.",
            Error::WorktreeRefused => {
                "Git on the host did not create the worktree; its folder may already exist, or the branch may be in use in another worktree."
            }
            Error::GitNotInstalled => "Git is not installed on the host, so the worktree was not created; install it there, then try again.",
            Error::SessionGone => "The host no longer has this session, so nothing was started; choose another one, or start a new chat.",
            Error::OptionsUnavailable => {
                "The host has no list of models for this agent; start it without choosing a model, or check on the host that it is installed and signed in."
            }
            Error::OptionNotOffered => "The host no longer offers this model, effort or permission mode, so nothing was done; choose again.",
            Error::NameTaken => "Something with this name already exists there, so nothing was created; use another name.",
            Error::FeatureTurnedOff => "This feature is turned off in that app on the host, so nothing was created; turn it on there, then try again.",
            Error::ChatOpeningUnavailable => {
                "This agent cannot open in the chat view right now; sign in to it in that app on the host, or open it in the command line view."
            }
            Error::SetupChoiceRequired => {
                "This project asks every time whether to run its setup, so no workspace was created; add the workspace in that app, or use one that exists."
            }
            Error::ProjectGone => "This project is no longer in that app on the host, so nothing was created; choose another one.",
            Error::BotGone => "This bot is no longer in that app on the host, so nothing was created; choose again.",
            Error::AgentNotReady => "The agent is still starting, or is asking something first, so nothing was sent; look at its terminal, then try again.",
            Error::HerdrTooOld { needs: Some(version) } => {
                return write!(formatter, "herdr on the host is too old for this; update herdr there to {version} or later, then try again.");
            }
            Error::HerdrTooOld { needs: None } => "herdr on the host is too old for this; update herdr there, then try again.",
            Error::ActionUnsupported => "This cannot be done from here, so nothing was done; do it in the app on the host.",
            Error::ActionRefused => "The app on the host did not take this, so nothing was done; look there, then try again.",
            Error::SourceUnavailable => "The app this chat runs in is not available on the host right now; open it there, or connect it to Purrdr again, then try again.",
            Error::OutputGone => "The host no longer has this output; reload the conversation.",
            Error::AgentNotInstalled => "This agent was not found on the host; install it there, then try again.",
            Error::AgentNotSignedIn => "This agent is not signed in with a plan on the host; sign in there, then try again.",
            Error::UsageUnsupported => "The host cannot read plan usage for this agent.",
            Error::UsageNotEnabled => "The integration for this agent is off on the host, so there is no usage to show; turn it on, then use the agent once.",
            Error::UsageAccountUnknown => "The host cannot tell which account this chat uses, so no plan usage is shown.",
            Error::UsageUnavailable => "The host could not read the plan usage of this agent; try again later.",
            Error::HostSettingsBroken => "A settings file on the host is damaged or was changed at the same time, so Purrdr left it alone; check it on the host, then try again.",
            Error::UploadFailed => "The file was not uploaded, and nothing else was done; try again.",
            Error::FileTooLarge { .. } => "This file is larger than 25 MB, which is the most the host accepts or shows in a chat; copy it another way.",
            Error::FileNotFound => "This file or folder is not on the host any more.",
            Error::FileNotAllowed => {
                "The host only shows files in the folders agents are working in, and temporary or uploaded files that an open conversation mentions, but never files that may hold secrets; open the conversation again, then try again."
            }
            Error::FileUnreadable => "The host cannot read this file; check its permissions there.",
            Error::NotAFile => "This path is a folder or something else that cannot be read as a file.",
            Error::FileChanged => "This file changed while it was being read; open it again.",
            Error::FileExists => "Something with this name is already there, so it was left alone; use another name, or move the other one first.",
            Error::NotAFolder => "This path is a file, not a folder.",
            Error::DifferentKind => "One of these is a file and the other is a folder, so it was not replaced; use another name, or move the other one first.",
            Error::HoldsProtected => "The folder with this name holds something the host protects, so it was not replaced; use another name, or look at it on the host.",
            Error::HostDiskFull => "The disk on the host is full, so this was not done; free some space there, then try again.",
            Error::FileInUse => "Another program on the host is using this, so it was left alone; close it there, then try again.",
            Error::NotText => "This is not a text file, so it cannot be edited here; download it instead.",
            Error::TextTooLarge { .. } => "This file or text is larger than 1 MB, which is the most that can be edited here; download the file, or make the text shorter.",
            Error::OutsideAllowedRoots => {
                "This is outside the folders the host allows, is one of those folders itself, or would go inside itself, so nothing was done; run `purrdr file-roots` on the host to see or add folders."
            }
            Error::FileAccessDenied => "The host is not allowed to do this, or there are protected files inside; look at the folder again, and check its permissions on the host.",
            Error::TransferTooLarge { .. } => "This file is larger than Purrdr transfers: 200 MB when connected directly, 50 MB through the relay; copy it another way.",
            Error::RelayQuotaUnconfirmed => "This is larger than 10 MB and would go through the relay, which has a daily allowance; confirm to go on.",
            Error::LocalFile => "The file or folder on this computer could not be read or written; check that it is there, its permissions and the free space.",
            Error::NotCounted => "The host did not finish counting what is inside; nothing was deleted.",
            Error::HostNotManaged => "The host service on this host was not installed normally, so it has to be updated on the host.",
            Error::UpdateInProgress => "The host service is already being updated.",
            Error::UpdateFailed => "The host could not find the latest version, start the update or save the setting; nothing was changed.",
            Error::ThisDevice => "This is the device you are using, so nothing was done; remove the host here instead.",
            Error::HostUnsupported => "Purrdr cannot be set up on this kind of computer from here, or something it needs is missing there, so nothing was changed; set it up on that computer instead.",
            Error::InstallNotDownloaded => {
                "The host could not download Purrdr, so nothing was installed; check that it can reach github.com, has `curl`, and that this version exists."
            }
            Error::InstallNotVerified => "What the host downloaded does not match the published checksum, so nothing was installed; try again.",
            Error::AutostartFailed => {
                "The host could not set Purrdr to start at login, so it was not installed; on Linux check that `systemctl --user` works, on a Mac that someone is logged in to the desktop."
            }
            Error::InstallFailed => "The installer on the host stopped, so Purrdr was not installed; see what it said, then try again.",
            Error::RemovalFailed => "Purrdr could not be removed from the host and may still be there; see what it said, then try again.",
            Error::NoteGone => "This note changed or was already handled on the host, so nothing was changed.",
            Error::NotesChanged => "Claude Code was updating the notes at the same time, or the host could not write them; try again.",
            Error::NotesUnreadable => "The notes file on the host is damaged, so Purrdr left it alone.",
            Error::HostBusy => "The host is busy or cannot do this right now; wait a minute and try again.",
            Error::OutcomeUnknown => {
                "The host did not confirm the change, so it may or may not have happened; check on the host before trying again."
            }
            Error::MessageExpired => {
                "This message is too old to send again safely, so nothing was sent; check the chat, then send it as a new message if it is not there."
            }
            Error::ConnectionFailed => {
                "Could not complete the connection to the host, and the cause is not known; check that the host is online and try again."
            }
        })
    }
}

impl std::error::Error for Error {}
