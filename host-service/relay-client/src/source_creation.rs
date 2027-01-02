//! 在 herdr 以外的來源新增一般聊天、專案對話、Bot 與 Bot 群組。能選什麼都由主機說,這裡不補也不猜。

use std::time::Duration;

use purrdr_protocol::{
    AdeCreatableKind, AgentSourceAddProject, AgentSourceCreate, AgentSourceCreateFieldName, AgentSourceCreateOptions, AgentSourceCreateOptionsResult,
    AgentSourceCreateOutcome, AgentSourceCreateReason, AgentSourceCreateResult, AgentSourceFirstMessage, AgentSourceNewBot, AgentSourceNewBotGroup,
    AgentSourceNewChat, AgentSourceNewPlainChat, AgentSourceOpening, AgentSourceProjects, ClientMessage, ServerMessage,
};

use crate::capability::Capability;
use crate::chats::{ChatId, agent_name, printable, shown};
use crate::error::Error;
use crate::host::Host;
use crate::launch_options::PermissionMode;
use crate::new_chat::AgentKind;
use crate::other_sources::SourceId;
use crate::send::new_key;

/// 來源第一次列出模型最多要一分半。
const OPTIONS_LIMIT: Duration = Duration::from_secs(150);
/// 主機建立工作區最多等兩分鐘,啟動 Agent 再等一分半。
const CREATE_LIMIT: Duration = Duration::from_secs(360);
const ADD_LIMIT: Duration = Duration::from_secs(30);

macro_rules! id {
    ($(#[$about:meta])* $name:ident) => {
        $(#[$about])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<String> for $name {
            fn from(text: String) -> Self {
                $name(text)
            }
        }
    };
}

id! {
    /// 來源的一個專案,只在同一個來源有意義。
    ProjectId
}
id! {
    /// 專案裡的一個工作區,只在同一個來源有意義;不是 herdr 的 [`WorkspaceId`](crate::WorkspaceId)。
    ProjectWorkspaceId
}
id! {
    /// 來源的一個 Bot,只在同一個來源有意義。
    BotId
}

/// 來源的一個專案。名稱都是一行,已去掉控制字元。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SourceProject {
    pub id: ProjectId,
    pub name: String,
    /// 主機上的完整路徑。
    pub path: String,
    /// 可以用 [`ChatPlace::NewWorkspace`]。
    pub can_add_workspace: bool,
    pub workspaces: Vec<ProjectWorkspace>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProjectWorkspace {
    pub id: ProjectWorkspaceId,
    pub name: String,
    pub path: String,
    /// 不是 Git 專案,或沒有在分支上時是空的。
    pub branch: Option<String>,
}

/// 要替什麼選 Agent。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentFor<'a> {
    /// 專案的對話;要開在現有的工作區就給它,Agent 有沒有安裝以那裡為準。
    Chat(Option<&'a ProjectWorkspaceId>),
    Bot,
}

/// 現在可以用的 Agent;沒有安裝的不在裡面。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SourceAgents {
    pub agents: Vec<SourceAgent>,
    /// 來源建議的;主機不知道時是空的。
    pub default: Option<AgentKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SourceAgent {
    pub kind: AgentKind,
    /// 顯示名稱。
    pub name: String,
    /// 可以怎麼打開;Bot 一律是聊天畫面。
    pub opens: Vec<ChatOpening>,
}

/// 新的對話怎麼打開。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ChatOpening {
    /// 聊天畫面。
    Chat,
    /// 命令列。
    Terminal,
}

impl ChatOpening {
    fn asked(self) -> AgentSourceOpening {
        match self {
            ChatOpening::Chat => AgentSourceOpening::Chat,
            ChatOpening::Terminal => AgentSourceOpening::Terminal,
        }
    }
}

/// 一種 Agent 的選項。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AgentChoices {
    /// 主機這次拿不到清單時是 `None`:不要讓使用者選,新增時不指定。
    pub models: Option<Vec<SourceModel>>,
    /// 只有 Bot 有;主機不允許的與這個版本不認得的不在裡面。
    pub permission_modes: Vec<PermissionMode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SourceModel {
    pub id: String,
    pub name: String,
    /// 沒有選時會用這一個;都不是時是主機不確定。
    pub is_default: bool,
    /// 這個模型可以選的推理強度;沒有可選的時是空的。
    pub efforts: Vec<String>,
    /// 開成聊天畫面時與 Bot 另外可以選的。
    pub chat_efforts: Vec<String>,
    /// 沒有選時會用的推理強度;主機不確定時是空的。
    pub default_effort: Option<String>,
    /// 選了這個模型就不能用的權限模式。
    pub unavailable_permission_modes: Vec<PermissionMode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SourceBot {
    pub id: BotId,
    pub name: String,
    /// 主機不知道時是空的。
    pub agent: Option<AgentKind>,
    /// 所在專案的名稱;沒有綁專案、主機說不準或主機太舊時是空的。
    pub project: Option<String>,
}

/// 新的對話開在專案的哪裡。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatPlace {
    Workspace(ProjectWorkspaceId),
    /// 以這個名稱新增工作區;要 [`SourceProject::can_add_workspace`]。
    NewWorkspace(String),
}

/// 在一個專案開的新對話。同一個在 24 小時內可以放心再送,不會建立兩份,拿到的是第一次的結果;說明原因的錯誤排除之後用新的一個。
#[derive(Clone)]
pub struct NewSourceChat {
    source: SourceId,
    chat: AgentSourceNewChat,
    key: String,
}

impl std::fmt::Debug for NewSourceChat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("NewSourceChat").field("source", &self.source).finish_non_exhaustive()
    }
}

impl NewSourceChat {
    pub fn new(source: &SourceId, project: &ProjectId, place: ChatPlace, agent: &AgentKind, opening: ChatOpening) -> Result<Self, Error> {
        let (workspace_id, new_workspace_name) = match place {
            ChatPlace::Workspace(workspace) => (Some(workspace.0), None),
            ChatPlace::NewWorkspace(name) => (None, Some(name)),
        };
        Ok(NewSourceChat {
            source: source.clone(),
            chat: AgentSourceNewChat {
                project_id: project.0.clone(),
                workspace_id,
                new_workspace_name,
                agent: agent.as_str().to_owned(),
                opening: opening.asked(),
                model: None,
                effort: None,
                first_message: None,
            },
            key: new_key()?,
        })
    }

    /// 指定模型與推理強度,來自 [`Connection::agent_choices`](crate::Connection::agent_choices);沒有給的用來源的預設。內容不同就是新的一個。
    pub fn with_options(mut self, model: Option<&SourceModel>, effort: Option<&str>) -> Result<Self, Error> {
        (self.chat.model, self.chat.effort) = picked(model, effort);
        self.key = new_key()?;
        Ok(self)
    }

    /// 建立後馬上送的訊息;送到了沒有看 [`SourceChatOutcome::Created`]。內容不同就是新的一個。
    pub fn with_first_message(mut self, text: &str) -> Result<Self, Error> {
        self.chat.first_message = Some(text.to_owned());
        self.key = new_key()?;
        Ok(self)
    }
}

/// 新增不屬於專案的一般聊天時要填的東西。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlainChatForm {
    /// 依主機建議的順序。有必填的 [`PlainChatFieldName::Unknown`] 時這個版本填不了,請使用者更新;沒有列的不要給使用者填。
    pub fields: Vec<PlainChatField>,
    pub agents: SourceAgents,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlainChatField {
    pub name: PlainChatFieldName,
    pub is_required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PlainChatFieldName {
    Agent,
    Opening,
    Model,
    Effort,
    FirstMessage,
    /// 較新版本才有的欄位。
    Unknown,
}

/// 不屬於專案的一般聊天。再送的規則同 [`NewSourceChat`]。
#[derive(Clone)]
pub struct NewPlainChat {
    source: SourceId,
    chat: AgentSourceNewPlainChat,
    key: String,
}

impl std::fmt::Debug for NewPlainChat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("NewPlainChat").field("source", &self.source).finish_non_exhaustive()
    }
}

impl NewPlainChat {
    pub fn new(source: &SourceId, agent: &AgentKind, opening: ChatOpening) -> Result<Self, Error> {
        Ok(NewPlainChat {
            source: source.clone(),
            chat: AgentSourceNewPlainChat {
                agent: agent.as_str().to_owned(),
                opening: opening.asked(),
                model: None,
                effort: None,
                first_message: None,
            },
            key: new_key()?,
        })
    }

    /// 同 [`NewSourceChat::with_options`],來自 [`Connection::plain_chat_choices`](crate::Connection::plain_chat_choices)。
    pub fn with_options(mut self, model: Option<&SourceModel>, effort: Option<&str>) -> Result<Self, Error> {
        (self.chat.model, self.chat.effort) = picked(model, effort);
        self.key = new_key()?;
        Ok(self)
    }

    /// 建立後馬上送的訊息;送到了沒有看 [`PlainChatCreated::first_message`]。內容不同就是新的一個。
    pub fn with_first_message(mut self, text: &str) -> Result<Self, Error> {
        self.chat.first_message = Some(text.to_owned());
        self.key = new_key()?;
        Ok(self)
    }
}

/// 建立好的一般聊天。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlainChatCreated {
    /// 和 [`OtherChat::id`](crate::OtherChat::id) 相同;來源還沒列出來時是空的,等列表更新。
    pub chat: Option<ChatId>,
    /// 沒有帶第一則訊息時是空的。
    pub first_message: Option<FirstMessage>,
}

fn picked(model: Option<&SourceModel>, effort: Option<&str>) -> (Option<String>, Option<String>) {
    (model.map(|model| model.id.clone()), effort.map(str::to_owned))
}

/// 新的 Bot。再送的規則同 [`NewSourceChat`]。
#[derive(Debug, Clone)]
pub struct NewBot {
    source: SourceId,
    bot: AgentSourceNewBot,
    key: String,
}

impl NewBot {
    pub fn new(source: &SourceId, name: &str, agent: &AgentKind) -> Result<Self, Error> {
        Ok(NewBot {
            source: source.clone(),
            bot: AgentSourceNewBot {
                name: name.to_owned(),
                project_id: None,
                agent: agent.as_str().to_owned(),
                model: None,
                effort: None,
                permission_mode: None,
            },
            key: new_key()?,
        })
    }

    /// 在這個專案工作;沒有指定的在它自己的資料夾。內容不同就是新的一個。
    pub fn in_project(mut self, project: &ProjectId) -> Result<Self, Error> {
        self.bot.project_id = Some(project.0.clone());
        self.key = new_key()?;
        Ok(self)
    }

    /// 同 [`NewSourceChat::with_options`],連同 [`AgentChoices::permission_modes`] 裡的一種。
    pub fn with_options(mut self, model: Option<&SourceModel>, effort: Option<&str>, mode: Option<PermissionMode>) -> Result<Self, Error> {
        (self.bot.model, self.bot.effort) = picked(model, effort);
        self.bot.permission_mode = mode.map(|mode| mode.in_controls().to_owned());
        self.key = new_key()?;
        Ok(self)
    }
}

/// 由現有的 Bot 組成的群組。再送的規則同 [`NewSourceChat`]。
#[derive(Debug, Clone)]
pub struct NewBotGroup {
    source: SourceId,
    group: AgentSourceNewBotGroup,
    key: String,
}

impl NewBotGroup {
    /// 1 到 32 個不同的 Bot。
    pub fn new(source: &SourceId, name: &str, bots: &[BotId]) -> Result<Self, Error> {
        Ok(NewBotGroup {
            source: source.clone(),
            group: AgentSourceNewBotGroup {
                name: name.to_owned(),
                bot_ids: bots.iter().map(|bot| bot.0.clone()).collect(),
            },
            key: new_key()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceChatOutcome {
    Created {
        /// 和 [`OtherChat::id`](crate::OtherChat::id) 相同,在列表出現後就能打開;來源還沒列出來時是空的,等列表更新。
        chat: Option<ChatId>,
        /// 對話所在的工作區;來源沒有說時是空的。
        workspace: Option<ProjectWorkspaceId>,
        /// 沒有帶第一則訊息時是空的。
        first_message: Option<FirstMessage>,
    },
    /// 新的工作區建好了,Agent 沒有啟動;`reason` 是 [`Error::OutcomeUnknown`] 時不知道啟動了沒有,先看工作區裡有沒有新的對話。再試時以 [`ChatPlace::Workspace`] 開在這裡,不要再建一次。
    WorkspaceOnly { workspace: ProjectWorkspaceId, reason: Error },
}

/// 新的 Bot 的聊天。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BotChat {
    /// 和 [`OtherChat::id`](crate::OtherChat::id) 相同,現在就能打開。
    Opened(ChatId),
    /// 來源還沒列出來,等列表更新。
    NotListedYet,
    /// Bot 建好了,聊天沒有打開,不用等;使用者在那個工具裡打開這個 Bot 就有。
    NotOpened,
}

/// 建立時帶的第一則訊息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FirstMessage {
    Delivered,
    /// 確定沒送到,可以放回輸入框。
    NotDelivered,
    /// 不知道有沒有送到;先看對話再決定要不要重送。
    Unknown,
}

impl FirstMessage {
    fn of(message: AgentSourceFirstMessage) -> Self {
        match message {
            AgentSourceFirstMessage::Delivered => FirstMessage::Delivered,
            AgentSourceFirstMessage::NotDelivered => FirstMessage::NotDelivered,
            AgentSourceFirstMessage::Unknown | AgentSourceFirstMessage::Unrecognized => FirstMessage::Unknown,
        }
    }
}

pub(crate) async fn projects(host: &Host, source: &SourceId) -> Result<Vec<SourceProject>, Error> {
    let ask = |request_id| {
        ClientMessage::AgentSourceProjects(AgentSourceProjects {
            request_id,
            source: source.as_str().to_owned(),
        })
    };
    let ServerMessage::AgentSourceProjectsResult(listed) = host.read(Capability::SourceCreation, Error::ActionRefused, ask).await? else {
        return Err(Error::ConnectionFailed);
    };
    let projects = listed.projects.into_iter().map(|project| SourceProject {
        id: ProjectId(project.id),
        name: printable(&project.name),
        path: project.path,
        can_add_workspace: project.can_add_workspace,
        workspaces: project
            .workspaces
            .into_iter()
            .map(|workspace| ProjectWorkspace {
                id: ProjectWorkspaceId(workspace.id),
                name: printable(&workspace.name),
                path: workspace.path,
                branch: workspace.branch.map(|branch| printable(&branch)),
            })
            .collect(),
    });
    Ok(projects.collect())
}

async fn options(
    host: &Host,
    capability: Capability,
    source: &SourceId,
    kind: AdeCreatableKind,
    agent: Option<&AgentKind>,
    workspace: Option<&ProjectWorkspaceId>,
) -> Result<AgentSourceCreateOptionsResult, Error> {
    let ask = |request_id| {
        ClientMessage::AgentSourceCreateOptions(AgentSourceCreateOptions {
            request_id,
            source: source.as_str().to_owned(),
            kind,
            agent: agent.map(|agent| agent.as_str().to_owned()),
            workspace_id: workspace.map(|workspace| workspace.0.clone()),
            model: None,
        })
    };
    match host.read_within(OPTIONS_LIMIT, capability, Error::ActionRefused, ask).await? {
        ServerMessage::AgentSourceCreateOptionsResult(options) => Ok(options),
        _ => Err(Error::ConnectionFailed),
    }
}

impl<'a> AgentFor<'a> {
    fn asked(self) -> (AdeCreatableKind, Option<&'a ProjectWorkspaceId>) {
        match self {
            AgentFor::Chat(workspace) => (AdeCreatableKind::Project, workspace),
            AgentFor::Bot => (AdeCreatableKind::Bot, None),
        }
    }
}

pub(crate) async fn agents(host: &Host, source: &SourceId, wanted: AgentFor<'_>) -> Result<SourceAgents, Error> {
    let (kind, workspace) = wanted.asked();
    let options = options(host, Capability::SourceCreation, source, kind, None, workspace).await?;
    Ok(offered_agents(options))
}

fn offered_agents(options: AgentSourceCreateOptionsResult) -> SourceAgents {
    let opening = |opening| match opening {
        AgentSourceOpening::Chat => Some(ChatOpening::Chat),
        AgentSourceOpening::Terminal => Some(ChatOpening::Terminal),
        AgentSourceOpening::Unrecognized => None,
    };
    let agents = options.agents.unwrap_or_default().into_iter().map(|agent| SourceAgent {
        name: agent_name(&agent.agent),
        opens: agent.opens.into_iter().filter_map(opening).collect(),
        kind: AgentKind::from(agent.agent),
    });
    SourceAgents {
        agents: agents.collect(),
        default: options.default_agent.map(AgentKind::from),
    }
}

pub(crate) async fn choices(host: &Host, source: &SourceId, wanted: AgentFor<'_>, agent: &AgentKind) -> Result<AgentChoices, Error> {
    let (kind, workspace) = wanted.asked();
    offered_choices(options(host, Capability::SourceCreation, source, kind, Some(agent), workspace).await?)
}

fn offered_choices(options: AgentSourceCreateOptionsResult) -> Result<AgentChoices, Error> {
    let choices = options.choices.ok_or(Error::OptionsUnavailable)?;
    let modes = |modes: Vec<String>| modes.iter().filter_map(|mode| PermissionMode::from_controls(mode)).collect();
    let model = |model: purrdr_protocol::AgentSourceModel| SourceModel {
        id: model.value,
        name: printable(&model.display),
        is_default: model.is_default,
        efforts: model.effort_options,
        chat_efforts: model.chat_effort_options.unwrap_or_default(),
        default_effort: model.default_effort,
        unavailable_permission_modes: modes(model.unavailable_permission_modes.unwrap_or_default()),
    };
    Ok(AgentChoices {
        models: choices.models.map(|models| models.into_iter().map(model).collect()),
        permission_modes: modes(choices.permission_modes),
    })
}

pub(crate) async fn bots(host: &Host, source: &SourceId) -> Result<Vec<SourceBot>, Error> {
    let options = options(host, Capability::SourceCreation, source, AdeCreatableKind::BotGroup, None, None).await?;
    let bots = options.bots.unwrap_or_default().into_iter().map(|bot| SourceBot {
        id: BotId(bot.id),
        name: printable(&bot.name),
        agent: bot.agent.map(AgentKind::from),
        project: shown(bot.project),
    });
    Ok(bots.collect())
}

pub(crate) async fn add_project(host: &Host, source: &SourceId, folder: &str) -> Result<ProjectId, Error> {
    let ask = |request_id| {
        ClientMessage::AgentSourceAddProject(AgentSourceAddProject {
            request_id,
            source: source.as_str().to_owned(),
            path: folder.to_owned(),
        })
    };
    let ServerMessage::AgentSourceAddProjectResult(added) = host.change(Capability::SourceCreation, ADD_LIMIT, Error::InvalidFolder, ask).await? else {
        return Err(Error::OutcomeUnknown);
    };
    match (added.outcome, added.project_id) {
        (AgentSourceCreateOutcome::Created, Some(project)) => Ok(ProjectId(project)),
        (AgentSourceCreateOutcome::Refused, _) => Err(reason(added.reason)),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn create_chat(host: &Host, new: &NewSourceChat) -> Result<SourceChatOutcome, Error> {
    let created = create(host, Capability::SourceCreation, &new.source, &new.key, |request| {
        request.project = Some(new.chat.clone())
    })
    .await?;
    match (created.outcome, created.workspace_id) {
        (AgentSourceCreateOutcome::Created, workspace) => Ok(SourceChatOutcome::Created {
            chat: created.conversation.map(ChatId),
            workspace: workspace.map(ProjectWorkspaceId),
            first_message: created.first_message.map(FirstMessage::of),
        }),
        (AgentSourceCreateOutcome::WorkspaceOnly, Some(workspace)) => Ok(SourceChatOutcome::WorkspaceOnly {
            workspace: ProjectWorkspaceId(workspace),
            reason: reason(created.reason),
        }),
        (AgentSourceCreateOutcome::Refused, _) => Err(reason(created.reason)),
        (_, Some(workspace)) if new.chat.new_workspace_name.is_some() => Ok(SourceChatOutcome::WorkspaceOnly {
            workspace: ProjectWorkspaceId(workspace),
            reason: Error::OutcomeUnknown,
        }),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn plain_chat_form(host: &Host, source: &SourceId) -> Result<PlainChatForm, Error> {
    let options = options(host, Capability::PlainChatCreation, source, AdeCreatableKind::Chat, None, None).await?;
    let fields = options.fields.iter().flatten().map(|field| PlainChatField {
        name: match field.name {
            AgentSourceCreateFieldName::Agent => PlainChatFieldName::Agent,
            AgentSourceCreateFieldName::Opening => PlainChatFieldName::Opening,
            AgentSourceCreateFieldName::Model => PlainChatFieldName::Model,
            AgentSourceCreateFieldName::Effort => PlainChatFieldName::Effort,
            AgentSourceCreateFieldName::FirstMessage => PlainChatFieldName::FirstMessage,
            AgentSourceCreateFieldName::Unrecognized => PlainChatFieldName::Unknown,
        },
        is_required: field.is_required,
    });
    Ok(PlainChatForm {
        fields: fields.collect(),
        agents: offered_agents(options),
    })
}

pub(crate) async fn plain_chat_choices(host: &Host, source: &SourceId, agent: &AgentKind) -> Result<AgentChoices, Error> {
    offered_choices(options(host, Capability::PlainChatCreation, source, AdeCreatableKind::Chat, Some(agent), None).await?)
}

pub(crate) async fn create_plain_chat(host: &Host, new: &NewPlainChat) -> Result<PlainChatCreated, Error> {
    let fill = |request: &mut AgentSourceCreate| request.chat = Some(new.chat.clone());
    let created = create(host, Capability::PlainChatCreation, &new.source, &new.key, fill).await?;
    let first_message = created.first_message.map(FirstMessage::of);
    Ok(PlainChatCreated {
        chat: opened(created)?,
        first_message,
    })
}

pub(crate) async fn create_bot(host: &Host, new: &NewBot) -> Result<BotChat, Error> {
    let created = create(host, Capability::SourceCreation, &new.source, &new.key, |request| {
        request.bot = Some(new.bot.clone())
    })
    .await?;
    let is_not_opened = created.chat_not_opened == Some(true);
    Ok(match opened(created)? {
        Some(chat) => BotChat::Opened(chat),
        None if is_not_opened => BotChat::NotOpened,
        None => BotChat::NotListedYet,
    })
}

pub(crate) async fn create_bot_group(host: &Host, new: &NewBotGroup) -> Result<Option<ChatId>, Error> {
    opened(
        create(host, Capability::SourceCreation, &new.source, &new.key, |request| {
            request.bot_group = Some(new.group.clone())
        })
        .await?,
    )
}

fn opened(created: AgentSourceCreateResult) -> Result<Option<ChatId>, Error> {
    match created.outcome {
        AgentSourceCreateOutcome::Created => Ok(created.conversation.map(ChatId)),
        AgentSourceCreateOutcome::Refused => Err(reason(created.reason)),
        _ => Err(Error::OutcomeUnknown),
    }
}

async fn create(
    host: &Host,
    capability: Capability,
    source: &SourceId,
    key: &str,
    fill: impl FnOnce(&mut AgentSourceCreate),
) -> Result<AgentSourceCreateResult, Error> {
    let ask = |request_id| {
        let mut request = AgentSourceCreate {
            request_id,
            source: source.as_str().to_owned(),
            idempotency_key: key.to_owned(),
            project: None,
            bot: None,
            bot_group: None,
            chat: None,
        };
        fill(&mut request);
        ClientMessage::AgentSourceCreate(request)
    };
    match host.change(capability, CREATE_LIMIT, Error::ActionRefused, ask).await? {
        ServerMessage::AgentSourceCreateResult(result) => Ok(result),
        _ => Err(Error::OutcomeUnknown),
    }
}

fn reason(reason: Option<AgentSourceCreateReason>) -> Error {
    match reason {
        Some(AgentSourceCreateReason::NameTaken | AgentSourceCreateReason::WorkspaceNameTaken) => Error::NameTaken,
        Some(AgentSourceCreateReason::InvalidName) => Error::InvalidName,
        Some(AgentSourceCreateReason::TurnedOff) => Error::FeatureTurnedOff,
        Some(AgentSourceCreateReason::AgentNotInstalled) => Error::AgentNotInstalled,
        Some(AgentSourceCreateReason::ChatUnavailable) => Error::ChatOpeningUnavailable,
        Some(AgentSourceCreateReason::OptionUnavailable) => Error::OptionNotOffered,
        Some(AgentSourceCreateReason::ProjectNotFound) => Error::ProjectGone,
        Some(AgentSourceCreateReason::WorkspaceNotFound) => Error::WorkspaceGone,
        Some(AgentSourceCreateReason::BotNotFound) => Error::BotGone,
        Some(AgentSourceCreateReason::FolderNotAllowed) => Error::OutsideAllowedRoots,
        Some(AgentSourceCreateReason::FolderNotFound) => Error::FolderNotFound,
        Some(AgentSourceCreateReason::SetupChoiceRequired) => Error::SetupChoiceRequired,
        Some(AgentSourceCreateReason::Refused | AgentSourceCreateReason::Unrecognized) | None => Error::ActionRefused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_message_is_not_printed() {
        let (source, project) = (SourceId::from("orca".to_owned()), ProjectId("p1".to_owned()));
        let place = ChatPlace::NewWorkspace("fix-login".to_owned());
        let chat = NewSourceChat::new(&source, &project, place, &AgentKind::from("claude".to_owned()), ChatOpening::Chat).unwrap();
        let printed = format!("{:?}", chat.with_first_message("password is hunter2").unwrap());
        assert!(printed.contains("orca") && !printed.contains("hunter2"), "{printed}");
        let chat = NewPlainChat::new(&source, &AgentKind::from("claude".to_owned()), ChatOpening::Chat).unwrap();
        let printed = format!("{:?}", chat.with_first_message("password is hunter2").unwrap());
        assert!(printed.contains("orca") && !printed.contains("hunter2"), "{printed}");
    }
}
