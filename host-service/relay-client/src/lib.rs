//! 連到主機的 client:以配對連結或自己輸入的位址與配對碼,直接以 HTTPS 或經中繼配對,或加入這台電腦、以 SSH 登入的電腦上的主機服務,再以拿到的憑證連線,看聊天與對話、送訊息、停止 Agent、回答核准與提問、使用終端機(ADR-0030、ADR-0032)。
//! 不依賴任何介面框架,也不存憑證;要在 tokio runtime 裡使用。

mod ades;
mod agent_activation;
mod agent_names;
mod attachments;
mod capability;
mod changes;
mod chats;
mod cloudflare;
mod connection;
mod connector;
mod controls;
mod conversation;
mod credentials;
mod deadline;
mod delegated;
mod devices;
mod direct;
mod error;
mod file_management;
mod files;
mod folders;
mod grants;
mod greeting;
mod handshake;
mod herdr_setup;
mod herdr_update;
mod host;
mod host_program;
mod host_service;
mod host_setup;
mod https;
mod https_pairing;
mod launch_options;
mod layouts;
mod local_files;
mod message;
mod new_chat;
mod new_devices;
mod notes;
mod other_sources;
mod pairing;
mod previews;
mod refresh;
mod relay_credentials;
mod relay_service;
mod relay_setup_code;
mod relay_usage;
mod requests;
mod resume;
mod running_output;
mod screen;
mod secure_wire;
mod send;
mod sessions;
mod shells;
mod slash_commands;
mod source_creation;
mod ssh;
mod ssh_command;
mod ssh_destination;
mod ssh_host_key;
mod status;
mod status_bar;
mod stop;
mod suggestions;
mod tabs;
mod tailscale_sign_in;
mod terminal;
mod text_files;
mod this_computer;
mod todos;
mod tool_output;
mod traffic;
mod transfers;
mod usage;
mod workflows;
mod workspaces;
mod worktrees;

use std::sync::Arc;

use purrdr_relay_wire::device_link::{DeviceInvitation, parse_device_link};
use purrdr_relay_wire::pairing_wire::parse_pair_link;
use tokio::runtime::Handle;
use tokio::sync::oneshot;

use crate::traffic::TrafficCounter;

pub use ades::{Ade, AdeCreation, AdeSetup, AdeState, CannotCreate, CannotCreateReason, CreatableKind, PairingCommands};
pub use agent_activation::{ActivationItem, ActivationItemKind, ActivationItemState, ActivationProblem, AgentActivation};
pub use attachments::Attachment;
pub use capability::{Capability, HostOs, ReleaseVersion};
pub use changes::{ChangedFile, ChangedLines, Changes, DiffContent, DiffHunk, DiffLine, Diffs, FileChange, FileDiff};
pub use chats::{Chat, ChatId, ChatStatus, ChatUpdates, LastMessage, TabId};
pub use cloudflare::{CLOUDFLARE_TOKEN_PAGE, Cloudflare, CloudflareAccount, CloudflareAccountId, CloudflareError, CloudflarePermission, CloudflareToken};
pub use connection::Connection;
pub use controls::{AgentControls, CurrentModel, ModelChoice, Setting, Switch, SwitchOutcome, SwitchReport};
pub use conversation::{Conversation, ConversationChange, ConversationId};
pub use credentials::{ConnectionMethod, Credentials};
pub use delegated::{Delegated, DelegatedState, delegated};
pub use devices::{DeviceId, DeviceTransport, LastConnected, PairedDevice};
pub use error::Error;
pub use file_management::{
    AllowedRoot, AllowedRoots, FileCount, FileEntry, FolderContents, ItemOutcome, MoreFolderContents, Placed, SameName, SameNameOutcome,
};
pub use files::{FILE_LIMIT, FileDetails, HostFile};
pub use folders::{Folder, FolderListing};
pub use grants::{Grant, Grants, Lasts};
pub use herdr_setup::{HerdrSetup, HerdrSetupFailure, HerdrSetupPhase, HerdrState};
pub use herdr_update::{HerdrByCommand, HerdrUpdateFailure, HerdrUpdateProgress, HerdrUpdateWay, HerdrVersions, NewestHerdr};
pub use host_service::{HostServiceStatus, HostServiceUpdate, LastUpdate, StartedUpdate, UpdateChannel, UpdateFailure, UpdateOutcome, UpdateProgress};
pub use host_setup::{
    HostChange, HostInstall, HostRemoval, HostServicePresence, HostServiceRelease, HostSetupError, InstallStage, InstalledHostService, RELEASES, SshHost,
    SshLook,
};
pub use launch_options::{LaunchEffort, LaunchModel, LaunchOptions, PermissionMode, PermissionModes};
pub use layouts::{PaneArea, PanePlace, PaneSplit, SplitDirection, TabLayout};
pub use message::{
    AgentMessage, AgentMessageDirection, AgentMessagePurpose, DelegationKind, DelegationResult, FileAction, ImageSource, Message, OutputId, Part, Role, TaskId,
    WorkflowId,
};
pub use new_chat::{AgentKind, AgentLaunch, AvailableAgent, Discarded, Launched, NewTab, ReadyAgent};
pub use new_devices::{NewDevice, NewDeviceAnswer, NewDeviceChange, NewDeviceEnd, NewDeviceId, NewDevices};
pub use notes::{Note, NoteAction};
pub use other_sources::{Ability, Activity, BackgroundWork, ChatSource, OtherChat, OtherChatUpdates, OtherChats, SourceId, SourceState};
pub use pairing::{Cancelled, Pairing, Stage};
pub use refresh::Refresher;
pub use relay_service::{RelayDeploy, RelayDeployStep, RelayDeployed, RelayDeployment, RelayServiceChange, RelayServiceStatus, relay_service_version};
pub use relay_setup_code::{RELAY_SETUP_COMMAND, RelaySetupCode};
pub use relay_usage::{HostRelay, HostRelayState, RELAY_DAILY_MESSAGES, RelayUsage};
pub use requests::{
    AgentRequest, AnswerOutcome, Approval, ApprovalOption, CloseReason, Completeness, Decision, OnScreen, OptionEffect, Preview, PreviewKind, Question,
    QuestionOption, QuestionReply, Questions, Reply, RequestChange, RequestContent, RequestId, Requests,
};
pub use running_output::{OutputSoFar, RunningOutput, RunningOutputUpdates};
pub use send::{Delivery, OutgoingMessage};
pub use sessions::{PastSession, PastSessions, SessionId};
pub use shells::{OpenedShell, Shell, ShellId};
pub use slash_commands::{CommandSource, SlashCommand, SlashCommands};
pub use source_creation::{
    AgentChoices, AgentFor, BotChat, BotId, ChatOpening, ChatPlace, FirstMessage, NewBot, NewBotGroup, NewPlainChat, NewSourceChat, PlainChatCreated,
    PlainChatField, PlainChatFieldName, PlainChatForm, ProjectId, ProjectWorkspace, ProjectWorkspaceId, SourceAgent, SourceAgents, SourceBot,
    SourceChatOutcome, SourceModel, SourceProject,
};
pub use ssh::{SshJoin, SshSettings};
pub use ssh_destination::SshDestination;
pub use ssh_host_key::SshHostKey;
pub use status::{ConnectionStatus, ConnectionStatuses};
pub use status_bar::StatusBar;
pub use stop::{BackgroundAgent, ForceStopOutcome, OtherStopOutcome, OtherStopReport, StopOneOutcome, StopOutcome, StopReport};
pub use suggestions::{SuggestionChange, Suggestions};
pub use tailscale_sign_in::{TailscaleSignIn, TailscaleSignIns};
pub use terminal::{Scroll, ScrollDirection, ScrollSource, Terminal, TerminalEnd, TerminalEvent, TerminalOpening, TerminalSize};
pub use text_files::{TEXT_LIMIT, TextFile, TextSave, TextVersion};
pub use this_computer::{HostInstallation, ThisComputer};
pub use todos::{Todo, TodoStatus, TodoUpdates, Todos};
pub use tool_output::OutputPage;
pub use traffic::{Traffic, TrafficMeter};
pub use transfers::{
    DIRECT_TRANSFER_LIMIT, RELAY_CONFIRMATION, RELAY_TRANSFER_LIMIT, RelayQuota, RenamedInside, SkipReason, Skipped, TransferProgress, Transferred,
};
pub use usage::{ContextUsage, ModelGroup, PlanAccount, PlanUsage, UsageLimit, UsagePeriod};
pub use workflows::{Workflow, WorkflowAgent, WorkflowAgentState, WorkflowPhase, WorkflowProgress, WorkflowUpdates};
pub use workspaces::{CloseError, OpenWorktree, Pane, PaneAgent, PaneId, Tab, Workspace, WorkspaceId, WorkspaceUpdates};
pub use worktrees::{GitProject, WorktreeError};

/// 換掉對外連線的測試接點,不在正式建置裡。
#[cfg(feature = "test-support")]
pub mod test_support {
    pub use crate::cloudflare::{Web, WebAnswer, WebBody, WebFailure, WebRequest};
    pub use crate::connector::{BoxFuture, Connector, Dial, DialError, Incoming, Place, Wire};
    pub use crate::deadline::Deadline;
    pub use crate::host_setup::{HostTask, TaskOutput};
    pub use crate::https::{HttpsAnswer, HttpsFailure, HttpsRequest};
    pub use crate::ssh::{SshPlace, SshReach};
    pub use crate::tailscale_sign_in::Caller;
    pub use crate::traffic::TrafficCounter;
    pub use purrdr_relay_wire::device_link::LinkAddress;
}

/// 加入成功但還沒交給呼叫端的憑證;沒有人收下就把裝置移除。
struct Unclaimed {
    route: Option<resume::Route>,
    runtime: Handle,
}

impl Unclaimed {
    fn new(connector: Arc<dyn connector::Connector>, credentials: Credentials) -> Self {
        Unclaimed {
            route: Some(resume::Route {
                connector,
                credentials,
                accepts: resume::Accepts::default(),
                traffic: TrafficCounter::default(),
            }),
            runtime: Handle::current(),
        }
    }

    fn claim(mut self) -> Option<Credentials> {
        self.route.take().map(|route| route.credentials)
    }
}

impl Drop for Unclaimed {
    fn drop(&mut self) {
        if let Some(route) = self.route.take() {
            self.runtime.spawn(connection::revoke_unattended(route));
        }
    }
}

pub struct Client {
    connector: Arc<dyn connector::Connector>,
    accepts: resume::Accepts,
    approval_interval: std::time::Duration,
}

impl Default for Client {
    fn default() -> Self {
        Client::new()
    }
}

impl Client {
    pub fn new() -> Self {
        Client::over(HostInstallation::in_home(), None)
    }

    /// 同 [`Client::new`],但這台電腦的主機服務不在平常的位置。
    pub fn with_installation(installation: HostInstallation) -> Self {
        Client::over(Some(installation), None)
    }

    /// 也能以 SSH 連線。`installation` 是這台電腦的主機服務,平常是 [`HostInstallation::in_home`]。
    pub fn with_ssh(installation: Option<HostInstallation>, ssh: SshSettings) -> Self {
        Client::over(installation, Some(ssh))
    }

    fn over(installation: Option<HostInstallation>, ssh: Option<SshSettings>) -> Self {
        Client {
            connector: Arc::new(connector::WebSocketConnector::new(installation, ssh)),
            accepts: resume::Accepts::default(),
            approval_interval: https_pairing::STATUS_INTERVAL,
        }
    }

    /// 之後的連線也要 herdr 以外來源的聊天:[`Connection::other_chats`] 與它們等著的核准與提問。沒有要求的連線看不到,其他內容不變。
    pub fn including_other_sources(mut self) -> Self {
        self.accepts.other_sources = true;
        self
    }

    /// 之後的連線把 Agent 訊息與安靜回覆分開交出:[`Part::AgentMessages`] 與 [`Part::Quiet`]。顯示得出這兩種的使用端才要求。
    /// 沒有要求的連線,Agent 訊息是 [`Part::Note`],安靜回覆不會出現。
    pub fn reading_agent_messages(mut self) -> Self {
        self.accepts.agent_messages = true;
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_connector(connector: Arc<dyn connector::Connector>) -> Self {
        Client {
            connector,
            accepts: resume::Accepts::default(),
            approval_interval: https_pairing::STATUS_INTERVAL,
        }
    }

    /// 以 HTTPS 配對時,隔多久問主機一次核准了沒。正式版固定 [`https_pairing::STATUS_INTERVAL`]。
    #[cfg(any(test, feature = "test-support"))]
    pub fn checking_approval_every(mut self, interval: std::time::Duration) -> Self {
        self.approval_interval = interval;
        self
    }

    /// 以主機 `purrdr pair` 的配對連結開始配對;連結格式不對立刻回錯誤,其餘結果由 [`Pairing::next`] 依序回報。
    /// 連結有 HTTPS 位址就依序直接連,確認連得到才使用配對碼;都不通而連結有中繼時停在 [`Stage::RelayOffered`]。只有中繼的連結直接經中繼。
    /// `device_name` 是主機端看到的裝置名稱。
    pub fn pair(&self, link: &str, device_name: &str) -> Result<Pairing, Error> {
        let invitation = parse_device_link(link).ok_or(Error::InvalidLink)?;
        Ok(self.start(pairing::Invitation::Link(invitation), device_name))
    }

    /// 同 [`Client::pair`],但不試連結上的 HTTPS 位址;連結沒有中繼就是 [`Error::InvalidLink`]。
    pub fn pair_over_relay(&self, link: &str, device_name: &str) -> Result<Pairing, Error> {
        let relay = parse_pair_link(link).ok_or(Error::InvalidLink)?;
        let invitation = DeviceInvitation {
            pairing_code: relay.pairing_code.clone(),
            addresses: Vec::new(),
            relay: Some(relay),
        };
        Ok(self.start(pairing::Invitation::Link(invitation), device_name))
    }

    /// 以自己輸入的 HTTPS 位址與配對碼開始配對。`address` 是網域或 IP,可以帶埠(沒寫是 443),`https://` 可以省略;格式不對立刻回 [`Error::InvalidAddress`]。
    /// 系統不信任那裡的憑證時停在 [`Stage::ConfirmFingerprint`],同意之後才送出配對碼。
    pub fn pair_at(&self, address: &str, pairing_code: &str, device_name: &str) -> Result<Pairing, Error> {
        let invitation = pairing::Invitation::Typed {
            address: https_pairing::typed_address(address).ok_or(Error::InvalidAddress)?,
            pairing_code: pairing_code.trim().to_owned(),
        };
        Ok(self.start(invitation, device_name))
    }

    fn start(&self, invitation: pairing::Invitation, device_name: &str) -> Pairing {
        Pairing::start(self.connector.clone(), invitation, device_name.to_owned(), self.approval_interval)
    }

    /// 這台電腦上有沒有可以加入的主機服務。
    pub async fn this_computer(&self) -> ThisComputer {
        self.connector.this_computer().await
    }

    /// 加入這台電腦的主機服務;能登入這台電腦的人就能加入,不必另外核准。`device_name` 是主機端看到的裝置名稱。
    /// 途中放掉回傳的 future 時,已經加入的會自動移除。
    pub async fn join_this_computer(&self, device_name: &str) -> Result<Credentials, Error> {
        self.join(connector::Place::ThisComputer, device_name.to_owned()).await
    }

    /// 以 SSH 登入 `destination` 並加入那台電腦的主機服務;能登入的人就能加入,不必另外核准。
    /// 主機金鑰沒見過時還沒登入,交出指紋;使用者確認後呼叫 [`Client::trust_ssh_host_key`] 再加入一次。
    pub async fn join_ssh(&self, destination: &SshDestination, device_name: &str) -> Result<SshJoin, Error> {
        match self.connector.reach_ssh(destination.clone()).await? {
            ssh::SshReach::Confirm(host_key) => Ok(SshJoin::ConfirmHostKey(host_key)),
            ssh::SshReach::Ready(place) => {
                let joined = self.join(connector::Place::Ssh(place), device_name.to_owned()).await?;
                Ok(SshJoin::Joined(joined))
            }
        }
    }

    /// 以 SSH 登入 `destination`,看那裡有沒有主機服務;什麼都不改。登入的規則同 [`Client::join_ssh`]:不收密碼,主機金鑰沒見過時先交出指紋。
    pub async fn look_at_ssh_host(&self, destination: &SshDestination) -> Result<SshLook, Error> {
        host_setup::look(self.connector.as_ref(), destination).await
    }

    /// 在主機上安裝主機服務。先以 [`SshHost::install_changes`] 讓使用者看會改變什麼,同意了再呼叫。
    ///
    /// 安裝之前會再看一次,已經裝了就什麼都不做;別的安裝還在主機上進行時也不另外執行,等它的結果。途中斷線時不再安裝一次,而是看主機實際裝好了沒有,看不出來是 [`Error::OutcomeUnknown`]。
    /// 裝好了但沒有起來是 [`HostInstall::Installed`],`is_running` 是假。
    /// 放掉回傳的 future 只是不再等,主機上的安裝可能會繼續做完。裝好之後以 [`Client::join_ssh`] 加入。
    ///
    /// Linux 沒開 linger 的帳號,最後一個登入結束後主機服務就停,重開機後也要登入才會啟動;`warnings` 會說,使用者要在主機上執行 `loginctl enable-linger`。
    ///
    /// Linux 要有 systemd 的使用者服務與 `curl`,macOS 要有登入中的桌面工作階段。Windows 主機不支援,是 [`Error::HostUnsupported`],先看 [`SshHost::can_be_set_up`]。
    pub async fn install_host_service(
        &self,
        host: &SshHost,
        release: &HostServiceRelease,
        progress: impl FnMut(InstallStage),
    ) -> Result<HostInstall, HostSetupError> {
        host_setup::install(self.connector.as_ref(), host, release, progress).await
    }

    /// 從主機上移除主機服務,照它的安裝紀錄還原。先以 [`SshHost::removal_changes`] 讓使用者看會拿掉什麼。斷線與放掉的規則同 [`Client::install_host_service`]。
    pub async fn remove_host_service(&self, host: &SshHost) -> Result<HostRemoval, HostSetupError> {
        host_setup::remove(self.connector.as_ref(), host).await
    }

    /// 記住使用者確認過的主機金鑰。主機現在的金鑰不是這一把時不記,回 [`Error::SshHostKeyChanged`]。
    pub async fn trust_ssh_host_key(&self, host_key: &SshHostKey) -> Result<(), Error> {
        self.connector.trust_ssh(host_key.clone()).await
    }

    async fn join(&self, place: connector::Place, device_name: String) -> Result<Credentials, Error> {
        let connector = self.connector.clone();
        let (_present, caller) = tailscale_sign_in::Caller::present();
        let (answer, answered) = oneshot::channel();
        tokio::spawn(async move {
            let joined = connector.join(place.clone(), device_name, caller).await;
            let _ = answer.send(joined.map(|device_token| Unclaimed::new(connector, Credentials::direct(place, device_token))));
        });
        answered.await.unwrap_or(Err(Error::ConnectionFailed))?.claim().ok_or(Error::ConnectionFailed)
    }

    /// 以加入時拿到的憑證連上主機;放掉回傳的 future 就取消。第一次連不上直接回錯誤,連上之後斷線才會自動恢復。
    pub async fn connect(&self, credentials: &Credentials) -> Result<Connection, Error> {
        Connection::open(self.route(credentials)).await
    }

    /// 沒有連線時移除這台裝置;同 [`Connection::revoke`],期限內連不上會再試。
    pub async fn revoke(&self, credentials: &Credentials) -> Result<(), Error> {
        connection::revoke(self.route(credentials), Arc::default()).await
    }

    fn route(&self, credentials: &Credentials) -> resume::Route {
        resume::Route {
            connector: self.connector.clone(),
            credentials: credentials.clone(),
            accepts: self.accepts,
            traffic: TrafficCounter::default(),
        }
    }
}
