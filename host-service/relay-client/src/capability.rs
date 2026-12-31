//! 主機打招呼時說的事:宣告的功能,以及這台裝置能不能改變主機。

use std::sync::{Arc, Mutex, PoisonError};

use purrdr_relay_wire::pairing_wire::host_fingerprint;

use crate::handshake::key_from_hex;
use crate::resume::Link;

/// 主機服務不一定有的功能。沒有時,需要它的操作回 [`Error::HostTooOld`](crate::Error::HostTooOld),什麼都不送。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Capability {
    /// 開啟對話。
    Conversations,
    /// herdr 的聊天的建議提示詞;沒有時 [`Suggestions`](crate::Suggestions) 一直是沒有,不是錯誤。
    Suggestions,
    /// 停止 Agent。
    Stop,
    /// 列出聊天還在跑的背景 Agent,只停其中一個。
    StopOne,
    /// 只停一個 workflow。
    StopWorkflow,
    /// 對 Agent 送 Ctrl-C。
    ForceStop,
    /// 接收與回答核准。
    Approvals,
    /// 主機判斷核准內容是不是全部;沒有的話仍收得到核准,只是不知道。
    ApprovalCompleteness,
    /// 拒絕時附理由。
    DenyReason,
    /// 接收與回答提問。
    Questions,
    /// 主機也從 Agent 的畫面判讀核准與提問;沒有的話,等你回答的聊天可能沒有對應的請求。
    ScreenRequests,
    /// 開終端機時先補上歷史與目前畫面。
    TerminalReplay,
    /// 列出 Workspace、Tab 與 Pane。
    Workspaces,
    /// 列出可用的 Agent,建立 Workspace 與 Tab 並啟動 Agent。
    NewChats,
    /// 替 Tab 改名。
    RenameTab,
    /// 關閉 Tab。
    CloseTab,
    /// 替 Workspace 改名與關閉 Workspace。
    ChangeWorkspaces,
    /// 新增 worktree。
    Worktrees,
    /// 判斷一個 Workspace 是不是 Git 專案。
    GitProjects,
    /// 列出指定資料夾的舊 session。
    FolderSessions,
    /// 列出整台主機的舊 session。
    AllSessions,
    /// 瀏覽主機上的資料夾。
    Folders,
    /// 列出模型與推理強度,並在啟動 Agent 時指定。
    LaunchOptions,
    /// 列出 herdr 以外的工具裡的聊天;連線時要求了才會有。
    OtherSources,
    /// 其他來源的終端機可以排成這台裝置要的大小,程式處理捲動時也傳得進去;連線時要求了其他來源才會有。沒有時尺寸一直由那個工具決定。
    OtherTerminalSizes,
    /// 讀取與切換其他來源的聊天現在的模型、推理強度與權限模式;連線時要求了其他來源才會有。
    OtherControls,
    /// 讀取其他來源的聊天的方案用量與 Context 用量;連線時要求了其他來源才會有。
    OtherUsage,
    /// 列出主機上每個 ADE 的狀態與版本。
    Ades,
    /// 列出每個 ADE 能新增什麼、怎麼讓它可以用。
    Creations,
    /// 在其他來源列出專案與選項,新增專案對話、Bot 與 Bot 群組;連線時要求了其他來源才會有。現在能不能新增看 [`Connection::creations`](crate::Connection::creations)。
    SourceCreation,
    /// 在其他來源新增不屬於專案的一般聊天,見 [`Connection::create_plain_chat`](crate::Connection::create_plain_chat);連線時要求了其他來源才會有。
    PlainChatCreation,
    /// 其他來源的聊天會說有幾個背景工作、正在用什麼工具,停止時也會說一起停了幾個;連線時要求了其他來源才會有。
    OtherBackgroundWork,
    /// 列出權限模式,並在啟動 Agent 時指定。
    PermissionModes,
    /// 讀取執行中的 Agent 現在的模型、推理強度與權限模式。
    Controls,
    /// 切換執行中的 Agent 的模型、推理強度與權限模式。
    SwitchControls,
    /// Claude Code 工作中也可以切換模型、推理強度與 Ultracode;沒有的話要等它停下來。
    SwitchWhileWorking,
    /// 讀取與切換 Claude Code 的 Ultracode。
    Ultracode,
    /// 讀取方案用量與 Context 用量。
    Usage,
    /// 讀取 workflow 的進度。
    Workflows,
    /// 讀取只有摘錄的工具結果的全文。
    ToolOutput,
    /// 讀取工具執行中的輸出。
    RunningOutput,
    /// 讀取工作資料夾裡改過的檔案與差異。
    Changes,
    /// 認出改名的檔案;沒有的話是一個刪除加一個新檔。
    Renames,
    /// 列出聊天可用的 slash 指令與 skill。
    SlashCommands,
    /// 同上,herdr 以外的工具裡的聊天。
    OtherSlashCommands,
    /// 上傳要附在訊息裡的檔案。
    Attachments,
    /// 讀取對話提到的主機檔案。
    Files,
    /// 讀取 You Should Know 註記、早就知道與復原。
    Notes,
    /// 展開註記的說明與關閉註記。
    NoteActions,
    /// 查看、啟用與停用 Agent。
    AgentActivation,
    /// 列出與清除已配對裝置。
    PairedDevices,
    /// 裝置清單有最後連線的時間與配對方式。
    DeviceDetails,
    /// 收到並核准新裝置。
    NewDevices,
    /// 查看與更新主機服務,開關自動更新。
    HostServiceUpdates,
    /// 看出更新頻道並切換。
    UpdateChannels,
    /// 由主機安裝與啟動 herdr。
    HerdrSetup,
    /// 查看 herdr 的新版本並由主機更新。
    HerdrUpdate,
    /// 判讀 Claude Code 自己的狀態列在終端機畫面的哪裡。
    StatusBar,
    /// 在允許的根目錄裡瀏覽與整理檔案。
    FileManagement,
    /// 上傳到主機檔案管理的範圍裡([`Connection::upload_to`](crate::Connection::upload_to));傳整個資料夾還要 [`Capability::FileManagement`]。
    FolderUploads,
    /// 上傳到檔案管理的範圍時,一個檔案的上限和下載相同;沒有的主機最多 [`FILE_LIMIT`](crate::FILE_LIMIT)。看 [`Connection::upload_limit`](crate::Connection::upload_limit)。
    LargeFolderUploads,
    /// 搬移、複製、改名與上傳時指定同名的怎麼處理([`SameName`](crate::SameName))。
    SameNameChoices,
    /// 上傳的資料夾全部傳完才出現,中斷或取消時什麼都不留下;沒有的主機上,取代以外的會留下已經傳完的。看 [`Connection::upload_to`](crate::Connection::upload_to)。
    WholeFolderUploads,
    /// 主機使用者的登入 Shell;經中繼時不能用。
    LoginShells,
    /// 主機使用中繼的狀態與今天的用量。
    RelayUsage,
    /// 替已加入的裝置換一份經中繼連線的憑證。主機服務沒有啟用中繼時也沒有。
    RelayCredentials,
}

/// 怎麼看出主機有沒有一項功能。
enum Sign {
    /// 打招呼時宣告的功能名稱,與第一個宣告它的正式版。
    Feature(&'static str, (u32, u32, u32)),
    /// 沒有功能名稱的,看主機服務的版本。
    Since((u32, u32, u32)),
}

impl Capability {
    fn sign(self) -> Sign {
        match self {
            Capability::Conversations => Sign::Feature("conversation_channel", (0, 22, 0)),
            Capability::Suggestions => Sign::Feature("pane_screen_state", (0, 27, 0)),
            Capability::Stop => Sign::Feature("agent_stop", (0, 30, 0)),
            Capability::StopOne => Sign::Feature("agent_stop_one", (0, 31, 0)),
            Capability::StopWorkflow => Sign::Feature("workflow_stop", (0, 31, 0)),
            Capability::ForceStop => Sign::Since((0, 7, 0)),
            Capability::Approvals => Sign::Feature("agent_requests", (0, 20, 0)),
            Capability::ApprovalCompleteness => Sign::Feature("approval_completeness", (0, 31, 0)),
            Capability::DenyReason => Sign::Feature("deny_reason", (0, 23, 0)),
            Capability::Questions => Sign::Feature("agent_questions", (0, 20, 0)),
            Capability::ScreenRequests => Sign::Feature("screen_requests", (0, 27, 0)),
            Capability::TerminalReplay => Sign::Feature("terminal_replay", (0, 23, 0)),
            Capability::Workspaces => Sign::Since((0, 17, 0)),
            Capability::NewChats => Sign::Since((0, 22, 0)),
            Capability::RenameTab => Sign::Since((0, 13, 1)),
            Capability::CloseTab => Sign::Since((0, 15, 0)),
            Capability::ChangeWorkspaces => Sign::Since((0, 6, 1)),
            Capability::Worktrees => Sign::Since((0, 6, 1)),
            Capability::GitProjects => Sign::Since((0, 7, 0)),
            Capability::FolderSessions => Sign::Since((0, 7, 0)),
            Capability::AllSessions => Sign::Feature("sessions_list_all", (0, 29, 1)),
            Capability::Folders => Sign::Since((0, 12, 0)),
            Capability::LaunchOptions => Sign::Feature("agent_launch_options", (0, 29, 1)),
            Capability::OtherSources => Sign::Feature("agent_sources", (0, 30, 0)),
            Capability::OtherTerminalSizes => Sign::Feature("agent_terminal_fit", (0, 31, 0)),
            Capability::OtherControls => Sign::Feature("agent_source_controls", (0, 31, 0)),
            Capability::OtherUsage => Sign::Feature("agent_source_usage", (0, 31, 0)),
            Capability::Ades => Sign::Feature("ade_status", (0, 31, 0)),
            Capability::Creations => Sign::Feature("ade_creates", (0, 31, 0)),
            Capability::SourceCreation => Sign::Feature("agent_source_create", (0, 31, 0)),
            Capability::PlainChatCreation => Sign::Feature("agent_source_create_chat", (0, 31, 0)),
            Capability::OtherBackgroundWork => Sign::Feature("agent_background_work", (0, 31, 0)),
            Capability::PermissionModes => Sign::Feature("launch_permission_modes", (0, 31, 0)),
            Capability::Controls => Sign::Feature("agent_controls", (0, 27, 0)),
            Capability::SwitchControls => Sign::Feature("agent_controls_switch", (0, 27, 0)),
            Capability::SwitchWhileWorking => Sign::Feature("agent_controls_switch_working", (0, 30, 0)),
            Capability::Ultracode => Sign::Feature("agent_controls_ultracode", (0, 27, 0)),
            Capability::Usage => Sign::Since((0, 19, 0)),
            Capability::Workflows => Sign::Feature("workflow_parsed", (0, 22, 0)),
            Capability::ToolOutput => Sign::Feature("paged_tool_output", (0, 23, 0)),
            Capability::RunningOutput => Sign::Feature("running_tool_output", (0, 31, 0)),
            Capability::Changes => Sign::Since((0, 7, 0)),
            Capability::Renames => Sign::Feature("git_renames", (0, 31, 0)),
            Capability::SlashCommands => Sign::Feature("slash_list_agents", (0, 29, 1)),
            Capability::OtherSlashCommands => Sign::Feature("slash_list_sources", (0, 31, 0)),
            Capability::Attachments => Sign::Since((0, 6, 1)),
            Capability::Files => Sign::Since((0, 4, 0)),
            Capability::Notes => Sign::Since((0, 22, 0)),
            Capability::NoteActions => Sign::Feature("you_should_know_actions", (0, 22, 0)),
            Capability::AgentActivation => Sign::Feature("agent_activation", (0, 29, 1)),
            Capability::PairedDevices => Sign::Since((0, 6, 1)),
            Capability::DeviceDetails => Sign::Feature("paired_device_details", (0, 30, 0)),
            Capability::NewDevices => Sign::Feature("device_approval", (0, 23, 0)),
            Capability::HostServiceUpdates => Sign::Since((0, 6, 1)),
            Capability::UpdateChannels => Sign::Feature("update_channel", (0, 23, 0)),
            Capability::HerdrSetup => Sign::Feature("herdr_setup", (0, 30, 0)),
            Capability::HerdrUpdate => Sign::Feature("herdr_update", (0, 31, 0)),
            Capability::StatusBar => Sign::Since((0, 29, 1)),
            Capability::RelayUsage => Sign::Since((0, 26, 0)),
            Capability::RelayCredentials => Sign::Feature("relay_access", (0, 26, 0)),
            Capability::FileManagement => Sign::Feature("file_management", (0, 24, 0)),
            Capability::FolderUploads => Sign::Feature("folder_upload", (0, 22, 0)),
            Capability::LargeFolderUploads => Sign::Feature("large_folder_upload", (0, 31, 0)),
            Capability::SameNameChoices => Sign::Feature("file_conflicts", (0, 31, 0)),
            Capability::WholeFolderUploads => Sign::Feature("folder_upload_staging", (0, 31, 0)),
            Capability::LoginShells => Sign::Feature("login_shell", (0, 23, 0)),
        }
    }

    /// 第一個有這項功能的正式版。
    fn since(self) -> ReleaseVersion {
        let (Sign::Feature(_, since) | Sign::Since(since)) = self.sign();
        ReleaseVersion::from(since)
    }

    /// 連線時要求了其他來源,主機才宣告的。
    fn is_only_on_request(self) -> bool {
        matches!(
            self,
            Capability::OtherTerminalSizes
                | Capability::OtherControls
                | Capability::OtherUsage
                | Capability::SourceCreation
                | Capability::PlainChatCreation
                | Capability::OtherBackgroundWork
        )
    }
}

/// 主版、次版、修訂,與是不是正式版;beta 比同版號的正式版舊。
pub(crate) type Version = (u32, u32, u32, bool);

/// 一個正式版的版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub struct ReleaseVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl ReleaseVersion {
    /// 不是正式版的寫法就是空的。
    pub(crate) fn of(text: &str) -> Option<Self> {
        let (major, minor, patch, is_release) = version(text)?;
        is_release.then_some(ReleaseVersion::from((major, minor, patch)))
    }

    fn as_version(self) -> Version {
        (self.major, self.minor, self.patch, true)
    }
}

impl From<(u32, u32, u32)> for ReleaseVersion {
    fn from((major, minor, patch): (u32, u32, u32)) -> Self {
        ReleaseVersion { major, minor, patch }
    }
}

impl std::fmt::Display for ReleaseVersion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// 主機的作業系統。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HostOs {
    MacOs,
    Linux,
    Windows,
}

impl HostOs {
    /// 不認得的是空的。
    fn of(text: &str) -> Option<Self> {
        match text {
            "macos" => Some(HostOs::MacOs),
            "linux" => Some(HostOs::Linux),
            "windows" => Some(HostOs::Windows),
            _ => None,
        }
    }
}

/// 看不懂的版本是空的,當成什麼都沒有。
pub(crate) fn version(text: &str) -> Option<Version> {
    let (numbers, prerelease) = text.split_once('-').map_or((text, None), |(numbers, rest)| (numbers, Some(rest)));
    let mut numbers = numbers.split('.').map(str::parse);
    let version = (numbers.next()?.ok()?, numbers.next()?.ok()?, numbers.next()?.ok()?, prerelease.is_none());
    numbers.next().is_none().then_some(version)
}

/// 最近一次打招呼的內容;主機更新後重新連上會換掉。
#[derive(Clone, Default)]
pub(crate) struct Greeting(Arc<Mutex<Facts>>);

#[derive(Default)]
struct Facts {
    read_only: bool,
    features: Vec<String>,
    host_id: Option<String>,
    host_fingerprint: Option<String>,
    os: Option<HostOs>,
    home: Option<String>,
    host_service_version: String,
    version: Option<Version>,
}

impl Greeting {
    pub(crate) fn update(&self, link: &mut Link) {
        let Some(welcome) = link.welcome.take() else { return };
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Facts {
            read_only: welcome.read_only,
            features: welcome.features.unwrap_or_default(),
            host_id: welcome.host_id,
            host_fingerprint: welcome
                .host_identity
                .and_then(|identity| key_from_hex(&identity.noise_public_key))
                .map(|key| host_fingerprint(&key)),
            os: welcome.host_os.as_deref().and_then(HostOs::of),
            home: welcome.home_directory,
            version: version(&welcome.host_service_version),
            host_service_version: welcome.host_service_version,
        };
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).read_only
    }

    pub(crate) fn host_id(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).host_id.clone()
    }

    /// 經中繼連線時用來核對主機的指紋;太舊的主機沒有。
    pub(crate) fn host_fingerprint(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).host_fingerprint.clone()
    }

    pub(crate) fn os(&self) -> Option<HostOs> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).os
    }

    /// 主機使用者家目錄的完整路徑。
    pub(crate) fn home(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).home.clone()
    }

    /// 正在執行的主機服務。
    pub(crate) fn host_service_version(&self) -> String {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).host_service_version.clone()
    }

    pub(crate) fn supports(&self, capability: Capability) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).supports(capability)
    }

    /// 主機太舊而沒有這項功能時,至少要更新到哪一版;說不出來是空的。
    pub(crate) fn needed_version(&self, capability: Capability) -> Option<ReleaseVersion> {
        let facts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let is_old = facts.version? < capability.since().as_version();
        let could_have_sources = facts.version? >= Capability::OtherSources.since().as_version();
        let was_not_requested = capability.is_only_on_request() && could_have_sources && !facts.supports(Capability::OtherSources);
        (is_old && !was_not_requested && !facts.supports(capability)).then(|| capability.since())
    }
}

impl Facts {
    fn supports(&self, capability: Capability) -> bool {
        match capability.sign() {
            Sign::Feature(name, _) => self.features.iter().any(|feature| feature == name),
            Sign::Since(since) => self.version >= Some(ReleaseVersion::from(since).as_version()),
        }
    }
}
