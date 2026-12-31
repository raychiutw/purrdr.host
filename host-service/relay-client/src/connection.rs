//! 核准之後的連線:以憑證連上主機,送請求、收回應;斷線時自動接回或重新建立。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use purrdr_protocol::{ClientMessage, DeviceRevokeSelf, ServerMessage, ShellDetach};
use serde::Deserialize;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use crate::ades::{self, Ade, AdeCreation};
use crate::agent_activation::{self, AgentActivation};
use crate::attachments::{self, Attachment};
use crate::capability::{Capability, Greeting, HostOs, ReleaseVersion};
use crate::changes::{self, Changes, Diffs, FileDiff};
use crate::chats::{self, Chat, ChatId, ChatUpdates, TabId};
use crate::controls::{self, AgentControls, Switch, SwitchReport};
use crate::conversation::{Conversation, ConversationId};
use crate::credentials::{ConnectionMethod, Credentials};
use crate::deadline::Deadline;
use crate::devices::{self, DeviceId, PairedDevice};
use crate::error::Error;
use crate::file_management::{self, AllowedRoots, FileCount, FolderContents, ItemOutcome, MoreFolderContents, Placed, SameName};
use crate::files::{self, FileDetails, HostFile};
use crate::folders::{self, FolderListing};
use crate::herdr_setup::{self, HerdrSetup};
use crate::herdr_update::{self, HerdrUpdateProgress, HerdrVersions};
use crate::host::{Effect, FOLDER_REPLACEMENTS, FOLDER_UPLOADS, Host, Request, Subscription, TELLS, Tell};
use crate::host_service::{self, HostServiceStatus, HostServiceUpdate, UpdateChannel};
use crate::launch_options::{self, LaunchOptions, PermissionModes};
use crate::message::{OutputId, TaskId, WorkflowId};
use crate::new_chat::{self, AgentKind, AgentLaunch, AvailableAgent, Discarded, Launched, NewTab};
use crate::new_devices::{self, NewDeviceAnswer, NewDeviceId, NewDevices};
use crate::notes::{self, Note, NoteAction};
use crate::other_sources::{self, OtherChat, OtherChatUpdates, OtherChats, SourceId};
use crate::relay_credentials;
use crate::relay_usage::{self, HostRelay};
use crate::requests::{self, AnswerOutcome, Decision, Reply, RequestId, Requests};
use crate::resume::{Backoff, HELLO_ID, Link, Loss, ResumableSession, Route};
use crate::running_output::RunningOutputUpdates;
use crate::send::{self, Delivery, OutgoingMessage};
use crate::sessions::{self, PastSessions};
use crate::shells::{self, OpenedShell, Shell, ShellId};
use crate::slash_commands::{self, SlashCommands};
use crate::source_creation::{
    self, AgentChoices, AgentFor, BotChat, NewBot, NewBotGroup, NewPlainChat, NewSourceChat, PlainChatCreated, PlainChatForm, ProjectId, SourceAgents,
    SourceBot, SourceChatOutcome, SourceProject,
};
use crate::status::{ConnectionStatus, ConnectionStatuses, Trouble};
use crate::status_bar::{self, StatusBar};
use crate::stop::{self, BackgroundAgent, ForceStopOutcome, OtherStopOutcome, OtherStopReport, StopOneOutcome, StopReport};
use crate::tabs;
use crate::terminal::{Terminal, TerminalOpening, TerminalSize};
use crate::text_files::{self, TextFile, TextSave, TextVersion};
use crate::tool_output::{self, OutputPage};
use crate::traffic::{Traffic, TrafficMeter};
use crate::transfers::{self, RelayQuota, TransferProgress, Transferred};
use crate::usage::{self, ContextUsage, PlanUsage};
use crate::workflows::WorkflowUpdates;
use crate::workspaces::{self, CloseError, PaneId, Workspace, WorkspaceId, WorkspaceUpdates};
use crate::worktrees::{self, GitProject, WorktreeError};

/// 一次連線從撥號到主機接受這台裝置的上限。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// 移除這台裝置的上限,包括途中重新連線。
const REVOKE_TIMEOUT: Duration = Duration::from_secs(15);
/// 等關閉通知送出去的上限。
const CLOSE_TIMEOUT: Duration = Duration::from_secs(4);
/// 斷線之後裝置已滿時最多連幾次。
const DEVICE_LIMIT_ATTEMPTS: u32 = 8;
const REQUESTS: usize = 16;

/// 與主機的連線;放掉它就中斷。網路斷了會自動恢復,途中的請求照樣等得到回應;
/// 主機已經不記得這條連線時,可能做過的寫入不重送,以錯誤結束。不能再連(例如裝置被撤銷)之後每個請求都回那個原因。
pub struct Connection {
    route: Route,
    requests: mpsc::Sender<Request>,
    pub(crate) host: Host,
    exchanging: JoinHandle<()>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Connection").finish_non_exhaustive()
    }
}

impl Connection {
    pub(crate) async fn open(route: Route) -> Result<Self, Error> {
        let deadline = Deadline::after(CONNECT_TIMEOUT);
        let link = deadline.limit(route.link(&mut None, &deadline)).await??;
        Ok(Connection::over(route, link))
    }

    fn over(route: Route, mut link: Link) -> Self {
        let (requests, queue) = mpsc::channel(REQUESTS);
        let (leaving, left) = mpsc::unbounded_channel();
        let (tells, told) = mpsc::channel(TELLS);
        let host = Host {
            requests: requests.downgrade(),
            leaving,
            tells,
            next_id: Arc::new(AtomicU64::new(HELLO_ID + 1)),
            trouble: Trouble::default(),
            heard: Arc::default(),
            greeting: Greeting::default(),
            uploads: Arc::new(Semaphore::new(FOLDER_UPLOADS)),
            replacements: Arc::new(Semaphore::new(FOLDER_REPLACEMENTS)),
        };
        host.greeting.update(&mut link);
        let trouble = host.trouble.clone();
        let mut exchange = Exchange {
            queue,
            left,
            told,
            waiting: BTreeMap::new(),
            streams: BTreeMap::new(),
            shells: BTreeMap::new(),
            trouble: host.trouble.clone(),
            heard: host.heard.clone(),
            greeting: host.greeting.clone(),
        };
        let own_route = route.clone();
        let exchanging = tokio::spawn(async move {
            exchange.run(&route, link).await;
            trouble.over();
        });
        Connection {
            route: own_route,
            requests,
            host,
            exchanging,
        }
    }

    /// 這台裝置配對成唯讀:看得到,但送訊息、停止、回答與終端機輸入都會被拒絕。
    pub fn is_read_only(&self) -> bool {
        self.host.greeting.is_read_only()
    }

    /// 主機服務第一次啟動時產生的識別,不論哪種連線方式都相同;太舊的主機沒有。只用來認出同一台主機,不能用來信任它。
    pub fn host_id(&self) -> Option<String> {
        self.host.greeting.host_id()
    }

    /// 主機有沒有這項功能。
    pub fn supports(&self, capability: Capability) -> bool {
        self.host.greeting.supports(capability)
    }

    /// 主機服務太舊而沒有這項功能時,至少要更新到哪一版。空的是說不出來:主機有這項功能、它已經夠新而是別的原因沒有(例如連線時沒有要求其他來源),或看不懂它的版本。
    pub fn needed_host_service_version(&self, capability: Capability) -> Option<ReleaseVersion> {
        self.host.greeting.needed_version(capability)
    }

    /// 主機正在執行的主機服務的版本,可能是 beta;再舊的主機都會說。
    pub fn host_service_version(&self) -> String {
        self.host.greeting.host_service_version()
    }

    /// 主機的作業系統;主機太舊沒有說,或說的是這裡不認得的,是空的。
    pub fn host_os(&self) -> Option<HostOs> {
        self.host.greeting.os()
    }

    /// 跟著連線的狀態。
    pub fn status(&self) -> ConnectionStatuses {
        self.host.trouble.statuses()
    }

    /// 從連上開始,這條連線到現在收到與送出多少;自動重連之後接著累加。量在哪一層看 [`Traffic`]。
    /// 上傳與下載也走這條連線,都算在內;配對、加入與沒連上的 [`Client::connect`](crate::Client::connect) 不算。重連時補送的訊息真的又送了一次,照算;重連途中失敗的嘗試已經收送的也算。
    /// 只為了測試而連上的也有自己的數字,要不要記由使用端決定。
    pub fn traffic(&self) -> Traffic {
        self.route.traffic.read()
    }

    /// 連線放掉之後仍讀得到最後數字的把手。連著時等到 [`Connection::close`] 之後就是最後的數字;直接放掉、正在重連,或網路慢到等關閉逾時的話,幾秒內還可能增加一點。
    pub fn traffic_meter(&self) -> TrafficMeter {
        TrafficMeter(self.route.traffic.clone())
    }

    /// 主機上現在的聊天;沒有聊天是空的列表。
    pub async fn chats(&self) -> Result<Vec<Chat>, Error> {
        Ok(chats::chats(chats::list(&self.host).await?))
    }

    /// 持續跟著聊天列表;斷線接回或重新連上後補上最新的。
    pub fn watch_chats(&self) -> ChatUpdates {
        ChatUpdates::start(self.host.clone())
    }

    /// 主機上 herdr 以外的工具裡的聊天,與那些工具能不能用。讀不讀得到 herdr 都不影響;herdr 的聊天仍看 [`Connection::chats`]。
    /// 只有以 [`Client::including_other_sources`](crate::Client::including_other_sources) 連上的才有,其他的一律是 [`Error::HostTooOld`]。
    pub async fn other_chats(&self) -> Result<OtherChats, Error> {
        other_sources::list(&self.host).await
    }

    /// 持續跟著 [`Connection::other_chats`];斷線接回或重新連上後補上最新的。
    pub fn watch_other_chats(&self) -> OtherChatUpdates {
        OtherChatUpdates::start(self.host.clone())
    }

    /// 主機支援的每個 ADE(herdr 與 Orca 等執行 Agent 的工具)現在的狀態與版本,包含沒有安裝的;每次都重新看。不必要求其他來源。
    /// 連著而主機沒有給能用的回應是 [`Error::HostBusy`]。連不上、重新連線中,或等回應時主機一點聲音都沒有,是連線的錯誤。
    pub async fn ades(&self) -> Result<Vec<Ade>, Error> {
        ades::list(&self.host).await
    }

    /// 同 [`Connection::ades`],連同每個 ADE 現在能新增什麼,以及還不能用時怎麼讓它可以用;每次都重新看。
    /// 唯讀裝置也讀得到,但不能新增。
    pub async fn creations(&self) -> Result<Vec<AdeCreation>, Error> {
        ades::creations(&self.host).await
    }

    /// 其他來源裡這台主機上的專案與它們的工作區;每次都重新讀。需要 [`Capability::SourceCreation`],下面幾項也是。
    pub async fn source_projects(&self, source: &SourceId) -> Result<Vec<SourceProject>, Error> {
        source_creation::projects(&self.host, source).await
    }

    /// 新增專案的對話或 Bot 時可以選的 Agent,以及怎麼打開。
    pub async fn source_agents(&self, source: &SourceId, wanted: AgentFor<'_>) -> Result<SourceAgents, Error> {
        source_creation::agents(&self.host, source, wanted).await
    }

    /// 一種 Agent 可以選的模型、推理強度與權限模式;第一次可能要一兩分鐘。
    pub async fn agent_choices(&self, source: &SourceId, wanted: AgentFor<'_>, agent: &AgentKind) -> Result<AgentChoices, Error> {
        source_creation::choices(&self.host, source, wanted, agent).await
    }

    /// 可以加入 [`NewBotGroup`] 的 Bot。
    pub async fn source_bots(&self, source: &SourceId) -> Result<Vec<SourceBot>, Error> {
        source_creation::bots(&self.host, source).await
    }

    /// 把主機上的資料夾加成來源的專案;已經是專案的就是原本那一個,所以 [`Error::OutcomeUnknown`] 時可以再做一次。要新的資料夾時先用 [`Connection::create_folder`]。
    /// 不在允許的範圍是 [`Error::OutsideAllowedRoots`],沒有這個資料夾是 [`Error::FolderNotFound`]。
    pub async fn add_project(&self, source: &SourceId, folder: &str) -> Result<ProjectId, Error> {
        source_creation::add_project(&self.host, source, folder).await
    }

    /// 在來源的專案開新的對話,可能要幾分鐘。工作區建好而 Agent 沒有啟動是 [`SourceChatOutcome::WorkspaceOnly`],不是錯誤;說明原因的錯誤都是什麼都沒建立。
    /// 不自動重送:[`Error::OutcomeUnknown`] 時再送同一個是安全的,不會建立兩份;仍然是它就到那個工具裡看。
    pub async fn create_source_chat(&self, new: &NewSourceChat) -> Result<SourceChatOutcome, Error> {
        source_creation::create_chat(&self.host, new).await
    }

    /// 新增不屬於專案的一般聊天時要填什麼、可以選哪些 Agent;每次都重新問。需要 [`Capability::PlainChatCreation`]。
    /// 選了 Agent 之後用 [`Connection::plain_chat_choices`] 看它的模型。
    pub async fn plain_chat_form(&self, source: &SourceId) -> Result<PlainChatForm, Error> {
        source_creation::plain_chat_form(&self.host, source).await
    }

    /// 同 [`Connection::agent_choices`],用在一般聊天。
    pub async fn plain_chat_choices(&self, source: &SourceId, agent: &AgentKind) -> Result<AgentChoices, Error> {
        source_creation::plain_chat_choices(&self.host, source, agent).await
    }

    /// 在來源新增一段不屬於專案的一般聊天,可能要一兩分鐘;資料夾由來源決定。說明原因的錯誤都是什麼都沒建立。
    /// 重送同 [`Connection::create_source_chat`]。
    pub async fn create_plain_chat(&self, new: &NewPlainChat) -> Result<PlainChatCreated, Error> {
        source_creation::create_plain_chat(&self.host, new).await
    }

    /// 新增 Bot 並替它開一段聊天。重送同 [`Connection::create_source_chat`]。
    /// 名稱重複是 [`Error::NameTaken`],不能用是 [`Error::InvalidName`],Bot 功能關閉是 [`Error::FeatureTurnedOff`]。
    pub async fn create_bot(&self, new: &NewBot) -> Result<BotChat, Error> {
        source_creation::create_bot(&self.host, new).await
    }

    /// 新增 Bot 群組,拿到的是其中一個成員的聊天,和 [`OtherChat::id`] 相同;還沒列出來時是空的。其他同 [`Connection::create_bot`]。
    pub async fn create_bot_group(&self, new: &NewBotGroup) -> Result<Option<ChatId>, Error> {
        source_creation::create_bot_group(&self.host, new).await
    }

    /// 主機上現在的 Workspace,連同它們的 Tab 與 Pane,包含沒有 Agent 的。
    pub async fn workspaces(&self) -> Result<Vec<Workspace>, Error> {
        workspaces::list(&self.host).await
    }

    /// 持續跟著 [`Connection::workspaces`],包含版面與 Agent 的狀態;斷線接回或重新連上後補上最新的。
    pub fn watch_workspaces(&self) -> WorkspaceUpdates {
        WorkspaceUpdates::start(self.host.clone())
    }

    /// 主機上可以用來開新聊天的 Agent。
    pub async fn agents(&self) -> Result<Vec<AvailableAgent>, Error> {
        new_chat::agents(&self.host).await
    }

    /// 主機上 `folder` 裡的子資料夾;沒有給時從主機使用者的家目錄開始。`folder` 是主機上的完整路徑。
    pub async fn folders(&self, folder: Option<&str>) -> Result<FolderListing, Error> {
        folders::list(&self.host, folder).await
    }

    /// 啟動這種 Agent 時可以選的模型與推理強度;主機拿不到清單是 [`Error::OptionsUnavailable`],仍可以不選就啟動。
    pub async fn launch_options(&self, kind: &AgentKind) -> Result<LaunchOptions, Error> {
        launch_options::read(&self.host, kind).await
    }

    /// 啟動這種 Agent 時可以選的權限模式;`None` 是這種 Agent 沒有這項設定。主機拿不到模型清單時仍可以選,但會等它試著拿,Antigravity 可能要 20 秒。
    pub async fn permission_modes(&self, kind: &AgentKind) -> Result<Option<PermissionModes>, Error> {
        launch_options::read_permission_modes(&self.host, kind).await
    }

    /// 主機上最近的舊 session,不分資料夾,不含正在執行的。只有 [`Capability::FolderSessions`] 的主機回 [`Error::HostTooOld`],改用 [`Connection::sessions_in`]。
    pub async fn recent_sessions(&self) -> Result<PastSessions, Error> {
        sessions::recent(&self.host).await
    }

    /// 在主機的 `folder` 開過的舊 session;`folder` 是主機上的完整路徑,不存在時清單是空的。
    pub async fn sessions_in(&self, folder: &str) -> Result<PastSessions, Error> {
        sessions::in_folder(&self.host, folder).await
    }

    /// 在主機的 `folder` 建立 Workspace,聊天開在它的第一個 Tab。`folder` 是主機上的完整路徑;沒有 `name` 時以資料夾命名。
    /// 不自動重送:[`Error::OutcomeUnknown`] 或途中放掉時可能已經建立了,先重新讀取 [`Connection::workspaces`]。
    pub async fn create_workspace(&self, folder: &str, name: Option<&str>) -> Result<NewTab, Error> {
        new_chat::create_workspace(&self.host, folder, name).await
    }

    /// 在現有的 Workspace 建立 Tab;沒有 `name` 時 herdr 給順序號。同 [`Connection::create_workspace`],不自動重送。
    pub async fn create_tab(&self, workspace: &WorkspaceId, name: Option<&str>) -> Result<NewTab, Error> {
        new_chat::create_tab(&self.host, workspace, name).await
    }

    /// 從 `workspace` 的 Git 專案新增 worktree,開成新的 Workspace。沒有 `branch` 這個分支就建立,已經有就切到那個分支。
    /// 同 [`Connection::create_workspace`],不自動重送。之後 [`Connection::discard`] 只關 Workspace,worktree 的資料夾與分支留在主機上。
    pub async fn create_worktree(&self, workspace: &WorkspaceId, branch: &str) -> Result<NewTab, WorktreeError> {
        worktrees::create(&self.host, workspace, branch).await
    }

    /// 這個 Workspace 是不是 Git 專案。主機只看得到有 Agent 的資料夾,判斷不了時是 [`GitProject::Unknown`]:照常可以新增,不是的話會回 [`Error::NotGitProject`]。
    pub async fn git_project(&self, workspace: &Workspace) -> Result<GitProject, Error> {
        worktrees::git_project(&self.host, workspace).await
    }

    /// 啟動 Agent 並等它就緒,可能要一分鐘。[`Error::OutcomeUnknown`] 是不知道啟動了沒有,再送同一次是安全的,拿到的是第一次的結果。確定沒送到 herdr([`Error::HerdrStopped`] 等)時,herdr 恢復之後可以再送同一次。
    /// 結果不明而 herdr 停止過的話,等 [`Connection::workspaces`] 讀得到而且 Pane 沒有 Agent,再以新的 [`AgentLaunch`] 啟動。
    pub async fn start_agent(&self, launch: &AgentLaunch) -> Result<Launched, Error> {
        new_chat::start_agent(&self.host, launch).await
    }

    /// 清掉建立了卻沒有用到的 Tab;連同 Workspace 一起建立的就關掉那個 Workspace。Agent 啟動了或可能啟動了、有人在用的都不關。
    /// 不自動重送:[`Error::OutcomeUnknown`] 時可以再呼叫一次,會先重新讀取列表。
    pub async fn discard(&self, tab: &NewTab) -> Result<Discarded, Error> {
        new_chat::discard(&self.host, tab).await
    }

    /// 替 Tab 改名;herdr 可能會整理名稱,以重新讀到的為準。不自動重送:[`Error::OutcomeUnknown`] 時重新讀取 [`Connection::workspaces`] 看名稱。
    pub async fn rename_tab(&self, tab: &TabId, name: &str) -> Result<(), Error> {
        tabs::rename(&self.host, tab, name).await
    }

    /// 關閉 Tab,裡面的 Pane、Agent 與程式都會停止;是 Workspace 的最後一個 Tab 時 Workspace 也會關掉。關之前以 [`Connection::workspaces`] 確認會停掉什麼。
    /// 最後一個 Tab 會連帶關掉同一個 repo 的其他 worktree 時不關,是 [`Error::WorktreesOpen`],主機說得出是哪幾個時在 [`CloseError::open_worktrees`]。
    /// [`Error::TabGone`] 是已經不在了。不自動重送:[`Error::OutcomeUnknown`] 時重新讀取列表,Tab 還在才再關。
    pub async fn close_tab(&self, tab: &TabId) -> Result<(), CloseError> {
        tabs::close(&self.host, tab).await
    }

    /// 替 Workspace 改名,回傳主機實際使用的名稱;主機沒說時是空的,以重新讀到的為準。[`Error::WorkspaceGone`] 是已經不在了。
    /// 不自動重送:[`Error::OutcomeUnknown`] 時重新讀取 [`Connection::workspaces`] 看名稱。
    pub async fn rename_workspace(&self, workspace: &WorkspaceId, name: &str) -> Result<Option<String>, Error> {
        workspaces::rename(&self.host, workspace, name).await
    }

    /// 關閉整個 Workspace,裡面的 Tab、Pane、Agent 與程式都會停止。關之前以 [`Connection::workspaces`] 確認會停掉什麼。
    /// 同一個 repo 的其他 worktree 還開著是 [`Error::WorktreesOpen`],主機說得出是哪幾個時在 [`CloseError::open_worktrees`];已經不在了是 [`Error::WorkspaceGone`]。不自動重送:[`Error::OutcomeUnknown`] 時重新讀取列表,確認裡面還是原來那些才再關,編號可能已經給了別的 Workspace。
    /// 比 [`Capability::Workspaces`] 早有的主機關得掉但列不出內容,要先看那一項才問得到會停掉什麼。
    pub async fn close_workspace(&self, workspace: &WorkspaceId) -> Result<(), CloseError> {
        workspaces::close(&self.host, workspace).await
    }

    /// 開啟對話並持續接收新內容。[`OtherChat`](crate::OtherChat) 的對話在重新連線後,或列表上的值變了之後失效,之後一直是 [`Error::ConversationUnavailable`],要以列表上新的重新開啟。
    pub fn conversation(&self, id: &ConversationId) -> Conversation {
        Conversation::start(self.host.clone(), id.clone())
    }

    /// 送出訊息。連線斷了會以同一個識別碼重送,主機不會做兩次;[`Error::OutcomeUnknown`] 是不知道主機做了沒有,
    /// 再送同一則是安全的;herdr 以外的聊天要等主機知道結果,主機也沒辦法確認時會一直是它,到那個工具上看。說明原因的錯誤排除之後用新的一則:除了確定沒送到 herdr 的,主機對同一則總是回一樣的結果。
    pub async fn send(&self, message: &OutgoingMessage) -> Result<Delivery, Error> {
        send::send(&self.host, message).await
    }

    /// 停止 Agent 這一輪。不自動重送:[`Error::OutcomeUnknown`] 時先看聊天的狀態再決定。
    pub async fn stop(&self, chat: &Chat) -> Result<StopReport, Error> {
        stop::stop(&self.host, chat).await
    }

    /// 停止 herdr 以外的聊天;沒有 [`Ability::Stop`](crate::Ability::Stop) 時是 [`Error::ActionUnsupported`]。和 [`Connection::stop`] 不同,背景工作可能會一起停:
    /// 有的工具只能結束整個 Agent,主機不說是哪一種,停之前先告訴使用者。不自動重送:[`Error::OutcomeUnknown`] 時先看聊天的狀態再決定。
    pub async fn stop_other(&self, chat: &OtherChat) -> Result<OtherStopOutcome, Error> {
        Ok(stop::stop_other(&self.host, chat).await?.outcome)
    }

    /// 同 [`Connection::stop_other`],另外說有幾個背景工作跟著停了。
    pub async fn stop_other_and_report(&self, chat: &OtherChat) -> Result<OtherStopReport, Error> {
        stop::stop_other(&self.host, chat).await
    }

    /// 停止 Agent 在背景交代的 Agent,不停它自己這一輪。背景指令停不掉,還剩幾個看 [`StopReport::background_commands`]。不自動重送:[`Error::OutcomeUnknown`] 時先看聊天的狀態再決定。
    pub async fn stop_background(&self, chat: &Chat) -> Result<StopReport, Error> {
        stop::stop_background(&self.host, chat).await
    }

    /// 聊天還在跑的背景 Agent,依啟動順序;需要 [`Capability::StopOne`]。空的是主機不會只停這種 Agent 的一個,不代表沒有背景 Agent,要停只能用 [`Connection::stop_background`]。
    /// 給的是這個 Pane 現在的對話。讀不到對話紀錄是 [`Error::ConversationUnavailable`]。主機不推送,要重新整理就再問一次。
    pub async fn background_agents(&self, chat: &Chat) -> Result<Option<Vec<BackgroundAgent>>, Error> {
        stop::background_agents(&self.host, chat).await
    }

    /// 只停一個背景 Agent,Agent 這一輪和其他背景 Agent 照常;`task` 是 [`BackgroundAgent::task`](crate::BackgroundAgent::task)。需要 [`Capability::StopOne`]。
    /// 主機會暫時打開 Agent 自己的清單去停,可能要幾秒。要求停止了但主機沒看到它停下來也是 [`Error::OutcomeUnknown`],不自動重送:先重新讀 [`Connection::background_agents`] 再決定。
    pub async fn stop_one(&self, chat: &Chat, task: &TaskId) -> Result<StopOneOutcome, Error> {
        stop::stop_one(&self.host, chat, task).await
    }

    /// 只停一個 workflow,Agent 這一輪、其他 workflow、背景 Agent 與背景指令照常;`workflow` 是啟動它的那個 [`DelegationResult::WorkflowStarted`](crate::DelegationResult::WorkflowStarted) 說的。需要 [`Capability::StopWorkflow`],能不能停看 [`Workflow::can_stop`](crate::Workflow::can_stop)。
    /// 已經結束是 [`StopOneOutcome::Gone`],在終端機上找不到是 [`StopOneOutcome::NotStopped`],要求停止了但主機沒看到它停下來是 [`Error::OutcomeUnknown`],不自動重送。
    pub async fn stop_workflow(&self, chat: &Chat, workflow: &WorkflowId) -> Result<StopOneOutcome, Error> {
        stop::stop_workflow(&self.host, chat, workflow).await
    }

    /// 聊天的 Agent 工作資料夾裡改過的檔案,和最後一次 commit 比;資料夾是 Git 專案的子資料夾時只有它底下的。不在 Git 專案裡是 [`Error::NotGitProject`]。
    pub async fn changes(&self, chat: &Chat) -> Result<Changes, Error> {
        changes::list(&self.host, chat).await
    }

    /// 同 [`Connection::changes`] 的每個檔案的差異。
    pub async fn diffs(&self, chat: &Chat) -> Result<Diffs, Error> {
        changes::diffs(&self.host, chat).await
    }

    /// 一個檔案的差異,`path` 是 [`ChangedFile::path`](crate::ChangedFile::path);現在沒有改過是空的。
    pub async fn diff(&self, chat: &Chat, path: &str) -> Result<Option<FileDiff>, Error> {
        changes::diff(&self.host, chat, path).await
    }

    /// 跟著對話裡啟動的一個 workflow 的進度。`conversation` 是啟動它的那個對話。
    pub fn workflow(&self, conversation: &ConversationId, workflow: &WorkflowId) -> WorkflowUpdates {
        WorkflowUpdates::start(self.host.clone(), conversation.clone(), workflow.clone())
    }

    /// 看著一個工具呼叫執行中的輸出;`call` 是 [`Part::ToolCall`](crate::Part::ToolCall) 的,`conversation` 是有它的那個對話。需要 [`Capability::RunningOutput`]。
    /// 每兩秒問一次主機,只在有人看的時候開著,不看就放掉。
    pub fn running_output(&self, conversation: &ConversationId, call: &str) -> RunningOutputUpdates {
        RunningOutputUpdates::start(self.host.clone(), conversation.clone(), call.to_owned())
    }

    /// 讀一頁工具結果的全文,`from` 先給 0,之後給 [`OutputPage::next`]。`conversation` 是有這個結果的那個對話。
    pub async fn tool_output(&self, conversation: &ConversationId, output: &OutputId, from: u64) -> Result<OutputPage, Error> {
        tool_output::read(&self.host, conversation, output, from).await
    }

    /// 對停不下來的 Agent 的 Pane 送一次 Ctrl-C。和 [`Connection::stop`] 不同:可能連 Agent 程式一起結束,聊天就不在了,先問過使用者。
    /// 只在 Agent 正在工作時送;已經換成別的 Agent 或別的對話是 [`Error::ChatChanged`],不在 herdr 裡的聊天是 [`Error::ActionUnsupported`]。
    /// 不自動重送:[`Error::OutcomeUnknown`] 時先看聊天的狀態再決定。
    pub async fn force_stop(&self, chat: &Chat) -> Result<ForceStopOutcome, Error> {
        stop::force_stop(&self.host, chat).await
    }

    /// 上傳一個附件,放進 [`OutgoingMessage::with`] 送出;還沒有送給 Agent。`extension` 是不含點的副檔名,Agent 據此判斷種類,不合格的不用。
    /// 每傳完一塊以已經傳了幾 bytes 呼叫 `progress`。超過 [`FILE_LIMIT`](crate::FILE_LIMIT) 的一開始就是 [`Error::FileTooLarge`],什麼都不傳。
    /// 中斷了就要從頭再傳,不自動重試。可以取消:放掉就不再傳。
    pub async fn upload(&self, content: &[u8], extension: Option<&str>, progress: impl FnMut(u64)) -> Result<Attachment, Error> {
        attachments::upload(&self.host, content, extension, progress).await
    }

    /// 查詢主機上的一個檔案能不能讀,`path` 是主機上的完整路徑。只能讀 Agent 工作資料夾裡的,與這條連線開過的對話裡提到的暫存檔和上傳的檔案。
    /// 直接連線斷掉重連後,主機不記得開過哪些對話:後一種要先重新開啟對話,不然是 [`Error::FileNotAllowed`]。
    pub async fn find_file(&self, path: &str) -> Result<HostFile, Error> {
        files::find(&self.host, path).await
    }

    /// 查詢主機上的一個檔案有多大、能不能直接讀、能不能存到這台電腦;太大而不能直接讀的也查得到,其他的錯誤與能查的範圍同 [`Connection::find_file`]。
    pub async fn file_details(&self, path: &str) -> Result<FileDetails, Error> {
        files::details(&self.host, path).await
    }

    /// 讀取查詢到的檔案的內容,每讀完一塊以已經讀了幾 bytes 呼叫 `progress`。查詢之後檔案被改過就是 [`Error::FileChanged`],不會拼出兩個版本。可以取消。
    pub async fn read_file(&self, file: &HostFile, progress: impl FnMut(u64)) -> Result<Vec<u8>, Error> {
        files::read(&self.host, file, progress).await
    }

    /// 主機服務的版本、有沒有更新、更新頻道與自動更新。主機要去查最新的版本,可能要等一會兒;主機查到後記住十五分鐘。可以取消。
    pub async fn host_service(&self) -> Result<HostServiceStatus, Error> {
        host_service::status(&self.host).await
    }

    /// 把主機服務更新到更新頻道裡最新的版本。不等正在工作的 Agent;先從 [`HostServiceStatus::agents_working`] 看並告訴使用者。
    pub async fn update_host_service(&self) -> Result<HostServiceUpdate, Error> {
        host_service::update(&self.host).await
    }

    /// 開關主機服務在背景自動更新。
    pub async fn set_auto_update(&self, enabled: bool) -> Result<(), Error> {
        host_service::set_auto_update(&self.host, enabled).await
    }

    /// 切換更新頻道;只改設定,不會馬上更新。切回正式版時主機留在現在的 beta 版,等正式版比它新才更新。
    pub async fn set_update_channel(&self, channel: UpdateChannel) -> Result<(), Error> {
        host_service::set_channel(&self.host, channel).await
    }

    /// 主機安裝與啟動 herdr 的進度;重新連線之後也看得到。主機不推送,自己隔一會兒再讀。
    pub async fn herdr_setup(&self) -> Result<HerdrSetup, Error> {
        herdr_setup::status(&self.host).await
    }

    /// 要主機讓 herdr 可以用:沒有安裝就執行 herdr 官方的安裝程式再啟動,有安裝就只啟動。要先說明並取得使用者同意。
    /// 給的是剛開始的進度,之後看 [`Connection::herdr_setup`];已經在進行就是同一次。斷線也會繼續。
    pub async fn set_up_herdr(&self) -> Result<HerdrSetup, Error> {
        herdr_setup::start(&self.host).await
    }

    /// 主機上 herdr 的版本、有沒有新版與怎麼更新。主機每次都上網查,要顯示時才讀。
    pub async fn herdr_versions(&self) -> Result<HerdrVersions, Error> {
        herdr_update::check(&self.host).await
    }

    /// 主機更新 herdr 的進度;重新連線之後也看得到。主機不推送,自己隔一會兒再讀。
    pub async fn herdr_update(&self) -> Result<HerdrUpdateProgress, Error> {
        herdr_update::status(&self.host).await
    }

    /// 要主機更新 herdr;[`HerdrVersions::way`] 是 [`ByHost`](crate::HerdrUpdateWay::ByHost) 時才做得到。不會結束正在執行的 Agent 與終端機。
    /// 給的是剛開始的進度,之後看 [`Connection::herdr_update`];已經在進行就是同一次。斷線也會繼續;[`Error::OutcomeUnknown`] 時讀取進度,不要再要求一次。
    pub async fn update_herdr(&self) -> Result<HerdrUpdateProgress, Error> {
        herdr_update::start(&self.host).await
    }

    /// 主機上已配對裝置,依配對先後;還在等核准的不在裡面。
    pub async fn paired_devices(&self) -> Result<Vec<PairedDevice>, Error> {
        devices::list(&self.host).await
    }

    /// 清除一台已配對裝置,它之後連不上這台主機。已經不在主機上也是成功;是這台裝置自己時回 [`Error::ThisDevice`],什麼都不做。
    pub async fn remove_device(&self, device: &PairedDevice) -> Result<(), Error> {
        devices::remove(&self.host, device).await
    }

    /// 同 [`Connection::remove_device`],以存起來的編號指定。[`Error::OutcomeUnknown`] 時以 [`Connection::paired_devices`] 裡還有沒有這個編號確認。
    pub async fn remove_device_by_id(&self, device: &DeviceId) -> Result<(), Error> {
        devices::remove_by_id(&self.host, device).await
    }

    /// 持續收到等著核准的新裝置。唯讀裝置收不到,是 [`Error::ReadOnly`]。主機到連線結束才停止訂閱,所以一條連線開一個就好。
    pub fn new_devices(&self) -> NewDevices {
        NewDevices::start(self.host.clone())
    }

    /// 核准新裝置;`code` 是使用者照新裝置畫面輸入的 6 位數驗證碼,由主機核對。只送一次。
    pub async fn approve_new_device(&self, id: &NewDeviceId, code: &str) -> Result<NewDeviceAnswer, Error> {
        new_devices::answer(&self.host, id, Some(code)).await
    }

    /// 拒絕新裝置。只送一次。
    pub async fn deny_new_device(&self, id: &NewDeviceId) -> Result<NewDeviceAnswer, Error> {
        new_devices::answer(&self.host, id, None).await
    }

    /// 每種 Agent 在主機上啟用了沒有,照主機的順序。
    pub async fn agent_activations(&self) -> Result<Vec<AgentActivation>, Error> {
        agent_activation::read(&self.host).await
    }

    /// 這台裝置啟用一種 Agent;這個動作就是同意主機安裝它需要的設定。已經啟用但有一項沒裝成時,再啟用一次會補裝。
    /// 回主機做完之後每一種的狀態;有一項沒裝成也是 `Ok`,看 [`AgentActivation::items`]。主機不認得這種 Agent 是 [`Error::HostTooOld`]。
    pub async fn enable_agent(&self, kind: &AgentKind) -> Result<Vec<AgentActivation>, Error> {
        agent_activation::turn(&self.host, kind, true).await
    }

    /// 這台裝置停用一種 Agent。沒有別的裝置啟用時,主機才還原它加的設定。
    pub async fn disable_agent(&self, kind: &AgentKind) -> Result<Vec<AgentActivation>, Error> {
        agent_activation::turn(&self.host, kind, false).await
    }

    /// 聊天目前的 You Should Know 註記。主機上的 Claude Code 沒有裝外掛、外掛沒有資料、聊天還不知道是哪個對話,或沒有註記時都是 `None`。
    pub async fn note(&self, chat: &Chat) -> Result<Option<Note>, Error> {
        notes::read(&self.host, chat).await
    }

    /// 處理一則註記,會改寫主機上 Claude Code 外掛的檔案:使用端在每台主機第一次處理之前要先說明並取得使用者同意。
    /// 別處同時改過就重讀再判斷,註記還是同一則才改;不是了就是 [`Error::NoteGone`]。
    pub async fn handle_note(&self, note: &Note, action: NoteAction) -> Result<(), Error> {
        notes::handle(&self.host, note, action).await
    }

    /// 復原 Purrdr 在這台主機上對註記做過的修改。外掛之後又改過的話,只拿掉 Purrdr 加的「早就知道」,關掉與展開的不會回來。這台主機從來沒有改過時回 `false`。
    pub async fn restore_notes(&self) -> Result<bool, Error> {
        notes::restore(&self.host).await
    }

    /// 聊天可用的 slash 指令與 skill,每次都重新讀;Agent 內建的指令不在裡面。`None` 是主機不知道這種 Agent 有哪些。
    pub async fn slash_commands(&self, chat: &Chat) -> Result<Option<SlashCommands>, Error> {
        slash_commands::of_chat(&self.host, chat).await
    }

    /// 同 [`Connection::slash_commands`],給 [`Connection::other_chats`] 裡的聊天。工具不在這台主機上執行的也是 `None`。
    pub async fn other_slash_commands(&self, chat: &OtherChat) -> Result<Option<SlashCommands>, Error> {
        slash_commands::of_other_chat(&self.host, chat).await
    }

    /// 聊天的 Agent 現在的模型、推理強度、權限模式與 Ultracode,以及可以切換的項目。看的是 Pane 裡現在的 Agent。
    pub async fn controls(&self, chat: &Chat) -> Result<AgentControls, Error> {
        controls::read(&self.host, chat).await
    }

    /// 切換聊天的 Agent 的一項設定,只影響目前這個 session。主機會按鍵、讀畫面確認,可能要幾十秒。
    /// 已經換成別的對話是 [`Error::ChatChanged`],什麼都沒送。不自動重送:[`Error::OutcomeUnknown`] 時重新讀取 [`Connection::controls`]。
    pub async fn switch(&self, chat: &Chat, to: &Switch) -> Result<SwitchReport, Error> {
        controls::switch(&self.host, chat, to).await
    }

    /// 同 [`Connection::controls`],給 [`Connection::other_chats`] 裡的聊天;需要 [`Capability::OtherControls`]。可以切換到的模型在 [`AgentControls::models`]。
    /// 不能切換的項目沒有可以選的(清單是空的),即使讀得到現在的值;主機完全讀不到這段聊天的設定時是 [`Error::ActionUnsupported`]。
    pub async fn other_controls(&self, chat: &OtherChat) -> Result<AgentControls, Error> {
        controls::read_other(&self.host, chat).await
    }

    /// 同 [`Connection::switch`],給 [`Connection::other_chats`] 裡的聊天。改好了但下一輪才用的是 [`SwitchOutcome::NextTurn`](crate::SwitchOutcome::NextTurn)。
    /// 不自動重送:[`Error::OutcomeUnknown`] 時重新讀取 [`Connection::other_controls`]。
    pub async fn switch_other(&self, chat: &OtherChat, to: &Switch) -> Result<SwitchReport, Error> {
        controls::switch_other(&self.host, chat, to).await
    }

    /// 這種 Agent 在主機上登入的帳號的方案用量,可能要幾十秒。主機五分鐘內查過就給那一次的,失敗也一樣:使用者登入或安裝之後要用 [`Connection::refresh_plan_usage`]。
    /// 沒有的原因是 [`Error::AgentNotInstalled`]、[`Error::AgentNotSignedIn`]、[`Error::UsageNotEnabled`]、[`Error::UsageUnsupported`] 或 [`Error::UsageUnavailable`]。
    pub async fn plan_usage(&self, kind: &AgentKind) -> Result<PlanUsage, Error> {
        usage::plan(&self.host, kind, false).await
    }

    /// 同 [`Connection::plan_usage`],但請主機現在就重新查詢,給使用者按重新整理時用。Antigravity 沒有可以查的介面,拿到的仍是它執行時存下的。
    pub async fn refresh_plan_usage(&self, kind: &AgentKind) -> Result<PlanUsage, Error> {
        usage::plan(&self.host, kind, true).await
    }

    /// 聊天最近一則回覆之後的 Context 用量;主機在最近的紀錄裡找不到回覆,或算不出這種 Agent 的,是空的。讀不到對話紀錄是 [`Error::ConversationUnavailable`]。
    pub async fn context_usage(&self, chat: &Chat) -> Result<Option<ContextUsage>, Error> {
        usage::context(&self.host, chat).await
    }

    /// 主機使用中繼的狀態與今天的用量;需要 [`Capability::RelayUsage`]。
    pub async fn relay(&self) -> Result<HostRelay, Error> {
        relay_usage::read(&self.host).await
    }

    /// 替這台裝置換一份經中繼連到同一台主機的憑證,給 [`Client::connect`](crate::Client::connect) 用;不必重新配對。
    /// 沿用這條連線的裝置權杖,在主機上仍是同一台裝置:以任一份憑證移除它,兩份都失效。
    ///
    /// 每次呼叫主機都換一把新的 app 金鑰,這台裝置先前經中繼的憑證馬上失效,正用它連著的連線也會被關閉。所以不可輪詢或同時呼叫好幾次,
    /// 只在使用者要加上中繼,或存著的憑證一直不能用時呼叫,拿到就存起來取代舊的。
    /// 剛拿到時中繼服務可能還沒收到主機的新清單,連線會是 [`Error::AccessRefused`] 或 [`Error::HostOffline`]:過幾秒用同一份再連,不要再換一份。
    ///
    /// 不自動重送。[`Error::OutcomeUnknown`] 時金鑰可能已經換掉、新的沒有收到,先前經中繼的憑證當成不能用;這條連線的憑證不受影響。
    /// 要恢復就在連得上時再呼叫一次,以新拿到的為準。途中放掉回傳的 future 也一樣。
    ///
    /// 主機太舊是 [`Error::HostTooOld`],沒有設定或啟用中繼是 [`Error::RelayNotConfigured`],唯讀裝置是 [`Error::ReadOnly`],這條連線本身經中繼是 [`Error::NotThroughRelay`];這幾種都沒有換金鑰。
    pub async fn relay_credentials(&self) -> Result<Credentials, Error> {
        self.not_through_relay()?;
        relay_credentials::issue(&self.host, &self.route.credentials.device_token).await
    }

    /// 同 [`Connection::plan_usage`],給 [`Connection::other_chats`] 裡的聊天,問的是這段對話用的帳號;需要 [`Capability::OtherUsage`]。
    /// 和主機登入的是同一個帳號時,拿到的就是 [`Connection::plan_usage`] 的那一份;怎麼判斷同一個方案見 [`PlanAccount`](crate::PlanAccount)。
    /// 這種 Agent 沒有是 [`Error::UsageUnsupported`],主機判斷不出是哪個帳號是 [`Error::UsageAccountUnknown`],問不到是 [`Error::UsageUnavailable`],工具不能用是 [`Error::SourceUnavailable`]。
    pub async fn other_plan_usage(&self, chat: &OtherChat) -> Result<PlanUsage, Error> {
        usage::plan_of_other(&self.host, chat, false).await
    }

    /// 同 [`Connection::other_plan_usage`],但請主機現在就重新查詢。
    pub async fn refresh_other_plan_usage(&self, chat: &OtherChat) -> Result<PlanUsage, Error> {
        usage::plan_of_other(&self.host, chat, true).await
    }

    /// 同 [`Connection::context_usage`],給 [`Connection::other_chats`] 裡的聊天;需要 [`Capability::OtherUsage`]。
    /// 不能讀的對話([`Ability::Read`](crate::Ability::Read))是 [`Error::ActionUnsupported`];空的是主機現在沒有數字,不是用量為零。
    pub async fn other_context_usage(&self, chat: &OtherChat) -> Result<Option<ContextUsage>, Error> {
        usage::context_of_other(&self.host, chat).await
    }

    /// 跟著所有等使用者回答的核准與提問。
    pub fn requests(&self) -> Requests {
        Requests::start(self.host.clone())
    }

    /// 回答核准。不自動重送:[`Error::OutcomeUnknown`] 時看 [`Requests`] 還在不在等。
    pub async fn answer_approval(&self, id: &RequestId, decision: Decision) -> Result<AnswerOutcome, Error> {
        requests::answer_approval(&self.host, id, decision).await
    }

    /// 回答提問;同 [`Connection::answer_approval`],不自動重送。
    pub async fn answer_question(&self, id: &RequestId, reply: Reply) -> Result<AnswerOutcome, Error> {
        requests::answer_question(&self.host, id, reply).await
    }

    /// 開啟聊天的終端機;已經有人在操作時以 [`crate::TerminalEnd::InUse`] 結束。
    pub async fn open_terminal(&self, chat: &ChatId, size: TerminalSize) -> Result<Terminal, Error> {
        Terminal::open(self.host.clone(), &chat.pane(), size, false).await
    }

    /// 從正在操作的人手上接管終端機。
    pub async fn take_over_terminal(&self, chat: &ChatId, size: TerminalSize) -> Result<Terminal, Error> {
        Terminal::open(self.host.clone(), &chat.pane(), size, true).await
    }

    /// 同 [`Connection::open_terminal`],開啟任一 Pane 的終端機,沒有 Agent 的也可以。
    pub async fn open_pane_terminal(&self, pane: &PaneId, size: TerminalSize) -> Result<Terminal, Error> {
        Terminal::open(self.host.clone(), pane, size, false).await
    }

    /// 同 [`Connection::take_over_terminal`],接管任一 Pane 的終端機。
    pub async fn take_over_pane_terminal(&self, pane: &PaneId, size: TerminalSize) -> Result<Terminal, Error> {
        Terminal::open(self.host.clone(), pane, size, true).await
    }

    /// 開啟 herdr 以外的聊天的終端機;沒有 [`Ability::Terminal`](crate::Ability::Terminal) 時是 [`Error::ActionUnsupported`],不必問主機。
    /// 打不開的馬上以 [`crate::TerminalEnd`] 結束,或直接是錯誤。只能看的裝置與 [`TerminalOpening::Automatic`] 不會搶走電腦上的人用的大小。
    pub async fn open_other_terminal(&self, chat: &OtherChat, size: TerminalSize, opening: TerminalOpening) -> Result<Terminal, Error> {
        Terminal::open_other(self.host.clone(), chat, size, opening).await
    }

    /// 這個 Pane 的終端機畫面最下面幾列是不是 Claude Code 自己的狀態列。主機讀不出來、不確定,或裡面不是 Claude Code 都是空的,照原樣顯示就好。
    /// 要用才讀;畫面有新內容或改了大小之後,之前讀到的就不算數,重新讀取。
    pub async fn status_bar(&self, pane: &PaneId) -> Result<Option<StatusBar>, Error> {
        status_bar::read(&self.host, pane).await
    }

    /// 可以用檔案管理的範圍與上限。
    pub async fn allowed_roots(&self) -> Result<AllowedRoots, Error> {
        file_management::roots(&self.host).await
    }

    /// 允許的根目錄或裡面的一個資料夾有什麼,第一頁。
    pub async fn folder_contents(&self, folder: &str) -> Result<FolderContents, Error> {
        file_management::first(&self.host, folder).await
    }

    /// 接著讀 [`FolderContents::more`] 的下一頁。
    pub async fn more_folder_contents(&self, from: &MoreFolderContents) -> Result<FolderContents, Error> {
        file_management::more(&self.host, from).await
    }

    /// 在 `folder` 裡新增一個資料夾,回它的完整路徑。同名的東西已經在時是 [`Error::FileExists`]。不自動重送:[`Error::OutcomeUnknown`] 時重新讀取 `folder`。
    pub async fn create_folder(&self, folder: &str, name: &str) -> Result<String, Error> {
        file_management::create_folder(&self.host, folder, name).await
    }

    /// 替檔案或資料夾改名,留在原來的資料夾。那裡已經有同名的時照 `same_name`;沒有指定時不改,是 [`Error::FileExists`]。
    /// 指定了而主機沒有 [`Capability::SameNameChoices`] 是 [`Error::HostTooOld`],什麼都沒送。不自動重送,同 [`Connection::create_folder`]。
    pub async fn rename_file(&self, path: &str, name: &str, same_name: Option<SameName>) -> Result<Placed, Error> {
        file_management::rename(&self.host, path, name, same_name).await
    }

    /// 把檔案與資料夾搬到另一個資料夾,每一個各有結果。同名的處理同 [`Connection::rename_file`],每一個都一樣。
    /// 最多等十分鐘,不自動重送:[`Error::OutcomeUnknown`] 時可能做了一部分,重新讀取兩邊的資料夾。搬到另一個磁碟的資料夾失敗時,也可能兩邊都有。
    pub async fn move_files(&self, paths: &[String], folder: &str, same_name: Option<SameName>) -> Result<Vec<ItemOutcome<Placed>>, Error> {
        file_management::move_to(&self.host, paths, folder, same_name).await
    }

    /// 同 [`Connection::move_files`],但留下原來的。資料夾裡主機保護的檔案不會複製過去。
    pub async fn copy_files(&self, paths: &[String], folder: &str, same_name: Option<SameName>) -> Result<Vec<ItemOutcome<Placed>>, Error> {
        file_management::copy_to(&self.host, paths, folder, same_name).await
    }

    /// 刪除之前看每一個裡面有多少;什麼都不刪。主機一分鐘內算不完或連線中斷是 [`Error::NotCounted`]。唯讀裝置不能算。
    pub async fn count_files(&self, paths: &[String]) -> Result<Vec<ItemOutcome<FileCount>>, Error> {
        file_management::count_inside(&self.host, paths).await
    }

    /// 永久刪除檔案與整個資料夾,沒有垃圾桶;先以 [`Connection::count_files`] 讓使用者確認。每一個各有結果;資料夾失敗時裡面可能已經少了一部分。
    /// 最多等十分鐘,不自動重送:[`Error::OutcomeUnknown`] 時重新讀取資料夾。
    pub async fn delete_files(&self, paths: &[String]) -> Result<Vec<ItemOutcome<()>>, Error> {
        file_management::delete(&self.host, paths).await
    }

    /// 把這台電腦上的檔案或整個資料夾傳到允許的根目錄裡的 `folder`,名稱照舊。那裡已經有同名的時照 `same_name`,看 [`Transferred::same_name`];沒有指定時加上編號,不覆蓋。指定了而主機沒有 [`Capability::SameNameChoices`] 是 [`Error::HostTooOld`],什麼都沒傳。
    /// 取代時全部傳完才一次換掉原本的,在那之前取消或失敗時原本的還在,傳到一半的不會留下。資料夾裡有一個沒傳成(不含連結)就不換上,是 [`SameNameOutcome::NotReplaced`](crate::SameNameOutcome::NotReplaced)。
    /// 每個檔案傳完才換成正式的名稱。主機有 [`Capability::WholeFolderUploads`] 時,資料夾也是全部傳完才出現在正式的位置;途中才出現的同名項目也照 `same_name` 處理,沒有選取代就不會蓋掉它。資料夾裡傳不了的略過,其他的繼續,看 [`Transferred::skipped`];連結不跟著走。
    ///
    /// 一個檔案的上限看連線方式;經中繼有檔案超過 [`RELAY_CONFIRMATION`](crate::RELAY_CONFIRMATION) 時先以 [`Error::RelayQuotaUnconfirmed`] 結束,什麼都沒傳,問過使用者再以 [`RelayQuota::Confirmed`] 重來。
    /// 舊主機最多收 [`FILE_LIMIT`](crate::FILE_LIMIT),超過的是 [`Error::FileTooLarge`],也是什麼都沒傳;現在的上限看 [`Connection::upload_limit`]。
    ///
    /// 可以取消:放掉就不再傳,傳到一半的檔案不會留下;主機沒有 [`Capability::WholeFolderUploads`] 而且不是取代時,資料夾裡已經傳完的會留著。傳資料夾途中連線斷掉或主機重新啟動,主機會刪掉收到的,是 [`Error::UploadFailed`]。不自動重試;[`Error::OutcomeUnknown`] 時重新讀取資料夾。
    pub async fn upload_to(
        &self,
        folder: &str,
        from: &Path,
        quota: RelayQuota,
        same_name: Option<SameName>,
        progress: impl FnMut(TransferProgress),
    ) -> Result<Transferred<String>, Error> {
        transfers::upload(&self.host, from, folder, self.upload_rule(quota), same_name, progress).await
    }

    /// 把允許的根目錄裡的檔案或整個資料夾傳到這台電腦的 `into` 資料夾裡;同名時加上編號,不覆蓋;大小、取消與略過的規則同 [`Connection::upload_to`],只是舊主機也用連線方式的上限。
    /// 主機不讓裝置看的(例如 `.env`、`.ssh`、指到範圍外的連結)與名稱不是文字的,主機不會列出,所以不在 [`Transferred::skipped`] 裡:下載完不代表可以刪掉主機上的。
    /// 途中檔案被改過是 [`Error::FileChanged`],不會拼出兩個版本。名稱會跑到 `into` 外面的不下載。唯讀裝置也能用。
    pub async fn download_to(&self, into: &Path, path: &str, quota: RelayQuota, progress: impl FnMut(TransferProgress)) -> Result<Transferred<PathBuf>, Error> {
        transfers::download(&self.host, path, into, self.transfer_rule(quota), progress).await
    }

    /// 以 [`Connection::upload_to`] 上傳時,一個檔案最多幾 bytes:看連線方式,舊主機更小。
    pub fn upload_limit(&self) -> u64 {
        self.upload_rule(RelayQuota::Confirmed).limit()
    }

    fn upload_rule(&self, quota: RelayQuota) -> transfers::Rule {
        transfers::Rule {
            host_limit: (!self.supports(Capability::LargeFolderUploads)).then_some(files::FILE_LIMIT),
            ..self.transfer_rule(quota)
        }
    }

    fn transfer_rule(&self, quota: RelayQuota) -> transfers::Rule {
        transfers::Rule {
            through_relay: self.route.credentials.method() == ConnectionMethod::Relay,
            quota,
            host_limit: None,
        }
    }

    /// 讀允許的根目錄裡的 UTF-8 文字檔,最多 [`TEXT_LIMIT`](crate::TEXT_LIMIT)。
    pub async fn read_text(&self, path: &str) -> Result<TextFile, Error> {
        text_files::read(&self.host, path).await
    }

    /// 存回文字檔;主機上的檔案還是 `over` 這個版本才寫,不是就回現在的版本。整個寫好才換掉原來的。
    /// 不自動重送:[`Error::OutcomeUnknown`] 時重新讀取,看內容是哪一個。
    pub async fn save_text(&self, path: &str, text: &str, over: &TextVersion) -> Result<TextSave, Error> {
        text_files::save(&self.host, path, text, over).await
    }

    /// 存成新的文字檔,`path` 是完整路徑;那裡已經有東西時是 [`Error::FileExists`],不覆蓋。不自動重送,同 [`Connection::save_text`]。
    pub async fn create_text(&self, path: &str, text: &str) -> Result<TextVersion, Error> {
        text_files::create(&self.host, path, text).await
    }

    /// 開一個登入 Shell:主機使用者自己的 Shell,由主機持有。放掉 [`OpenedShell::terminal`] 是離開,Shell 繼續跑,之後用 [`Connection::attach_shell`] 接回;[`Connection::close_shell`] 才是結束它。
    /// 一台裝置同時最多三個,滿了是 [`Error::ShellLimit`]。經中繼不能用登入 Shell,是 [`Error::NotThroughRelay`]。不自動重送:[`Error::OutcomeUnknown`] 時看 [`Connection::shells`]。
    pub async fn open_shell(&self, size: TerminalSize) -> Result<OpenedShell, Error> {
        self.not_through_relay()?;
        shells::open(&self.host, size).await
    }

    /// 接回這台裝置開著的登入 Shell,先補上歷史與畫面。這條連線已經接著它時,原來的終端機以 [`crate::TerminalEnd::TakenOver`] 結束,不要自動接回去,兩邊會互搶。
    /// 已經結束的是 [`Error::ShellGone`]。
    pub async fn attach_shell(&self, id: &ShellId, size: TerminalSize) -> Result<Terminal, Error> {
        self.not_through_relay()?;
        shells::attach(&self.host, id, size).await
    }

    /// 這台裝置開著的登入 Shell,包括已經離開的;別台裝置開的不在裡面。
    pub async fn shells(&self) -> Result<Vec<Shell>, Error> {
        self.not_through_relay()?;
        shells::list(&self.host).await
    }

    /// 結束一個登入 Shell 與它裡面的程式,不必接在上面;已經結束的也算成功。
    pub async fn close_shell(&self, id: &ShellId) -> Result<(), Error> {
        self.not_through_relay()?;
        shells::end(&self.host, id).await
    }

    fn not_through_relay(&self) -> Result<(), Error> {
        match self.route.credentials.method() {
            ConnectionMethod::Relay => Err(Error::NotThroughRelay),
            _ => Ok(()),
        }
    }

    /// 請主機移除這台裝置,然後中斷。送出之後被拒絕也算成功;
    /// 回錯誤時裝置可能還在主機上。連線已經放棄時另開一條來做。有時間上限。
    pub async fn revoke(self) -> Result<(), Error> {
        let attempted = Arc::default();
        let result = self.ask_to_revoke(&attempted).await;
        let given_up = self.requests.is_closed();
        let route = self.route.clone();
        self.close().await;
        if result.is_ok() || !given_up {
            return result;
        }
        revoke(route, attempted).await
    }

    async fn ask_to_revoke(&self, attempted: &Arc<AtomicBool>) -> Result<(), Error> {
        let revoking = self.host.ask(REVOKE_TIMEOUT, attempted, |request_id| {
            ClientMessage::DeviceRevokeSelf(DeviceRevokeSelf { request_id })
        });
        match revoking.await {
            Ok(ServerMessage::DeviceRevokeSelfResult(_)) | Err(Error::DeviceRevoked) => Ok(()),
            Err(Error::AccessRefused) if attempted.load(Ordering::Relaxed) => Ok(()),
            Ok(ServerMessage::ErrorMessage(error)) => match Error::of_host(&error) {
                Error::DeviceRevoked => Ok(()),
                error => Err(error),
            },
            Ok(_) => Err(Error::ConnectionFailed),
            Err(error) => Err(error),
        }
    }

    /// 中斷,並等關閉的通知送出去(有時間上限)。直接放掉也會中斷,只是程式馬上結束時通知可能來不及送。
    pub async fn close(self) {
        drop(self.requests);
        let _ = timeout(CLOSE_TIMEOUT, self.exchanging).await;
    }
}

/// 新開一條連線移除這台裝置;連不上就在期限內再試。`attempted` 是先前送出過撤銷。
pub(crate) async fn revoke(route: Route, attempted: Arc<AtomicBool>) -> Result<(), Error> {
    revoke_until(Deadline::after(REVOKE_TIMEOUT), route, attempted).await
}

/// 沒有人等著結果時,移除剛加入的裝置。
pub(crate) async fn revoke_unattended(route: Route) {
    let _ = revoke_until(Deadline::unattended(REVOKE_TIMEOUT), route, Arc::default()).await;
}

async fn revoke_until(deadline: Deadline, route: Route, attempted: Arc<AtomicBool>) -> Result<(), Error> {
    let mut reason = Error::ConnectionFailed;
    let connecting = async {
        let mut backoff = Backoff::default();
        loop {
            match route.link(&mut None, &deadline).await {
                Ok(link) => return Ok(link),
                Err(Loss::Refused(error)) => return Err(error),
                Err(loss) => {
                    reason = loss.into();
                    sleep(backoff.delay(loss == Loss::Replaced)).await;
                }
            }
        }
    };
    match deadline.limit(connecting).await {
        Ok(Ok(link)) => {
            let connection = Connection::over(route, link);
            let result = connection.ask_to_revoke(&attempted).await;
            connection.close().await;
            result
        }
        Ok(Err(Error::DeviceRevoked)) => Ok(()),
        Ok(Err(Error::AccessRefused)) if attempted.load(Ordering::Relaxed) => Ok(()),
        Err(Error::ConnectionFailed) => Err(reason),
        Ok(Err(error)) | Err(error) => Err(error),
    }
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(rename = "type")]
    kind: String,
    request_id: Option<String>,
    stream_id: Option<String>,
    shell_id: Option<String>,
}

struct Waiting {
    request: Request,
    /// 在目前的 session 裡送過了。
    sent: bool,
    /// 主機分段回應時已經收到的。
    parts: Vec<String>,
}

/// 還沒有回應的請求與開著的訂閱;跨越多條連線。
struct Exchange {
    queue: mpsc::Receiver<Request>,
    left: mpsc::UnboundedReceiver<u64>,
    told: mpsc::Receiver<Tell>,
    waiting: BTreeMap<u64, Waiting>,
    streams: BTreeMap<u64, Subscription>,
    /// 每個登入 Shell 最近一次接上的訂閱;它的推送只帶 Shell 的識別碼。
    shells: BTreeMap<String, u64>,
    trouble: Trouble,
    heard: Arc<AtomicU64>,
    greeting: Greeting,
}

impl Exchange {
    /// 直到 `Connection` 放掉,或再連也沒用。
    async fn run(&mut self, route: &Route, mut link: Link) {
        let mut backoff = Backoff::default();
        loop {
            let connected = Instant::now();
            let Err(mut loss) = self.serve(&mut link).await else {
                link.leave().await;
                return;
            };
            backoff.connection_lasted(connected.elapsed());
            let mut full = 0;
            let mut kept = link.into_session();
            link = loop {
                if matches!(loss, Loss::Refused(_)) {
                    self.trouble.set(ConnectionStatus::Ended(loss.into()));
                    return;
                }
                self.trouble.set(ConnectionStatus::Reconnecting(loss.into()));
                match self.reconnect(route, &mut kept, backoff.delay(loss == Loss::Replaced)).await {
                    None => return,
                    Some(Ok(link)) => break link,
                    Some(Err(Loss::Dropped(Error::DeviceLimit))) => {
                        full += 1;
                        loss = if full < DEVICE_LIMIT_ATTEMPTS {
                            Loss::Dropped(Error::DeviceLimit)
                        } else {
                            Loss::Refused(Error::DeviceLimit)
                        };
                    }
                    Some(Err(next)) => loss = next,
                }
            };
            self.greeting.update(&mut link);
            self.trouble.set(ConnectionStatus::Connected);
        }
    }

    /// 送出請求、把回應交給等它的人;`Connection` 放掉就回 `Ok`。只在等下一件事時可以被打斷。
    async fn serve(&mut self, link: &mut Link) -> Result<(), Loss> {
        link.catch_up().await?;
        if !link.resumed {
            self.start_over();
        }
        loop {
            self.waiting.retain(|_, waiting| !waiting.request.reply.is_closed());
            // 先停掉不要的再送新的,馬上重開同一個對象才不會互相擋到。
            while let Ok(id) = self.left.try_recv() {
                self.leave(id, link).await?;
            }
            self.pass_on(link).await?;
            for (id, waiting) in self.waiting.iter_mut().filter(|(_, waiting)| !waiting.sent) {
                waiting.sent = true;
                if let Some(stream) = &waiting.request.stream {
                    self.streams.insert(*id, stream.clone());
                }
                waiting.request.attempted.store(true, Ordering::Relaxed);
                link.send(waiting.request.text.clone()).await?;
            }
            tokio::select! {
                request = self.queue.recv() => match request {
                    Some(request) => self.accept(request),
                    None => return Ok(()),
                },
                Some(id) = self.left.recv() => self.leave(id, link).await?,
                Some(tell) = self.told.recv() => self.tell(tell, link).await?,
                event = link.wait() => {
                    let event = event?;
                    if event.is_from_host() {
                        self.heard.fetch_add(1, Ordering::Relaxed);
                    }
                    if let Some(text) = link.handle(event).await?
                        && let Some(unwanted) = self.answer(text)
                    {
                        self.leave(unwanted, link).await?;
                    }
                },
            }
        }
    }

    /// 等 `delay` 再連一次;途中收下的請求等連上再送。`Connection` 放掉了回 `None`。
    async fn reconnect(&mut self, route: &Route, kept: &mut Option<ResumableSession>, delay: Duration) -> Option<Result<Link, Loss>> {
        let mut attempt = pin!(async {
            sleep(delay).await;
            let deadline = Deadline::after(CONNECT_TIMEOUT);
            deadline.limit(route.link(kept, &deadline)).await.unwrap_or_else(|reason| Err(reason.into()))
        });
        loop {
            tokio::select! {
                result = &mut attempt => return Some(result),
                request = self.queue.recv() => self.accept(request?),
            }
        }
    }

    fn accept(&mut self, request: Request) {
        let waiting = Waiting {
            request,
            sent: false,
            parts: Vec::new(),
        };
        self.waiting.insert(waiting.request.id, waiting);
    }

    /// 主機不記得之前的 session:訂閱都沒了;請求重新送,只有送過而不可重送的不知道做了沒有,以錯誤結束。
    fn start_over(&mut self) {
        self.streams.clear();
        self.shells.clear();
        for (id, mut waiting) in std::mem::take(&mut self.waiting) {
            if waiting.sent && waiting.request.effect == Effect::Once {
                let _ = waiting.request.reply.send(Err(Error::OutcomeUnknown));
            } else {
                waiting.sent = false;
                waiting.parts.clear();
                self.waiting.insert(id, waiting);
            }
        }
    }

    async fn tell(&mut self, tell: Tell, link: &mut Link) -> Result<(), Loss> {
        if self.streams.contains_key(&tell.stream) {
            link.send(tell.text).await
        } else {
            Ok(())
        }
    }

    async fn pass_on(&mut self, link: &mut Link) -> Result<(), Loss> {
        while let Ok(tell) = self.told.try_recv() {
            self.tell(tell, link).await?;
        }
        Ok(())
    }

    /// 不要這個訂閱了:送完給它的訊息,再請主機停止。登入 Shell 的只說是哪個 Shell,又接了一次時不能送,會停掉新的。
    async fn leave(&mut self, id: u64, link: &mut Link) -> Result<(), Loss> {
        self.pass_on(link).await?;
        let close = self.streams.remove(&id).and_then(|stream| stream.close);
        match close {
            Some(close) if self.streams.values().all(|other| other.close.as_ref() != Some(&close)) => link.send(close).await,
            _ => Ok(()),
        }
    }

    /// 主機只把一個登入 Shell 接給一條連線一次:之前接著的那個訂閱就此結束。剛開的這時才知道識別碼,才能請主機放開。
    /// 等的人已經放棄時沒有人會放開它,回這個訂閱,馬上離開。
    fn follow_shell(&mut self, shell: String, id: u64) -> Option<u64> {
        let detach = ClientMessage::ShellDetach(ShellDetach { shell_id: shell.clone() });
        let close = serde_json::to_string(&detach).ok();
        let id_of_shell = shell.clone();
        if let Some(before) = self.shells.insert(shell, id)
            && before != id
            && let Some(replaced) = self.streams.remove(&before)
        {
            let _ = replaced.pushes.try_send(shells::attached_again(id_of_shell));
        }
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.close = close;
            return None;
        }
        let (pushes, _) = mpsc::channel(1);
        self.streams.insert(id, Subscription { pushes, close });
        Some(id)
    }

    /// 把主機送來的交給等它的人;回來不及處理或沒有人要而該離開的訂閱。
    fn answer(&mut self, text: String) -> Option<u64> {
        let envelope: Envelope = serde_json::from_str(&text).ok()?;
        if envelope.kind == "request.accepted" {
            return None;
        }
        if let Some(id) = envelope.request_id {
            let id = id.parse().ok()?;
            if let Some(shell) = envelope.shell_id
                && let Some(unwanted) = self.follow_shell(shell, id)
            {
                return Some(unwanted);
            }
            if matches!(envelope.kind.as_str(), "pane.terminal.replay.chunk" | "shell.attach.result") {
                self.waiting.get_mut(&id)?.parts.push(text);
                return None;
            }
            let mut waiting = self.waiting.remove(&id)?;
            if envelope.kind == "error" {
                self.streams.remove(&id);
            }
            waiting.parts.push(text);
            let _ = waiting.request.reply.send(Ok(waiting.parts));
            return None;
        }
        let id = match envelope.shell_id {
            Some(shell) => *self.shells.get(&shell)?,
            None => envelope.stream_id?.parse().ok()?,
        };
        let push = serde_json::from_str(&text).ok()?;
        self.streams.get(&id)?.pushes.try_send(push).err().map(|_| id)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use futures_util::{FutureExt, SinkExt, StreamExt};
    use purrdr_protocol::{ConversationTodo, TabClose};
    use purrdr_relay_wire::frame::Frame;
    use purrdr_relay_wire::pairing_wire::host_fingerprint;
    use purrdr_relay_wire::resume::{ResumeRequest, reply_json};
    use serde_json::{Value, json};
    use tokio_tungstenite::tungstenite::Message;

    use super::*;
    use crate::agent_activation::{ActivationItemKind, ActivationItemState, ActivationProblem};
    use crate::connector::tests::plaintext;
    use crate::connector::{BoxFuture, Connector, Dial, DialError, Incoming, Wire};
    use crate::credentials::{Access, Credentials, RelayAccess};
    use crate::pairing::tests::{Far, HostChannel, HostKeys, UP, client, host_keys, wire};
    use crate::suggestions::SuggestionChange;
    use crate::todos::{Todo, TodoStatus, Todos};
    use crate::{
        AgentRequest, ChatStatus, Client, Completeness, ConnectionStatus, ConversationChange, HostRelayState, LastConnected, NewDeviceChange, NewDeviceEnd,
        PermissionMode, RequestChange, RequestContent, SwitchOutcome, UpdateFailure, UpdateOutcome, UpdateProgress,
    };

    const APP_KEY: &str = "b0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";
    const APP_KEY_FINGERPRINT: &str = "61e60ad66e020f901974dab7da02ca5f848e8196c60bb1946e484101e6574303";
    const ROOM: &str = "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd";
    const TOKEN: &str = "device-token-value";

    fn credentials(fingerprint: String) -> Credentials {
        let relay = RelayAccess {
            relay_url: "https://relay.example".to_owned(),
            room: ROOM.to_owned(),
            host_fingerprint: fingerprint,
            app_key: APP_KEY.to_owned(),
        };
        Credentials {
            access: Access::Relay(relay),
            device_token: TOKEN.to_owned(),
        }
    }

    /// 中繼服務:每次撥號交出一條新的線;先用完排好的拒絕。
    struct Switchboard {
        refusals: Arc<Mutex<VecDeque<DialError>>>,
        dials: mpsc::UnboundedSender<(Instant, Option<Far>)>,
    }

    impl Connector for Switchboard {
        fn connect(&self, _: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
            let refusal = self.refusals.lock().unwrap().pop_front();
            Box::pin(async move {
                if let Some(refusal) = refusal {
                    let _ = self.dials.send((Instant::now(), None));
                    return Err(refusal);
                }
                let (near, far) = wire();
                let _ = self.dials.send((Instant::now(), Some(far)));
                Ok(near)
            })
        }
    }

    struct Relay {
        keys: HostKeys,
        refusals: Arc<Mutex<VecDeque<DialError>>>,
        dials: mpsc::UnboundedReceiver<(Instant, Option<Far>)>,
    }

    impl Relay {
        fn new() -> (Relay, Client) {
            let (sender, dials) = mpsc::unbounded_channel();
            let refusals = Arc::default();
            let board = Switchboard {
                refusals: Arc::clone(&refusals),
                dials: sender,
            };
            let keys = host_keys();
            (Relay { keys, refusals, dials }, Client::with_connector(Arc::new(board)))
        }

        fn credentials(&self) -> Credentials {
            credentials(host_fingerprint(&self.keys.public))
        }

        fn refuse(&self, refusals: impl IntoIterator<Item = DialError>) {
            self.refusals.lock().unwrap().extend(refusals);
        }

        async fn dialed(&mut self) -> Instant {
            self.dials.recv().await.unwrap().0
        }

        async fn line(&mut self) -> (Instant, Far) {
            loop {
                if let (at, Some(far)) = self.dials.recv().await.unwrap() {
                    return (at, far);
                }
            }
        }

        /// 接起下一次連線,走到主機收到接回請求。
        async fn answer(&mut self) -> Host {
            let (at, far) = self.line().await;
            let mut channel = far.accept(&self.keys).await;
            assert!(channel.receive().await == Frame::Auth(TOKEN.to_owned()), "第一個加密訊息是裝置權杖");
            let Frame::Resume(asked) = channel.receive().await else {
                panic!("權杖之後緊接著接回請求");
            };
            Host {
                channel,
                asked,
                at,
                heard: 0,
                said: 0,
            }
        }

        /// 一段時間內都沒有再撥號。
        async fn stays_quiet(&mut self) {
            sleep(Duration::from_secs(600)).await;
            assert!(self.dials.try_recv().is_err(), "不該再連");
        }
    }

    /// 等不到就失敗,不要一直等下去。
    async fn soon<T>(expected: impl Future<Output = T>) -> T {
        timeout(Duration::from_secs(900), expected).await.expect("一直沒有發生")
    }

    /// 主機這一側的一條連線。
    struct Host {
        channel: HostChannel,
        asked: ResumeRequest,
        at: Instant,
        heard: u64,
        said: u64,
    }

    impl Host {
        async fn resumes(&mut self, before: &Host) {
            assert_eq!(self.asked.session_id, before.asked.session_id);
            assert_eq!(self.asked.last_received_seq, before.said, "回報收到哪裡");
            (self.heard, self.said) = (before.heard, before.said);
            self.channel.send(Frame::ResumeReply(reply_json(true, self.heard))).await;
        }

        async fn starts_over(&mut self) {
            self.starts_over_at("0.30.0", &["conversation_channel"]).await;
        }

        async fn starts_over_at(&mut self, version: &str, features: &[&str]) {
            self.greets(json!({"host_service_version": version, "features": features})).await;
        }

        /// 不接回,打招呼時另外說這些。
        async fn greets(&mut self, told: Value) {
            self.channel.send(Frame::ResumeReply(reply_json(false, 0))).await;
            let hello = self.request().await;
            assert_eq!(hello["type"], "hello");
            let mut welcome = welcome(&hello["request_id"]);
            welcome.as_object_mut().unwrap().extend(told.as_object().unwrap().clone());
            self.reply(welcome).await;
        }

        /// 下一個請求以 herdr 不能用回應;回那個請求的種類。
        async fn meets_herdr_that_is(&mut self, state: &str) -> String {
            let asked = self.request().await;
            self.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "herdr_unavailable", "herdr_state": state, "message": ""}))
                .await;
            asked["type"].as_str().unwrap().to_owned()
        }

        /// 下一則有序號的訊息,略過 ack。
        async fn request(&mut self) -> Value {
            loop {
                let frame = soon(self.channel.receive()).await;
                match frame {
                    Frame::Sequenced { seq, text } => {
                        self.heard += 1;
                        assert_eq!(seq, self.heard);
                        return serde_json::from_str(&text).unwrap();
                    }
                    Frame::Ack(_) | Frame::Pong => {}
                    other => panic!("應該是有序號的訊息:{other:?}"),
                }
            }
        }

        async fn say(&mut self, seq: u64, message: &Value) {
            self.channel
                .send(Frame::Sequenced {
                    seq,
                    text: message.to_string(),
                })
                .await;
        }

        async fn reply(&mut self, message: Value) {
            self.said += 1;
            self.say(self.said, &message).await;
        }

        async fn relay_closes(&self, code: Option<u16>) {
            self.channel.far.to_client.send(Incoming::Closed(code)).await.unwrap();
        }
    }

    fn welcome(request_id: &Value) -> Value {
        json!({
            "type": "welcome", "request_id": request_id, "protocol_version": 1, "host_service_version": "0.30.0",
            "herdr": {"version": "0.9.5", "protocol": 1, "capabilities": []}, "read_only": false,
            "features": []
        })
    }

    fn agents(asked: &Value, status: &str) -> Value {
        let agent = json!({"pane_id": "p", "workspace_id": "w", "tab_id": "t", "status": status});
        json!({"type": "agents.list.result", "request_id": asked["request_id"], "workspaces": [], "agents": [agent]})
    }

    fn close(code: u16) -> Frame {
        Frame::Close { code, reason: String::new() }
    }

    async fn connected() -> (Relay, Arc<Connection>, Host) {
        connected_to("0.30.0").await
    }

    async fn connected_to(version: &str) -> (Relay, Arc<Connection>, Host) {
        connected_with(version, &["conversation_channel"]).await
    }

    /// 不讀最後一句的主機。
    async fn connected_without_last_messages() -> (Relay, Arc<Connection>, Host) {
        connected_with("0.30.0", &[]).await
    }

    async fn connected_with(version: &str, features: &[&str]) -> (Relay, Arc<Connection>, Host) {
        connected_to_one_that_says(json!({"host_service_version": version, "features": features})).await
    }

    async fn connected_to_one_that_says(told: Value) -> (Relay, Arc<Connection>, Host) {
        let (mut relay, client) = Relay::new();
        let credentials = relay.credentials();
        let connecting = tokio::spawn(async move { client.connect(&credentials).await });
        let mut host = relay.answer().await;
        assert_eq!(host.asked.last_received_seq, 0);
        host.greets(told).await;
        (relay, Arc::new(connecting.await.unwrap().unwrap()), host)
    }

    fn list(connection: &Arc<Connection>) -> JoinHandle<Result<Vec<Chat>, Error>> {
        let connection = connection.clone();
        tokio::spawn(async move { connection.chats().await })
    }

    fn close_tab(connection: &Arc<Connection>) -> JoinHandle<Result<ServerMessage, Error>> {
        let connection = connection.clone();
        let message = |request_id| {
            ClientMessage::TabClose(TabClose {
                request_id,
                tab_id: "t".to_owned(),
            })
        };
        tokio::spawn(async move { connection.host.request(message).await })
    }

    /// 真的 WebSocket 後面的主機:依序接起 `lines` 條連線,各自走完才接下一條。結束時回送給 client 與從它收到的內容有多少。
    async fn relay_over_tcp(lines: usize) -> (Relay, Credentials, JoinHandle<(u64, u64)>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, dials) = mpsc::unbounded_channel();
        let serving = tokio::spawn(async move {
            let (mut to_client, mut from_client) = (0, 0);
            for _ in 0..lines {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                let (Wire { mut incoming, outgoing }, far) = wire();
                sender.send((Instant::now(), Some(far))).unwrap();
                let mut is_open = true;
                loop {
                    tokio::select! {
                        said = incoming.recv(), if is_open => {
                            let message = match said {
                                Some(Incoming::Text(text)) => Message::text(text),
                                Some(Incoming::Binary(bytes)) => Message::binary(bytes),
                                Some(Incoming::Ping) => Message::Ping(Vec::new().into()),
                                Some(Incoming::Closed(_)) | None => {
                                    is_open = false;
                                    let _ = socket.close(None).await;
                                    continue;
                                }
                            };
                            to_client += if message.is_ping() { 0 } else { message.len() as u64 };
                            socket.send(message).await.unwrap();
                        }
                        heard = socket.next() => match heard {
                            Some(Ok(Message::Binary(bytes))) => {
                                from_client += bytes.len() as u64;
                                let _ = outgoing.send(bytes.to_vec()).await;
                            }
                            Some(Ok(_)) => {}
                            Some(Err(_)) | None => break,
                        },
                    }
                }
            }
            (to_client, from_client)
        });
        let relay = Relay {
            keys: host_keys(),
            refusals: Arc::default(),
            dials,
        };
        let mut credentials = relay.credentials();
        if let Access::Relay(access) = &mut credentials.access {
            access.relay_url = format!("https://127.0.0.1:{port}");
        }
        (relay, credentials, serving)
    }

    async fn status(listed: JoinHandle<Result<Vec<Chat>, Error>>) -> ChatStatus {
        listed.await.unwrap().unwrap()[0].status
    }

    #[tokio::test(start_paused = true)]
    async fn the_greeting_accepts_a_host_without_herdr_and_the_current_error_codes_and_claims_nothing_else() {
        let (mut relay, client) = Relay::new();
        let credentials = relay.credentials();
        tokio::spawn(async move { client.connect(&credentials).await });
        let mut host = relay.answer().await;
        host.channel.send(Frame::ResumeReply(reply_json(false, 0))).await;
        let hello = host.request().await;
        assert_eq!(
            hello,
            json!({"type": "hello", "request_id": hello["request_id"], "protocol_version": 1, "app_version": "0.56.0", "accepts_herdr_state": true})
        );
    }

    #[tokio::test]
    async fn traffic_is_what_went_over_every_line_and_can_be_read_after_the_connection_is_gone() {
        let (mut relay, credentials, serving) = relay_over_tcp(2).await;
        let client = Client::with_connector(Arc::new(plaintext()));
        let connecting = tokio::spawn(async move { client.connect(&credentials).await });
        let mut host = relay.answer().await;
        host.starts_over().await;
        let connection = Arc::new(connecting.await.unwrap().unwrap());
        let meter = connection.traffic_meter();
        let greeted = connection.traffic();
        assert!(greeted.received > 0 && greeted.sent > 0, "{greeted:?}");

        let listed = list(&connection);
        host.request().await;
        host.heard -= 1;
        host.relay_closes(None).await;
        let mut again = relay.answer().await;
        again.resumes(&host).await;
        let asked = again.request().await;
        again.reply(agents(&asked, "working")).await;
        assert_eq!(status(listed).await, ChatStatus::Working);
        let listened = meter.read();
        assert!(listened.received > greeted.received && listened.sent > greeted.sent, "{greeted:?} {listened:?}");

        Arc::into_inner(connection).unwrap().close().await;
        let (to_client, from_client) = soon(serving).await.unwrap();
        let last = meter.read();
        assert_eq!((last.received, last.sent), (to_client, from_client));
    }

    #[tokio::test(start_paused = true)]
    async fn agent_messages_are_only_accepted_when_asked_for_and_an_older_host_is_not_an_error() {
        let (mut relay, client) = Relay::new();
        let credentials = relay.credentials();
        let connecting = tokio::spawn(async move { client.reading_agent_messages().connect(&credentials).await });
        let mut host = relay.answer().await;
        host.channel.send(Frame::ResumeReply(reply_json(false, 0))).await;
        let hello = host.request().await;
        assert_eq!(
            (
                &hello["accepts_agent_messages"],
                hello.get("accepts_agent_sources"),
                hello.get("accepts_agent_source_controls")
            ),
            (&json!(true), None, None),
            "{hello}"
        );
        let mut welcome = welcome(&hello["request_id"]);
        welcome["host_service_version"] = json!("0.29.0");
        welcome["features"] = json!(["conversation_channel"]);
        host.reply(welcome).await;
        assert!(connecting.await.unwrap().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn what_an_older_host_does_not_know_is_not_sent() {
        for (version, workspaces, new_chats) in [
            ("0.16.9", false, false),
            ("0.17.0", true, false),
            ("0.22.0-beta.3", true, false),
            ("0.22.0", true, true),
            ("0.100.0-beta.1", true, true),
            ("unknown", false, false),
        ] {
            let (_relay, connection, mut host) = connected_to(version).await;
            assert_eq!(connection.supports(Capability::Workspaces), workspaces, "{version}");
            assert_eq!(connection.supports(Capability::NewChats), new_chats, "{version}");
            if !workspaces {
                assert_eq!(connection.workspaces().await, Err(Error::HostTooOld), "{version}");
            }
            if !new_chats {
                assert_eq!(connection.agents().await, Err(Error::HostTooOld), "{version}");
            }
            let _listing = list(&connection);
            assert_eq!(host.request().await["type"], "agents.list", "{version}:前面的都沒送");
            assert!(timeout(Duration::from_secs(1), host.channel.receive()).await.is_err(), "{version}");
        }
    }

    /// 到目前為止什麼都沒送給主機。
    async fn nothing_was_sent(connection: &Arc<Connection>, host: &mut Host) {
        let listing = list(connection);
        assert_eq!(host.request().await["type"], "agents.list");
        assert!(timeout(Duration::from_secs(1), host.channel.receive()).await.is_err());
        listing.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn tabs_are_not_changed_on_a_host_that_cannot() {
        let tab = crate::TabId::from("t".to_owned());
        let (_relay, connection, mut host) = connected_to("0.13.0").await;
        assert_eq!(connection.rename_tab(&tab, "帳本").await, Err(Error::HostTooOld));
        assert_eq!(connection.close_tab(&tab).await, Err(Error::HostTooOld.into()));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_to("0.14.9").await;
        assert_eq!(connection.close_tab(&tab).await, Err(Error::HostTooOld.into()), "改名比關閉早有");
        let renaming = tokio::spawn({
            let connection = connection.clone();
            async move { connection.rename_tab(&tab, "帳本").await }
        });
        let asked = host.request().await;
        assert_eq!(asked["type"], "tab.rename");
        host.reply(json!({"type": "tab.rename.result", "request_id": asked["request_id"]})).await;
        assert_eq!(renaming.await.unwrap(), Ok(()));

        let (_relay, connection, _host) = connected_to("0.15.0").await;
        assert!(connection.supports(Capability::CloseTab));
    }

    #[tokio::test(start_paused = true)]
    async fn other_sources_are_only_asked_of_a_host_that_lists_them() {
        let (_relay, connection, mut host) = connected().await;
        assert_eq!(connection.other_chats().await, Err(Error::HostTooOld));
        assert_eq!(connection.watch_other_chats().next().await, Some(Err(Error::HostTooOld)));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn what_this_version_does_not_know_about_a_source_is_left_out() {
        let (_relay, connection, mut host) = connected_with("0.40.0", &["agent_sources"]).await;
        let answering = async {
            let asked = host.request().await;
            let mut listed = agents(&asked, "later");
            listed["agent_sources"] = json!([{"id": "later-tool", "name": "Later", "state": "later"}]);
            let mut elsewhere = listed["agents"][0].clone();
            elsewhere["source"] = json!("later-tool");
            elsewhere["capabilities"] = json!(["later", "stop"]);
            listed["agents"].as_array_mut().unwrap().push(elsewhere);
            host.reply(listed).await;
        };
        let (listed, ()) = tokio::join!(connection.other_chats(), answering);
        let listed = listed.unwrap();
        assert_eq!(listed.sources[0].state, crate::SourceState::Unknown);
        assert_eq!(listed.chats.len(), 1, "herdr 的不在裡面");
        let chat = &listed.chats[0];
        assert_eq!((chat.status, chat.source_name.as_str()), (ChatStatus::Unknown, "later-tool"));
        assert_eq!((chat.abilities.as_slice(), &chat.conversation), ([crate::Ability::Stop].as_slice(), &None));

        for (code, expected) in [
            ("herdr_unavailable", Ok(crate::OtherChats::default())),
            ("herdr_capability_missing", Ok(crate::OtherChats::default())),
            ("internal_error", Err(Error::HostBusy)),
        ] {
            let answering = async {
                let asked = host.request().await;
                host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": code, "herdr_state": "not_running", "message": ""}))
                    .await;
            };
            let (listed, ()) = tokio::join!(connection.other_chats(), answering);
            assert_eq!(listed, expected, "沒有設定其他來源時,讀不到 herdr 的錯誤和它們無關");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn usage_of_other_chats_is_not_asked_of_a_host_without_it_and_nothing_known_is_not_zero() {
        for features in [&["agent_sources"][..], &["agent_sources", "agent_source_usage"]] {
            let (_relay, connection, mut host) = connected_with("0.40.0", features).await;
            let answering = async {
                let asked = host.request().await;
                let mut listed = agents(&asked, "idle");
                listed["agent_sources"] = json!([{"id": "later-tool", "name": "Later", "state": "available"}]);
                let chat = &mut listed["agents"][0];
                (chat["source"], chat["capabilities"], chat["conversation"]) = (json!("later-tool"), json!(["read"]), json!("ref"));
                chat["agent"] = json!("codex");
                host.reply(listed).await;
            };
            let (listed, ()) = tokio::join!(connection.other_chats(), answering);
            let chat = listed.unwrap().chats.remove(0);
            if features.len() == 1 {
                assert_eq!(connection.other_plan_usage(&chat).await, Err(Error::HostTooOld));
                assert_eq!(connection.refresh_other_plan_usage(&chat).await, Err(Error::HostTooOld));
                assert_eq!(connection.other_context_usage(&chat).await, Err(Error::HostTooOld));
                nothing_was_sent(&connection, &mut host).await;
                continue;
            }
            let answering = async {
                let asked = host.request().await;
                assert_eq!((&asked["type"], &asked["pane_id"]), (&json!("usage.codex"), &json!(chat.id.0)));
                for _ in 0..5 {
                    tokio::time::sleep(Duration::from_secs(20)).await;
                    host.channel.send(Frame::Ping).await;
                }
                host.reply(json!({"type": "usage.codex.result", "request_id": asked["request_id"], "captured_at": "2026-12-05T00:00:00Z", "periods": []}))
                    .await;
            };
            let (usage, ()) = tokio::join!(connection.other_plan_usage(&chat), answering);
            assert_eq!(usage, Err(Error::UsageUnavailable));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_another_app_does_not_take_is_not_a_connection_problem() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["agent_requests", "agent_sources"]).await;
        let approval = requests::request(serde_json::from_value(asks_to_run(None)).unwrap(), true).id;
        for (code, expected) in [
            ("agent_action_unsupported", Error::ActionUnsupported),
            ("agent_action_refused", Error::ActionRefused),
        ] {
            let answering = async {
                let asked = host.request().await;
                host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": code, "message": ""}))
                    .await;
            };
            let (answered, ()) = tokio::join!(connection.answer_approval(&approval, Decision::AllowOnce), answering);
            assert_eq!(answered, Err(expected), "{code}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn every_ade_the_host_reports_is_listed_in_its_order() {
        use crate::AdeState as State;
        let (_relay, connection, mut host) = connected().await;
        assert_eq!(connection.ades().await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_with("0.40.0", &["ade_status"]).await;
        let cases = [
            (
                "兩個都有",
                vec![("herdr", "available", State::Available), ("orca", "available", State::Available)],
            ),
            (
                "只有 herdr",
                vec![("herdr", "available", State::Available), ("orca", "not_installed", State::NotInstalled)],
            ),
            (
                "只有 Orca",
                vec![("herdr", "not_installed", State::NotInstalled), ("orca", "available", State::Available)],
            ),
            (
                "Orca 還沒配對",
                vec![("herdr", "not_running", State::NotRunning), ("orca", "not_paired", State::NotPaired)],
            ),
            (
                "都沒有",
                vec![("herdr", "not_installed", State::NotInstalled), ("orca", "not_installed", State::NotInstalled)],
            ),
            (
                "其他狀態與第三種 ADE",
                vec![
                    ("herdr", "unknown", State::Unknown),
                    ("orca", "reconnect_required", State::ReconnectRequired),
                    ("third", "unsupported_version", State::UnsupportedVersion),
                    ("fourth", "later", State::Unknown),
                ],
            ),
        ];
        for (situation, ades) in cases {
            let answering = async {
                let asked = host.request().await;
                assert_eq!(asked["type"], "ade.status");
                let ades: Vec<Value> = ades
                    .iter()
                    .map(|(id, state, _)| json!({"id": id, "name": id, "state": state, "version": "1.2"}))
                    .collect();
                host.reply(json!({"type": "ade.status.result", "request_id": asked["request_id"], "ades": ades}))
                    .await;
            };
            let (listed, ()) = tokio::join!(connection.ades(), answering);
            let listed = listed.unwrap();
            let listed: Vec<_> = listed.iter().map(|ade| (ade.id.as_str(), ade.state, ade.version.as_deref())).collect();
            let expected: Vec<_> = ades.iter().map(|(id, _, state)| (*id, *state, Some("1.2"))).collect();
            assert_eq!(listed, expected, "{situation}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn kinds_and_ways_it_does_not_know_are_not_errors() {
        use crate::{AdeSetup, CannotCreateReason, CreatableKind};
        let (_relay, connection, mut host) = connected_with("0.40.0", &["ade_status"]).await;
        assert_eq!(connection.creations().await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_with("0.40.0", &["ade_status", "ade_creates"]).await;
        let answering = async {
            let asked = host.request().await;
            assert_eq!(asked["type"], "ade.status");
            let ades = json!([
                {"id": "third", "name": "Third", "state": "available", "creates": ["canvas", "bot", "chat"],
                 "cannot_create": [{"kind": "canvas", "reason": "turned_off"}, {"kind": "project", "reason": "later"}], "setup": "later"},
                {"id": "fourth", "name": "Fourth", "state": "not_paired"},
            ]);
            host.reply(json!({"type": "ade.status.result", "request_id": asked["request_id"], "ades": ades}))
                .await;
        };
        let (listed, ()) = tokio::join!(connection.creations(), answering);
        let listed = listed.unwrap();
        assert_eq!(listed[0].creates, [CreatableKind::Bot, CreatableKind::Chat], "照主機的順序");
        let refused: Vec<_> = listed[0].cannot_create.iter().map(|refused| (refused.kind, refused.reason)).collect();
        assert_eq!(refused, [(CreatableKind::Project, CannotCreateReason::Unknown)]);
        assert_eq!(listed[0].setup, AdeSetup::Unknown);
        assert_eq!((listed[1].creates.len(), listed[1].setup), (0, AdeSetup::Unknown));
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_does_not_answer_is_told_apart_from_a_lost_connection() {
        let (_relay, connection, mut host) = connected_with("0.40.0", &["ade_status"]).await;
        let still_there = async {
            host.request().await;
            host.channel.send(Frame::Ping).await;
        };
        let (listed, ()) = tokio::join!(connection.ades(), still_there);
        assert_eq!(listed, Err(Error::HostBusy), "連著,主機沒有回答");

        let unusable = async {
            let asked = host.request().await;
            host.reply(json!({"type": "tab.close.result", "request_id": asked["request_id"]})).await;
        };
        let (listed, ()) = tokio::join!(connection.ades(), unusable);
        assert_eq!(listed, Err(Error::HostBusy), "回應種類不對");

        assert_eq!(connection.ades().await, Err(Error::ConnectionFailed), "一點聲音都沒有,還沒判定斷線");
        connection.host.trouble.set(ConnectionStatus::Reconnecting(Error::HostBusy));
        assert_eq!(connection.ades().await, Err(Error::ConnectionFailed), "重新連線時主機忙");
        connection.host.trouble.set(ConnectionStatus::Connected);

        host.relay_closes(None).await;
        while connection.host.trouble.get().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(connection.ades().await, Err(connection.host.trouble.get().unwrap()));
    }

    #[tokio::test(start_paused = true)]
    async fn workspaces_are_not_changed_on_a_host_that_cannot() {
        let workspace = WorkspaceId::from("w".to_owned());
        let (_relay, connection, mut host) = connected_to("0.6.0").await;
        assert_eq!(connection.rename_workspace(&workspace, "帳本").await, Err(Error::HostTooOld));
        assert_eq!(connection.close_workspace(&workspace).await, Err(Error::HostTooOld.into()));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_to("0.6.1").await;
        let renaming = tokio::spawn(async move { connection.rename_workspace(&workspace, "帳本").await });
        let asked = host.request().await;
        assert_eq!(asked["type"], "workspace.rename");
        host.reply(json!({"type": "workspace.rename.result", "request_id": asked["request_id"]})).await;
        assert_eq!(renaming.await.unwrap(), Ok(None), "主機沒說用了什麼名稱");
    }

    #[tokio::test(start_paused = true)]
    async fn only_an_agent_in_a_pane_on_a_host_that_checks_the_session_is_force_stopped() {
        let (_relay, connection, mut host) = connected_to("0.6.9").await;
        let listing = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "working")).await;
        let chat = listing.await.unwrap().unwrap().remove(0);
        assert_eq!(connection.force_stop(&chat).await, Err(Error::HostTooOld), "舊主機不看 session 就送");
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_to("0.7.0").await;
        let elsewhere = async {
            let asked = host.request().await;
            let mut listed = agents(&asked, "working");
            listed["agents"][0]["source"] = json!("orca");
            host.reply(listed).await;
        };
        let (refused, ()) = tokio::join!(connection.force_stop(&chat), elsewhere);
        assert_eq!(refused, Err(Error::ActionUnsupported));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_worktree_is_not_created_on_a_host_that_cannot() {
        let (_relay, connection, mut host) = connected_to("0.6.0").await;

        let refused = connection.create_worktree(&WorkspaceId::from("w".to_owned()), "feature").await.unwrap_err();

        assert_eq!(refused.reason, Error::HostTooOld);
        nothing_was_sent(&connection, &mut host).await;
        let (_relay, connection, mut host) = connected_to("0.6.1").await;
        assert!(connection.supports(Capability::Worktrees));
        let workspace = Workspace {
            id: WorkspaceId::from("w".to_owned()),
            name: String::new(),
            tabs: Vec::new(),
        };
        assert_eq!(connection.git_project(&workspace).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_only_lists_sessions_of_one_folder_is_told_apart() {
        let (_relay, connection, mut host) = connected_to("0.6.9").await;
        assert_eq!(connection.sessions_in("/a").await.unwrap_err(), Error::HostTooOld);
        assert_eq!(connection.recent_sessions().await.unwrap_err(), Error::HostTooOld);
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_to("0.7.0").await;
        assert!(connection.supports(Capability::FolderSessions) && !connection.supports(Capability::AllSessions));
        assert_eq!(connection.recent_sessions().await.unwrap_err(), Error::HostTooOld);
        let listing = tokio::spawn({
            let connection = connection.clone();
            async move { connection.sessions_in("/a").await }
        });
        for (kind, modified) in [("claude", "2025-11-20T00:00:00Z"), ("codex", "2025-11-21T00:00:00Z")] {
            let asked = host.request().await;
            assert_eq!(
                (&asked["type"], &asked["cwd"], &asked["agent_kind"]),
                (&json!("sessions.list"), &json!("/a"), &json!(kind))
            );
            let sessions = json!([{"id": kind, "modified": modified}]);
            host.reply(json!({"type": "sessions.list.result", "request_id": asked["request_id"], "sessions": sessions}))
                .await;
        }
        let listed = listing.await.unwrap().unwrap().sessions;
        let listed: Vec<_> = listed.iter().map(|session| (session.agent.as_str(), session.folder.as_deref())).collect();
        assert_eq!(listed, [("codex", Some("/a")), ("claude", Some("/a"))], "舊主機不說種類與資料夾");
    }

    #[tokio::test(start_paused = true)]
    async fn folders_and_launch_options_are_not_asked_of_a_host_without_them() {
        let (_relay, connection, mut host) = connected_to("0.11.9").await;
        let claude = AgentKind::from("claude".to_owned());

        assert_eq!(connection.folders(Some("/a")).await.unwrap_err(), Error::HostTooOld);
        assert_eq!(connection.folders(None).await.unwrap_err(), Error::HostTooOld);
        assert_eq!(connection.launch_options(&claude).await.unwrap_err(), Error::HostTooOld);

        nothing_was_sent(&connection, &mut host).await;
        let (_relay, connection, _host) = connected_to("0.12.0").await;
        assert!(connection.supports(Capability::Folders) && !connection.supports(Capability::LaunchOptions));
        assert_eq!(connection.folders(None).await.unwrap_err(), Error::FolderUnreadable, "主機沒說家目錄在哪裡");
    }

    #[tokio::test(start_paused = true)]
    async fn launch_options_wait_as_long_as_the_host_does() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["agent_launch_options"]).await;
        let asking = tokio::spawn(async move { connection.launch_options(&AgentKind::from("agy".to_owned())).await });
        let asked = host.request().await;
        assert_eq!(asked["type"], "agent.launch_options");

        tokio::time::sleep(Duration::from_secs(25)).await;
        host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "launch_options_unsupported", "message": ""}))
            .await;

        assert_eq!(asking.await.unwrap().unwrap_err(), Error::OptionsUnavailable);
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_is_not_started_without_the_model_that_was_chosen() {
        let (_relay, connection, mut host) = connected().await;
        let tab = half_created_tab(&connection, &mut host).await;
        let model = crate::LaunchModel {
            id: "opus".to_owned(),
            name: "Opus".to_owned(),
            efforts: Vec::new(),
            default_effort: None,
        };
        let launch = AgentLaunch::new(&tab, &AgentKind::from("claude".to_owned())).unwrap();
        let chosen = launch.with_options(Some(&model), None).unwrap();

        assert!(matches!(connection.start_agent(&chosen).await, Err(Error::HostTooOld)));

        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_does_not_list_permission_modes_is_not_given_one() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["agent_launch_options"]).await;
        let claude = AgentKind::from("claude".to_owned());
        let tab = half_created_tab(&connection, &mut host).await;

        assert_eq!(connection.permission_modes(&claude).await, Err(Error::HostTooOld));
        let launch = AgentLaunch::new(&tab, &claude).unwrap();
        let unavailable = launch.clone().with_permission_mode(Some(PermissionMode::DontAsk));
        assert!(matches!(unavailable, Err(Error::OptionNotOffered)));
        let chosen = launch.with_permission_mode(Some(PermissionMode::Plan)).unwrap();
        assert!(matches!(connection.start_agent(&chosen).await, Err(Error::HostTooOld)));

        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn controls_are_not_asked_of_a_host_without_them() {
        let (_relay, connection, mut host) = connected().await;
        let listing = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "idle")).await;
        let chat = listing.await.unwrap().unwrap().remove(0);
        assert_eq!(connection.controls(&chat).await, Err(Error::HostTooOld));
        let plan = Switch::PermissionMode(PermissionMode::Plan);
        assert_eq!(connection.switch(&chat, &plan).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_with("0.30.0", &["agent_controls", "agent_controls_switch"]).await;
        assert_eq!(connection.switch(&chat, &Switch::Ultracode(true)).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_creation_whose_answer_was_lost_is_not_sent_again_by_itself() {
        let (mut relay, connection, mut host) = connected_with("0.40.0", &["agent_source_create"]).await;
        let source = SourceId::from("seedling".to_owned());
        let bot = NewBot::new(&source, "a", &AgentKind::from("claude".to_owned())).unwrap();
        let lost = async {
            let asked = host.request().await;
            assert_eq!(asked["type"], "agent_source.create");
            host.relay_closes(None).await;
            let mut host = relay.answer().await;
            host.starts_over_at("0.40.0", &["agent_source_create"]).await;
            (host, asked["idempotency_key"].clone())
        };
        let (created, (mut host, key)) = tokio::join!(connection.create_bot(&bot), lost);
        assert_eq!(created, Err(Error::OutcomeUnknown));
        nothing_was_sent(&connection, &mut host).await;

        let answering = async {
            let asked = host.request().await;
            assert_eq!(asked["idempotency_key"], key, "再送同一個時主機認得");
            host.reply(json!({"type": "agent_source.create.result", "request_id": asked["request_id"], "outcome": "created", "conversation": "seedling:1"}))
                .await;
        };
        let (created, ()) = tokio::join!(connection.create_bot(&bot), answering);
        assert_eq!(created.unwrap(), BotChat::Opened(ChatId("seedling:1".to_owned())));

        for (told, expected) in [(json!(true), BotChat::NotOpened), (Value::Null, BotChat::NotListedYet)] {
            let answering = async {
                let asked = host.request().await;
                let mut created = json!({"type": "agent_source.create.result", "request_id": asked["request_id"], "outcome": "created"});
                if told == true {
                    created["chat_not_opened"] = told;
                }
                host.reply(created).await;
            };
            let (created, ()) = tokio::join!(connection.create_bot(&bot), answering);
            assert_eq!(created, Ok(expected));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn how_a_host_uses_the_relay_is_asked_only_when_it_can_tell_and_quota_is_told_apart() {
        let (_relay, connection, mut host) = connected_to("0.25.0").await;
        assert_eq!(connection.relay().await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_to("0.26.0").await;
        for (told, state, is_out_of_quota) in [
            (json!({"paired": false, "state": "disabled", "apps": 0}), HostRelayState::Disabled, false),
            (
                json!({"paired": true, "state": "waiting", "last_error": "relay_quota_exhausted", "apps": 0}),
                HostRelayState::Unavailable,
                true,
            ),
            (
                json!({"paired": true, "state": "connected", "last_error": "relay_quota_exhausted", "apps": 0}),
                HostRelayState::Connected,
                false,
            ),
            (json!({"paired": true, "state": "later-state", "apps": 0}), HostRelayState::Unavailable, false),
        ] {
            let answering = async {
                let asked = host.request().await;
                let mut reply = told.clone();
                (reply["type"], reply["request_id"]) = (json!("relay.status.result"), asked["request_id"].clone());
                host.reply(reply).await;
            };
            let (relay, ()) = tokio::join!(connection.relay(), answering);
            let relay = relay.unwrap();
            assert_eq!((relay.state, relay.is_out_of_quota, relay.usage), (state, is_out_of_quota, None), "{told}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_operating_system_of_the_host_is_unknown_when_it_does_not_say() {
        for (told, os) in [
            (json!({"host_os": "macos"}), Some(HostOs::MacOs)),
            (json!({"host_os": "linux"}), Some(HostOs::Linux)),
            (json!({"host_os": "windows"}), Some(HostOs::Windows)),
            (json!({"host_os": "from_the_future"}), None),
            (json!({}), None),
        ] {
            let (_relay, connection, _host) = connected_to_one_that_says(told.clone()).await;
            assert_eq!(connection.host_os(), os, "{told}");
        }
    }

    fn with_a_relay() -> Value {
        json!({"host_service_version": "0.30.0", "features": ["relay_access"],
               "host_identity": {"noise_public_key": APP_KEY, "signing_public_key": APP_KEY}})
    }

    #[tokio::test(start_paused = true)]
    async fn relay_credentials_are_not_asked_of_a_host_that_cannot_issue_them() {
        for (version, expected) in [
            ("0.25.0", Error::HostTooOld),
            ("0.30.0", Error::RelayNotConfigured),
            ("unknown", Error::HostTooOld),
        ] {
            let (_relay, connection, mut host) = connected_to(version).await;
            assert_eq!(relay_credentials::issue(&connection.host, TOKEN).await.unwrap_err(), expected, "{version}");
            nothing_was_sent(&connection, &mut host).await;
        }
        let mut anonymous = with_a_relay();
        anonymous["host_identity"]["noise_public_key"] = json!("zz");
        let (_relay, connection, mut host) = connected_to_one_that_says(anonymous).await;
        assert_eq!(
            relay_credentials::issue(&connection.host, TOKEN).await.unwrap_err(),
            Error::ConnectionFailed,
            "認不出主機時不換金鑰"
        );
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn relay_credentials_whose_answer_was_lost_are_not_asked_again_until_the_caller_does() {
        let (mut relay, connection, mut host) = connected_to_one_that_says(with_a_relay()).await;
        let lost = async {
            assert_eq!(host.request().await["type"], "relay.access");
            host.relay_closes(None).await;
            let mut host = relay.answer().await;
            host.greets(with_a_relay()).await;
            host
        };
        let (issued, mut host) = tokio::join!(relay_credentials::issue(&connection.host, TOKEN), lost);
        assert_eq!(issued.unwrap_err(), Error::OutcomeUnknown);
        nothing_was_sent(&connection, &mut host).await;

        let whole = json!({"type": "relay.access.result", "paired": true, "relay_url": "https://relay.example", "room_id": ROOM, "app_key": APP_KEY});
        for (field, value) in [
            ("relay_url", json!("http://relay.example")),
            ("room_id", json!("1")),
            ("app_key", Value::Null),
            ("", Value::Null),
        ] {
            let answering = async {
                let asked = host.request().await;
                let mut reply = whole.clone();
                reply["request_id"] = asked["request_id"].clone();
                if !field.is_empty() {
                    reply[field] = value;
                }
                host.reply(reply).await;
            };
            let (issued, ()) = tokio::join!(relay_credentials::issue(&connection.host, TOKEN), answering);
            if !field.is_empty() {
                assert_eq!(issued.unwrap_err(), Error::OutcomeUnknown, "{field}:舊的金鑰已經換掉了");
                continue;
            }
            let issued = issued.unwrap();
            let dial = issued.dial();
            assert_eq!(
                (dial.relay_url.as_str(), dial.room.as_str(), dial.app_key.as_str()),
                ("https://relay.example", ROOM, APP_KEY)
            );
            assert_eq!((issued.device_token(), issued.host_fingerprint()), (TOKEN, APP_KEY_FINGERPRINT));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn usage_is_not_asked_of_a_host_without_it_and_a_busy_host_is_waited_for() {
        let (_relay, connection, mut host) = connected_to("0.18.2").await;
        let listing = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "idle")).await;
        let chat = listing.await.unwrap().unwrap().remove(0);
        let codex = AgentKind::from("codex".to_owned());
        assert_eq!(connection.plan_usage(&codex).await, Err(Error::HostTooOld));
        assert_eq!(connection.refresh_plan_usage(&codex).await, Err(Error::HostTooOld));
        assert_eq!(connection.context_usage(&chat).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_to("0.19.0").await;
        assert_eq!(connection.plan_usage(&AgentKind::from("grok".to_owned())).await, Err(Error::UsageUnsupported));
        nothing_was_sent(&connection, &mut host).await;
        let asking = tokio::spawn(async move { connection.refresh_plan_usage(&codex).await });
        let asked = host.request().await;
        assert_eq!((&asked["type"], &asked["refresh"]), (&json!("usage.codex"), &json!(true)));
        tokio::time::sleep(Duration::from_secs(30)).await;
        host.reply(
            json!({"type": "usage.codex.result", "request_id": asked["request_id"], "captured_at": "2026-12-05T00:00:00Z",
            "periods": [{"kind": "later", "used_percentage": 1.0}, {"kind": "month", "used_percentage": 2.5}], "account_workspace": "Team"}),
        )
        .await;
        let usage = asking.await.unwrap().unwrap();
        assert_eq!(usage.limits.len(), 1, "不認得的週期不猜");
        assert_eq!((usage.limits[0].period, usage.limits[0].used_percentage), (crate::UsagePeriod::Month, 2.5));
        assert_eq!(usage.account, None, "沒有 email 認不出是誰的方案");
    }

    fn new_device(id: &str) -> Value {
        json!({"approval_id": id, "device_name": "新手機", "read_only": false, "requested_at": "2026-12-30T00:00:00Z", "expires_at": "2026-12-30T00:10:00Z"})
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_device_is_told_once_and_why_it_ended_is_told_apart() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["device_approval"]).await;
        let mut devices = connection.new_devices();
        let asked = host.request().await;
        assert_eq!(asked["type"], "device_approvals.subscribe");
        let stream = &asked["stream_id"];
        host.reply(json!({"type": "device_approvals.subscribe.result", "request_id": asked["request_id"], "stream_id": stream, "pending": [new_device("a")]}))
            .await;
        for id in ["a", "b", "b"] {
            host.reply(json!({"type": "device_approval.opened", "stream_id": stream, "approval": new_device(id)}))
                .await;
        }
        for (id, outcome) in [("a", "expired"), ("a", "denied"), ("b", "denied"), ("c", "approved"), ("d", "later")] {
            host.reply(json!({"type": "device_approval.closed", "stream_id": stream, "approval_id": id, "outcome": outcome}))
                .await;
        }

        let Some(Ok(NewDeviceChange::All(waiting))) = soon(devices.next()).await else {
            panic!("先給全部")
        };
        assert_eq!(waiting.len(), 1);
        assert!(matches!(soon(devices.next()).await, Some(Ok(NewDeviceChange::Waiting(device))) if device.id != waiting[0].id));
        let mut reasons = Vec::new();
        for _ in 0..4 {
            let Some(Ok(NewDeviceChange::Ended { id, reason })) = soon(devices.next()).await else {
                panic!("同一台不再給一次")
            };
            assert_eq!(id == waiting[0].id, reasons.is_empty());
            reasons.push(reason);
        }
        assert_eq!(
            reasons,
            [NewDeviceEnd::Expired, NewDeviceEnd::Denied, NewDeviceEnd::Approved, NewDeviceEnd::Unrecognized]
        );

        let interrupted = async {
            let asked = host.request().await;
            assert_eq!(
                (&asked["type"], &asked["verification_code"]),
                (&json!("device_approval.answer"), &json!("123456"))
            );
            host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "request_interrupted", "message": "x"}))
                .await;
        };
        let (answered, ()) = tokio::join!(connection.approve_new_device(&waiting[0].id, "123456"), interrupted);
        assert_eq!(answered, Err(Error::OutcomeUnknown));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn files_are_not_changed_twice_and_an_old_host_is_not_asked() {
        let paths = ["/a".to_owned(), "/b".to_owned(), "/c".to_owned()];
        let (_relay, connection, mut host) = connected().await;
        assert_eq!(connection.allowed_roots().await, Err(Error::HostTooOld));
        assert_eq!(connection.folder_contents("/a").await, Err(Error::HostTooOld));
        assert_eq!(connection.create_folder("/a", "b").await, Err(Error::HostTooOld));
        assert_eq!(connection.rename_file("/a", "b", None).await, Err(Error::HostTooOld));
        assert_eq!(connection.move_files(&paths, "/d", None).await, Err(Error::HostTooOld));
        assert_eq!(connection.copy_files(&paths, "/d", None).await, Err(Error::HostTooOld));
        assert_eq!(connection.count_files(&paths).await, Err(Error::HostTooOld));
        assert_eq!(connection.delete_files(&paths).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (mut relay, connection, mut host) = connected_with("0.30.0", &["file_management"]).await;
        for name in ["", ".", "..", "a/b", r"a\b", "a\nb"] {
            assert_eq!(connection.create_folder("/a", name).await, Err(Error::InvalidName), "{name:?}");
            assert_eq!(connection.rename_file("/a", name, None).await, Err(Error::InvalidName), "{name:?}");
        }
        nothing_was_sent(&connection, &mut host).await;

        let partly = async {
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["dry_run"]), (&json!("files.delete"), &Value::Null));
            let results = json!([{"path": "/a", "ok": true}, {"path": "/b", "ok": false, "error_code": "from_a_newer_host"}]);
            host.reply(json!({"type": "files.delete.result", "request_id": asked["request_id"], "results": results}))
                .await;
        };
        let (deleted, ()) = tokio::join!(connection.delete_files(&paths), partly);
        let results: Vec<_> = deleted.unwrap().into_iter().map(|item| item.result).collect();
        assert_eq!(results, [Ok(()), Err(Error::OutcomeUnknown), Err(Error::OutcomeUnknown)]);

        let counting = async {
            let asked = host.request().await;
            let results = json!([
                {"path": "/a", "ok": false, "error_code": "files_in_use", "deleted": {"files": 4, "directories": 1}, "remaining": {"files": 2, "directories": 3}},
                {"path": "/b", "ok": false, "error_code": "files_permission_denied", "deleted": {"files": 0, "directories": 0}},
                {"path": "/c", "ok": false, "error_code": "files_in_use"}
            ]);
            host.reply(json!({"type": "files.delete.result", "request_id": asked["request_id"], "results": results}))
                .await;
        };
        let (deleted, ()) = tokio::join!(connection.delete_files(&paths), counting);
        let told = |count: Option<crate::FileCount>| count.map(|count| (count.files, count.folders));
        let counts: Vec<_> = deleted.unwrap().iter().map(|item| (told(item.deleted), told(item.remaining))).collect();
        assert_eq!(counts, [(Some((4, 1)), Some((2, 3))), (Some((0, 0)), None), (None, None)]);

        for counts in [false, true] {
            let lost = async {
                assert_eq!(host.request().await["type"], "files.delete");
                host.relay_closes(None).await;
                let mut host = relay.answer().await;
                host.starts_over_at("0.30.0", &["file_management"]).await;
                host
            };
            let asking = async {
                if counts {
                    connection.count_files(&paths).await.unwrap_err()
                } else {
                    connection.delete_files(&paths).await.unwrap_err()
                }
            };
            let (reason, reconnected) = tokio::join!(asking, lost);
            host = reconnected;
            assert_eq!(reason, if counts { Error::NotCounted } else { Error::OutcomeUnknown });
            nothing_was_sent(&connection, &mut host).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_cannot_choose_where_a_downloaded_folder_goes_and_a_lost_upload_is_explained() {
        let folder = std::env::temp_dir().join(format!("purrdr-transfers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let (from, into) = (folder.join("from.bin"), folder.join("into"));
        std::fs::create_dir_all(&into).unwrap();
        std::fs::write(&from, vec![7; 600_000]).unwrap();
        let ask = RelayQuota::Ask;

        let (_relay, connection, mut host) = connected().await;
        assert_eq!(connection.upload_to("/a", &from, ask, None, |_| ()).await, Err(Error::HostTooOld));
        assert_eq!(connection.download_to(&into, "/a", ask, |_| ()).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (mut relay, connection, mut host) = connected_with("0.30.0", &["file_management", "folder_upload"]).await;
        let answering = async {
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["length"]), (&json!("files.download"), &json!(1)));
            host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "files_not_file", "message": ""}))
                .await;
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["path"]), (&json!("files.list"), &json!("/a/photos")));
            let entry = |name: &str, is_directory: bool| json!({"name": name, "is_directory": is_directory, "size": 1});
            let entries = json!([
                entry("..", true),
                entry("../above.txt", false),
                entry("/etc/x", false),
                entry(r"..\above.txt", false),
                entry("inside", true)
            ]);
            host.reply(json!({"type": "files.list.result", "request_id": asked["request_id"], "path": "/a/photos", "entries": entries}))
                .await;
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["path"]), (&json!("files.list"), &json!("/a/photos/inside")));
            host.reply(json!({"type": "files.list.result", "request_id": asked["request_id"], "path": "/a/photos/inside", "entries": []}))
                .await;
        };
        let (downloaded, ()) = tokio::join!(connection.download_to(&into, "/a/photos", ask, |_| ()), answering);
        let downloaded = downloaded.unwrap();
        assert_eq!((&downloaded.path, downloaded.same_name), (&into.join("photos"), None));
        let skipped: Vec<_> = downloaded.skipped.iter().map(|skipped| (skipped.path.as_str(), skipped.reason)).collect();
        let refused = crate::SkipReason::Failed(Error::InvalidName);
        assert_eq!(
            skipped,
            [("..", refused), ("../above.txt", refused), ("/etc/x", refused), (r"..\above.txt", refused)]
        );
        assert!(into.join("photos/inside").is_dir());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
        assert_eq!(std::fs::read_dir(&into).unwrap().count(), 1);

        for (answered, expected) in [(0, Error::UploadFailed), (1, Error::OutcomeUnknown)] {
            let lost = async {
                let asked = host.request().await;
                assert_eq!((&asked["type"], &asked["size"]), (&json!("folder.upload.start"), &json!(600_000)));
                host.reply(json!({"type": "folder.upload.start.result", "request_id": asked["request_id"], "upload_id": "u"}))
                    .await;
                for _ in 0..answered {
                    let asked = host.request().await;
                    host.reply(json!({"type": "folder.upload.chunk.result", "request_id": asked["request_id"], "upload_id": "u", "received": 524_288}))
                        .await;
                }
                assert_eq!(host.request().await["type"], "folder.upload.chunk");
                host.relay_closes(None).await;
                let mut host = relay.answer().await;
                host.starts_over_at("0.30.0", &["file_management", "folder_upload"]).await;
                host
            };
            let (uploaded, reconnected) = tokio::join!(connection.upload_to("/a", &from, ask, None, |_| ()), lost);
            host = reconnected;
            assert_eq!(uploaded, Err(expected));
            if answered == 0 {
                assert_eq!(host.request().await["type"], "folder.upload.chunk", "請主機丟掉收到一半的");
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_cannot_take_a_same_name_choice_is_sent_nothing_and_an_unclear_end_is_not_repeated() {
        let folder = std::env::temp_dir().join(format!("purrdr-same-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("photos")).unwrap();
        let (from, ask) = (folder.join("photos"), RelayQuota::Ask);
        let paths = ["/a/x".to_owned()];

        let (_relay, connection, mut host) = connected_with("0.30.0", &["file_management", "folder_upload"]).await;
        for choice in [SameName::Replace, SameName::KeepBoth, SameName::Skip] {
            let choice = Some(choice);
            assert_eq!(connection.rename_file("/a", "b", choice).await, Err(Error::HostTooOld));
            assert_eq!(connection.move_files(&paths, "/d", choice).await, Err(Error::HostTooOld));
            assert_eq!(connection.copy_files(&paths, "/d", choice).await, Err(Error::HostTooOld));
            assert_eq!(connection.upload_to("/d", &from, ask, choice, |_| ()).await, Err(Error::HostTooOld));
        }
        nothing_was_sent(&connection, &mut host).await;

        let features = ["file_management", "folder_upload", "file_conflicts"];
        let (mut relay, connection, mut host) = connected_with("0.30.0", &features).await;
        let replace = Some(SameName::Replace);
        let lost = async {
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["on_conflict"]), (&json!("files.move"), &json!("replace")));
            host.relay_closes(None).await;
            let mut host = relay.answer().await;
            host.starts_over_at("0.30.0", &features).await;
            host
        };
        let (moved, mut host) = tokio::join!(connection.move_files(&paths, "/d", replace), lost);
        assert_eq!(moved, Err(Error::OutcomeUnknown));
        nothing_was_sent(&connection, &mut host).await;

        let lost = async {
            let asked = host.request().await;
            assert_eq!(asked["type"], "files.mkdir");
            host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "files_already_exists", "message": ""}))
                .await;
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["name"]), (&json!("folder.replace.start"), &json!("photos")));
            host.reply(json!({"type": "folder.replace.start.result", "request_id": asked["request_id"], "path": "/d/.staged"}))
                .await;
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["path"]), (&json!("folder.replace.finish"), &json!("/d/.staged")));
            host.relay_closes(None).await;
            let mut host = relay.answer().await;
            host.starts_over_at("0.30.0", &features).await;
            host
        };
        let (uploaded, mut host) = tokio::join!(connection.upload_to("/d", &from, ask, replace, |_| ()), lost);
        assert_eq!(uploaded, Err(Error::OutcomeUnknown));
        nothing_was_sent(&connection, &mut host).await;

        for (code, expected) in [
            ("files_not_found", Error::UploadFailed),
            ("directory_not_allowed", Error::FileAccessDenied),
            ("files_protected", Error::HoldsProtected),
            ("files_disk_full", Error::HostDiskFull),
            ("files_in_use", Error::FileInUse),
        ] {
            let refusing = async {
                for answer in [
                    json!({"type": "error", "code": "files_already_exists", "message": ""}),
                    json!({"type": "folder.replace.start.result", "path": "/d/.staged"}),
                    json!({"type": "error", "code": code, "message": ""}),
                ] {
                    let mut answer = answer;
                    answer["request_id"] = host.request().await["request_id"].take();
                    host.reply(answer).await;
                }
            };
            let (uploaded, ()) = tokio::join!(connection.upload_to("/d", &from, ask, replace, |_| ()), refusing);
            assert_eq!(uploaded, Err(expected), "{code}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_folder_is_staged_only_on_a_host_that_can_and_fails_whole_when_the_staging_place_is_gone() {
        let folder = std::env::temp_dir().join(format!("purrdr-staged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("photos/inside")).unwrap();
        let (from, ask) = (folder.join("photos"), RelayQuota::Ask);
        let features = ["file_management", "folder_upload", "file_conflicts"];

        let (_relay, connection, mut host) = connected_with("0.30.0", &features).await;
        assert!(!connection.supports(Capability::WholeFolderUploads));
        let old = async {
            for made in ["/d/photos", "/d/photos/inside"] {
                let asked = host.request().await;
                assert_eq!((&asked["type"], &asked["path"]), (&json!("files.mkdir"), &json!(made)));
                host.reply(json!({"type": "files.mkdir.result", "request_id": asked["request_id"], "path": made}))
                    .await;
            }
        };
        let (uploaded, ()) = tokio::join!(connection.upload_to("/d", &from, ask, None, |_| ()), old);
        assert_eq!(uploaded.unwrap().path, "/d/photos");

        let staging = [&features[..], &["folder_upload_staging"]].concat();
        let (_relay, connection, mut host) = connected_with("0.30.0", &staging).await;
        for (choice, asked_for) in [(None, "keep_both"), (Some(SameName::Skip), "skip"), (Some(SameName::Replace), "replace")] {
            let new = async {
                let asked = host.request().await;
                assert_eq!((&asked["type"], &asked["on_conflict"]), (&json!("folder.replace.start"), &json!(asked_for)));
                host.reply(json!({"type": "folder.replace.start.result", "request_id": asked["request_id"], "path": "/d/.staged"}))
                    .await;
                let asked = host.request().await;
                assert_eq!((&asked["type"], &asked["path"]), (&json!("files.mkdir"), &json!("/d/.staged/inside")));
                host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "files_not_found", "message": ""}))
                    .await;
                let asked = host.request().await;
                assert_eq!((&asked["type"], &asked["path"]), (&json!("files.list"), &json!("/d/.staged")));
                host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "files_not_found", "message": ""}))
                    .await;
            };
            let (uploaded, ()) = tokio::join!(connection.upload_to("/d", &from, ask, choice, |_| ()), new);
            assert_eq!(uploaded, Err(Error::UploadFailed), "{choice:?}");
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["paths"]), (&json!("files.delete"), &json!(["/d/.staged"])));
            host.reply(json!({"type": "files.delete.result", "request_id": asked["request_id"],
                              "results": [{"path": "/d/.staged", "ok": false, "error_code": "files_not_found"}]}))
                .await;
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn more_about_a_refusal_is_used_when_the_host_says_it() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["file_management"]).await;
        let refused = |more: Value| {
            let mut error = json!({"type": "error", "message": ""});
            error.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            error
        };
        for (answer, expected) in [
            (json!({"code": "files_too_large", "file_size": 9}), Error::TextTooLarge { size: Some(9) }),
            (json!({"code": "files_too_large"}), Error::TextTooLarge { size: None }),
            (json!({"code": "invalid_message", "reason": "name_not_allowed"}), Error::InvalidName),
            (json!({"code": "invalid_message", "reason": "from_a_newer_host"}), Error::InvalidFolder),
            (json!({"code": "invalid_message"}), Error::InvalidFolder),
        ] {
            let answering = async {
                let mut reply = refused(answer.clone());
                reply["request_id"] = host.request().await["request_id"].take();
                host.reply(reply).await;
            };
            let (created, ()) = tokio::join!(connection.create_text("/a", "x"), answering);
            assert_eq!(created, Err(expected), "{answer}");
        }

        let moving = async {
            let asked = host.request().await;
            let results = json!([{"path": "/a", "ok": false, "error_code": "invalid_message", "error_reason": "name_not_allowed"},
                                 {"path": "/b", "ok": false, "error_code": "invalid_message"}]);
            host.reply(json!({"type": "files.move.result", "request_id": asked["request_id"], "results": results}))
                .await;
        };
        let paths = ["/a".to_owned(), "/b".to_owned()];
        let (moved, ()) = tokio::join!(connection.move_files(&paths, "/d", None), moving);
        let reasons: Vec<_> = moved.unwrap().into_iter().map(|item| item.result.unwrap_err()).collect();
        assert_eq!(reasons, [Error::InvalidName, Error::InvalidFolder]);
    }

    #[tokio::test(start_paused = true)]
    async fn text_is_not_saved_twice_and_what_cannot_be_saved_is_not_sent() {
        let (_relay, connection, mut host) = connected().await;
        assert_eq!(connection.read_text("/a").await, Err(Error::HostTooOld));
        assert_eq!(connection.create_text("/a", "x").await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (mut relay, connection, mut host) = connected_with("0.30.0", &["file_management"]).await;
        let too_long = "a".repeat(crate::TEXT_LIMIT as usize + 1);
        let size = Some(crate::TEXT_LIMIT + 1);
        assert_eq!(connection.create_text("/a", &too_long).await, Err(Error::TextTooLarge { size }));
        nothing_was_sent(&connection, &mut host).await;

        let answering = async {
            let asked = host.request().await;
            host.reply(json!({"type": "files.text.read.result", "request_id": asked["request_id"], "path": "/a", "text": "x", "version": "v1", "size": 1}))
                .await;
        };
        let (file, ()) = tokio::join!(connection.read_text("/a"), answering);
        let version = file.unwrap().version;
        let lost = async {
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["expected_version"]), (&json!("files.text.write"), &json!("v1")));
            host.relay_closes(None).await;
            let mut host = relay.answer().await;
            host.starts_over_at("0.30.0", &["file_management"]).await;
            host
        };
        let (saved, mut host) = tokio::join!(connection.save_text("/a", "y", &version), lost);
        assert_eq!(saved, Err(Error::OutcomeUnknown));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_shell_says_why_it_ended_and_leaving_it_is_not_ending_it() {
        let size = crate::TerminalSize { columns: 80, rows: 24 };
        let id = ShellId("s1".to_owned());
        let (_relay, connection, mut host) = connected().await;
        assert_eq!(shells::open(&connection.host, size).await.unwrap_err(), Error::HostTooOld);
        assert_eq!(shells::attach(&connection.host, &id, size).await.unwrap_err(), Error::HostTooOld);
        assert_eq!(shells::list(&connection.host).await, Err(Error::HostTooOld));
        assert_eq!(shells::end(&connection.host, &id).await, Err(Error::HostTooOld));
        assert_eq!(connection.shells().await, Err(Error::NotThroughRelay));
        nothing_was_sent(&connection, &mut host).await;

        let (mut relay, connection, mut host) = connected_with("0.30.0", &["login_shell"]).await;
        for (ending, expected) in [
            (json!({"type": "shell.closed", "reason": "exited", "exit_code": 0}), crate::TerminalEnd::Exited),
            (json!({"type": "shell.closed", "reason": "closed"}), crate::TerminalEnd::Ended),
            (json!({"type": "shell.closed", "reason": "idle"}), crate::TerminalEnd::Idle),
            (json!({"type": "shell.closed", "reason": "device_revoked"}), crate::TerminalEnd::DeviceRevoked),
            (json!({"type": "shell.closed", "reason": "shutdown"}), crate::TerminalEnd::HostStopped),
            (json!({"type": "shell.closed", "reason": "from_a_newer_host"}), crate::TerminalEnd::Unknown),
            (json!({"type": "shell.detached", "reason": "too_slow"}), crate::TerminalEnd::Interrupted),
        ] {
            let answering = async {
                let asked = host.request().await;
                assert_eq!(asked["type"], "shell.open");
                host.reply(json!({"type": "shell.open.result", "request_id": asked["request_id"], "shell_id": "s1"}))
                    .await;
                let mut ending = ending;
                ending["shell_id"] = json!("s1");
                host.reply(ending).await;
            };
            let (opened, ()) = tokio::join!(shells::open(&connection.host, size), answering);
            let mut opened = opened.unwrap();
            assert_eq!(soon(opened.terminal.next()).await, Some(crate::TerminalEvent::Closed(expected)));
            drop(opened);
            assert_eq!(host.request().await, json!({"type": "shell.detach", "shell_id": "s1"}));
        }

        let detach = json!({"type": "shell.detach", "shell_id": "s1"});
        let opened_as = |asked: &Value| json!({"type": "shell.open.result", "request_id": asked["request_id"], "shell_id": "s1"});
        let answering = async {
            let asked = host.request().await;
            host.reply(opened_as(&asked)).await;
        };
        let (opened, ()) = tokio::join!(shells::open(&connection.host, size), answering);
        let first = opened.unwrap().terminal;
        let answering = async {
            let asked = host.request().await;
            assert_eq!(asked["type"], "shell.attach");
            drop(first);
            sleep(Duration::from_millis(10)).await;
            host.reply(json!({"type": "shell.attach.result", "request_id": asked["request_id"], "shell_id": "s1"}))
                .await;
            host.reply(
                json!({"type": "pane.terminal.replay.end", "request_id": asked["request_id"], "chunks": 0, "width": 80, "height": 24,
                              "history_lines": 0, "cursor_row": 0, "cursor_column": 0, "cursor_visible": true, "alt_screen": false,
                              "mouse_mode": "none", "mouse_encoding": "default", "application_cursor": false,
                              "application_keypad": false, "bracketed_paste": false, "focus_reporting": false,
                              "alternate_scroll": false}),
            )
            .await;
        };
        let (again, ()) = tokio::join!(shells::attach(&connection.host, &id, size), answering);
        let again = again.unwrap();
        nothing_was_sent(&connection, &mut host).await;
        drop(again);
        assert_eq!(host.request().await, detach);

        let asked = {
            let mut opening = pin!(shells::open(&connection.host, size));
            tokio::select! {
                _ = &mut opening => panic!("還沒有回應"),
                asked = host.request() => asked,
            }
        };
        sleep(Duration::from_millis(10)).await;
        host.reply(opened_as(&asked)).await;
        assert_eq!(host.request().await, detach, "沒有人接著的不能一直佔著");

        let lost = async {
            assert_eq!(host.request().await["type"], "shell.open");
            host.relay_closes(None).await;
            let mut host = relay.answer().await;
            host.starts_over_at("0.30.0", &["login_shell"]).await;
            host
        };
        let (opened, mut host) = tokio::join!(shells::open(&connection.host, size), lost);
        assert_eq!(opened.unwrap_err(), Error::OutcomeUnknown);
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_status_bar_is_nowhere_unless_the_host_is_sure_and_the_sizes_match() {
        let (_relay, connection, mut host) = connected().await;
        let pane = PaneId("w1:p1".to_owned());
        let size = |rows| crate::TerminalSize { columns: 80, rows };
        let mut read = async |mut answer: Value| {
            let answering = async {
                let asked = host.request().await;
                assert_eq!((&asked["type"], &asked["want"]), (&json!("pane.screen_state"), &json!(["status_bar"])));
                answer["request_id"] = asked["request_id"].clone();
                host.reply(answer).await;
            };
            let (read, ()) = tokio::join!(connection.status_bar(&pane), answering);
            read.unwrap()
        };

        let result = |bar: Value| json!({"type": "pane.screen_state.result", "status_bar": bar});

        let bar = read(result(json!({"state": "found", "bottom_rows": 7, "screen_rows": 24}))).await.unwrap();
        assert_eq!((bar.rows_in(size(24)), bar.rows_in(size(30))), (Some(7), None));
        let tall = json!({"state": "found", "bottom_rows": 7, "screen_rows": 40, "whole_screen": true});
        assert_eq!(read(result(tall)).await.unwrap().rows_in(size(40)), Some(7));
        for uncertain in [
            result(json!({"state": "found", "lines": ["x"]})),
            result(json!({"state": "found", "bottom_rows": 7, "screen_rows": 40})),
            result(json!({"state": "found", "bottom_rows": 0, "screen_rows": 24})),
            result(json!({"state": "found", "bottom_rows": 24, "screen_rows": 24})),
            result(json!({"state": "found", "bottom_rows": -1, "screen_rows": 24})),
            result(json!({"state": "from_a_newer_host", "bottom_rows": 7, "screen_rows": 24})),
            result(json!({"state": "unsupported"})),
            json!({"type": "error", "code": "herdr_error", "herdr_code": "pane_not_found", "message": ""}),
        ] {
            assert_eq!(read(uncertain.clone()).await, None, "{uncertain}");
        }

        let (_relay, connection, mut host) = connected_to("0.29.0").await;
        assert_eq!(connection.status_bar(&pane).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_an_old_host_would_refuse_is_not_sent() {
        let from = std::env::temp_dir().join(format!("purrdr-large-{}.bin", std::process::id()));
        std::fs::File::create(&from).unwrap().set_len((25 << 20) + 1).unwrap();
        let (_relay, connection, mut host) = connected_with("0.30.0", &["file_management", "folder_upload"]).await;

        assert_eq!(connection.upload_limit(), 25 << 20);
        for quota in [RelayQuota::Ask, RelayQuota::Confirmed] {
            let size = Some((25 << 20) + 1);
            assert_eq!(connection.upload_to("/d", &from, quota, None, |_| ()).await, Err(Error::FileTooLarge { size }));
        }
        nothing_was_sent(&connection, &mut host).await;
        std::fs::remove_file(&from).unwrap();

        let (_relay, connection, _host) = connected_with("0.31.0", &["folder_upload", "large_folder_upload"]).await;
        assert_eq!(connection.upload_limit(), 50 << 20, "經中繼");
    }

    fn host_service_status(asked: &Value, more: &Value) -> Value {
        assert_eq!(asked["type"], "host_service.status");
        let mut status = json!({"type": "host_service.status.result", "request_id": asked["request_id"], "installed_version": "0.30.0",
                                "latest_version": "0.31.0", "update_available": true, "auto_update": true});
        status.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        status
    }

    #[tokio::test(start_paused = true)]
    async fn an_update_is_judged_by_the_version_the_host_says_after_reconnecting() {
        let (mut relay, connection, mut host) = connected().await;
        let starting = async {
            let asked = host.request().await;
            assert_eq!(asked["type"], "host_service.update");
            host.reply(json!({"type": "host_service.update.result", "request_id": asked["request_id"], "outcome": "started", "from_version": "0.30.0", "to_version": "0.31.0"}))
                .await;
        };
        let (started, ()) = tokio::join!(connection.update_host_service(), starting);
        let Ok(HostServiceUpdate::Started(update)) = started else {
            panic!("{started:?}")
        };
        let old_host = async {
            let asked = host.request().await;
            host.reply(host_service_status(&asked, &json!({}))).await;
        };
        let (status, ()) = tokio::join!(connection.host_service(), old_host);
        let status = status.unwrap();
        assert_eq!((status.channel, status.is_updating), (Some(UpdateChannel::Stable), None));
        assert_eq!(update.progress(&status), UpdateProgress::NotConfirmed);

        host.relay_closes(None).await;
        let restarted = async {
            let mut host = relay.answer().await;
            host.starts_over_at("0.31.0", &["update_channel"]).await;
            let asked = host.request().await;
            host.reply(host_service_status(
                &asked,
                &json!({"installed_version": "0.31.0", "channel": "nightly", "updating": true}),
            ))
            .await;
        };
        let (status, ()) = tokio::join!(connection.host_service(), restarted);
        let status = status.unwrap();
        assert_eq!((status.running.as_str(), status.channel), ("0.31.0", None));
        assert_eq!(update.progress(&status), UpdateProgress::Updated);
    }

    #[tokio::test(start_paused = true)]
    async fn the_last_update_says_what_happened_and_an_old_host_only_has_words() {
        let (_relay, connection, mut host) = connected().await;
        let words = json!({"checked_at": "2026-12-30T01:00:00Z", "result": "update failed: no route"});
        let failed = |failure: &str| json!({"id": "f1", "outcome": "failed", "to_version": "0.31.0", "failure": failure});
        let cases = [
            (json!({}), None, None),
            (
                json!({"id": "u1", "outcome": "updated", "to_version": "0.31.0"}),
                Some(UpdateOutcome::Updated),
                Some("u1"),
            ),
            (json!({"id": "u1", "outcome": "up_to_date"}), Some(UpdateOutcome::UpToDate), Some("u1")),
            (json!({"id": "u1", "outcome": "deferred"}), Some(UpdateOutcome::Deferred), Some("u1")),
            (json!({"id": "u1", "outcome": "skipped"}), Some(UpdateOutcome::Skipped), Some("u1")),
            (json!({"id": "u1", "outcome": "started"}), Some(UpdateOutcome::Started), Some("u1")),
            (json!({"id": "u1", "outcome": "from_a_newer_host"}), None, Some("u1")),
            (failed("check_failed"), Some(UpdateOutcome::Failed(Some(UpdateFailure::Check))), Some("f1")),
            (
                failed("rate_limited"),
                Some(UpdateOutcome::Failed(Some(UpdateFailure::RateLimited))),
                Some("f1"),
            ),
            (
                failed("download_failed"),
                Some(UpdateOutcome::Failed(Some(UpdateFailure::Download))),
                Some("f1"),
            ),
            (failed("verify_failed"), Some(UpdateOutcome::Failed(Some(UpdateFailure::Verify))), Some("f1")),
            (failed("install_failed"), Some(UpdateOutcome::Failed(Some(UpdateFailure::Install))), Some("f1")),
            (failed("start_failed"), Some(UpdateOutcome::Failed(Some(UpdateFailure::Start))), Some("f1")),
            (failed("from_a_newer_host"), Some(UpdateOutcome::Failed(None)), Some("f1")),
        ];
        for (more, outcome, id) in cases {
            let mut last_update = words.clone();
            last_update.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let answering = async {
                let asked = host.request().await;
                host.reply(host_service_status(&asked, &json!({"last_update": last_update}))).await;
            };
            let (status, ()) = tokio::join!(connection.host_service(), answering);
            let last = status.unwrap().last_update.unwrap();
            assert_eq!((last.outcome, last.id.as_deref()), (outcome, id), "{more}");
            assert_eq!(last.to.as_deref(), more["to_version"].as_str(), "{more}");
            assert_eq!(last.result, "update failed: no route");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_update_asked_for_after_the_host_already_changed_versions_is_not_taken_as_done() {
        let (mut relay, connection, host) = connected().await;
        host.relay_closes(None).await;
        let mut host = relay.answer().await;
        let newer_host = async {
            host.starts_over_at("0.31.0", &["update_channel"]).await;
            let asked = host.request().await;
            assert_eq!(asked["type"], "host_service.update");
            host.reply(json!({"type": "host_service.update.result", "request_id": asked["request_id"], "outcome": "started", "from_version": "0.31.0", "to_version": "0.32.0"}))
                .await;
            let asked = host.request().await;
            host.reply(host_service_status(&asked, &json!({"installed_version": "0.31.0", "updating": true})))
                .await;
        };
        let updating = async {
            let Ok(HostServiceUpdate::Started(update)) = connection.update_host_service().await else {
                panic!("應該開始更新")
            };
            update.progress(&connection.host_service().await.unwrap())
        };
        let (progress, ()) = tokio::join!(updating, newer_host);
        assert_eq!(progress, UpdateProgress::Underway);
    }

    #[tokio::test(start_paused = true)]
    async fn an_update_whose_answer_was_lost_is_not_asked_for_again_and_an_old_host_is_not_asked() {
        let (mut relay, connection, mut host) = connected().await;
        assert_eq!(connection.set_update_channel(UpdateChannel::Beta).await, Err(Error::HostTooOld));
        assert_eq!(connection.set_up_herdr().await, Err(Error::HostTooOld));
        assert_eq!(connection.herdr_setup().await, Err(Error::HostTooOld));
        assert_eq!(connection.herdr_versions().await, Err(Error::HostTooOld));
        assert_eq!(connection.herdr_update().await, Err(Error::HostTooOld));
        assert_eq!(connection.update_herdr().await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let lost = async {
            assert_eq!(host.request().await["type"], "host_service.update");
            host.relay_closes(None).await;
            let mut host = relay.answer().await;
            host.starts_over().await;
            host
        };
        let (started, mut host) = tokio::join!(connection.update_host_service(), lost);
        assert_eq!(started, Err(Error::OutcomeUnknown));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_to("0.6.0").await;
        assert_eq!(connection.host_service().await, Err(Error::HostTooOld));
        assert_eq!(connection.update_host_service().await, Err(Error::HostTooOld));
        assert_eq!(connection.set_auto_update(true).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn what_an_old_host_does_not_tell_about_devices_is_unknown_and_it_is_not_asked_to_approve_any() {
        let (_relay, connection, mut host) = connected_to("0.6.0").await;
        assert_eq!(connection.paired_devices().await, Err(Error::HostTooOld));
        assert_eq!(soon(connection.new_devices().next()).await, Some(Err(Error::HostTooOld)));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected().await;
        let answering = async {
            let asked = host.request().await;
            let devices = json!([{"device_id": "d", "name": "手機", "read_only": false, "paired_at": "2026-01-01T00:00:00Z", "current": false}]);
            host.reply(json!({"type": "devices.list.result", "request_id": asked["request_id"], "devices": devices}))
                .await;
        };
        let (listed, ()) = tokio::join!(connection.paired_devices(), answering);
        let device = listed.unwrap().remove(0);
        assert_eq!(
            (device.last_connected, device.connected_by, device.paired_by),
            (LastConnected::Unknown, None, None)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_device_whose_removal_was_not_confirmed_is_still_recognized_after_it_was_renamed() {
        let (mut relay, connection, mut host) = connected().await;
        let phone = DeviceId::from("d1".to_owned());
        let removing = tokio::spawn({
            let (connection, phone) = (connection.clone(), phone.clone());
            async move { connection.remove_device_by_id(&phone).await }
        });
        let asked = host.request().await;
        assert_eq!((&asked["type"], &asked["device_id"]), (&json!("devices.revoke"), &json!("d1")));
        host.relay_closes(None).await;
        let mut host = relay.answer().await;
        host.starts_over().await;
        assert_eq!(removing.await.unwrap(), Err(Error::OutcomeUnknown));

        let answering = async {
            let asked = host.request().await;
            assert_eq!(asked["type"], "devices.list", "清除不重送");
            let devices = json!([{"device_id": "d1", "name": "改了名的手機", "read_only": false, "paired_at": "2026-01-01T00:00:00Z", "current": false}]);
            host.reply(json!({"type": "devices.list.result", "request_id": asked["request_id"], "devices": devices}))
                .await;
        };
        let (listed, ()) = tokio::join!(connection.paired_devices(), answering);
        assert_eq!(listed.unwrap()[0].id, phone);

        let (_relay, connection, mut host) = connected_to("0.6.0").await;
        assert_eq!(connection.remove_device_by_id(&phone).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_host_needs_at_least_the_version_that_brought_the_capability() {
        for (version, features, capability, needed) in [
            ("0.6.0", &[][..], Capability::HostServiceUpdates, Some("0.6.1")),
            ("0.6.1", &[], Capability::HostServiceUpdates, None),
            ("0.29.1", &[], Capability::HerdrSetup, Some("0.30.0")),
            ("0.30.0", &["herdr_setup"], Capability::HerdrSetup, None),
            ("0.30.0", &[], Capability::HerdrUpdate, Some("0.31.0")),
            ("0.31.0-beta.80", &[], Capability::HerdrUpdate, Some("0.31.0")),
            ("0.31.0-beta.124", &["herdr_update"], Capability::HerdrUpdate, None),
            ("0.31.0", &[], Capability::OtherSources, None),
            ("0.30.0", &[], Capability::OtherControls, None),
            ("0.30.0", &["agent_sources"], Capability::OtherControls, Some("0.31.0")),
            ("dev", &[], Capability::UpdateChannels, None),
        ] {
            let (_relay, connection, _host) = connected_with(version, features).await;
            let said = connection.needed_host_service_version(capability).map(|version| version.to_string());
            assert_eq!(said.as_deref(), needed, "{version} {capability:?}");
            assert_eq!(connection.host_service_version(), version);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_herdr_that_is_too_old_needs_the_version_the_host_says_and_an_old_host_says_nothing() {
        let (_relay, connection, mut host) = connected().await;
        for (said, needs) in [
            (json!("0.7.5"), Some("0.7.5")),
            (json!(null), None),
            (json!("0.7.5-preview"), None),
            (json!("newest"), None),
        ] {
            let creating = tokio::spawn({
                let connection = connection.clone();
                async move { connection.create_tab(&WorkspaceId::from("w".to_owned()), None).await }
            });
            let asked = host.request().await;
            let mut answer = json!({"type": "error", "request_id": asked["request_id"], "code": "herdr_capability_missing", "message": ""});
            if !said.is_null() {
                answer["minimum_herdr_version"] = said;
            }
            host.reply(answer).await;
            let Err(Error::HerdrTooOld { needs: told }) = creating.await.unwrap() else {
                panic!("應該是 herdr 太舊");
            };
            assert_eq!(told.map(|version| version.to_string()).as_deref(), needs);
            let shown = Error::HerdrTooOld { needs: told }.to_string();
            assert_eq!(shown.contains("to 0.7.5 or later"), needs.is_some(), "{shown}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_whose_answer_was_lost_is_not_enabled_again_and_an_old_host_is_not_asked() {
        let kind = AgentKind::from("claude".to_owned());
        let (_relay, connection, mut host) = connected().await;
        assert_eq!(connection.agent_activations().await, Err(Error::HostTooOld));
        assert_eq!(connection.enable_agent(&kind).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_with("0.30.0", &["agent_activation"]).await;
        let interrupted = async {
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["agent"]), (&json!("agent_activation.enable"), &json!("claude")));
            host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "request_interrupted", "message": "x"}))
                .await;
        };
        let (turned, ()) = tokio::join!(connection.enable_agent(&kind), interrupted);
        assert_eq!(turned, Err(Error::OutcomeUnknown));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_activation_from_a_newer_host_is_not_a_failure() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["agent_activation"]).await;
        let answering = async {
            let asked = host.request().await;
            let items = json!([{"item": "later", "state": "later"}, {"item": "claude_hook", "state": "failed", "reason": "claude_later"}]);
            let agents = json!([{"agent": "claude", "enabled": false, "device_count": 2, "items": items, "restart_required": false}]);
            host.reply(json!({"type": "agent_activation.status.result", "request_id": asked["request_id"], "agents": agents}))
                .await;
        };
        let (read, ()) = tokio::join!(connection.agent_activations(), answering);
        let activation = read.unwrap().remove(0);
        assert_eq!(activation.other_devices, 2);
        let states: Vec<_> = activation.items.iter().map(|item| (item.kind, item.state)).collect();
        assert_eq!(
            states,
            [
                (ActivationItemKind::Unrecognized, ActivationItemState::Unrecognized),
                (ActivationItemKind::ClaudeHook, ActivationItemState::Failed(ActivationProblem::Other)),
            ]
        );
    }

    /// 回一份有這則註記的檔案。
    async fn has_note(host: &mut Host, version: &str, view: Value) {
        let asked = host.request().await;
        assert_eq!(asked["type"], "you_should_know.read");
        let store = json!({"sessions": [{"id": "s1", "view": view}]}).to_string();
        host.reply(json!({"type": "you_should_know.read.result", "request_id": asked["request_id"], "found": true, "version": version, "store": store}))
            .await;
    }

    async fn chat_with_session(connection: &Arc<Connection>, host: &mut Host) -> Chat {
        let listing = list(connection);
        host.lists(&[("w:p", "idle", "s1")]).await;
        listing.await.unwrap().unwrap().remove(0)
    }

    #[tokio::test(start_paused = true)]
    async fn a_note_changed_at_the_same_time_is_read_again_and_handled_only_if_it_is_still_the_same_one() {
        let same = json!({"kind": "offer", "line": "先備份", "shownAt": 1});
        let another = json!({"kind": "offer", "line": "別的", "shownAt": 2});
        for (now, conflicts, expected) in [
            (&same, 1, Ok(())),
            (&same, 2, Err(Error::NotesChanged)),
            (&another, 1, Err(Error::NoteGone)),
            (&json!(null), 1, Err(Error::NoteGone)),
        ] {
            let (_relay, connection, mut host) = connected().await;
            let chat = chat_with_session(&connection, &mut host).await;
            let (note, ()) = tokio::join!(connection.note(&chat), has_note(&mut host, "v1", same.clone()));
            let note = note.unwrap().unwrap();
            let playing = async {
                let mut versions = Vec::new();
                loop {
                    let asked = host.request().await;
                    assert_eq!(asked["type"], "you_should_know.knew_it");
                    versions.push(asked["expected_version"].clone());
                    if versions.len() > conflicts {
                        host.reply(json!({"type": "you_should_know.knew_it.result", "request_id": asked["request_id"], "version": "v3"}))
                            .await;
                        return versions;
                    }
                    host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "you_should_know_conflict", "message": "x"}))
                        .await;
                    if versions.len() == 2 {
                        return versions;
                    }
                    has_note(&mut host, "v2", now.clone()).await;
                    if expected == Err(Error::NoteGone) {
                        return versions;
                    }
                }
            };
            let (handled, versions) = tokio::join!(connection.handle_note(&note, NoteAction::KnewIt), playing);
            assert_eq!(handled, expected);
            let sent = if expected == Err(Error::NoteGone) { vec!["v1"] } else { vec!["v1", "v2"] };
            assert_eq!(versions, sent, "再試時帶新的版本");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_cannot_change_notes_is_not_asked_and_a_lost_answer_is_not_sent_again() {
        let (_relay, connection, mut host) = connected_to("0.21.0").await;
        let chat = chat_with_session(&connection, &mut host).await;
        assert_eq!(connection.note(&chat).await, Err(Error::HostTooOld));
        assert_eq!(connection.restore_notes().await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected().await;
        let chat = chat_with_session(&connection, &mut host).await;
        let view = json!({"kind": "offer", "line": "先備份"});
        let (note, ()) = tokio::join!(connection.note(&chat), has_note(&mut host, "v1", view));
        let note = note.unwrap().unwrap();
        for action in [NoteAction::LearnMore, NoteAction::Dismiss] {
            assert_eq!(connection.handle_note(&note, action).await, Err(Error::HostTooOld));
        }
        nothing_was_sent(&connection, &mut host).await;

        let interrupted = async {
            let asked = host.request().await;
            host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "request_interrupted", "message": "x"}))
                .await;
        };
        let (handled, ()) = tokio::join!(connection.handle_note(&note, NoteAction::KnewIt), interrupted);
        assert_eq!(handled, Err(Error::OutcomeUnknown));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn files_are_not_transferred_with_a_host_that_cannot_and_a_file_too_large_is_known_before_anything_is_sent() {
        let (_relay, connection, mut host) = connected_to("0.3.0").await;
        assert_eq!(connection.upload(b"x", None, |_| ()).await, Err(Error::HostTooOld));
        assert_eq!(connection.find_file("/a").await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected().await;
        let large = vec![0; crate::FILE_LIMIT as usize + 1];
        let size = Some(crate::FILE_LIMIT + 1);
        assert_eq!(connection.upload(&large, None, |_| ()).await, Err(Error::FileTooLarge { size }));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn why_a_file_cannot_be_read_is_told_apart() {
        let (_relay, connection, mut host) = connected().await;
        for (status, expected) in [
            ("missing", Error::FileNotFound),
            ("not_regular_file", Error::NotAFile),
            ("unreadable", Error::FileUnreadable),
            ("denied", Error::FileNotAllowed),
            ("too_large", Error::FileTooLarge { size: Some(1) }),
            ("later", Error::FileUnreadable),
        ] {
            let answering = async {
                let asked = host.request().await;
                assert_eq!((&asked["type"], &asked["path"]), (&json!("file.stat"), &json!("/a")));
                host.reply(json!({"type": "file.stat.result", "request_id": asked["request_id"], "status": status, "size": 1}))
                    .await;
            };
            let (found, ()) = tokio::join!(connection.find_file("/a"), answering);
            assert_eq!(found, Err(expected), "{status}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn slash_commands_are_not_asked_of_a_host_that_would_list_those_of_another_agent() {
        let (_relay, connection, mut host) = connected().await;
        let listing = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "idle")).await;
        let chat = listing.await.unwrap().unwrap().remove(0);
        assert_eq!(connection.slash_commands(&chat).await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected_with("0.30.0", &["slash_list_agents"]).await;
        let of = |asked: &Value, agent: Value| {
            let mut listed = agents(asked, "idle");
            listed["agents"][0]["agent"] = agent;
            listed
        };
        let unknown = async {
            let asked = host.request().await;
            host.reply(of(&asked, Value::Null)).await;
        };
        let (listed, ()) = tokio::join!(connection.slash_commands(&chat), unknown);
        assert_eq!(listed, Ok(None), "不知道是哪一種 Agent");
        nothing_was_sent(&connection, &mut host).await;

        let codex = Chat {
            agent: Some("Codex".to_owned()),
            ..chat
        };
        let gone = async {
            let asked = host.request().await;
            host.reply(of(&asked, json!("codex"))).await;
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["per_agent"]), (&json!("slash.list"), &json!(true)));
            host.reply(
                json!({"type": "slash.list.result", "request_id": asked["request_id"], "commands": [], "disabled_plugins": [],
                "truncated": false, "agent": "claude_code"}),
            )
            .await;
        };
        let (listed, ()) = tokio::join!(connection.slash_commands(&codex), gone);
        assert_eq!(listed, Err(Error::ChatChanged), "讀完列表之後才不見的");
    }

    #[tokio::test(start_paused = true)]
    async fn changes_are_not_asked_of_a_host_without_them_and_what_the_host_left_out_is_told() {
        let (_relay, connection, mut host) = connected_to("0.6.0").await;
        let listing = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "idle")).await;
        let chat = listing.await.unwrap().unwrap().remove(0);
        assert_eq!(connection.changes(&chat).await, Err(Error::HostTooOld));
        assert_eq!(connection.diffs(&chat).await, Err(Error::HostTooOld));
        assert_eq!(connection.diff(&chat, "a").await, Err(Error::HostTooOld));
        nothing_was_sent(&connection, &mut host).await;

        let (_relay, connection, mut host) = connected().await;
        assert!(!connection.supports(Capability::Renames));
        let answering = async {
            let asked = host.request().await;
            let mut listed = agents(&asked, "idle");
            listed["agents"][0]["cwd"] = json!("/w");
            host.reply(listed).await;
            let asked = host.request().await;
            assert_eq!((&asked["type"], &asked["cwd"]), (&json!("git.diff"), &json!("/w")));
            let files = json!([{"path": "a", "change": "modified", "omitted": "too_large"}, {"path": "b", "change": "later", "omitted": "later"}]);
            host.reply(json!({"type": "git.diff.result", "request_id": asked["request_id"], "truncated": true, "incomplete": true, "files": files}))
                .await;
        };
        let (diffs, ()) = tokio::join!(connection.diffs(&chat), answering);
        let diffs = diffs.unwrap();
        assert!(diffs.truncated && diffs.is_incomplete);
        assert_eq!(diffs.files[0].content, crate::DiffContent::TooLarge { lines: None, size: None });
        assert_eq!(
            (&diffs.files[1].change, &diffs.files[1].content),
            (&crate::FileChange::Unrecognized, &crate::DiffContent::Unreadable)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn workflows_and_full_outputs_are_not_asked_of_a_host_without_them() {
        let (_relay, connection, mut host) = connected().await;
        let session = json!({"source": "herdr:claude", "agent": "claude", "kind": "id", "value": "s"});
        let conversation = ConversationId::of(&serde_json::from_value(session).unwrap());

        let full = connection.tool_output(&conversation, &OutputId("o".to_owned()), 0).await;
        assert_eq!(full, Err(Error::HostTooOld));
        let mut progress = connection.workflow(&conversation, &WorkflowId("w".to_owned()));
        assert_eq!(progress.next().await, Some(Err(Error::HostTooOld)));
        let mut output = connection.running_output(&conversation, "call-1");
        assert_eq!(output.next().await, Some(Err(Error::HostTooOld)));

        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_one_background_agent_is_only_asked_of_a_host_that_can_and_says_what_happened() {
        let task = TaskId("a1".to_owned());
        for features in [&["agent_stop"][..], &["agent_stop", "agent_stop_one"]] {
            let (_relay, connection, mut host) = connected_with("0.30.0", features).await;
            let listing = list(&connection);
            let asked = host.request().await;
            let mut listed = agents(&asked, "working");
            listed["agents"][0]["session"] = json!({"source": "herdr:claude", "agent": "claude", "kind": "id", "value": "s"});
            host.reply(listed).await;
            let chat = listing.await.unwrap().unwrap().remove(0);
            if features.len() == 1 {
                assert_eq!(connection.background_agents(&chat).await, Err(Error::HostTooOld));
                assert_eq!(connection.stop_one(&chat, &task).await, Err(Error::HostTooOld));
                nothing_was_sent(&connection, &mut host).await;
                continue;
            }
            for (outcome, more, expected) in [
                ("stopped", json!({"background_shells": 3}), Ok(StopOneOutcome::Stopped)),
                ("stopped", json!({"leaves_shells": true, "background_shells": 0}), Ok(StopOneOutcome::Stopped)),
                (
                    "stopped",
                    json!({"leaves_shells": true, "background_shells": 2}),
                    Ok(StopOneOutcome::StoppedLeavingCommands(Some(2))),
                ),
                ("stopped", json!({"leaves_shells": true}), Ok(StopOneOutcome::StoppedLeavingCommands(None))),
                ("stopped", json!({"is_left_on_agent": true}), Ok(StopOneOutcome::TerminalLeftOnIt)),
                ("gone", json!({}), Ok(StopOneOutcome::Gone)),
                ("ambiguous", json!({}), Ok(StopOneOutcome::CannotTellApart)),
                ("blocked", json!({}), Ok(StopOneOutcome::NeedsAnswer)),
                ("unreadable", json!({}), Ok(StopOneOutcome::NotStopped)),
                ("not_stopped", json!({}), Err(Error::OutcomeUnknown)),
                ("later-outcome", json!({}), Err(Error::OutcomeUnknown)),
            ] {
                let answering = async {
                    let asked = host.request().await;
                    assert_eq!(
                        (&asked["target"], &asked["agent_id"], &asked["expected_session"]),
                        (&json!("agent"), &json!("a1"), &json!("s"))
                    );
                    tokio::time::sleep(Duration::from_secs(40)).await;
                    let mut reply = json!({"type": "agent.stop.result", "request_id": asked["request_id"], "target": "agent", "outcome": outcome});
                    reply.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
                    host.reply(reply).await;
                };
                let (stopped, ()) = tokio::join!(connection.stop_one(&chat, &task), answering);
                assert_eq!(stopped, expected, "{outcome} {more}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_one_workflow_is_only_asked_of_a_host_that_can_and_says_what_happened() {
        let workflow = WorkflowId("wf_1".to_owned());
        for features in [&["agent_stop", "agent_stop_one"][..], &["agent_stop", "workflow_stop"]] {
            let (_relay, connection, mut host) = connected_with("0.30.0", features).await;
            let listing = list(&connection);
            let asked = host.request().await;
            let mut listed = agents(&asked, "working");
            listed["agents"][0]["session"] = json!({"source": "herdr:claude", "agent": "claude", "kind": "id", "value": "s"});
            host.reply(listed).await;
            let chat = listing.await.unwrap().unwrap().remove(0);
            if !features.contains(&"workflow_stop") {
                assert_eq!(connection.stop_workflow(&chat, &workflow).await, Err(Error::HostTooOld));
                nothing_was_sent(&connection, &mut host).await;
                continue;
            }
            for (outcome, expected) in [
                ("stopped", Ok(StopOneOutcome::Stopped)),
                ("gone", Ok(StopOneOutcome::Gone)),
                ("ambiguous", Ok(StopOneOutcome::CannotTellApart)),
                ("unsupported", Ok(StopOneOutcome::Unsupported)),
                ("unreadable", Ok(StopOneOutcome::NotStopped)),
                ("not_stopped", Err(Error::OutcomeUnknown)),
            ] {
                let answering = async {
                    let asked = host.request().await;
                    assert_eq!(
                        (&asked["target"], &asked["run_id"], &asked["expected_session"], asked.get("agent_id")),
                        (&json!("workflow"), &json!("wf_1"), &json!("s"), None)
                    );
                    host.reply(json!({"type": "agent.stop.result", "request_id": asked["request_id"], "target": "workflow", "outcome": outcome}))
                        .await;
                };
                let (stopped, ()) = tokio::join!(connection.stop_workflow(&chat, &workflow), answering);
                assert_eq!(stopped, expected, "{outcome}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_background_of_a_chat_that_is_gone_is_not_stopped() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["agent_stop"]).await;
        let listing = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "idle")).await;
        let chat = listing.await.unwrap().unwrap().remove(0);

        let gone = async {
            let asked = host.request().await;
            assert_eq!(asked["type"], "agents.list");
            host.reply(json!({"type": "agents.list.result", "request_id": asked["request_id"], "workspaces": [], "agents": []}))
                .await;
        };
        let (stopped, ()) = tokio::join!(connection.stop_background(&chat), gone);

        assert_eq!(stopped, Err(Error::ChatChanged));
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_control_this_version_does_not_know_is_unknown_and_a_switch_it_does_not_understand_is_not_confirmed() {
        let (_relay, connection, mut host) = connected_with("0.50.0", &["agent_controls", "agent_controls_switch"]).await;
        let listing = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "idle")).await;
        let chat = listing.await.unwrap().unwrap().remove(0);
        let state = json!({"agent": "claude", "model": {"state": "later"}, "effort": {"state": "known"},
            "permission_mode": {"state": "known", "value": "dontAsk"}, "permission_mode_options": ["normal", "later", "plan"],
            "effort_options": ["low", "high"], "effort_options_source": "catalog"});

        let answering = async {
            let asked = host.request().await;
            let mut answer = state.clone();
            answer["type"] = json!("agent.controls.result");
            answer["request_id"] = asked["request_id"].clone();
            host.reply(answer).await;
        };
        let (controls, ()) = tokio::join!(connection.controls(&chat), answering);
        let controls = controls.unwrap();
        assert_eq!((&controls.model, &controls.effort), (&crate::Setting::Unknown, &crate::Setting::Unknown));
        assert_eq!(controls.permission_mode, crate::Setting::Known(PermissionMode::DontAsk));
        assert_eq!(controls.ultracode, crate::Setting::Unsupported, "主機沒有說");
        assert_eq!(controls.permission_modes, [PermissionMode::Manual, PermissionMode::Plan]);
        assert!(!controls.efforts_are_guessed);

        for (outcome, reason, expected) in [
            ("switched", None, SwitchOutcome::Switched),
            ("busy", Some("working"), SwitchOutcome::Working),
            ("not_applied", Some("input_not_empty"), SwitchOutcome::InputNotEmpty),
            ("not_applied", Some("panel_not_found"), SwitchOutcome::NotConfirmed),
            ("later", None, SwitchOutcome::NotConfirmed),
        ] {
            let answering = async {
                let asked = host.request().await;
                assert_eq!(asked["type"], "agents.list", "不知道 session 的先重讀列表");
                host.reply(agents(&asked, "idle")).await;
                let asked = host.request().await;
                assert_eq!((&asked["control"], &asked["value"]), (&json!("permission_mode"), &json!("normal")));
                let mut answer = json!({"type": "agent.controls.switch.result", "request_id": asked["request_id"], "control": "permission_mode",
                    "requested": "normal", "outcome": outcome, "controls": state});
                if let Some(reason) = reason {
                    answer["reason"] = json!(reason);
                }
                host.reply(answer).await;
            };
            let manual = Switch::PermissionMode(PermissionMode::Manual);
            let (report, ()) = tokio::join!(connection.switch(&chat, &manual), answering);
            assert_eq!(report.unwrap().outcome, expected, "{outcome}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn permission_modes_this_version_does_not_know_are_left_out() {
        let (_relay, connection, mut host) = connected_with("0.40.0", &["launch_permission_modes"]).await;
        let asking = tokio::spawn(async move { connection.permission_modes(&AgentKind::from("claude".to_owned())).await });
        let asked = host.request().await;
        host.reply(
            json!({"type": "agent.launch_options.result", "request_id": asked["request_id"], "kind": "claude", "support": "unsupported",
                          "models": [], "resume": {"model": false, "effort": false}, "effort_may_be_ignored": false,
                          "permission_modes": ["plan", "later"], "default_permission_mode": "later"}),
        )
        .await;

        let modes = asking.await.unwrap().unwrap().unwrap();
        assert_eq!((modes.modes, modes.default), (vec![PermissionMode::Plan], None));
    }

    #[tokio::test(start_paused = true)]
    async fn workspaces_are_not_followed_on_a_host_that_cannot() {
        let (_relay, connection, mut host) = connected_to("0.16.9").await;
        let mut updates = connection.watch_workspaces();

        assert_eq!(updates.next().await, Some(Err(Error::HostTooOld)));
        assert!(timeout(Duration::from_secs(20), updates.next()).await.is_err(), "同一個原因只說一次");

        nothing_was_sent(&connection, &mut host).await;
    }

    fn half_created(asked: &Value, terminal: &str, shell_activity: &str) -> Value {
        let tab = |tab: &str| json!({"tab_id": tab, "workspace_id": "w", "label": ""});
        let pane = json!({"pane_id": "p9", "terminal_id": terminal, "workspace_id": "w", "tab_id": "t9", "focused": false,
                          "agent_status": "unknown", "shell_activity": shell_activity});
        json!({"type": "agents.list.result", "request_id": asked["request_id"], "workspaces": [{"workspace_id": "w", "label": ""}],
               "tabs": [tab("t1"), tab("t9")], "panes": [pane], "agents": []})
    }

    async fn half_created_tab(connection: &Arc<Connection>, host: &mut Host) -> NewTab {
        let creating = tokio::spawn({
            let connection = connection.clone();
            async move { connection.create_tab(&WorkspaceId::from("w".to_owned()), None).await }
        });
        let asked = host.request().await;
        host.reply(json!({"type": "tab.create.result", "request_id": asked["request_id"], "tab_id": "t9", "root_pane_id": "p9"}))
            .await;
        creating.await.unwrap().unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_that_met_a_stopped_herdr_may_have_happened() {
        let (_relay, connection, mut host) = connected().await;
        let created = half_created_tab(&connection, &mut host).await;
        let unused = half_created_tab(&connection, &mut host).await;
        let launch = AgentLaunch::new(&created, &AgentKind::from("claude".to_owned())).unwrap();
        let (tab, workspace) = (TabId::from("t".to_owned()), WorkspaceId::from("w".to_owned()));
        for (state, reason) in [("not_running", Error::HerdrStopped), ("not_installed", Error::HerdrMissing)] {
            let changes: [(&str, BoxFuture<'_, Option<Error>>); 8] = [
                ("workspace.create", connection.create_workspace("/a", None).map(Result::err).boxed()),
                ("tab.create", connection.create_tab(&workspace, None).map(Result::err).boxed()),
                ("tab.rename", connection.rename_tab(&tab, "帳本").map(Result::err).boxed()),
                (
                    "tab.close",
                    connection.close_tab(&tab).map(|closed| closed.err().map(|error| error.reason)).boxed(),
                ),
                ("workspace.rename", connection.rename_workspace(&workspace, "帳本").map(Result::err).boxed()),
                (
                    "workspace.close",
                    connection
                        .close_workspace(&workspace)
                        .map(|closed| closed.err().map(|error| error.reason))
                        .boxed(),
                ),
                (
                    "worktree.create",
                    connection
                        .create_worktree(&workspace, "feature")
                        .map(|created| created.err().map(|error| error.reason))
                        .boxed(),
                ),
                ("agent.start", connection.start_agent(&launch).map(Result::err).boxed()),
            ];
            for (kind, change) in changes {
                let (outcome, asked) = tokio::join!(change, host.meets_herdr_that_is(state));
                assert_eq!((asked.as_str(), outcome), (kind, Some(Error::OutcomeUnknown)), "{state}");
            }
            let (listed, _) = tokio::join!(connection.workspaces(), host.meets_herdr_that_is(state));
            assert_eq!(listed, Err(reason), "讀取仍說得出原因");
            let (discarded, asked) = tokio::join!(connection.discard(&unused), host.meets_herdr_that_is(state));
            assert_eq!((asked.as_str(), discarded), ("agents.list", Err(reason)), "關閉還沒送");
        }
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_says_whether_herdr_was_reached_is_believed_for_every_change() {
        let says = |code: &str, state: &str, may_have_reached: Option<bool>| {
            let mut answer = json!({"type": "error", "code": code, "herdr_state": state, "message": ""});
            if let Some(may_have_reached) = may_have_reached {
                answer["may_have_reached_herdr"] = json!(may_have_reached);
            }
            answer
        };
        let (stopped, unknown) = (Error::HerdrStopped, Error::OutcomeUnknown);
        let results_of_close_send_stop_and_answer = [
            (says("herdr_unavailable", "not_running", Some(false)), [stopped; 4]),
            (says("herdr_error", "not_running", Some(false)), [stopped; 4]),
            (says("herdr_error", "not_installed", Some(false)), [Error::HerdrMissing; 4]),
            (says("herdr_unavailable", "unknown", Some(false)), [Error::HerdrFailed; 4]),
            (says("herdr_unavailable", "not_running", Some(true)), [unknown; 4]),
            (says("herdr_error", "not_running", Some(true)), [unknown; 4]),
            (says("herdr_unavailable", "not_running", None), [unknown, stopped, stopped, stopped]),
            (
                says("herdr_unavailable", "unknown", None),
                [unknown, unknown, Error::HerdrFailed, Error::HerdrFailed],
            ),
            (says("herdr_error", "unknown", None), [unknown, unknown, Error::HerdrFailed, Error::HerdrFailed]),
        ];
        let (_relay, connection, mut host) = connected_with("0.30.0", &["agent_requests", "agent_stop"]).await;
        let listing = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "working")).await;
        let chat = listing.await.unwrap().unwrap().remove(0);
        let (tab, approval) = (
            TabId::from("t".to_owned()),
            requests::request(serde_json::from_value(asks_to_run(None)).unwrap(), true).id,
        );
        for (answer, expected) in results_of_close_send_stop_and_answer {
            let message = OutgoingMessage::to(&chat, "一次").unwrap();
            let changes: [BoxFuture<'_, Option<Error>>; 4] = [
                connection.close_tab(&tab).map(|closed| closed.err().map(|error| error.reason)).boxed(),
                connection.send(&message).map(Result::err).boxed(),
                connection.stop(&chat).map(Result::err).boxed(),
                connection.answer_approval(&approval, Decision::AllowOnce).map(Result::err).boxed(),
            ];
            for (change, expected) in changes.into_iter().zip(expected) {
                let answering = async {
                    let asked = host.request().await;
                    let mut answer = answer.clone();
                    answer["request_id"] = asked["request_id"].clone();
                    host.reply(answer).await;
                    asked["type"].clone()
                };
                let (outcome, asked) = tokio::join!(change, answering);
                assert_eq!(outcome, Some(expected), "{asked} {answer}");
            }
        }
        nothing_was_sent(&connection, &mut host).await;
    }

    fn discard(connection: &Arc<Connection>, tab: &NewTab) -> JoinHandle<Result<Discarded, Error>> {
        let (connection, tab) = (connection.clone(), tab.clone());
        tokio::spawn(async move { connection.discard(&tab).await })
    }

    #[tokio::test(start_paused = true)]
    async fn a_terminal_that_runs_something_or_took_over_the_number_is_not_closed() {
        let (_relay, connection, mut host) = connected().await;
        let tab = half_created_tab(&connection, &mut host).await;

        let discarding = discard(&connection, &tab);
        let asked = host.request().await;
        host.reply(half_created(&asked, "mine", "working")).await;
        assert_eq!(discarding.await.unwrap(), Ok(Discarded::Kept));

        let discarding = discard(&connection, &tab);
        let asked = host.request().await;
        host.reply(half_created(&asked, "mine", "idle")).await;
        let closing = host.request().await;
        assert_eq!(closing["type"], "tab.close");
        host.reply(json!({"type": "error", "request_id": closing["request_id"], "code": "herdr_error", "message": ""}))
            .await;
        assert_eq!(discarding.await.unwrap(), Err(Error::OutcomeUnknown));

        let discarding = discard(&connection, &tab);
        let asked = host.request().await;
        host.reply(half_created(&asked, "someone else's", "idle")).await;
        assert_eq!(discarding.await.unwrap(), Ok(Discarded::AlreadyGone));
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_is_not_started_in_a_tab_that_may_be_closed() {
        let (_relay, connection, mut host) = connected().await;
        let tab = half_created_tab(&connection, &mut host).await;
        let launch = AgentLaunch::new(&tab, &AgentKind::from("claude".to_owned())).unwrap();

        let (discarding, again) = (discard(&connection, &tab), discard(&connection, &tab));
        let asked = host.request().await;
        host.reply(half_created(&asked, "mine", "idle")).await;
        let closing = host.request().await;
        assert_eq!(closing["type"], "tab.close", "同時要關兩次時一次做完再做下一次");
        assert_eq!(soon(connection.start_agent(&launch)).await.unwrap_err(), Error::PaneGone);
        host.reply(json!({"type": "error", "request_id": closing["request_id"], "code": "herdr_error", "message": ""}))
            .await;
        let asked = host.request().await;
        assert_eq!(soon(connection.start_agent(&launch)).await.unwrap_err(), Error::PaneGone, "可能已經關了");
        host.reply(half_created(&asked, "mine", "idle")).await;
        let closing = host.request().await;
        host.reply(json!({"type": "tab.close.result", "request_id": closing["request_id"]})).await;
        let mut results = [discarding.await.unwrap(), again.await.unwrap()];
        results.sort_by_key(|result| result.is_err());
        assert_eq!(results, [Ok(Discarded::Closed), Err(Error::OutcomeUnknown)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_close_does_not_settle_an_earlier_one_that_may_still_happen() {
        let (_relay, connection, mut host) = connected().await;
        let tab = half_created_tab(&connection, &mut host).await;
        let launch = AgentLaunch::new(&tab, &AgentKind::from("claude".to_owned())).unwrap();
        for (herdr_code, reason) in [("timeout", Error::OutcomeUnknown), ("something_new", Error::HerdrRefused)] {
            let discarding = discard(&connection, &tab);
            let asked = host.request().await;
            host.reply(half_created(&asked, "mine", "idle")).await;
            let closing = host.request().await;
            host.reply(json!({"type": "error", "request_id": closing["request_id"], "code": "herdr_error", "herdr_code": herdr_code, "message": ""}))
                .await;
            assert_eq!(discarding.await.unwrap(), Err(reason));
        }
        assert_eq!(soon(connection.start_agent(&launch)).await.unwrap_err(), Error::PaneGone);
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_started_before_the_tab_is_closed_keeps_it() {
        let (_relay, connection, mut host) = connected().await;
        let tab = half_created_tab(&connection, &mut host).await;
        let launch = AgentLaunch::new(&tab, &AgentKind::from("claude".to_owned())).unwrap();

        let abandoned = discard(&connection, &tab);
        host.request().await;
        abandoned.abort();
        let _ = abandoned.await;
        let discarding = discard(&connection, &tab);
        let asked = host.request().await;
        let starting = tokio::spawn({
            let connection = connection.clone();
            async move { connection.start_agent(&launch).await }
        });
        assert_eq!(host.request().await["type"], "agent.start");
        host.reply(half_created(&asked, "mine", "idle")).await;
        assert_eq!(discarding.await.unwrap(), Ok(Discarded::Kept));
        starting.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn pings_are_answered_while_idle_and_answers_reach_the_request_they_belong_to() {
        let (_relay, connection, mut host) = connected().await;
        host.channel.send(Frame::Ping).await;
        while host.channel.receive().await != Frame::Pong {}

        let (first, second) = (list(&connection), list(&connection));
        let (one, two) = (host.request().await, host.request().await);
        host.reply(json!({"type": "from.a.newer.host"})).await;
        host.reply(agents(&two, "done")).await;
        host.reply(agents(&one, "idle")).await;
        let mut seen = [status(first).await, status(second).await];
        seen.sort_by_key(|status| *status == ChatStatus::Done);
        assert_eq!(seen, [ChatStatus::Idle, ChatStatus::Done]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_the_host_never_got_is_sent_again_after_resuming() {
        let (mut relay, connection, host) = connected().await;
        host.relay_closes(Some(1006)).await;
        let lost = Instant::now();
        let listed = list(&connection);
        let mut resumed = relay.answer().await;
        assert_eq!(resumed.at, lost, "第一次立刻重連");
        resumed.resumes(&host).await;
        let asked = resumed.request().await;
        resumed.reply(agents(&asked, "idle")).await;
        assert_eq!(status(listed).await, ChatStatus::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn messages_around_a_drop_are_neither_lost_nor_handled_twice() {
        let (mut relay, connection, mut host) = connected().await;
        let (first, second) = (list(&connection), close_tab(&connection));
        let (one, two) = (host.request().await, host.request().await);
        let (listing, closing) = if one["type"] == "agents.list" { (one, two) } else { (two, one) };
        host.heard -= 1;
        host.relay_closes(None).await;

        let mut resumed = relay.answer().await;
        resumed.resumes(&host).await;
        let again = resumed.request().await;
        assert!(again == listing || again == closing, "主機沒收到的那一則以原序號補送");
        resumed.say(1, &welcome(&json!("0"))).await;
        resumed.reply(agents(&listing, "working")).await;
        resumed.say(2, &agents(&listing, "idle")).await;
        resumed.reply(json!({"type": "tab.close.result", "request_id": closing["request_id"]})).await;
        assert_eq!(status(first).await, ChatStatus::Working);
        assert!(matches!(second.await.unwrap(), Ok(ServerMessage::TabCloseResult(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn when_the_host_lost_the_session_reads_are_asked_again_but_writes_are_not() {
        let (mut relay, connection, mut host) = connected().await;
        let read = list(&connection);
        host.request().await;
        let write = close_tab(&connection);
        assert_eq!(host.request().await["type"], "tab.close");
        host.relay_closes(None).await;

        let mut fresh = relay.answer().await;
        let not_sent_yet = close_tab(&connection);
        sleep(Duration::from_millis(1)).await;
        fresh.starts_over().await;
        assert_eq!(write.await.unwrap(), Err(Error::OutcomeUnknown), "可能做過的寫入不重送");
        let asked = fresh.request().await;
        assert_eq!(asked["type"], "agents.list");
        fresh.reply(agents(&asked, "done")).await;
        assert_eq!(status(read).await, ChatStatus::Done);
        let closing = fresh.request().await;
        assert_eq!(closing["type"], "tab.close", "斷線期間才提出、沒送出過的寫入照送");
        fresh.reply(json!({"type": "tab.close.result", "request_id": closing["request_id"]})).await;
        assert!(not_sent_yet.await.unwrap().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_claims_more_than_was_sent_gets_a_new_session() {
        let (mut relay, connection, host) = connected().await;
        host.relay_closes(None).await;
        let mut confused = relay.answer().await;
        confused.channel.send(Frame::ResumeReply(reply_json(true, 99))).await;
        assert!(confused.channel.receive().await == close(1000), "主機那邊的 session 也結束");

        let mut fresh = relay.answer().await;
        assert_ne!(fresh.asked.session_id, host.asked.session_id);
        assert_eq!(fresh.asked.last_received_seq, 0);
        fresh.starts_over().await;
        let listed = list(&connection);
        let asked = fresh.request().await;
        fresh.reply(agents(&asked, "idle")).await;
        assert_eq!(status(listed).await, ChatStatus::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn a_skipped_number_or_an_unnumbered_message_makes_the_client_resume() {
        for wrong in [Frame::Sequenced { seq: 9, text: "{}".to_owned() }, Frame::Text("{}".to_owned())] {
            let (mut relay, _connection, mut host) = connected().await;
            host.channel.send(wrong).await;
            relay.answer().await.resumes(&host).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_goes_silent_is_treated_as_a_dropped_connection() {
        let (mut relay, _connection, mut host) = connected().await;
        sleep(Duration::from_secs(40)).await;
        host.channel.send(Frame::Ping).await;
        let heard = Instant::now();
        let mut resumed = relay.answer().await;
        assert_eq!((resumed.at - heard).as_secs(), 45);
        resumed.resumes(&host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn reconnecting_starts_at_once_and_slows_down_the_longer_the_host_is_away() {
        let (mut relay, _connection, host) = connected().await;
        sleep(Duration::from_secs(20)).await;
        relay.refuse([DialError::Network; 30]);
        let lost = Instant::now();
        host.relay_closes(Some(1006)).await;
        let mut dialed = Vec::new();
        for _ in 0..30 {
            dialed.push(relay.dialed().await - lost);
        }
        let millis: Vec<u128> = dialed.iter().take(6).map(Duration::as_millis).collect();
        assert_eq!(millis, [0, 500, 1500, 3500, 7500, 11500]);
        let last = dialed[29] - dialed[28];
        assert_eq!(last.as_secs(), 60, "最多隔一分鐘");
        relay.answer().await.resumes(&host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_replaced_connection_waits_longer_each_time_before_coming_back() {
        let (mut relay, _connection, mut host) = connected().await;
        for seconds in [5, 10, 20, 40, 60, 60] {
            let replaced = Instant::now();
            host.relay_closes(Some(4000)).await;
            let mut next = relay.answer().await;
            assert_eq!((next.at - replaced).as_secs(), seconds);
            next.starts_over().await;
            host = next;
        }
        for _ in 0..5 {
            sleep(Duration::from_secs(15)).await;
            host.channel.send(Frame::Ping).await;
        }
        let replaced = Instant::now();
        host.relay_closes(Some(4000)).await;
        assert_eq!((relay.dialed().await - replaced).as_secs(), 5, "穩定連了一陣子就重新算");
    }

    #[tokio::test(start_paused = true)]
    async fn revoked_credentials_end_the_connection_without_another_attempt() {
        for reason in 0..3 {
            let (mut relay, connection, mut host) = connected().await;
            let waiting = list(&connection);
            host.request().await;
            match reason {
                0 => host.relay_closes(Some(4001)).await,
                1 => host.channel.send(close(4401)).await,
                _ => {
                    relay.refuse([DialError::Rejected(401)]);
                    host.relay_closes(None).await;
                    relay.dialed().await;
                }
            }
            let expected = [Error::DeviceRevoked, Error::DeviceRevoked, Error::AccessRefused][reason];
            assert_eq!(waiting.await.unwrap(), Err(expected));
            assert_eq!(connection.chats().await, Err(expected));
            relay.stays_quiet().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_house_after_a_drop_is_waited_out_because_the_old_connection_may_still_count() {
        let (mut relay, connection, mut host) = connected().await;
        let waiting = list(&connection);
        let asked = host.request().await;
        relay.refuse([DialError::Rejected(409); 5]);
        host.relay_closes(None).await;
        let mut resumed = relay.answer().await;
        resumed.resumes(&host).await;
        resumed.reply(agents(&asked, "idle")).await;
        assert_eq!(status(waiting).await, ChatStatus::Idle);
    }

    /// 斷線之後中繼服務一直說裝置已滿,直到連線放棄。
    async fn given_up() -> (Relay, Connection) {
        let (mut relay, connection, host) = connected().await;
        relay.refuse([DialError::Rejected(409); 8]);
        host.relay_closes(None).await;
        for _ in 0..8 {
            relay.dialed().await;
        }
        relay.stays_quiet().await;
        assert_eq!(connection.chats().await, Err(Error::DeviceLimit));
        (relay, Arc::into_inner(connection).unwrap())
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_gave_up_can_still_remove_the_device() {
        let (mut relay, connection) = given_up().await;
        let revoking = tokio::spawn(connection.revoke());
        let mut host = relay.answer().await;
        host.starts_over().await;
        let asked = host.request().await;
        assert_eq!(asked["type"], "device.revoke_self");
        host.reply(revoked(&asked)).await;
        assert_eq!(revoking.await.unwrap(), Ok(()));

        let (relay, connection) = given_up().await;
        relay.refuse([DialError::Rejected(409); 50]);
        let started = Instant::now();
        assert_eq!(connection.revoke().await, Err(Error::DeviceLimit));
        assert!(started.elapsed().as_secs() <= 20, "{:?}", started.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn the_status_tells_when_and_why_the_connection_is_away_and_when_it_is_back() {
        let (mut relay, connection, host) = connected().await;
        let mut status = connection.status();
        assert_eq!(soon(status.next()).await, Some(ConnectionStatus::Connected));

        relay.refuse([DialError::Network]);
        host.relay_closes(Some(1006)).await;
        assert_eq!(soon(status.next()).await, Some(ConnectionStatus::Reconnecting(Error::RelayUnreachable)));
        let mut resumed = relay.answer().await;
        resumed.resumes(&host).await;
        assert_eq!(soon(status.next()).await, Some(ConnectionStatus::Connected));

        resumed.relay_closes(Some(4001)).await;
        assert_eq!(soon(status.next()).await, Some(ConnectionStatus::Ended(Error::DeviceRevoked)));
        assert_eq!(soon(status.next()).await, None);
        assert_eq!(soon(connection.status().next()).await, Some(ConnectionStatus::Ended(Error::DeviceRevoked)));
    }

    #[tokio::test(start_paused = true)]
    async fn the_status_ends_with_the_connection() {
        let (_relay, connection, _host) = connected().await;
        let mut status = connection.status();
        soon(status.next()).await;
        drop(connection);
        assert_eq!(soon(status.next()).await, None);
    }

    /// 每個 `(Pane, 狀態, 對話)` 一個 Tab。
    fn listed(asked: &Value, chats: &[(&str, &str, &str)]) -> Value {
        assert_eq!(asked["type"], "agents.list");
        let agents: Vec<Value> = chats
            .iter()
            .map(|(pane, status, session)| {
                json!({"pane_id": pane, "workspace_id": "w", "tab_id": format!("{pane}-tab"), "status": status,
                       "session": {"source": "herdr:claude", "agent": "claude", "kind": "id", "value": session}})
            })
            .collect();
        json!({"type": "agents.list.result", "request_id": asked["request_id"], "workspaces": [], "agents": agents})
    }

    impl Host {
        /// 回列表、接受訂閱、再回一次列表;回訂閱的編號。
        async fn shows(&mut self, chats: &[(&str, &str, &str)]) -> Value {
            let mut asked = self.request().await;
            while asked["type"] == "events.unsubscribe" {
                asked = self.request().await;
            }
            self.reply(listed(&asked, chats)).await;
            let subscribing = self.request().await;
            assert_eq!(subscribing["type"], "events.subscribe");
            let stream = subscribing["stream_id"].clone();
            self.reply(json!({"type": "events.subscribe.result", "request_id": subscribing["request_id"], "stream_id": stream}))
                .await;
            let asked = self.request().await;
            self.reply(listed(&asked, chats)).await;
            stream
        }

        async fn has_an_empty_list_because_herdr_is(&mut self, state: &str) {
            let asked = self.request().await;
            assert_eq!(asked["type"], "agents.list");
            self.reply(
                json!({"type": "agents.list.result", "request_id": asked["request_id"], "workspaces": [], "tabs": [], "panes": [], "agents": [],
                              "herdr_state": state}),
            )
            .await;
        }

        /// 有事件,列表變成這樣。
        async fn changes(&mut self, stream: &Value, chats: &[(&str, &str, &str)]) {
            self.reply(json!({"type": "events.event", "stream_id": stream, "event": "pane_agent_status_changed", "data": "{}"}))
                .await;
            let asked = self.request().await;
            self.reply(listed(&asked, chats)).await;
        }

        /// 回答定位請求,直到要預覽;回定位過的對話與預覽請求。
        async fn locates(&mut self) -> (Vec<String>, Value) {
            let mut located = Vec::new();
            loop {
                let asked = self.request().await;
                if asked["type"] != "transcript.locate" {
                    assert_eq!(asked["type"], "conversation.previews", "{asked}");
                    return (located, asked);
                }
                let session = asked["session"]["value"].as_str().unwrap().to_owned();
                self.reply(json!({"type": "transcript.locate.result", "request_id": asked["request_id"], "path": format!("/{session}"), "size": 1}))
                    .await;
                located.push(session);
            }
        }

        async fn previews(&mut self, asked: &Value, previews: &[Value]) {
            self.reply(json!({"type": "conversation.previews.result", "request_id": asked["request_id"], "previews": previews}))
                .await;
        }
    }

    fn preview(key: &Value, version: &str, text: &str) -> Value {
        json!({"key": key, "change": "whole", "version": version, "text": text, "date": "2026-12-24T01:00:00.000Z", "is_from_user": false})
    }

    fn unchanged(key: &Value, version: &str) -> Value {
        json!({"key": key, "change": "unchanged", "version": version})
    }

    fn entries(asked: &Value) -> Vec<(&str, Option<&str>)> {
        let mut entries: Vec<_> = asked["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (entry["path"].as_str().unwrap(), entry["known_version"].as_str()))
            .collect();
        entries.sort_unstable();
        entries
    }

    fn last_messages(chats: &[Chat]) -> Vec<Option<&str>> {
        chats
            .iter()
            .map(|chat| chat.last_message.as_ref().map(|message| message.text.as_str()))
            .collect()
    }

    async fn next_messages(updates: &mut ChatUpdates) -> Vec<Option<String>> {
        let chats = soon(updates.next()).await.unwrap().unwrap();
        last_messages(&chats).into_iter().map(|text| text.map(str::to_owned)).collect()
    }

    fn some(texts: &[&str]) -> Vec<Option<String>> {
        texts.iter().map(|text| Some((*text).to_owned())).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn the_list_comes_first_and_the_last_messages_follow_in_one_request() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_chats();
        host.shows(&[("a", "idle", "s1"), ("b", "idle", "s2")]).await;
        assert_eq!(next_messages(&mut updates).await, [None, None], "還沒問最後一句就先給列表");

        let (mut located, asked) = host.locates().await;
        located.sort_unstable();
        assert_eq!(located, ["s1", "s2"]);
        assert_eq!(entries(&asked), [("/s1", None), ("/s2", None)]);
        let first = asked["entries"][0].clone();
        host.previews(&asked, &[preview(&first["key"], "v1", "第一\u{202e}句")]).await;

        let chats = soon(updates.next()).await.unwrap().unwrap();
        let chat = chats.iter().find(|chat| chat.last_message.is_some()).unwrap();
        let message = chat.last_message.as_ref().unwrap();
        assert_eq!(
            (message.text.as_str(), message.sent_at.as_deref(), message.from_user),
            ("第一句", Some("2026-12-24T01:00:00.000Z"), false)
        );
        assert_eq!(chats.iter().filter(|chat| chat.last_message.is_some()).count(), 1, "讀不到的就是沒有");
        assert!(!format!("{chats:?}").contains("第一"), "除錯輸出不帶對話內容");
    }

    impl Host {
        /// 其他來源的列表:聊天、狀態與對話參照。
        async fn lists_others(&mut self, state: &str, chats: &[(&str, &str, Option<&str>)]) {
            let asked = self.request().await;
            assert_eq!(asked["type"], "agents.list");
            let agents: Vec<Value> = chats
                .iter()
                .map(|(id, status, reference)| {
                    let mut agent = json!({"pane_id": id, "workspace_id": "", "tab_id": "", "status": status, "source": "later-tool", "capabilities": []});
                    if let Some(reference) = reference {
                        agent["conversation"] = json!(reference);
                    }
                    agent
                })
                .collect();
            self.reply(
                json!({"type": "agents.list.result", "request_id": asked["request_id"], "workspaces": [], "agents": agents,
                              "agent_sources": [{"id": "later-tool", "name": "Later", "state": state}]}),
            )
            .await;
        }

        async fn shows_others(&mut self, chats: &[(&str, &str, Option<&str>)]) -> Value {
            let asked = self.request().await;
            assert_eq!(asked["type"], "events.subscribe");
            let stream = asked["stream_id"].clone();
            self.reply(json!({"type": "events.subscribe.result", "request_id": asked["request_id"], "stream_id": stream}))
                .await;
            self.lists_others("available", chats).await;
            stream
        }

        async fn says_sources_changed(&mut self, stream: &Value) {
            self.reply(json!({"type": "events.event", "stream_id": stream, "event": "agent_sources.changed", "data": "{}"}))
                .await;
        }

        /// 下一個請求要一次讀這些參照;回答每一個,`None` 是讀不到。
        async fn is_asked_for(&mut self, expected: &[(&str, Option<&str>)], answers: &[Option<Value>]) {
            let asked = self.request().await;
            assert_eq!(asked["type"], "conversation.previews", "{asked}");
            let entries = asked["entries"].as_array().unwrap();
            let read: Vec<_> = entries
                .iter()
                .map(|entry| (entry["conversation"].as_str().unwrap(), entry["known_version"].as_str()))
                .collect();
            assert_eq!(read, expected);
            assert!(entries.iter().all(|entry| entry.get("path").is_none()));
            let answers = entries.iter().zip(answers).filter_map(|(entry, answer)| {
                let mut answer = answer.clone()?;
                answer["key"] = entry["key"].clone();
                Some(answer)
            });
            self.previews(&asked, &answers.collect::<Vec<_>>()).await;
        }
    }

    async fn next_others(updates: &mut crate::OtherChatUpdates) -> Vec<Option<String>> {
        let listed = soon(updates.next()).await.unwrap().unwrap();
        listed.chats.into_iter().map(|chat| chat.last_message.map(|message| message.text)).collect()
    }

    fn tells(version: &str, text: &str) -> Option<Value> {
        Some(preview(&Value::Null, version, text))
    }

    fn still(version: &str) -> Option<Value> {
        Some(unchanged(&Value::Null, version))
    }

    const WITH_OTHERS: &[&str] = &["agent_sources", "conversation_channel"];

    #[tokio::test(start_paused = true)]
    async fn last_messages_of_other_chats_come_in_one_request_and_only_what_changed_is_read_again() {
        let (_relay, connection, mut host) = connected_with("0.40.0", WITH_OTHERS).await;
        let mut updates = connection.watch_other_chats();
        let stream = host
            .shows_others(&[("a", "idle", Some("r1")), ("b", "idle", Some("r2")), ("c", "idle", None)])
            .await;
        assert_eq!(next_others(&mut updates).await, [None, None, None], "列表先給");
        host.is_asked_for(&[("r1", None), ("r2", None)], &[tells("v1", "一"), tells("v2", "二")]).await;
        assert_eq!(next_others(&mut updates).await, [Some("一".to_owned()), Some("二".to_owned()), None]);
        host.is_not_asked_for(300).await;

        host.says_sources_changed(&stream).await;
        host.lists_others("available", &[("a", "done", Some("r1")), ("b", "idle", Some("r2")), ("c", "idle", None)])
            .await;
        assert_eq!(next_others(&mut updates).await, [Some("一".to_owned()), Some("二".to_owned()), None]);
        host.is_asked_for(&[("r1", Some("v1"))], &[tells("v3", "三")]).await;
        assert_eq!(next_others(&mut updates).await[0].as_deref(), Some("三"));
        host.is_asked_for(&[("r1", Some("v3")), ("r2", Some("v2"))], &[still("v3"), still("v2")]).await;
        host.is_not_asked_for(300).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_that_does_not_show_in_the_list_of_other_chats_is_looked_for_once_a_while() {
        let (_relay, connection, mut host) = connected_with("0.40.0", WITH_OTHERS).await;
        let mut updates = connection.watch_other_chats();
        let chats = [("a", "idle", Some("r1")), ("b", "idle", Some("r2"))];
        let stream = host.shows_others(&chats).await;
        next_others(&mut updates).await;
        host.is_asked_for(&[("r1", None), ("r2", None)], &[tells("v1", "一"), tells("v2", "二")]).await;
        next_others(&mut updates).await;

        let changed = Instant::now();
        for _ in 0..3 {
            host.says_sources_changed(&stream).await;
            host.lists_others("available", &chats).await;
        }
        host.is_asked_for(&[("r1", Some("v1")), ("r2", Some("v2"))], &[still("v1"), tells("v3", "三")])
            .await;
        assert_eq!(changed.elapsed().as_secs(), 30, "合成一次,不馬上每個都讀");
        assert_eq!(next_others(&mut updates).await, some(&["一", "三"]));
        host.is_not_asked_for(300).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_other_chat_that_hides_behind_another_change_is_not_missed() {
        let (_relay, connection, mut host) = connected_with("0.40.0", WITH_OTHERS).await;
        let mut updates = connection.watch_other_chats();
        let stream = host.shows_others(&[("a", "idle", Some("r1")), ("b", "idle", Some("r2"))]).await;
        next_others(&mut updates).await;
        host.is_asked_for(&[("r1", None), ("r2", None)], &[tells("v1", "一"), tells("v2", "二")]).await;
        next_others(&mut updates).await;

        host.says_sources_changed(&stream).await;
        host.lists_others("available", &[("a", "idle", Some("r1")), ("b", "done", Some("r2"))]).await;
        next_others(&mut updates).await;
        host.is_asked_for(&[("r2", Some("v2"))], &[still("v2")]).await;
        host.is_asked_for(&[("r1", Some("v1")), ("r2", Some("v2"))], &[tells("v3", "三"), still("v2")])
            .await;
        assert_eq!(next_others(&mut updates).await, some(&["三", "二"]));
    }

    #[tokio::test(start_paused = true)]
    async fn an_other_chat_whose_title_changed_is_read_again() {
        let (_relay, connection, mut host) = connected_with("0.40.0", WITH_OTHERS).await;
        let mut updates = connection.watch_other_chats();
        let stream = host.shows_others(&[("a", "idle", Some("r1"))]).await;
        next_others(&mut updates).await;
        host.is_asked_for(&[("r1", None)], &[tells("v1", "一")]).await;
        next_others(&mut updates).await;

        host.says_sources_changed(&stream).await;
        let asked = host.request().await;
        host.reply(json!({"type": "agents.list.result", "request_id": asked["request_id"], "workspaces": [],
                          "agents": [{"pane_id": "a", "workspace_id": "", "tab_id": "", "status": "idle", "source": "later-tool", "capabilities": [],
                                      "conversation": "r1", "title": "新標題"}],
                          "agent_sources": [{"id": "later-tool", "name": "Later", "state": "available"}]}))
            .await;
        next_others(&mut updates).await;
        let changed = Instant::now();
        host.is_asked_for(&[("r1", Some("v1"))], &[tells("v2", "二")]).await;
        assert_eq!(changed.elapsed().as_secs(), 0);
        assert_eq!(next_others(&mut updates).await, some(&["二"]));
    }

    #[tokio::test(start_paused = true)]
    async fn one_other_chat_that_hangs_does_not_take_the_last_messages_of_the_rest() {
        let (_relay, connection, mut host) = connected_with("0.40.0", WITH_OTHERS).await;
        let mut updates = connection.watch_other_chats();
        host.shows_others(&[("a", "idle", Some("r1")), ("b", "idle", Some("r2"))]).await;
        next_others(&mut updates).await;
        let asked = host.request().await;
        sleep(Duration::from_secs(25)).await;
        let answer = preview(&asked["entries"][1]["key"], "v2", "二");
        host.previews(&asked, &[answer]).await;
        assert_eq!(next_others(&mut updates).await, [None, Some("二".to_owned())]);
        host.is_asked_for(&[("r1", None)], &[tells("v1", "一")]).await;
        assert_eq!(next_others(&mut updates).await, some(&["一", "二"]));
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_last_message_of_an_other_chat_is_not_shown_when_it_cannot_be_read_now() {
        let (_relay, connection, mut host) = connected_with("0.40.0", WITH_OTHERS).await;
        let mut updates = connection.watch_other_chats();
        let refresher = updates.refresher();
        let stream = host.shows_others(&[("a", "idle", Some("r1"))]).await;
        next_others(&mut updates).await;
        host.is_asked_for(&[("r1", None)], &[tells("v1", "一")]).await;
        assert_eq!(next_others(&mut updates).await, some(&["一"]));

        host.says_sources_changed(&stream).await;
        host.lists_others("available", &[("a", "done", Some("r1"))]).await;
        next_others(&mut updates).await;
        host.is_asked_for(&[("r1", Some("v1"))], &[None]).await;
        assert_eq!(next_others(&mut updates).await, [None]);
        for _ in 0..2 {
            host.is_asked_for(&[("r1", None)], &[None]).await;
        }
        host.is_not_asked_for(300).await;

        let (refreshed, ()) = tokio::join!(refresher.refresh(), async {
            host.lists_others("available", &[("a", "done", Some("r1"))]).await;
            host.is_asked_for(&[("r1", None)], &[None]).await;
        });
        assert_eq!(refreshed, Ok(()));
        for _ in 0..2 {
            host.is_asked_for(&[("r1", None)], &[None]).await;
        }
        host.is_not_asked_for(300).await;

        host.says_sources_changed(&stream).await;
        host.lists_others("available", &[("a", "idle", Some("r1"))]).await;
        next_others(&mut updates).await;
        host.is_asked_for(&[("r1", None)], &[tells("v1", "一")]).await;
        assert_eq!(next_others(&mut updates).await, some(&["一"]));
        host.says_sources_changed(&stream).await;
        host.lists_others("not_running", &[("a", "unknown", None)]).await;
        assert_eq!(next_others(&mut updates).await, [None], "來源不在了,馬上就沒有");
        host.is_not_asked_for(300).await;
    }

    #[tokio::test(start_paused = true)]
    async fn other_chats_of_a_host_that_cannot_tell_last_messages_are_still_listed() {
        let (_relay, connection, mut host) = connected_with("0.40.0", &["agent_sources"]).await;
        let mut updates = connection.watch_other_chats();
        let refresher = updates.refresher();
        host.shows_others(&[("a", "working", Some("r1"))]).await;
        assert_eq!(next_others(&mut updates).await, [None]);
        host.is_not_asked_for(300).await;
        let (refreshed, ()) = tokio::join!(refresher.refresh(), host.lists_others("available", &[("a", "working", Some("r1"))]));
        assert_eq!(refreshed, Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn whether_the_host_judged_the_last_message_can_be_told_apart() {
        for judged in [None, Some(false), Some(true)] {
            let (_relay, connection, mut host) = connected().await;
            let mut updates = connection.watch_chats();
            host.shows(&[("a", "idle", "s1")]).await;
            next_messages(&mut updates).await;
            let (_, asked) = host.locates().await;
            let mut answer = preview(&asked["entries"][0]["key"], "v1", "to\u{200e}ken: hunter2");
            if let Some(judged) = judged {
                answer["may_contain_secret"] = json!(judged);
            }
            host.previews(&asked, &[answer]).await;

            let chats = soon(updates.next()).await.unwrap().unwrap();
            let message = chats[0].last_message.as_ref().unwrap();
            assert_eq!((message.may_contain_secret, message.text.as_str()), (judged, "token: hunter2"));
            assert!(!format!("{chats:?}{message:?}").contains("hunter2"));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_working_chat_is_read_again_every_thirty_seconds_and_a_quiet_one_only_when_it_changes() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_chats();
        let stream = host.shows(&[("a", "working", "s1"), ("b", "idle", "s2")]).await;
        next_messages(&mut updates).await;
        let (_, asked) = host.locates().await;
        let started = Instant::now();
        let texts: Vec<Value> = asked["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| preview(&entry["key"], &format!("v{}", entry["path"].as_str().unwrap()), entry["path"].as_str().unwrap()))
            .collect();
        host.previews(&asked, &texts).await;
        assert_eq!(next_messages(&mut updates).await, some(&["/s1", "/s2"]));

        for round in 1..=2 {
            let asked = host.request().await;
            assert_eq!((Instant::now() - started).as_secs(), round * 30);
            assert_eq!(entries(&asked), [("/s1", Some("v/s1"))], "只問工作中的,而且不必再定位");
            host.previews(&asked, &[unchanged(&asked["entries"][0]["key"], "v/s1")]).await;
        }

        host.changes(&stream, &[("a", "done", "s1"), ("b", "idle", "s2")]).await;
        assert_eq!(next_messages(&mut updates).await, some(&["/s1", "/s2"]), "狀態先變,最後一句沿用舊的");
        let asked = host.request().await;
        assert_eq!(entries(&asked), [("/s1", Some("v/s1"))]);
        host.previews(&asked, &[json!({"key": asked["entries"][0]["key"], "change": "appended", "version": "v2"})])
            .await;
        let asked = host.request().await;
        assert_eq!(entries(&asked), [("/s1", Some("v2"))], "停下來之後再補讀一次,避免最後一句還沒寫完");
        host.previews(&asked, &[preview(&asked["entries"][0]["key"], "v3", "好了")]).await;
        assert_eq!(next_messages(&mut updates).await, some(&["好了", "/s2"]), "附加的部分沒有新的話時沿用舊的");

        for _ in 0..10 {
            let quiet = timeout(Duration::from_secs(30), host.request()).await;
            assert!(quiet.is_err(), "都閒著就不問:{quiet:?}");
            host.channel.send(Frame::Ping).await;
        }
    }

    impl Host {
        /// 開始讀列表與最後一句,都是 `v1`;回訂閱的編號。
        async fn shows_with_last_messages(&mut self, updates: &mut ChatUpdates, chats: &[(&str, &str, &str)]) -> Value {
            let stream = self.shows(chats).await;
            next_messages(updates).await;
            let (_, asked) = self.locates().await;
            let previews: Vec<_> = asked["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| preview(&entry["key"], "v1", "舊的"))
                .collect();
            self.previews(&asked, &previews).await;
            next_messages(updates).await;
            stream
        }

        async fn pushes(&mut self, stream: &Value, event: &str, pane: &str) {
            self.reply(json!({"type": "events.event", "stream_id": stream, "event": event, "pane_id": pane}))
                .await;
        }

        /// 不接受訂閱。
        async fn refuses_to_subscribe(&mut self, code: &str, herdr_code: Option<&str>) {
            let asked = self.request().await;
            assert_eq!(asked["type"], "events.subscribe");
            self.reply(json!({"type": "error", "request_id": asked["request_id"], "code": code, "herdr_code": herdr_code, "message": "x"}))
                .await;
        }

        /// 直到下一次要訂閱為止列表都是 `chats`、最後一句都讀不到,然後以有 Pane 不在了拒絕訂閱。
        async fn says_a_pane_is_gone(&mut self, chats: &[(&str, &str, &str)]) {
            loop {
                let asked = self.request().await;
                let failed = json!({"type": "error", "request_id": asked["request_id"], "code": "internal_error", "message": "x"});
                match asked["type"].as_str().unwrap() {
                    "agents.list" => self.reply(listed(&asked, chats)).await,
                    "events.subscribe" => {
                        let mut refusal = failed;
                        refusal["code"] = json!("herdr_error");
                        refusal["herdr_code"] = json!("pane_not_found");
                        return self.reply(refusal).await;
                    }
                    _ => self.reply(failed).await,
                }
            }
        }

        async fn lists(&mut self, chats: &[(&str, &str, &str)]) {
            let asked = self.request().await;
            self.reply(listed(&asked, chats)).await;
        }

        /// 列表都是 `chats`,接受 Workspace 的訂閱並讓它再讀一次;一直只讀列表、不訂閱就失敗。
        async fn subscribes_to_workspaces(&mut self, chats: &[(&str, &str, &str)]) -> Value {
            self.subscribes_while_showing(|asked| workspace(asked, chats)).await
        }

        /// 以 `answer` 回列表,直到接受訂閱並再回一次列表;回訂閱的編號。
        async fn subscribes_while_showing(&mut self, answer: impl Fn(&Value) -> Value) -> Value {
            for _ in 0..8 {
                let asked = self.request().await;
                match asked["type"].as_str().unwrap() {
                    "agents.list" => self.reply(answer(&asked)).await,
                    "events.subscribe" => {
                        let stream = asked["stream_id"].clone();
                        self.reply(json!({"type": "events.subscribe.result", "request_id": asked["request_id"], "stream_id": stream}))
                            .await;
                        let asked = self.request().await;
                        self.reply(answer(&asked)).await;
                        return stream;
                    }
                    _ => {}
                }
            }
            panic!("不停重讀列表,沒有重新訂閱");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_chat_an_event_mentions_is_checked_again_even_if_its_status_is_the_same_as_before() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_chats();
        let chats = [("a", "idle", "s1"), ("b", "idle", "s2")];
        let stream = host.shows_with_last_messages(&mut updates, &chats).await;

        host.pushes(&stream, "pane_agent_status_changed", "a").await;
        host.pushes(&stream, "pane_agent_status_changed", "a").await;
        host.lists(&chats).await;
        let asked = soon(host.request()).await;
        assert_eq!(entries(&asked), [("/s1", Some("v1"))], "只問事件提到的,帶已知的版本");
        host.previews(&asked, &[preview(&asked["entries"][0]["key"], "v2", "新的")]).await;
        assert_eq!(next_messages(&mut updates).await, some(&["新的", "舊的"]));

        let asked = host.request().await;
        assert_eq!(entries(&asked), [("/s1", Some("v2"))], "當下可能還沒寫完,之後再補讀一次");
        host.previews(&asked, &[unchanged(&asked["entries"][0]["key"], "v2")]).await;
        assert!(timeout(Duration::from_secs(40), updates.next()).await.is_err(), "沒變就不給");
    }

    #[tokio::test(start_paused = true)]
    async fn a_chat_that_closed_before_the_subscription_is_not_an_error_and_refusals_are_not_repeated_quickly() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_chats();
        host.lists(&[("a", "idle", "s1"), ("b", "idle", "s2")]).await;
        assert_eq!(soon(updates.next()).await.unwrap().unwrap().len(), 2);
        host.refuses_to_subscribe("herdr_error", Some("pane_not_found")).await;

        let refused = Instant::now();
        host.lists(&[("a", "idle", "s1")]).await;
        assert_eq!(refused.elapsed().as_secs(), 0, "第一次馬上重讀");
        assert_eq!(soon(updates.next()).await.unwrap().map(|chats| chats.len()), Ok(1), "不說 herdr 沒有回應");

        let mut waits = Vec::new();
        for _ in 0..4 {
            let started = Instant::now();
            host.says_a_pane_is_gone(&[("a", "idle", "s1")]).await;
            waits.push(started.elapsed().as_secs());
        }
        assert!(waits.windows(2).skip(1).all(|pair| pair[0] < pair[1]), "越隔越久:{waits:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn refreshing_while_the_subscription_is_refused_does_not_make_the_wait_longer() {
        let (_relay, connection, mut host) = connected().await;
        let updates = connection.watch_chats();
        let chats = [("a", "idle", "s1")];
        for _ in 0..3 {
            host.says_a_pane_is_gone(&chats).await;
        }
        let refused = Instant::now();
        for _ in 0..5 {
            let refresher = updates.refresher();
            let refreshed = tokio::spawn(async move { refresher.refresh().await });
            host.says_a_pane_is_gone(&chats).await;
            let asked = host.request().await;
            host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "internal_error", "message": "x"}))
                .await;
            soon(refreshed).await.unwrap().unwrap_err();
            assert!(refused.elapsed() < Duration::from_secs(1), "要求了就馬上重讀");
        }
        host.says_a_pane_is_gone(&chats).await;
        assert_eq!(refused.elapsed().as_secs(), 2, "照原本排的時間再試");
        let refused = Instant::now();
        host.says_a_pane_is_gone(&chats).await;
        assert_eq!(refused.elapsed().as_secs(), 4);
    }

    /// 一個 Workspace,每個聊天各一個 Tab 與 Pane。
    fn workspace(asked: &Value, chats: &[(&str, &str, &str)]) -> Value {
        let mut answer = listed(asked, chats);
        let tab = |pane: &str| json!({"tab_id": format!("{pane}-tab"), "workspace_id": "w", "label": pane});
        let pane = |pane: &str| {
            json!({"pane_id": pane, "terminal_id": format!("{pane}-terminal"), "workspace_id": "w", "tab_id": format!("{pane}-tab"),
                   "focused": false, "agent": "claude", "agent_status": "idle"})
        };
        answer["workspaces"] = json!([{"workspace_id": "w", "label": "w"}]);
        answer["tabs"] = chats.iter().map(|chat| tab(chat.0)).collect();
        answer["panes"] = chats.iter().map(|chat| pane(chat.0)).collect();
        answer
    }

    #[tokio::test(start_paused = true)]
    async fn workspaces_go_on_when_a_pane_closed_before_the_subscription() {
        let (_relay, connection, mut host) = connected_without_last_messages().await;
        let mut updates = connection.watch_workspaces();
        let asked = host.request().await;
        host.reply(workspace(&asked, &[("a", "idle", "s1"), ("b", "idle", "s2")])).await;
        assert_eq!(soon(updates.next()).await.unwrap().unwrap()[0].tabs.len(), 2);

        let mut waits = Vec::new();
        for _ in 0..5 {
            host.refuses_to_subscribe("herdr_error", Some("pane_not_found")).await;
            let refused = Instant::now();
            let asked = host.request().await;
            waits.push(refused.elapsed().as_secs());
            host.reply(workspace(&asked, &[("a", "idle", "s1")])).await;
        }
        assert_eq!(waits, [0, 1, 2, 4, 8], "第一次馬上重讀,之後越隔越久");
        assert_eq!(
            soon(updates.next()).await.unwrap().map(|listed| listed[0].tabs.len()),
            Ok(1),
            "不說 herdr 沒有回應"
        );

        let subscribing = host.request().await;
        let stream = subscribing["stream_id"].clone();
        host.reply(json!({"type": "events.subscribe.result", "request_id": subscribing["request_id"], "stream_id": stream}))
            .await;
        for chats in [&[("a", "idle", "s1")][..], &[("a", "idle", "s1"), ("c", "idle", "s3")]] {
            let asked = host.request().await;
            host.reply(workspace(&asked, chats)).await;
            host.pushes(&stream, "pane.agent_detected", "c").await;
        }
        assert_eq!(soon(updates.next()).await.unwrap().map(|listed| listed[0].tabs.len()), Ok(2));
        while host.request().await["type"] != "events.subscribe" {}
    }

    const ONE_CHAT: [(&str, &str, &str); 1] = [("a", "idle", "s1")];

    /// 看著一個 Workspace,直到訂閱成立、列表也重讀過。
    async fn workspaces_followed(updates: &mut WorkspaceUpdates, host: &mut Host) -> Value {
        let asked = host.request().await;
        host.reply(workspace(&asked, &ONE_CHAT)).await;
        soon(updates.next()).await.unwrap().unwrap();
        host.subscribes_to_workspaces(&ONE_CHAT).await
    }

    /// 沒有事件就不再讀,有事件還收得到變化。
    async fn workspaces_still_followed(updates: &mut WorkspaceUpdates, host: &mut Host, stream: &Value) {
        assert!(timeout(Duration::from_secs(30), host.request()).await.is_err(), "沒有事件就不再讀");
        host.pushes(stream, "pane.agent_detected", "b").await;
        let asked = host.request().await;
        host.reply(workspace(&asked, &[("a", "idle", "s1"), ("b", "idle", "s2")])).await;
        assert_eq!(soon(updates.next()).await.unwrap().unwrap()[0].tabs.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn workspaces_are_subscribed_to_again_after_the_host_forgot_the_session() {
        let (mut relay, connection, mut host) = connected_without_last_messages().await;
        let mut updates = connection.watch_workspaces();
        workspaces_followed(&mut updates, &mut host).await;

        host.relay_closes(None).await;
        let mut host = relay.answer().await;
        host.starts_over_at("0.30.0", &[]).await;
        let stream = host.subscribes_to_workspaces(&ONE_CHAT).await;
        workspaces_still_followed(&mut updates, &mut host, &stream).await;
    }

    #[tokio::test(start_paused = true)]
    async fn workspaces_are_subscribed_to_again_when_events_came_faster_than_they_were_read() {
        let (_relay, connection, mut host) = connected_without_last_messages().await;
        let mut updates = connection.watch_workspaces();
        let stream = workspaces_followed(&mut updates, &mut host).await;

        host.pushes(&stream, "pane.agent_detected", "a").await;
        let asked = host.request().await;
        for _ in 0..300 {
            host.pushes(&stream, "pane.agent_detected", "a").await;
        }
        host.reply(workspace(&asked, &ONE_CHAT)).await;
        let stream = host.subscribes_to_workspaces(&ONE_CHAT).await;
        workspaces_still_followed(&mut updates, &mut host, &stream).await;
    }

    /// 這些 Agent 都在同一個 Tab。
    fn agents_sharing_a_tab(asked: &Value, chats: &[(&str, &str, &str)]) -> Value {
        let mut answer = workspace(asked, chats);
        for pane in answer["panes"].as_array_mut().unwrap() {
            pane["tab_id"] = json!("a-tab");
            pane["terminal_title_stripped"] = json!("Claude Code");
        }
        answer
    }

    /// 一個 Tab 有兩個 Agent 與一個標題是 `title` 的終端機。
    fn shared_tab(asked: &Value, title: &str) -> Value {
        let mut answer = agents_sharing_a_tab(asked, &[("a", "idle", "s1"), ("b", "idle", "s2")]);
        answer["panes"].as_array_mut().unwrap().push(
            json!({"pane_id": "t", "workspace_id": "w", "tab_id": "a-tab", "focused": false, "agent_status": "unknown", "terminal_title_stripped": title}),
        );
        answer
    }

    fn titles(listed: &[Workspace]) -> Vec<Option<&str>> {
        listed[0].tabs[0].panes.iter().map(|pane| pane.title.as_deref()).collect()
    }

    fn said(listed: &[Workspace]) -> Vec<Option<&str>> {
        let agents = listed[0].tabs[0].panes.iter().filter_map(|pane| pane.agent.as_ref());
        agents.map(|agent| agent.last_message.as_ref().map(|message| message.text.as_str())).collect()
    }

    /// 看著 [`shared_tab`],直到兩個最後一句都有了;回訂閱的編號。
    async fn shared_tab_followed(updates: &mut WorkspaceUpdates, host: &mut Host) -> Value {
        let asked = host.request().await;
        host.reply(shared_tab(&asked, "vim")).await;
        let listed = soon(updates.next()).await.unwrap().unwrap();
        assert_eq!((titles(&listed), said(&listed)), (vec![None, None, Some("vim")], vec![None, None]), "列表先給");

        let subscribing = host.request().await;
        assert_eq!(subscribing["type"], "events.subscribe");
        let stream = subscribing["stream_id"].clone();
        host.reply(json!({"type": "events.subscribe.result", "request_id": subscribing["request_id"], "stream_id": stream}))
            .await;
        let asked = host.request().await;
        host.reply(shared_tab(&asked, "vim")).await;
        let (_, asked) = host.locates().await;
        assert_eq!(entries(&asked), [("/s1", None), ("/s2", None)]);
        let answers: Vec<Value> = (asked["entries"].as_array().unwrap().iter())
            .map(|entry| preview(&entry["key"], "v1", entry["path"].as_str().unwrap()))
            .collect();
        host.previews(&asked, &answers).await;
        let listed = soon(updates.next()).await.unwrap().unwrap();
        assert_eq!(said(&listed), [Some("/s1"), Some("/s2")]);
        assert_eq!(listed[0].chat(&PaneId::from("b".to_owned())).unwrap().last_message.unwrap().text, "/s2");
        stream
    }

    #[tokio::test(start_paused = true)]
    async fn every_agent_in_a_tab_has_its_own_last_message_and_only_the_mentioned_one_is_read_again() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_workspaces();
        let stream = shared_tab_followed(&mut updates, &mut host).await;

        host.pushes(&stream, "pane.agent_status_changed", "b").await;
        let asked = host.request().await;
        host.reply(shared_tab(&asked, "vim")).await;
        let asked = host.request().await;
        assert_eq!(entries(&asked), [("/s2", Some("v1"))]);
        host.previews(&asked, &[preview(&asked["entries"][0]["key"], "v2", "好了")]).await;
        assert_eq!(said(&soon(updates.next()).await.unwrap().unwrap()), [Some("/s1"), Some("好了")]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_title_that_keeps_changing_is_read_again_only_every_two_seconds() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_workspaces();
        let stream = shared_tab_followed(&mut updates, &mut host).await;

        for title in ["10%", "20%"] {
            let changed = Instant::now();
            for _ in 0..50 {
                host.pushes(&stream, "pane_updated", "t").await;
            }
            let asked = host.request().await;
            assert_eq!(changed.elapsed().as_secs(), 2);
            host.reply(shared_tab(&asked, title)).await;
            assert_eq!(titles(&soon(updates.next()).await.unwrap().unwrap()), [None, None, Some(title)]);
        }

        host.pushes(&stream, "pane_updated", "a").await;
        assert!(
            timeout(Duration::from_secs(30), host.request()).await.is_err(),
            "Agent 換標題不必重讀,標題沒變也不讀"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_terminal_that_starts_an_agent_has_a_last_message_instead_of_a_title_until_the_agent_ends() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_workspaces();
        let stream = shared_tab_followed(&mut updates, &mut host).await;

        host.pushes(&stream, "pane.agent_detected", "t").await;
        let chats = [("a", "idle", "s1"), ("b", "idle", "s2"), ("t", "idle", "s3")];
        let stream = host.subscribes_while_showing(|asked| agents_sharing_a_tab(asked, &chats)).await;
        let listed = soon(updates.next()).await.unwrap().unwrap();
        assert_eq!((titles(&listed), said(&listed)), (vec![None; 3], vec![Some("/s1"), Some("/s2"), None]));
        let (_, asked) = host.locates().await;
        assert_eq!(entries(&asked), [("/s1", Some("v1")), ("/s2", Some("v1")), ("/s3", None)]);
        let key = |at: usize| &asked["entries"][at]["key"];
        host.previews(&asked, &[unchanged(key(0), "v1"), unchanged(key(1), "v1"), preview(key(2), "v1", "/s3")])
            .await;
        assert_eq!(said(&soon(updates.next()).await.unwrap().unwrap()), [Some("/s1"), Some("/s2"), Some("/s3")]);
        host.pushes(&stream, "pane_updated", "t").await;
        assert!(timeout(Duration::from_secs(30), host.request()).await.is_err(), "已經是 Agent,換標題不必重讀");

        host.pushes(&stream, "pane.agent_detected", "t").await;
        let stream = host.subscribes_while_showing(|asked| shared_tab(asked, "zsh")).await;
        let listed = soon(updates.next()).await.unwrap().unwrap();
        assert_eq!(
            (titles(&listed), said(&listed)),
            (vec![None, None, Some("zsh")], vec![Some("/s1"), Some("/s2")])
        );
        let (_, asked) = host.locates().await;
        let key = |at: usize| &asked["entries"][at]["key"];
        host.previews(&asked, &[unchanged(key(0), "v1"), unchanged(key(1), "v1")]).await;
        host.pushes(&stream, "pane_updated", "t").await;
        let asked = host.request().await;
        host.reply(shared_tab(&asked, "make")).await;
        assert_eq!(titles(&soon(updates.next()).await.unwrap().unwrap()), [None, None, Some("make")]);
    }

    #[tokio::test(start_paused = true)]
    async fn every_agents_last_message_is_checked_after_the_host_forgot_the_session() {
        let (mut relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_workspaces();
        shared_tab_followed(&mut updates, &mut host).await;

        host.relay_closes(None).await;
        let mut host = relay.answer().await;
        host.starts_over().await;
        host.subscribes_while_showing(|asked| shared_tab(asked, "vim")).await;
        let (located, asked) = host.locates().await;
        assert_eq!(located, ["s1", "s2"], "路徑要重新定位");
        let key = |at: usize| &asked["entries"][at]["key"];
        host.previews(&asked, &[preview(key(0), "v2", "斷線時說的"), preview(key(1), "v1", "/s2")])
            .await;
        assert_eq!(said(&soon(updates.next()).await.unwrap().unwrap()), [Some("斷線時說的"), Some("/s2")]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_terminal_without_a_title_has_none() {
        let (_relay, connection, mut host) = connected().await;
        for (sent, expected) in [
            (json!(null), None),
            (json!(""), None),
            (json!(" \u{202e} "), None),
            (json!("make\n\u{202e}test"), Some("maketest")),
        ] {
            let asking = tokio::spawn({
                let connection = connection.clone();
                async move { connection.workspaces().await }
            });
            let asked = host.request().await;
            let mut answer = shared_tab(&asked, "");
            if sent.is_null() {
                answer["panes"][2].as_object_mut().unwrap().remove("terminal_title_stripped");
            } else {
                answer["panes"][2]["terminal_title_stripped"] = sent;
            }
            host.reply(answer).await;
            assert_eq!(titles(&asking.await.unwrap().unwrap()), [None, None, expected]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn workspaces_are_read_again_every_thirty_seconds_from_a_herdr_without_events() {
        let (_relay, connection, mut host) = connected_without_last_messages().await;
        let mut updates = connection.watch_workspaces();
        let chats = [("a", "idle", "s1")];
        let asked = host.request().await;
        host.reply(workspace(&asked, &chats)).await;
        soon(updates.next()).await.unwrap().unwrap();
        for _ in 0..2 {
            host.refuses_to_subscribe("herdr_capability_missing", None).await;
            let refused = Instant::now();
            let asked = host.request().await;
            assert_eq!(refused.elapsed().as_secs(), 30);
            host.reply(workspace(&asked, &chats)).await;
        }
        assert!(timeout(Duration::from_millis(1), updates.next()).await.is_err(), "沒變就不給,也沒有錯誤");
    }

    #[tokio::test(start_paused = true)]
    async fn lists_waiting_to_be_read_again_end_with_the_connection() {
        let chats = [("a", "idle", "s1")];
        let (_relay, connection, mut host) = connected_without_last_messages().await;
        let mut workspaces = connection.watch_workspaces();
        let asked = host.request().await;
        host.reply(workspace(&asked, &chats)).await;
        soon(workspaces.next()).await.unwrap().unwrap();
        host.refuses_to_subscribe("herdr_capability_missing", None).await;
        sleep(Duration::from_millis(1)).await;
        let left = Instant::now();
        drop(connection);
        while workspaces.next().await.is_some() {}
        assert!(left.elapsed() < Duration::from_secs(5), "{:?}", left.elapsed());

        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_chats();
        for _ in 0..5 {
            host.says_a_pane_is_gone(&chats).await;
        }
        sleep(Duration::from_millis(1)).await;
        let left = Instant::now();
        drop(connection);
        while updates.next().await.is_some() {}
        assert!(left.elapsed() < Duration::from_secs(5), "{:?}", left.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_herdr_without_events_is_asked_again_every_thirty_seconds_and_that_is_not_an_error() {
        for (code, herdr_code) in [("herdr_capability_missing", None), ("herdr_error", Some("invalid_request"))] {
            let (_relay, connection, mut host) = connected().await;
            let mut updates = connection.watch_chats();
            host.lists(&[("a", "idle", "s1")]).await;
            next_messages(&mut updates).await;
            host.refuses_to_subscribe(code, herdr_code).await;
            let (_, asked) = host.locates().await;
            host.previews(&asked, &[preview(&asked["entries"][0]["key"], "v1", "舊的")]).await;
            assert_eq!(next_messages(&mut updates).await, some(&["舊的"]));

            for round in 1..=2 {
                let before = Instant::now();
                host.lists(&[("a", "idle", "s1")]).await;
                assert_eq!(before.elapsed().as_secs(), 30, "{round}");
                host.refuses_to_subscribe(code, herdr_code).await;
                let asked = host.request().await;
                assert_eq!(entries(&asked), [("/s1", Some("v1"))]);
                host.previews(&asked, &[unchanged(&asked["entries"][0]["key"], "v1")]).await;
            }
            assert!(timeout(Duration::from_millis(1), updates.next()).await.is_err(), "沒變就不給,也沒有錯誤");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_refresh_reads_everything_once_for_everyone_waiting_and_says_when_it_is_done() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_chats();
        let chats = [("a", "idle", "s1")];
        host.shows_with_last_messages(&mut updates, &chats).await;
        let refresher = updates.refresher();
        let refresh = || {
            let refresher = refresher.clone();
            tokio::spawn(async move { refresher.refresh().await })
        };

        let first = refresh();
        let asked = soon(host.request()).await;
        let second = refresh();
        host.reply(listed(&asked, &chats)).await;
        let asked = soon(host.request()).await;
        assert_eq!(entries(&asked), [("/s1", Some("v1"))], "沒變的不重新傳內容");
        let third = refresh();
        sleep(Duration::from_secs(1)).await;
        assert!(!first.is_finished());
        host.previews(&asked, &[preview(&asked["entries"][0]["key"], "v2", "新的")]).await;
        for refreshed in [first, second, third] {
            assert_eq!(soon(refreshed).await.unwrap(), Ok(()));
        }
        assert_eq!(next_messages(&mut updates).await, some(&["新的"]));
        assert!(timeout(Duration::from_secs(20), host.request()).await.is_err(), "只讀一次");
        host.channel.send(Frame::Ping).await;

        let failing = refresh();
        host.lists(&chats).await;
        let asked = host.request().await;
        host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "internal_error", "message": "x"}))
            .await;
        assert_eq!(soon(failing).await.unwrap(), Err(Error::HostBusy), "最後一句沒有讀到");
        assert!(timeout(Duration::from_secs(1), updates.next()).await.is_err(), "原來的內容留著");

        let failing = refresh();
        let asked = host.request().await;
        host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "herdr_error", "message": "x"}))
            .await;
        assert_eq!(soon(failing).await.unwrap(), Err(Error::HerdrFailed));
        assert_eq!(soon(updates.next()).await, Some(Err(Error::HerdrFailed)));

        let started = Instant::now();
        let hurried = refresh();
        host.shows(&chats).await;
        let (_, asked) = host.locates().await;
        host.previews(&asked, &[preview(&asked["entries"][0]["key"], "v2", "新的")]).await;
        assert_eq!(soon(hurried).await.unwrap(), Ok(()));
        assert!(started.elapsed() < Duration::from_millis(500), "不等重試的時間");

        drop(updates);
        assert_eq!(soon(refresher.refresh()).await, Err(Error::ConnectionFailed));
    }

    #[tokio::test(start_paused = true)]
    async fn every_last_message_is_checked_after_subscribing_again_because_events_in_between_are_lost() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_chats();
        let stream = host.shows_with_last_messages(&mut updates, &[("a", "idle", "s1"), ("b", "idle", "s2")]).await;

        let chats = [("a", "idle", "s1"), ("b", "idle", "s2"), ("c", "idle", "s3")];
        host.pushes(&stream, "pane_agent_detected", "c").await;
        host.lists(&chats).await;
        let mut asked = host.request().await;
        while asked["type"] == "events.unsubscribe" {
            asked = host.request().await;
        }
        assert_eq!(asked["type"], "events.subscribe");
        host.reply(json!({"type": "events.subscribe.result", "request_id": asked["request_id"], "stream_id": asked["stream_id"]}))
            .await;
        host.lists(&chats).await;

        let (located, asked) = host.locates().await;
        assert_eq!(located, ["s3"]);
        assert_eq!(entries(&asked), [("/s1", Some("v1")), ("/s2", Some("v1")), ("/s3", None)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refresh_that_missed_one_last_message_fails_even_if_another_was_read_afterwards() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_chats();
        let chats = [("a", "idle", "s1"), ("b", "idle", "s2")];
        let stream = host.shows_with_last_messages(&mut updates, &chats).await;
        let refresher = updates.refresher();
        let refreshed = tokio::spawn(async move { refresher.refresh().await });
        host.lists(&chats).await;
        let both = host.request().await;
        assert_eq!(entries(&both).len(), 2);
        host.pushes(&stream, "pane_agent_status_changed", "a").await;
        host.lists(&chats).await;
        host.reply(json!({"type": "error", "request_id": both["request_id"], "code": "internal_error", "message": "x"}))
            .await;

        let (_, asked) = host.locates().await;
        assert_eq!(entries(&asked), [("/s1", Some("v1"))]);
        host.previews(&asked, &[unchanged(&asked["entries"][0]["key"], "v1")]).await;

        assert_eq!(soon(refreshed).await.unwrap(), Err(Error::HostBusy));
    }

    #[tokio::test(start_paused = true)]
    async fn a_refresh_is_not_held_up_by_a_long_wait_and_does_not_make_the_next_wait_longer() {
        let (_relay, connection, mut host) = connected().await;
        let updates = connection.watch_chats();
        let chats = [("a", "idle", "s1")];
        for _ in 0..5 {
            let stream = host.shows(&chats).await;
            host.locates().await;
            host.reply(json!({"type": "events.ended", "stream_id": stream})).await;
        }
        let stream = host.shows(&chats).await;
        host.locates().await;
        let refresher = updates.refresher();
        let refreshed = tokio::spawn(async move { refresher.refresh().await });
        host.lists(&chats).await;
        host.reply(json!({"type": "events.ended", "stream_id": stream})).await;
        let ended = Instant::now();
        host.shows(&chats).await;
        assert!(ended.elapsed() < Duration::from_secs(3), "{:?}", ended.elapsed());
        let (_, asked) = host.locates().await;
        host.previews(&asked, &[preview(&asked["entries"][0]["key"], "v1", "新的")]).await;
        assert_eq!(soon(refreshed).await.unwrap(), Ok(()));

        let (_relay, connection, mut host) = connected().await;
        let updates = connection.watch_chats();
        for round in 0..6 {
            let refresher = updates.refresher();
            let refreshed = (round > 0).then(|| tokio::spawn(async move { refresher.refresh().await }));
            let asked = host.request().await;
            host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "herdr_error", "message": "x"}))
                .await;
            if let Some(refreshed) = refreshed {
                assert_eq!(soon(refreshed).await.unwrap(), Err(Error::HerdrFailed));
            }
        }
        let failed = Instant::now();
        host.request().await;
        assert!(failed.elapsed() < Duration::from_secs(3), "{:?}", failed.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_conversation_drops_the_old_last_message() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_chats();
        let stream = host.shows(&[("a", "idle", "s1")]).await;
        next_messages(&mut updates).await;
        let (_, asked) = host.locates().await;
        host.previews(&asked, &[preview(&asked["entries"][0]["key"], "v1", "舊的")]).await;
        assert_eq!(next_messages(&mut updates).await, some(&["舊的"]));

        host.changes(&stream, &[("a", "idle", "s9")]).await;
        assert_eq!(next_messages(&mut updates).await, [None]);
        let (located, asked) = host.locates().await;
        assert_eq!((located, entries(&asked)), (vec!["s9".to_owned()], vec![("/s9", None)]));
    }

    #[tokio::test(start_paused = true)]
    async fn after_the_host_forgot_the_session_the_last_messages_stay_and_are_located_again() {
        for (judged, known) in [(Some(false), Some("v1")), (Some(true), Some("v1")), (None, None)] {
            let (mut relay, connection, mut host) = connected().await;
            let mut updates = connection.watch_chats();
            host.shows(&[("a", "idle", "s1")]).await;
            next_messages(&mut updates).await;
            let (_, asked) = host.locates().await;
            let mut answer = preview(&asked["entries"][0]["key"], "v1", "一");
            if let Some(judged) = judged {
                answer["may_contain_secret"] = json!(judged);
            }
            host.previews(&asked, &[answer]).await;
            assert_eq!(next_messages(&mut updates).await, some(&["一"]));

            host.relay_closes(None).await;
            let mut host = relay.answer().await;
            host.starts_over().await;
            host.shows(&[("a", "done", "s1")]).await;
            assert_eq!(next_messages(&mut updates).await, some(&["一"]));
            let (located, asked) = host.locates().await;
            assert_eq!(
                (located, entries(&asked)),
                (vec!["s1".to_owned()], vec![("/s1", known)]),
                "沒有判斷過的整句重讀,主機更新之後才拿得到判斷"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn failing_to_read_last_messages_never_disturbs_the_list_and_is_tried_again_later() {
        let (_relay, connection, mut host) = connected().await;
        let mut updates = connection.watch_chats();
        let stream = host.shows(&[("a", "idle", "s1")]).await;
        next_messages(&mut updates).await;
        let (_, asked) = host.locates().await;
        let refused = Instant::now();
        host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": "transcript_not_allowed", "message": "x"}))
            .await;

        let (located, asked) = host.locates().await;
        assert_eq!(located, ["s1"], "主機不認得路徑時重新定位");
        assert_eq!((Instant::now() - refused).as_secs(), 30);
        host.changes(&stream, &[("a", "working", "s1")]).await;
        let chats = soon(updates.next()).await.unwrap().unwrap();
        assert_eq!(chats[0].status, ChatStatus::Working, "等最後一句時列表照樣更新");
        host.previews(&asked, &[preview(&asked["entries"][0]["key"], "v1", "一")]).await;
        assert_eq!(next_messages(&mut updates).await, some(&["一"]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_token_the_host_refuses_after_reconnecting_is_not_tried_again() {
        let (mut relay, _connection, host) = connected().await;
        host.relay_closes(None).await;
        let mut refusing = relay.answer().await;
        refusing.channel.send(Frame::ResumeReply(reply_json(false, 0))).await;
        refusing.request().await;
        refusing.reply(json!({"type": "error", "code": "device_token_revoked", "message": "x"})).await;
        relay.stays_quiet().await;
    }

    #[tokio::test(start_paused = true)]
    async fn another_host_after_a_drop_never_sees_the_token_and_every_request_learns_why() {
        let (mut relay, connection, mut host) = connected().await;
        let waiting = list(&connection);
        host.request().await;
        host.relay_closes(None).await;

        let (_, mut far) = relay.line().await;
        far.text(UP).await;
        assert!(far.from_client.recv().await.is_some());
        let public: String = host_keys().public.iter().map(|byte| format!("{byte:02x}")).collect();
        let answer = json!({"v": 1, "suite": "mlkem768-nkpsk0", "kem_ciphertext": "", "host_public_key": public});
        far.to_client.send(Incoming::Binary(answer.to_string().into_bytes())).await.unwrap();
        assert!(far.from_client.recv().await.is_none(), "協商之後什麼都沒送");
        assert_eq!(waiting.await.unwrap(), Err(Error::HostMismatch));
        assert_eq!(connection.chats().await, Err(Error::HostMismatch));
        relay.stays_quiet().await;
    }

    #[tokio::test(start_paused = true)]
    async fn what_was_received_is_acknowledged_after_a_second_or_sixteen_messages() {
        let (_relay, _connection, mut host) = connected().await;
        let received = Instant::now();
        assert!(host.channel.receive().await == Frame::Ack(1));
        assert_eq!((Instant::now() - received).as_secs(), 1);
        for _ in 0..16 {
            host.reply(json!({"type": "from.a.newer.host"})).await;
        }
        let received = Instant::now();
        assert!(host.channel.receive().await == Frame::Ack(17));
        assert_eq!(Instant::now(), received);
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_refuses_ends_the_attempt_and_a_refused_request_does_not_end_the_connection() {
        let refused = |request_id: &Value| json!({"type": "error", "request_id": request_id, "code": "herdr_unavailable", "message": "x"});
        let (mut relay, client) = Relay::new();
        let credentials = relay.credentials();
        let connecting = tokio::spawn(async move { client.connect(&credentials).await });
        let mut host = relay.answer().await;
        host.channel.send(Frame::ResumeReply(reply_json(false, 0))).await;
        let hello = host.request().await;
        host.reply(refused(&hello["request_id"])).await;
        assert_eq!(connecting.await.unwrap().err(), Some(Error::HerdrFailed));

        let (_relay, connection, mut host) = connected().await;
        let listed = list(&connection);
        let asked = host.request().await;
        host.reply(refused(&asked["request_id"])).await;
        assert_eq!(listed.await.unwrap(), Err(Error::HerdrFailed));
        let listed = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "idle")).await;
        assert_eq!(status(listed).await, ChatStatus::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_never_answers_is_given_up_after_the_timeouts() {
        let started = Instant::now();
        let stuck = client(None);
        assert_eq!(stuck.connect(&credentials("ab".repeat(32))).await.err(), Some(Error::RelayUnreachable));
        assert_eq!(started.elapsed().as_secs(), 10);

        let (_relay, connection, _host) = connected().await;
        let started = Instant::now();
        assert_eq!(connection.chats().await, Err(Error::ConnectionFailed));
        assert_eq!(started.elapsed().as_secs(), 20);
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_the_connection_closes_it_and_debug_output_carries_no_secrets() {
        let (_relay, connection, mut host) = connected().await;
        assert_eq!(format!("{connection:?}"), "Connection { .. }");
        drop(connection);
        assert!(host.channel.receive().await == close(1000), "主機不必留著等接回");
        assert!(host.channel.far.from_client.recv().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_the_connection_while_it_is_away_stops_reconnecting() {
        let (mut relay, connection, host) = connected().await;
        relay.refuse([DialError::Network; 3]);
        host.relay_closes(None).await;
        for _ in 0..3 {
            relay.dialed().await;
        }
        drop(connection);
        relay.stays_quiet().await;
    }

    fn revoked(asked: &Value) -> Value {
        json!({"type": "device.revoke_self.result", "request_id": asked["request_id"], "device_id": "d"})
    }

    fn owned(connection: Arc<Connection>) -> Connection {
        Arc::into_inner(connection).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn revoking_succeeds_when_the_host_says_so_or_stops_accepting_the_device_afterwards() {
        for ending in 0..5 {
            let (mut relay, connection, mut host) = connected().await;
            let revoking = tokio::spawn(owned(connection).revoke());
            let asked = host.request().await;
            assert_eq!(asked["type"], "device.revoke_self");
            match ending {
                0 => host.reply(revoked(&asked)).await,
                1 => host.relay_closes(Some(4001)).await,
                2 => host.channel.send(close(4401)).await,
                3 => {
                    relay.refuse([DialError::Rejected(401)]);
                    host.relay_closes(None).await;
                    relay.dialed().await;
                }
                _ => {
                    let reason = "device_revoked".to_owned();
                    host.channel.send(Frame::Close { code: 1000, reason }).await;
                }
            }
            assert_eq!(revoking.await.unwrap(), Ok(()), "第 {ending} 種");
            relay.stays_quiet().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_revocation_the_host_may_not_have_seen_is_asked_again() {
        let (mut relay, connection, mut host) = connected().await;
        let revoking = tokio::spawn(owned(connection).revoke());
        host.request().await;
        host.relay_closes(None).await;
        let mut fresh = relay.answer().await;
        fresh.starts_over().await;
        let asked = fresh.request().await;
        assert_eq!(asked["type"], "device.revoke_self", "權杖還能用,代表還沒撤銷");
        fresh.reply(revoked(&asked)).await;
        assert_eq!(revoking.await.unwrap(), Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_revocation_that_cannot_be_confirmed_fails_within_the_time_limit() {
        let (relay, connection, mut host) = connected().await;
        let started = Instant::now();
        let revoking = tokio::spawn(owned(connection).revoke());
        host.request().await;
        relay.refuse([DialError::Network; 50]);
        host.relay_closes(None).await;
        assert!(revoking.await.unwrap().is_err());
        assert!((15..=20).contains(&started.elapsed().as_secs()), "{:?}", started.elapsed());

        for (code, expected) in [("invalid_message", Error::HostTooOld), ("internal_error", Error::HostBusy)] {
            let (_relay, connection, mut host) = connected().await;
            let revoking = tokio::spawn(owned(connection).revoke());
            let asked = host.request().await;
            host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": code, "message": "x"}))
                .await;
            assert_eq!(revoking.await.unwrap(), Err(expected));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_device_without_a_connection_can_be_revoked_and_a_refusal_before_asking_is_not_success() {
        let (mut relay, client) = Relay::new();
        let credentials = relay.credentials();
        relay.refuse([DialError::Network]);
        let revoking = tokio::spawn(async move { client.revoke(&credentials).await });
        let mut host = relay.answer().await;
        host.starts_over().await;
        let asked = host.request().await;
        host.reply(revoked(&asked)).await;
        assert_eq!(revoking.await.unwrap(), Ok(()));

        let (relay, client) = Relay::new();
        relay.refuse([DialError::Rejected(401)]);
        assert_eq!(client.revoke(&relay.credentials()).await, Err(Error::AccessRefused));
    }

    #[tokio::test(start_paused = true)]
    async fn closing_waits_until_the_goodbye_has_left() {
        let (_relay, connection, mut host) = connected().await;
        let closing = tokio::spawn(owned(connection).close());
        while host.channel.receive().await != close(1000) {}
        assert!(host.channel.far.from_client.recv().await.is_none());
        assert!(!closing.is_finished(), "還沒確定送出去");
        drop(host);
        closing.await.unwrap();
    }

    async fn connecting_fails_with(refusal: DialError) -> Error {
        let (relay, client) = Relay::new();
        relay.refuse([refusal]);
        client.connect(&relay.credentials()).await.unwrap_err()
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_attempt_says_which_side_it_failed_on() {
        assert_eq!(connecting_fails_with(DialError::Network).await, Error::RelayUnreachable);
        assert_eq!(connecting_fails_with(DialError::Rejected(429)).await, Error::RelayBusy);
        assert_eq!(connecting_fails_with(DialError::Rejected(503)).await, Error::RelayBusy);
        assert_eq!(connecting_fails_with(DialError::Rejected(401)).await, Error::AccessRefused);
        assert_eq!(connecting_fails_with(DialError::Rejected(409)).await, Error::DeviceLimit);

        let (mut relay, client) = Relay::new();
        let credentials = relay.credentials();
        let connecting = tokio::spawn(async move { client.connect(&credentials).await });
        let (_, far) = relay.line().await;
        far.text(r#"{"type":"peer","state":"down"}"#).await;
        assert_eq!(connecting.await.unwrap().unwrap_err(), Error::HostOffline);

        for (code, expected) in [
            ("device_token_revoked", Error::DeviceRevoked),
            ("protocol_version_unsupported", Error::VersionUnsupported),
            ("internal_error", Error::HostBusy),
        ] {
            let (mut relay, client) = Relay::new();
            let credentials = relay.credentials();
            let connecting = tokio::spawn(async move { client.connect(&credentials).await });
            let mut host = relay.answer().await;
            host.channel.send(Frame::ResumeReply(reply_json(false, 0))).await;
            let hello = host.request().await;
            host.reply(json!({"type": "error", "request_id": hello["request_id"], "code": code, "message": "x"}))
                .await;
            assert_eq!(connecting.await.unwrap().unwrap_err(), expected, "{code}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_is_an_error_says_what_is_wrong_on_the_host() {
        let cases = [
            (json!({"code": "herdr_unavailable", "herdr_state": "not_installed"}), Error::HerdrMissing),
            (json!({"code": "herdr_unavailable", "herdr_state": "not_running"}), Error::HerdrStopped),
            (json!({"code": "herdr_unavailable", "herdr_state": "from_a_newer_host"}), Error::HerdrFailed),
            (json!({"code": "herdr_error"}), Error::HerdrFailed),
            (json!({"code": "invalid_message"}), Error::HostTooOld),
            (json!({"code": "internal_error"}), Error::HostBusy),
            (json!({"code": "from_a_newer_host"}), Error::ConnectionFailed),
        ];
        let (_relay, connection, mut host) = connected().await;
        for (mut answer, expected) in cases {
            let listed = list(&connection);
            let asked = host.request().await;
            answer["type"] = json!("error");
            answer["message"] = json!("x");
            answer["request_id"] = asked["request_id"].clone();
            host.reply(answer.clone()).await;
            assert_eq!(listed.await.unwrap(), Err(expected), "{answer}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn whether_an_approval_is_everything_follows_the_request_and_the_host() {
        let features = ["agent_requests", "approval_completeness"];
        let (mut relay, connection, mut host) = connected_with("0.30.0", &features).await;
        let mut requests = connection.requests();
        let asked = host.request().await;
        host.reply(
            json!({"type": "agent_requests.subscribe.result", "request_id": asked["request_id"], "stream_id": asked["stream_id"],
                          "pending": [asks_to_run(Some("truncated"))]}),
        )
        .await;
        let changed = soon(requests.next()).await.unwrap().unwrap();
        assert!(matches!(changed, RequestChange::All(waiting) if completeness(&waiting[0]) == Completeness::Truncated));
        for (says, expected) in [
            (Some("complete"), Completeness::Complete),
            (Some("offscreen"), Completeness::PartlyOffscreen),
            (None, Completeness::NotStated),
        ] {
            host.reply(json!({"type": "agent_request.opened", "stream_id": asked["stream_id"], "agent_request": asks_to_run(says)}))
                .await;
            let changed = soon(requests.next()).await.unwrap().unwrap();
            assert!(
                matches!(changed, RequestChange::Opened(request) if completeness(&request) == expected),
                "{says:?}"
            );
        }

        host.relay_closes(None).await;
        let mut host = relay.answer().await;
        host.starts_over_at("0.30.0", &["agent_requests"]).await;
        let asked = host.request().await;
        host.reply(
            json!({"type": "agent_requests.subscribe.result", "request_id": asked["request_id"], "stream_id": asked["stream_id"],
                          "pending": [asks_to_run(None)]}),
        )
        .await;
        let changed = soon(requests.next()).await.unwrap().unwrap();
        assert!(matches!(changed, RequestChange::All(waiting) if completeness(&waiting[0]) == Completeness::HostTooOld));
    }

    fn asks_to_run(completeness: Option<&str>) -> Value {
        let mut request = json!({"agent_request_id": "r1", "kind": "permission", "pane_id": "p1", "session_id": "s1", "opened_at": 0, "source": "hook",
                                 "permission": {"tool_name": "Bash", "tool_input_json": "{}", "options": []}});
        if let Some(completeness) = completeness {
            request["permission"]["completeness"] = json!(completeness);
        }
        request
    }

    fn completeness(request: &AgentRequest) -> Completeness {
        match &request.content {
            RequestContent::Approval(approval) => approval.completeness,
            other => panic!("應該是核准:{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_list_of_a_host_that_cannot_reach_herdr_is_not_an_answer() {
        let (_relay, connection, mut host) = connected().await;
        let created = half_created_tab(&connection, &mut host).await;
        for (state, expected) in [
            ("not_installed", Error::HerdrMissing),
            ("not_running", Error::HerdrStopped),
            ("unknown", Error::HerdrFailed),
            ("from_a_newer_host", Error::HerdrFailed),
        ] {
            let listing = list(&connection);
            host.has_an_empty_list_because_herdr_is(state).await;
            assert_eq!(listing.await.unwrap(), Err(expected), "{state}");
            let discarding = discard(&connection, &created);
            host.has_an_empty_list_because_herdr_is(state).await;
            assert_eq!(discarding.await.unwrap(), Err(expected), "{state}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_runs_out_of_time_reports_what_is_wrong_right_now() {
        let (relay, connection, host) = connected().await;
        relay.refuse([DialError::Network; 50]);
        host.relay_closes(None).await;
        assert_eq!(connection.chats().await, Err(Error::RelayUnreachable));

        let (_relay, connection, mut host) = connected().await;
        let closing = close_tab(&connection);
        host.request().await;
        assert_eq!(closing.await.unwrap(), Err(Error::OutcomeUnknown), "主機可能做了");
        assert_eq!(connection.chats().await, Err(Error::ConnectionFailed), "連著卻沒回應:原因不明");
    }

    #[tokio::test(start_paused = true)]
    async fn being_removed_with_a_change_under_way_leaves_its_outcome_unknown() {
        let (_relay, connection, mut host) = connected().await;
        let closing = close_tab(&connection);
        host.request().await;
        host.relay_closes(Some(4001)).await;
        assert_eq!(closing.await.unwrap(), Err(Error::OutcomeUnknown));
        assert_eq!(close_tab(&connection).await.unwrap(), Err(Error::DeviceRevoked), "這一個根本沒送");
    }

    /// 一頁:`(游標, 訊息 id)`。
    fn page(reset: bool, cursor: &str, older: Option<&str>, ids: &[&str]) -> Value {
        let messages: Vec<String> = ids
            .iter()
            .map(|id| json!({"id": id, "role": "user", "isSidechain": false, "parts": []}).to_string())
            .collect();
        let mut page = json!({"reset": reset, "messages": messages, "cursor": cursor});
        if let Some(older) = older {
            page["older_cursor"] = json!(older);
        }
        page
    }

    /// 主機定位對話並收下開啟請求,回那個請求。
    async fn opening(host: &mut Host) -> Value {
        let locating = host.request().await;
        assert_eq!(locating["type"], "transcript.locate");
        host.reply(json!({"type": "transcript.locate.result", "request_id": locating["request_id"], "path": "/t.jsonl", "size": 1}))
            .await;
        let opening = host.request().await;
        assert_eq!(opening["type"], "conversation.open");
        opening
    }

    fn opened(opening: &Value, page: &Value) -> Value {
        json!({"type": "conversation.open.result", "request_id": opening["request_id"], "stream_id": opening["stream_id"], "page": page})
    }

    fn conversation(connection: &Connection) -> Conversation {
        let session = json!({"source": "herdr:claude", "agent": "claude", "kind": "id", "value": "s"});
        connection.conversation(&ConversationId::of(&serde_json::from_value(session).unwrap()))
    }

    /// 開著的 herdr 對話,還沒有人要建議。
    async fn open_conversation(connection: &Connection, host: &mut Host) -> Conversation {
        let mut conversation = conversation(connection);
        let asked = opening(host).await;
        host.reply(opened(&asked, &page(true, "c1", None, &["a"]))).await;
        conversation.next().await.unwrap().unwrap();
        conversation
    }

    impl Host {
        /// 這段時間裡沒有新的請求。
        async fn is_not_asked_for(&mut self, seconds: u64) {
            for _ in 0..seconds.div_ceil(20) {
                let asked = timeout(Duration::from_secs(20), self.request()).await;
                assert!(asked.is_err(), "{asked:?}");
                self.channel.send(Frame::Ping).await;
            }
        }

        /// 下一個請求,略過取消訂閱。
        async fn request_after_leaving(&mut self) -> Value {
            loop {
                let asked = self.request().await;
                if asked["type"] != "events.unsubscribe" {
                    return asked;
                }
            }
        }

        /// 換了要跟著的 Pane:重新訂閱,再回一次列表;回訂閱的編號。
        async fn shows_again(&mut self, chats: &[(&str, &str, &str)]) -> Value {
            let asked = self.request_after_leaving().await;
            assert_eq!(asked["type"], "events.subscribe");
            let stream = asked["stream_id"].clone();
            self.reply(json!({"type": "events.subscribe.result", "request_id": asked["request_id"], "stream_id": stream}))
                .await;
            let asked = self.request_after_leaving().await;
            self.reply(listed(&asked, chats)).await;
            stream
        }

        /// 下一個請求是請主機判讀建議;回 `reading`。
        async fn reads_the_screen(&mut self, reading: Value) {
            let asked = self.request_after_leaving().await;
            assert_eq!(
                (&asked["type"], &asked["pane_id"], &asked["want"]),
                (&json!("pane.screen_state"), &json!("p"), &json!(["suggestion"]))
            );
            self.reply(json!({"type": "pane.screen_state.result", "request_id": asked["request_id"], "suggestion": reading}))
                .await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_screen_is_read_again_until_there_is_a_suggestion_but_only_a_few_times() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["conversation_channel", "pane_screen_state"]).await;
        let conversation = open_conversation(&connection, &mut host).await;
        let mut suggestions = conversation.suggestions();
        let nothing = json!({"state": "none"});
        let stream = host.shows(&[("p", "done", "s")]).await;

        let started = Instant::now();
        host.reads_the_screen(nothing.clone()).await;
        host.reads_the_screen(nothing.clone()).await;
        assert!(started.elapsed() >= Duration::from_secs(4), "Agent 回完才產生,隔一下再讀");
        host.reads_the_screen(nothing).await;
        host.is_not_asked_for(60).await;
        assert!(timeout(Duration::from_secs(1), suggestions.next()).await.is_err(), "一直沒有就是沒有變");

        host.pushes(&stream, "pane_agent_status_changed", "p").await;
        host.lists(&[("p", "done", "s")]).await;
        host.reads_the_screen(json!({"state": "text", "text": "跑測試"})).await;
        assert_eq!(
            soon(suggestions.next()).await,
            Some(SuggestionChange::Suggested("跑測試".to_owned())),
            "跑完一輪又停下來"
        );
        host.is_not_asked_for(60).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_suggestion_read_while_the_agent_started_again_does_not_count() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["conversation_channel", "pane_screen_state"]).await;
        let conversation = open_conversation(&connection, &mut host).await;
        let mut suggestions = conversation.suggestions();
        let stream = host.shows(&[("p", "done", "s")]).await;

        let asked = host.request().await;
        assert_eq!(asked["type"], "pane.screen_state");
        host.pushes(&stream, "pane_agent_status_changed", "p").await;
        let late = json!({"state": "text", "text": "過期的"});
        host.reply(json!({"type": "pane.screen_state.result", "request_id": asked["request_id"], "suggestion": late}))
            .await;
        host.lists(&[("p", "working", "s")]).await;

        assert!(timeout(Duration::from_secs(30), suggestions.next()).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_suggestion_that_was_read_before_anyone_looked_stays() {
        for _ in 0..8 {
            let (_relay, connection, mut host) = connected_with("0.30.0", &["conversation_channel", "pane_screen_state"]).await;
            let conversation = open_conversation(&connection, &mut host).await;
            let mut suggestions = conversation.suggestions();
            host.shows(&[("p", "done", "s")]).await;
            host.reads_the_screen(json!({"state": "text", "text": "跑測試"})).await;
            host.is_not_asked_for(20).await;

            assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Suggested("跑測試".to_owned())));
            assert!(timeout(Duration::from_secs(1), suggestions.next()).await.is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_suggestion_is_withdrawn_when_its_pane_changes_or_the_events_end() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["conversation_channel", "pane_screen_state"]).await;
        let conversation = open_conversation(&connection, &mut host).await;
        let mut suggestions = conversation.suggestions();
        let stream = host.shows(&[("p", "done", "s"), ("q", "idle", "other")]).await;
        host.reads_the_screen(json!({"state": "text", "text": "跑測試"})).await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Suggested("跑測試".to_owned())));

        host.pushes(&stream, "pane_agent_status_changed", "p").await;
        host.lists(&[("p", "idle", "new"), ("q", "idle", "other")]).await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Withdrawn), "Pane 裡是另一段對話");
        let both = [("p", "idle", "new"), ("q", "idle", "other")];
        let stream = host.shows_again(&both).await;

        host.pushes(&stream, "pane_agent_status_changed", "q").await;
        let asked = host.request_after_leaving().await;
        host.reply(listed(&asked, &[("p", "idle", "s")])).await;
        let stream = host.shows_again(&[("p", "idle", "s")]).await;
        host.reads_the_screen(json!({"state": "text", "text": "開 PR"})).await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Suggested("開 PR".to_owned())));

        host.reply(json!({"type": "events.ended", "stream_id": stream, "code": "herdr_unavailable", "message": "x"}))
            .await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Withdrawn), "中斷的時候可能又跑完一輪");
    }

    #[tokio::test(start_paused = true)]
    async fn without_herdr_events_the_screen_is_read_again_now_and_then() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["conversation_channel", "pane_screen_state"]).await;
        let conversation = open_conversation(&connection, &mut host).await;
        let mut suggestions = conversation.suggestions();
        host.lists(&[("p", "done", "s")]).await;
        host.refuses_to_subscribe("herdr_capability_missing", None).await;
        host.lists(&[("p", "done", "s")]).await;
        host.reads_the_screen(json!({"state": "text", "text": "跑測試"})).await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Suggested("跑測試".to_owned())));

        host.lists(&[("p", "done", "s")]).await;
        host.reads_the_screen(json!({"state": "text", "text": "開 PR"})).await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Suggested("開 PR".to_owned())));
        host.lists(&[("p", "working", "s")]).await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Withdrawn));
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_or_a_host_without_suggestions_is_not_asked_again() {
        let (_relay, connection, mut host) = connected_with("0.30.0", &["conversation_channel", "pane_screen_state"]).await;
        let conversation = open_conversation(&connection, &mut host).await;
        let mut suggestions = conversation.suggestions();
        host.shows(&[("p", "idle", "s")]).await;
        host.reads_the_screen(json!({"state": "unsupported"})).await;
        assert!(timeout(Duration::from_secs(10), suggestions.next()).await.is_err());
        host.is_not_asked_for(20).await;

        let (_relay, connection, mut host) = connected().await;
        let conversation = open_conversation(&connection, &mut host).await;
        let mut suggestions = conversation.suggestions();
        assert!(timeout(Duration::from_secs(30), suggestions.next()).await.is_err(), "沒有就是沒有,不是錯誤");
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_pushed_suggestion_does_not_outlive_the_stream_or_a_fresh_start() {
        let (_relay, connection, mut host) = connected().await;
        let mut conversation = connection.conversation(&ConversationId::of_reference("ref".to_owned()));
        let mut suggestions = conversation.suggestions();
        let suggesting = |reset: bool, suggestion: Value| {
            let mut page = page(reset, "c1", None, &[]);
            page["suggestion"] = suggestion;
            page
        };
        let asked = host.request().await;
        host.reply(opened(&asked, &suggesting(true, json!({"text": "澆水"})))).await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Suggested("澆水".to_owned())));

        let update = |page: Value| json!({"type": "conversation.update", "stream_id": asked["stream_id"], "page": page});
        host.reply(update(page(true, "c2", None, &["a"]))).await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Withdrawn), "重新開始");
        host.reply(update(suggesting(false, json!({"text": "施肥"})))).await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Suggested("施肥".to_owned())));

        let mut ended = update(page(false, "c2", None, &[]));
        ended["ended"] = json!("replaced");
        host.reply(ended).await;
        assert_eq!(soon(suggestions.next()).await, Some(SuggestionChange::Withdrawn), "對話換掉了");
        assert!(matches!(soon(conversation.next()).await, Some(Ok(_))));
        drop(conversation);
        assert_eq!(soon(suggestions.next()).await, None);
    }

    fn todo(text: &str, status: TodoStatus) -> Todos {
        let todo = ConversationTodo {
            text: text.to_owned(),
            status: "pending".to_owned(),
        };
        let mut todo = Todo::from(todo);
        todo.status = status;
        Todos::Listed(vec![todo])
    }

    /// 帶進度的一頁。
    fn progressing(reset: bool, progress: Value) -> Value {
        let mut page = page(reset, "c1", None, &[]);
        page["progress"] = progress;
        page
    }

    #[tokio::test(start_paused = true)]
    async fn todos_follow_the_conversation_and_none_yet_cleared_and_not_provided_are_told_apart() {
        let (mut relay, connection, mut host) = connected().await;
        let mut conversation = conversation(&connection);
        let mut todos = conversation.todos();
        assert!(timeout(Duration::from_secs(1), todos.next()).await.is_err(), "還沒讀到");
        let asked = opening(&mut host).await;
        let update = |page: Value| json!({"type": "conversation.update", "stream_id": asked["stream_id"], "page": page});
        host.reply(opened(&asked, &page(true, "c1", None, &["a"]))).await;
        assert_eq!(soon(todos.next()).await, Some(Todos::NotProvided), "舊主機沒說");
        host.reply(update(progressing(false, json!({"todos_known": true})))).await;
        assert_eq!(soon(todos.next()).await, Some(Todos::NoneYet));
        host.reply(update(progressing(false, json!({"permission_mode": "plan"})))).await;
        assert_eq!(soon(todos.next()).await, Some(Todos::NotProvided), "後來看不出來了");

        for (said, status) in [
            ("pending", TodoStatus::Pending),
            ("in_progress", TodoStatus::InProgress),
            ("completed", TodoStatus::Completed),
            ("paused", TodoStatus::Unknown),
        ] {
            host.reply(update(progressing(false, json!({"todos": [{"text": "寫測試", "status": said}]}))))
                .await;
            assert_eq!(soon(todos.next()).await, Some(todo("寫測試", status)));
        }
        host.reply(update(progressing(false, json!({"todos_known": true})))).await;
        host.reply(update(page(false, "c2", None, &["b"]))).await;
        assert!(timeout(Duration::from_secs(1), todos.next()).await.is_err(), "沒帶清單就是沒變");
        assert_eq!(
            soon(conversation.todos().next()).await,
            Some(todo("寫測試", TodoStatus::Unknown)),
            "後來才看的也有"
        );
        host.reply(update(progressing(false, json!({"todos_known": false})))).await;
        assert_eq!(soon(todos.next()).await, Some(Todos::NotProvided), "主機說不準了,不留舊的");
        host.reply(update(progressing(false, json!({"todos": []})))).await;
        assert_eq!(soon(todos.next()).await, Some(Todos::Listed(Vec::new())), "全部清掉");
        host.reply(update(progressing(true, json!({"todos": [{"text": "舊的", "status": "pending"}]}))))
            .await;
        assert_eq!(soon(todos.next()).await, Some(todo("舊的", TodoStatus::Pending)), "快照裡的清單");

        host.relay_closes(None).await;
        let mut again = relay.answer().await;
        again.starts_over().await;
        let asked = opening(&mut again).await;
        again.reply(opened(&asked, &progressing(true, json!({"todos_known": true})))).await;
        assert_eq!(soon(todos.next()).await, Some(Todos::NoneYet), "重新連線後不留舊的");
        assert!(soon(conversation.next()).await.is_some());
        drop(conversation);
        assert_eq!(soon(todos.next()).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn todos_of_another_source_are_not_kept_once_its_reference_is_gone() {
        let (mut relay, connection, mut host) = connected().await;
        let conversation = connection.conversation(&ConversationId::of_reference("ref".to_owned()));
        let mut todos = conversation.todos();
        let asked = host.request().await;
        host.reply(opened(&asked, &progressing(true, json!({"todos": [{"text": "澆水", "status": "pending"}]}))))
            .await;
        assert_eq!(soon(todos.next()).await, Some(todo("澆水", TodoStatus::Pending)));

        host.relay_closes(None).await;
        let mut again = relay.answer().await;
        again.starts_over().await;
        let asked = again.request().await;
        again
            .reply(json!({"type": "error", "request_id": asked["request_id"], "code": "transcript_not_allowed", "message": ""}))
            .await;
        assert_eq!(soon(todos.next()).await, Some(Todos::NotProvided));
    }

    #[tokio::test(start_paused = true)]
    async fn a_conversation_that_is_let_go_is_closed_on_the_host() {
        let (_relay, connection, mut host) = connected().await;
        let mut conversation = conversation(&connection);
        let asked = opening(&mut host).await;
        host.reply(opened(&asked, &page(true, "c1", None, &["a"]))).await;
        conversation.next().await.unwrap().unwrap();

        drop(conversation);

        let closing = host.request().await;
        assert_eq!((&closing["type"], &closing["stream_id"]), (&json!("conversation.close"), &asked["stream_id"]));
    }

    #[tokio::test(start_paused = true)]
    async fn an_older_page_whose_cursor_is_refused_reopens_the_conversation_from_scratch() {
        let (_relay, connection, mut host) = connected().await;
        let mut conversation = conversation(&connection);
        let asked = opening(&mut host).await;
        host.reply(opened(&asked, &page(true, "c1", Some("o1"), &["b"]))).await;
        conversation.next().await.unwrap().unwrap();

        conversation.load_older();
        let older = host.request().await;
        assert_eq!((&older["type"], &older["cursor"]), (&json!("conversation.older"), &json!("o1")));
        host.reply(json!({"type": "conversation.older.result", "request_id": older["request_id"], "page": page(true, "c9", None, &["x"])}))
            .await;
        assert_eq!(host.request().await["type"], "conversation.close");
        let again = opening(&mut host).await;
        assert!(again.get("cursor").is_none(), "{again}");
        host.reply(opened(&again, &page(true, "c2", None, &["x"]))).await;
        let Some(Ok(ConversationChange::Replaced { messages, has_older })) = conversation.next().await else {
            panic!("應該整份換掉");
        };
        assert_eq!((messages[0].id.as_str(), has_older), ("x", false));
    }

    #[tokio::test(start_paused = true)]
    async fn a_reader_that_falls_behind_reopens_from_its_cursor_without_losing_messages() {
        let (_relay, connection, mut host) = connected().await;
        let mut conversation = conversation(&connection);
        let asked = opening(&mut host).await;
        host.reply(opened(&asked, &page(true, "c", None, &[]))).await;
        for id in 0..400 {
            let id = id.to_string();
            let update = json!({"type": "conversation.update", "stream_id": asked["stream_id"], "page": page(false, &id, None, &[&id])});
            host.reply(update).await;
        }
        assert_eq!(host.request().await["type"], "conversation.close");

        conversation.next().await.unwrap().unwrap();
        let reading = tokio::spawn(async move {
            let mut seen = Vec::new();
            while seen.len() < 400 {
                let Some(Ok(ConversationChange::Newer(messages))) = conversation.next().await else {
                    panic!("只會接在後面");
                };
                seen.extend(messages.into_iter().map(|message| message.id));
            }
            seen
        });
        let again = opening(&mut host).await;
        let read: usize = again["cursor"].as_str().unwrap().parse().unwrap();
        let rest: Vec<String> = (read + 1..400).map(|id| id.to_string()).collect();
        let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
        host.reply(opened(&again, &page(false, "399", None, &rest))).await;
        let expected: Vec<String> = (0..400).map(|id| id.to_string()).collect();
        assert_eq!(reading.await.unwrap(), expected);
    }

    #[tokio::test(start_paused = true)]
    async fn a_message_is_sent_again_with_the_same_key_when_the_host_lost_the_session() {
        let (mut relay, connection, mut host) = connected().await;
        let chat = {
            let listed = list(&connection);
            let asked = host.request().await;
            host.reply(agents(&asked, "idle")).await;
            listed.await.unwrap().unwrap().remove(0)
        };
        let message = OutgoingMessage::to(&chat, "一次").unwrap();
        let sending = tokio::spawn({
            let connection = connection.clone();
            async move { connection.send(&message).await }
        });
        let first = host.request().await;
        assert!(!first["idempotency_key"].as_str().unwrap().is_empty());
        host.reply(json!({"type": "request.accepted", "request_id": first["request_id"], "idempotency_key": first["idempotency_key"], "repeated": false}))
            .await;
        host.relay_closes(None).await;

        let mut fresh = relay.answer().await;
        fresh.starts_over().await;
        assert_eq!(fresh.request().await, first, "內容與識別碼都一樣");
        fresh
            .reply(json!({"type": "agent.prompt.result", "request_id": first["request_id"], "delivery": "written_to_pty"}))
            .await;
        assert_eq!(sending.await.unwrap(), Ok(Delivery::Sent));
    }

    #[tokio::test(start_paused = true)]
    async fn a_restored_message_keeps_its_key_until_the_host_may_have_forgotten_it() {
        let (_relay, connection, mut host) = connected().await;
        let listing = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "idle")).await;
        let chat = listing.await.unwrap().unwrap().remove(0);
        let made_at = |hours: i64| {
            let mut saved: Value = serde_json::from_str(&OutgoingMessage::to(&chat, "一次").unwrap().to_saved_string()).unwrap();
            saved["created_at"] = json!(saved["created_at"].as_i64().unwrap() + hours * 3600);
            OutgoingMessage::from_saved_string(&saved.to_string()).unwrap()
        };
        for hours in [0, -22, 1] {
            let message = made_at(hours);
            let mut keys = Vec::new();
            for _ in 0..2 {
                let answering = async {
                    let asked = host.request().await;
                    host.reply(json!({"type": "agent.prompt.result", "request_id": asked["request_id"], "delivery": "written_to_pty"}))
                        .await;
                    asked["idempotency_key"].clone()
                };
                let restored = OutgoingMessage::from_saved_string(&message.to_saved_string()).unwrap();
                let (sent, key) = tokio::join!(connection.send(&restored), answering);
                assert_eq!(sent, Ok(Delivery::Sent), "{hours}");
                keys.push(key);
            }
            assert_eq!(keys[0], keys[1], "{hours}");
        }
        for hours in [-23, -24, -24 * 30, 24] {
            assert_eq!(connection.send(&made_at(hours)).await, Err(Error::MessageExpired), "{hours}");
        }
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_host_is_not_a_failed_attachment() {
        let (_relay, connection, mut host) = connected().await;
        for (code, expected) in [("internal_error", Error::HostBusy), ("invalid_message", Error::UploadFailed)] {
            for accepts_the_start in [false, true] {
                let answering = async {
                    if accepts_the_start {
                        let asked = host.request().await;
                        host.reply(json!({"type": "file.upload.start.result", "request_id": asked["request_id"], "upload_id": "u"}))
                            .await;
                    }
                    let asked = host.request().await;
                    host.reply(json!({"type": "error", "request_id": asked["request_id"], "code": code, "message": ""}))
                        .await;
                };
                let (uploaded, ()) = tokio::join!(connection.upload(b"x", None, |_| ()), answering);
                assert_eq!(uploaded, Err(expected), "{code} {accepts_the_start}");
            }
        }
        nothing_was_sent(&connection, &mut host).await;
    }

    #[tokio::test(start_paused = true)]
    async fn terminal_input_goes_before_the_close_and_is_never_sent_to_a_new_session() {
        let (mut relay, connection, mut host) = connected().await;
        let chat = list(&connection);
        let asked = host.request().await;
        host.reply(agents(&asked, "idle")).await;
        let chat = chat.await.unwrap().unwrap().remove(0).id;
        let size = TerminalSize { columns: 80, rows: 24 };
        let open = || {
            let (connection, chat) = (connection.clone(), chat.clone());
            tokio::spawn(async move { connection.open_terminal(&chat, size).await })
        };

        let opening = open();
        let asked = host.request().await;
        assert_eq!((&asked["type"], &asked["target"]), (&json!("pane.terminal.open"), &json!("p")));
        let stream = asked["request_id"].clone();
        let opened = |stream: &Value| json!({"type": "pane.terminal.open.result", "request_id": stream, "stream_id": stream, "read_only": false});
        host.reply(opened(&stream)).await;
        let terminal = opening.await.unwrap().unwrap();
        terminal.input(b"a").unwrap();
        terminal.input(b"b").unwrap();
        drop(terminal);
        let mut sent = Vec::new();
        for _ in 0..3 {
            sent.push(host.request().await);
        }
        let input = |bytes: &str| json!({"type": "pane.terminal.input", "stream_id": stream, "bytes": bytes});
        assert_eq!(
            sent,
            [input("YQ=="), input("Yg=="), json!({"type": "pane.terminal.close", "stream_id": stream})]
        );

        let opening = open();
        let asked = host.request().await;
        host.reply(opened(&asked["request_id"])).await;
        let mut terminal = opening.await.unwrap().unwrap();
        host.relay_closes(None).await;
        sleep(Duration::from_millis(1)).await;
        terminal.input(b"lost").unwrap();
        let mut host = relay.answer().await;
        host.starts_over().await;
        assert_eq!(terminal.next().await, Some(crate::TerminalEvent::Closed(crate::TerminalEnd::Interrupted)));
        let _listing = list(&connection);
        assert_eq!(host.request().await["type"], "agents.list", "舊的輸入沒有送到新的 session");
    }
}
