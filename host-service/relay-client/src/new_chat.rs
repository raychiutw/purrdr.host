//! 開新聊天:有哪些 Agent 可用、建立 Tab、啟動 Agent,以及清掉沒有用到的 Tab。

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use purrdr_protocol::{AgentStart, AgentsInstalled, ClientMessage, ServerMessage, TabClose, TabCreate, WorkspaceClose, WorkspaceCreate};
use tokio::time::sleep;

use crate::capability::Capability;
use crate::chats::{self, TabId};
use crate::error::Error;
use crate::host::{Host, REQUEST_TIMEOUT};
use crate::send::new_key;
use crate::workspaces::{self, PaneId, Workspace, WorkspaceId};

/// 等主機建立完的上限,比主機自己等 herdr 的時間長。
const CREATE_TIMEOUT: Duration = Duration::from_secs(70);
/// 主機等 Agent 就緒的時間。
const LAUNCH_WAIT_MS: i64 = 60_000;
/// 等啟動結果的上限,包括主機等 Agent 就緒與途中重新連線。
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);
/// 剛建立的 Tab 裡 shell 還沒準備好時,隔多久再試、最多再試幾次。
const SHELL_WAIT: Duration = Duration::from_millis(750);
const SHELL_RETRIES: u32 = 4;
/// herdr 接受的 Agent 名稱最多幾個字元。
const AGENT_NAME_LENGTH: usize = 32;
/// 主機接受的名稱最多幾個字元。
const NAME_LENGTH: usize = 200;

/// Agent 的種類,來自 [`AvailableAgent`];可以存起來。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AgentKind(String);

impl AgentKind {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for AgentKind {
    fn from(text: String) -> Self {
        AgentKind(text)
    }
}

/// 主機上有設定資料夾的 Agent;不保證它的執行檔啟動得了。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AvailableAgent {
    pub kind: AgentKind,
    /// 顯示名稱。
    pub name: String,
}

pub(crate) async fn agents(host: &Host) -> Result<Vec<AvailableAgent>, Error> {
    let installed = |request_id| ClientMessage::AgentsInstalled(AgentsInstalled { request_id });
    let ServerMessage::AgentsInstalledResult(result) = host.read(Capability::NewChats, installed).await? else {
        return Err(Error::ConnectionFailed);
    };
    let installed = result.agents.into_iter().filter(|agent| agent.installed);
    Ok(installed
        .map(|agent| AvailableAgent {
            name: chats::agent_name(&agent.agent),
            kind: AgentKind(agent.agent),
        })
        .collect())
}

/// 這裡建立的 Tab,還沒有 Agent;可能連同新的 Workspace。
#[derive(Debug, Clone)]
pub struct NewTab {
    workspace: WorkspaceId,
    tab: Option<TabId>,
    pane: PaneId,
    usage: Usage,
}

#[derive(Debug, Clone, Default)]
struct Usage(Arc<Mutex<Used>>);

#[derive(Debug, Default)]
struct Used {
    launches: BTreeSet<String>,
    closed: bool,
}

impl Usage {
    fn with<T>(&self, look: impl FnOnce(&mut Used) -> T) -> T {
        look(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl NewTab {
    pub fn workspace(&self) -> &WorkspaceId {
        &self.workspace
    }

    /// 還沒有 Agent 的 Pane;啟動之後的聊天也在這裡。
    pub fn pane(&self) -> &PaneId {
        &self.pane
    }
}

pub(crate) async fn create_workspace(host: &Host, folder: &str, name: Option<&str>) -> Result<NewTab, Error> {
    host.may_write()?;
    let label = checked(name)?;
    let create = |request_id| {
        ClientMessage::WorkspaceCreate(WorkspaceCreate {
            request_id,
            cwd: folder.to_owned(),
            label,
        })
    };
    match host.change(Capability::NewChats, CREATE_TIMEOUT, Error::InvalidFolder, create).await? {
        ServerMessage::WorkspaceCreateResult(created) => Ok(NewTab {
            workspace: WorkspaceId(identified(created.workspace_id)?),
            tab: None,
            pane: PaneId(identified(created.root_pane_id)?),
            usage: Usage::default(),
        }),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn create_tab(host: &Host, workspace: &WorkspaceId, name: Option<&str>) -> Result<NewTab, Error> {
    host.may_write()?;
    let label = checked(name)?;
    let create = |request_id| {
        ClientMessage::TabCreate(TabCreate {
            request_id,
            workspace_id: workspace.0.clone(),
            label,
        })
    };
    match host.change(Capability::NewChats, CREATE_TIMEOUT, Error::WorkspaceGone, create).await? {
        ServerMessage::TabCreateResult(created) => Ok(NewTab {
            workspace: workspace.clone(),
            tab: Some(TabId(identified(created.tab_id)?)),
            pane: PaneId(identified(created.root_pane_id)?),
            usage: Usage::default(),
        }),
        _ => Err(Error::OutcomeUnknown),
    }
}

fn checked(name: Option<&str>) -> Result<Option<String>, Error> {
    let accepted = |name: &str| !name.trim().is_empty() && name.chars().count() <= NAME_LENGTH && !name.chars().any(char::is_control);
    if name.is_none_or(accepted) {
        Ok(name.map(str::to_owned))
    } else {
        Err(Error::InvalidName)
    }
}

fn identified(id: String) -> Result<String, Error> {
    if id.is_empty() { Err(Error::OutcomeUnknown) } else { Ok(id) }
}

/// 在 [`NewTab`] 啟動一個 Agent。同一次啟動可以放心再送,不會啟動兩次;主機總是回一樣的結果,所以說明原因的錯誤排除之後要用新的一次。
#[derive(Debug, Clone)]
pub struct AgentLaunch {
    pane: PaneId,
    kind: AgentKind,
    key: String,
    usage: Usage,
}

impl AgentLaunch {
    pub fn new(tab: &NewTab, kind: &AgentKind) -> Result<Self, Error> {
        Ok(AgentLaunch {
            pane: tab.pane.clone(),
            kind: kind.clone(),
            key: new_key()?,
            usage: tab.usage.clone(),
        })
    }
}

/// Agent 啟動了。
#[derive(Debug, Clone)]
pub enum Launched {
    /// 可以送第一則訊息。
    Ready(ReadyAgent),
    /// 還在啟動,或停在啟動時的問題(例如要不要信任資料夾);到終端機處理,之後從聊天列表送訊息。
    NotReady,
}

/// 剛啟動、可以收第一則訊息的 Agent。
#[derive(Debug, Clone)]
pub struct ReadyAgent {
    pane: PaneId,
}

impl ReadyAgent {
    pub fn pane(&self) -> &PaneId {
        &self.pane
    }
}

pub(crate) async fn start_agent(host: &Host, launch: &AgentLaunch) -> Result<Launched, Error> {
    let mut retries = 0;
    loop {
        match try_start(host, launch, retries).await {
            Err(Error::PaneBusy) if retries < SHELL_RETRIES => {
                retries += 1;
                sleep(SHELL_WAIT).await;
            }
            result => return result,
        }
    }
}

async fn try_start(host: &Host, launch: &AgentLaunch, retry: u32) -> Result<Launched, Error> {
    let key = format!("{}-{retry}", launch.key);
    if launch.usage.with(|used| used.closed) {
        return Err(Error::PaneGone);
    }
    let first_time = launch.usage.with(|used| used.launches.insert(key.clone()));
    let result = send_start(host, launch, key.clone()).await;
    if first_time && !matches!(result, Ok(_) | Err(Error::OutcomeUnknown)) {
        launch.usage.with(|used| used.launches.remove(&key));
    }
    result
}

async fn send_start(host: &Host, launch: &AgentLaunch, key: String) -> Result<Launched, Error> {
    let start = |request_id| {
        ClientMessage::AgentStart(AgentStart {
            request_id,
            pane_id: launch.pane.0.clone(),
            name: agent_name(launch),
            kind: launch.kind.0.clone(),
            permission_mode: None,
            args: None,
            resume_session: None,
            model: None,
            effort: None,
            timeout_ms: Some(LAUNCH_WAIT_MS),
            idempotency_key: Some(key),
        })
    };
    match host.change(Capability::NewChats, LAUNCH_TIMEOUT, Error::AgentUnsupported, start).await {
        Ok(ServerMessage::AgentStartResult(result)) if !result.launch_pending => Ok(Launched::Ready(ReadyAgent { pane: launch.pane.clone() })),
        Ok(ServerMessage::AgentStartResult(_)) | Err(Error::AgentNotReady | Error::NeedsAnswer) => Ok(Launched::NotReady),
        Ok(_) => Err(Error::OutcomeUnknown),
        Err(error) => Err(error),
    }
}

fn agent_name(launch: &AgentLaunch) -> String {
    let name: String = format!("{}-{}", launch.kind.0, launch.pane.0)
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let start = name.len().saturating_sub(AGENT_NAME_LENGTH);
    name[start..].trim_start_matches('-').to_owned()
}

/// 清掉建立了卻沒有用到的 Tab 的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Discarded {
    Closed,
    /// 已經不在了。
    AlreadyGone,
    /// 沒有關:Agent 啟動了或可能啟動了、有人在用,或關掉會連同原本就有的 Workspace 一起關。
    Kept,
}

pub(crate) async fn discard(host: &Host, tab: &NewTab) -> Result<Discarded, Error> {
    host.may_write()?;
    let (launched, closed) = tab.usage.with(|used| (!used.launches.is_empty(), used.closed));
    if closed {
        return Ok(Discarded::AlreadyGone);
    }
    if launched {
        return Ok(Discarded::Kept);
    }
    let listed = workspaces::list(host).await?;
    let Some(workspace) = listed.iter().find(|workspace| workspace.id == tab.workspace) else {
        return Ok(Discarded::AlreadyGone);
    };
    if tab.tab.as_ref().is_some_and(|id| workspace.tabs.iter().all(|tab| tab.id != *id)) {
        return Ok(Discarded::AlreadyGone);
    }
    if !is_untouched(tab, workspace) {
        return Ok(Discarded::Kept);
    }
    match close(host, tab).await {
        Ok(ServerMessage::TabCloseResult(_) | ServerMessage::WorkspaceCloseResult(_)) => {
            tab.usage.with(|used| used.closed = true);
            Ok(Discarded::Closed)
        }
        Ok(_) => Err(Error::OutcomeUnknown),
        Err(Error::TabGone | Error::WorkspaceGone) => Ok(Discarded::AlreadyGone),
        Err(error) => Err(error),
    }
}

/// 還是剛建立時的樣子,而且關掉它不會連同原本就有的 Workspace 一起關。
fn is_untouched(created: &NewTab, workspace: &Workspace) -> bool {
    let tab = match &created.tab {
        None if workspace.tabs.len() == 1 => workspace.tabs.first(),
        Some(id) if workspace.tabs.len() > 1 => workspace.tabs.iter().find(|tab| tab.id == *id),
        _ => None,
    };
    tab.is_some_and(|tab| matches!(tab.panes.as_slice(), [pane] if pane.id == created.pane && pane.agent.is_none()))
}

async fn close(host: &Host, created: &NewTab) -> Result<ServerMessage, Error> {
    let workspace_id = created.workspace.0.clone();
    match created.tab.clone() {
        Some(TabId(tab_id)) => {
            let close = |request_id| ClientMessage::TabClose(TabClose { request_id, tab_id });
            host.change(Capability::NewChats, REQUEST_TIMEOUT, Error::TabGone, close).await
        }
        None => {
            let close = |request_id| ClientMessage::WorkspaceClose(WorkspaceClose { request_id, workspace_id });
            host.change(Capability::NewChats, REQUEST_TIMEOUT, Error::WorkspaceGone, close).await
        }
    }
}
