//! Agent 來源的 interface(ADR-0042):主機服務從哪個工具取得 Agent 對話。規則見 ADR,每個 adapter 都要通過
//! `tests/agent_source_contract.rs`。

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use futures_util::stream::BoxStream;

use crate::agent_terminal::AgentTerminals;
use crate::protocol::{
    AdeCannotCreate, AdeCreatableKind, AdePairingCommands, AdeSetup, AdeState, AgentBackgroundWork, AgentCapability, AgentChatKind, AgentControlsState,
    AgentSession, AgentSourceAgent, AgentSourceAgentChoices, AgentSourceBot, AgentSourceCreateField, AgentSourceCreateReason, AgentSourceFirstMessage,
    AgentSourceNewBot, AgentSourceNewBotGroup, AgentSourceNewChat, AgentSourceNewPlainChat, AgentSourceProject, AgentStatus, AgentSwitchControl,
    ConversationPage, PermissionOptionSemantic, PlanUsagePeriod, TranscriptStreamEnd,
};
use crate::transcript::TranscriptFailure;

pub(crate) const AWAITS_ANSWER: &str = "the agent is waiting for an answer";

pub trait AgentSource: Send + Sync + std::fmt::Debug {
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn watch(&self) -> BoxStream<'static, SourceChange>;
    fn read(&self, conversation: &str, request: ReadRequest) -> BoxFuture<'static, Result<Reading, SourceFailure>>;
    fn act(&self, target: ActTarget, action: Action, key: &str) -> BoxFuture<'static, ActResult>;

    /// 對話最近做完的一輪是不是 Agent 之間的事(別的 Agent 或來源自己開始的,使用者沒有參與);分不出來時不是。
    fn is_between_agents(&self, _conversation: &str) -> BoxFuture<'static, bool> {
        std::future::ready(false).boxed()
    }

    fn request_end(&self, _target: &ActTarget, _request: &str) -> BoxFuture<'static, Option<RequestEnd>> {
        std::future::ready(None).boxed()
    }

    fn terminals(&self) -> Option<&dyn AgentTerminals> {
        None
    }

    fn usage(&self) -> Option<&dyn AgentUsage> {
        None
    }

    fn controls(&self) -> Option<&dyn AgentControlling> {
        None
    }

    fn creating(&self) -> Option<&dyn AgentCreating> {
        None
    }

    /// 有設定、但還沒回報過清單(例如正在連線):它在做什麼是「不知道」,不是沒在用。
    fn is_pending(&self) -> bool {
        false
    }

    /// 這個工具在這台主機上的狀態、版本與能新增什麼;每次都重新看。
    fn presence(&self) -> BoxFuture<'static, SourcePresence> {
        std::future::ready(SourcePresence::new(AdeState::Unknown, None, AdeSetup::Manual)).boxed()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourcePresence {
    /// 來源回報過清單時以清單的狀態為準,這裡是還沒回報(沒有設定,或還在連線)時看得出的。
    pub state: AdeState,
    /// 已連上時是正在執行的版本,否則是已安裝的版本。
    pub version: Option<String>,
    /// 能用時才有意義。
    pub creates: Vec<AdeCreatableKind>,
    pub cannot_create: Vec<AdeCannotCreate>,
    /// 還不能用時,怎麼讓它可以用。
    pub setup: AdeSetup,
    /// 需要配對時使用者要執行的指令;不知道時是空的。
    pub pairing_commands: Option<AdePairingCommands>,
}

impl SourcePresence {
    pub fn new(state: AdeState, version: Option<String>, setup: AdeSetup) -> Self {
        SourcePresence {
            state,
            version,
            creates: Vec::new(),
            cannot_create: Vec::new(),
            setup,
            pairing_commands: None,
        }
    }
}

/// 來源知道自己的對話用哪個帳號時實作(#522)。
pub trait AgentUsage {
    fn usage(&self, target: ActTarget) -> BoxFuture<'static, Result<SessionUsage, SourceFailure>>;
}

/// 來源自己管對話的模型、推理強度與權限模式時實作。
pub trait AgentControlling {
    /// `None` 是來源不管這段對話的設定,由主機讀它的終端機。
    fn controls(&self, target: ActTarget) -> BoxFuture<'static, Result<Option<AgentControlsState>, ActFailure>>;

    /// 值是 `controls` 列出的其中一個。
    fn switch(&self, target: ActTarget, control: AgentSwitchControl, value: &str, key: &str) -> BoxFuture<'static, Result<SwitchEnd, ActFailure>>;
}

/// 在來源新增專案對話、Bot 與 Bot 群組。能新增哪些種類由 `presence` 回報;`Err` 只用在什麼都還沒送出的時候。
pub trait AgentCreating: Sync {
    fn projects(&self) -> BoxFuture<'static, Result<Vec<AgentSourceProject>, ActFailure>>;
    fn options(&self, kind: AdeCreatableKind, agent: Option<String>, workspace: Option<String>) -> BoxFuture<'static, Result<CreateOptions, ActFailure>>;
    /// `folder` 是核心查過在允許範圍內的資料夾。已經是專案時回原本的識別碼。
    fn add_project(&self, folder: &Path) -> BoxFuture<'static, Result<AddEnd, ActFailure>>;
    /// `key` 每次新增一個,同一次的每個步驟都用它。來源不一定認得重送的,所以核心同一個 `key` 只呼叫一次。
    fn create(&self, new: NewInSource, key: &str) -> BoxFuture<'static, Result<CreateEnd, ActFailure>>;
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CreateOptions {
    pub agents: Option<Vec<AgentSourceAgent>>,
    pub default_agent: Option<String>,
    pub choices: Option<AgentSourceAgentChoices>,
    pub bots: Option<Vec<AgentSourceBot>>,
    pub fields: Option<Vec<AgentSourceCreateField>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NewInSource {
    /// 不屬於任何專案的一般聊天。
    PlainChat(AgentSourceNewPlainChat),
    Chat(AgentSourceNewChat),
    Bot(AgentSourceNewBot),
    BotGroup(AgentSourceNewBotGroup),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddEnd {
    Added { project: String },
    Refused(AgentSourceCreateReason),
    Unproven,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateEnd {
    Created {
        /// 新對話的 `SourceSession::key`;還沒列出來時是 `None`。
        session: Option<String>,
        workspace: Option<String>,
        first_message: Option<AgentSourceFirstMessage>,
    },
    /// Bot 建好了,它的聊天確定沒有打開。
    BotOnly,
    /// 新的工作區建好了,Agent 確定沒有啟動。
    WorkspaceOnly { workspace: String, reason: AgentSourceCreateReason },
    /// 什麼都沒建立。
    Refused(AgentSourceCreateReason),
    /// 送出了,但不知道結果;`workspace` 是確定建好的。
    Unproven { workspace: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchEnd {
    /// Agent 已經回報用上了。
    InEffect,
    /// 設定改好了,Agent 從下一輪開始用。
    NextTurn,
    /// 送出了,但不知道有沒有改。
    Unproven,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionUsage {
    /// 對話用的登入和這台主機的比得出來時給;`None` 是不可沿用本機讀法。
    pub host_login: Option<HostLogin>,
    /// 來源回報的這個帳號的方案用量。
    pub reported: Option<ReportedUsage>,
    /// 暫時判斷不出是哪個登入;核心不記住這次的結果。
    pub may_change: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostLogin {
    /// email 加組織(Claude)或工作區帳號(Codex)的識別;同一個 email 可能有個人與團隊。
    Account { email: String, id: String },
    /// Agent 的設定資料夾(`CLAUDE_CONFIG_DIR`、`CODEX_HOME`)。
    Folder(PathBuf),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReportedUsage {
    pub periods: Vec<PlanUsagePeriod>,
    pub captured_at: String,
    pub email: Option<String>,
    pub workspace: Option<String>,
    pub stale: bool,
}

pub(crate) const SENDS: &[AgentCapability] = &[AgentCapability::Send, AgentCapability::PostToGroup];

pub type ActResult = Result<Outcome, ActFailure>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActTarget {
    pub session: String,
    pub conversation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Send {
        text: String,
    },
    /// 附圖片與檔案的訊息;`attachments` 是上傳資料夾裡的檔案,依 app 附加的順序。
    SendAttached {
        text: String,
        attachments: Vec<PathBuf>,
    },
    Answer {
        request: String,
        revision: String,
        answer: Answer,
    },
    Stop,
}

/// 請求鍵以此開頭的,是 Agent 放在這一輪之外等回答的問題(Orca Bot 的項目提問)。
/// 它讓對話顯示「需要你」,但不擋住 Agent 正在做的事。
pub const ASIDE_REQUEST_PREFIX: &str = "bot-item:";

impl SourceSession {
    /// 給使用者看、也用來推播的狀態。排隊訊息、切換設定等看 Agent 真正的 `status`。
    pub fn shown_status(&self) -> AgentStatus {
        let asks_aside = self.requests.iter().any(|request| request.key.starts_with(ASIDE_REQUEST_PREFIX));
        if asks_aside { AgentStatus::Blocked } else { self.status }
    }

    pub fn offers(&self, any_of: &[AgentCapability]) -> bool {
        any_of.iter().any(|capability| self.capabilities.contains(capability))
    }
}

impl Action {
    /// 有其中一項就做得到。
    pub fn capabilities(&self) -> &'static [AgentCapability] {
        match self {
            Action::Send { .. } => SENDS,
            // 只會和 send 或 post_to_group 一起出現。
            Action::SendAttached { .. } => &[AgentCapability::Attach],
            Action::Answer { .. } => &[AgentCapability::Answer],
            Action::Stop => &[AgentCapability::Stop],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Option { id: String, message: Option<String> },
    Questions(Vec<QuestionReply>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionReply {
    pub question: String,
    pub options: Vec<String>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Confirmed,
    /// 確認停了,也知道跟著停了哪些背景工作;只有停止會有。
    StoppedWith(BackgroundWork),
    Accepted,
    Unproven,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActFailure {
    Unavailable,
    Unsupported,
    Changed,
    Gone,
    AnsweredElsewhere(Option<Answer>),
    Refused(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestEnd {
    AnsweredHere,
    AnsweredElsewhere,
    Gone,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SourceChange {
    NotConfigured,
    Unavailable(Unavailable),
    /// 完整清單,取代先前的;來源可用。
    Listed(Vec<SourceSession>),
    Changed(Box<SourceSession>),
    /// 原本就如此、來源現在才讀到的(例如啟動後才讀到早就在等的提問):清單要更新,但不是新變化,不推播。
    CaughtUp(Box<SourceSession>),
    Removed {
        key: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    NotRunning,
    ReconnectRequired,
    UnsupportedVersion,
}

/// 背景工作的數量,分種類。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackgroundWork {
    pub agents: usize,
    pub shells: usize,
    pub others: usize,
}

impl BackgroundWork {
    pub(crate) fn to_protocol(self) -> AgentBackgroundWork {
        let count = |count: usize| i64::try_from(count).unwrap_or(i64::MAX);
        AgentBackgroundWork {
            agents: count(self.agents),
            shells: count(self.shells),
            others: count(self.others),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceActivity {
    pub tool: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceSession {
    /// 這個來源內唯一且穩定。
    pub key: String,
    /// 交給 [`AgentSource::read`] 的值;同一個 `key` 換了一段對話時要換。
    pub conversation: Option<String>,
    pub agent: Option<String>,
    pub status: AgentStatus,
    pub title: Option<String>,
    pub group_name: Option<String>,
    /// 群組目前的成員數;不知道是 `None`。
    pub group_member_count: Option<usize>,
    pub chat_kind: Option<AgentChatKind>,
    /// 還在跑的背景工作;不知道是 `None`,不是 0。
    pub background_work: Option<BackgroundWork>,
    /// 這一輪正在用的工具;來源沒說是 `None`。
    pub activity: Option<SourceActivity>,
    pub cwd: Option<String>,
    /// Agent 在這台主機上跑;在別台電腦上跑的,這台主機的檔案不是它看得到的。
    pub runs_here: bool,
    pub session: Option<AgentSession>,
    /// Agent 自己的 session id(對話紀錄的檔名),不是來源給的;不知道就是 `None`。
    pub agent_session_id: Option<String>,
    /// Agent 已經結束、只是還列在清單上。
    pub has_ended: bool,
    pub capabilities: Vec<AgentCapability>,
    pub requests: Vec<SourceRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRequest {
    pub key: String,
    pub revision: String,
    pub content: RequestContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestContent {
    Permission {
        tool_name: String,
        tool_input_json: String,
        options: Vec<SourceOption>,
    },
    Question {
        questions: Vec<SourceQuestion>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub semantic: PermissionOptionSemantic,
    pub persistent: bool,
    pub accepts_text: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceQuestion {
    pub id: String,
    pub question: String,
    pub header: Option<String>,
    pub options: Vec<SourceQuestionOption>,
    pub multi_select: bool,
    pub allow_other: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceQuestionOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub preview: Option<String>,
    /// Agent 建議的選項。
    pub recommended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRequest {
    pub at: ReadAt,
    pub limit: usize,
    pub max_bytes: Option<u64>,
    /// app 看得懂 `agentMessages` 與 `quiet` 片段。
    pub agent_messages: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadAt {
    Latest,
    /// 從 `page.cursor` 接著讀;游標失效時回 `reset` 的快照。
    After(String),
    Before(String),
}

pub struct Reading {
    pub page: ConversationPage,
    /// `page` 之後的變化,drop 就停止追蹤。`Before` 的不會被讀取。
    pub updates: BoxStream<'static, ConversationChange>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConversationChange {
    Page(Box<ConversationPage>),
    Ended(TranscriptStreamEnd),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFailure {
    Unavailable,
    Conversation(TranscriptFailure),
}

#[derive(Clone, Default)]
pub struct ActOnce {
    acts: Arc<Mutex<Acts>>,
}

#[derive(Default)]
struct Acts {
    results: HashMap<String, Shared<BoxFuture<'static, ActResult>>>,
    order: VecDeque<String>,
}

const REMEMBERED_ACTS: usize = 1000;

impl ActOnce {
    pub fn run(&self, key: &str, act: impl Future<Output = ActResult> + Send + 'static) -> BoxFuture<'static, ActResult> {
        let mut acts = self.lock();
        if let Some(known) = acts.results.get(key) {
            return known.clone().boxed();
        }
        let (registry, own_key) = (self.clone(), key.to_owned());
        let running = tokio::spawn(async move {
            let result = act.await;
            if result.is_err() {
                let mut acts = registry.lock();
                acts.results.remove(&own_key);
                acts.order.retain(|key| *key != own_key);
            }
            result
        });
        let result = running.map(|joined| joined.unwrap_or(Ok(Outcome::Unproven))).boxed().shared();
        acts.results.insert(key.to_owned(), result.clone());
        acts.order.push_back(key.to_owned());
        while acts.order.len() > REMEMBERED_ACTS {
            if let Some(oldest) = acts.order.pop_front() {
                acts.results.remove(&oldest);
            }
        }
        result.boxed()
    }

    fn lock(&self) -> MutexGuard<'_, Acts> {
        self.acts.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
