//! 主機上的 Workspace、Tab 與 Pane,包含沒有 Agent 的;替 Workspace 改名與關閉。

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use purrdr_protocol::{
    Agent, AgentSession, AgentsListResult, ClientMessage, ErrorMessage, Layout, ServerMessage, ShellActivity, WorkspaceClose, WorkspaceRename,
};
use tokio::time::{Instant, sleep_until};

use crate::capability::Capability;
use crate::chats::{self, Chat, ChatId, ChatStatus, LastMessage, POLL, Refusal, Refusals, TabId, printable};
use crate::conversation::ConversationId;
use crate::error::Error;
use crate::host::{Feed, Follow, Host, Outlet, REQUEST_TIMEOUT, Stream};
use crate::layouts::{TabLayout, tab_layout};
use crate::previews::{Previews, Talk};
use crate::tabs::checked_name;

/// 同一台主機上不會重複,可以存起來。Workspace 關掉後 herdr 可能把編號給別的 Workspace。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkspaceId(pub(crate) String);

/// 同一台主機上不會重複,可以存起來。Pane 關掉後 herdr 可能把編號給別的 Pane。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PaneId(pub(crate) String);

impl WorkspaceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for WorkspaceId {
    fn from(text: String) -> Self {
        WorkspaceId(text)
    }
}

impl PaneId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for PaneId {
    fn from(text: String) -> Self {
        PaneId(text)
    }
}

/// 名稱都是一行,已去掉控制字元。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    pub tabs: Vec<Tab>,
}

impl Workspace {
    /// `pane` 的 Agent 當成一筆聊天來開;一個 Tab 有好幾個 Agent 時,聊天列表只有第一個。沒有 Agent 或不在這個 Workspace 時是空的。
    pub fn chat(&self, pane: &PaneId) -> Option<Chat> {
        let (tab, pane) = self
            .tabs
            .iter()
            .find_map(|tab| tab.panes.iter().find(|listed| listed.id == *pane).map(|pane| (tab, pane)))?;
        let agent = pane.agent.as_ref()?;
        Some(Chat {
            id: ChatId(pane.id.0.clone()),
            tab: tab.id.clone(),
            agent: agent.name.clone(),
            name: if tab.name.is_empty() { &self.name } else { &tab.name }.clone(),
            workspace: self.name.clone(),
            status: agent.status,
            conversation: agent.conversation.clone(),
            last_message: agent.last_message.clone(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Tab {
    pub id: TabId,
    /// 沒有命名時 herdr 給順序號。
    pub name: String,
    pub panes: Vec<Pane>,
    /// 主機沒說,或是這裡看不懂的排列時是空的。
    pub layout: Option<TabLayout>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Pane {
    pub id: PaneId,
    /// 沒有 Agent 的是終端機。
    pub agent: Option<PaneAgent>,
    /// 終端機裡的程式設定的標題,一行。沒有設定、主機沒說,或是有 Agent 的 Pane 都是空的,不拿別的東西代替。
    pub title: Option<String>,
    /// 工作資料夾在主機上的完整路徑;主機不知道,或路徑含有不能直接顯示的字元時是空的。
    pub folder: Option<String>,
    pub(crate) terminal: Option<String>,
    pub(crate) runs_command: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PaneAgent {
    /// 顯示名稱;主機不知道是哪一種時是空的。
    pub name: Option<String>,
    pub status: ChatStatus,
    /// 現在的對話;主機還不知道是哪一個時是空的。
    pub conversation: Option<ConversationId>,
    /// 對話的最後一句。只有 [`WorkspaceUpdates`] 會給,而且比列表晚到;主機沒有這項功能或還讀不到時是空的。
    pub last_message: Option<LastMessage>,
}

pub(crate) async fn list(host: &Host) -> Result<Vec<Workspace>, Error> {
    host.require(Capability::Workspaces)?;
    let listed = chats::list(host).await?;
    if listed.tabs.is_none() || listed.panes.is_none() {
        return Err(Error::HostTooOld);
    }
    Ok(workspaces(listed))
}

/// 依主機回報的順序。
fn workspaces(listed: AgentsListResult) -> Vec<Workspace> {
    let agents: HashMap<&str, &Agent> = listed.agents.iter().map(|agent| (agent.pane_id.as_str(), agent)).collect();
    let mut panes: HashMap<String, Vec<Pane>> = HashMap::new();
    for pane in listed.panes.unwrap_or_default() {
        let agent = match agents.get(pane.pane_id.as_str()) {
            Some(agent) => Some(pane_agent(agent.agent.as_deref(), ChatStatus::of(agent.status), agent.session.as_ref())),
            None => pane
                .agent
                .as_deref()
                .map(|name| pane_agent(Some(name), ChatStatus::of(pane.agent_status), pane.agent_session.as_ref())),
        };
        panes.entry(pane.tab_id).or_default().push(Pane {
            id: PaneId(pane.pane_id),
            title: chats::shown(pane.terminal_title_stripped).filter(|_| agent.is_none()),
            agent,
            terminal: pane.terminal_id,
            runs_command: pane.shell_activity == Some(ShellActivity::Working),
            folder: pane.cwd.filter(|folder| !folder.is_empty() && printable(folder) == *folder),
        });
    }
    let layouts = listed.layouts.unwrap_or_default();
    let layouts: HashMap<&str, &Layout> = layouts.iter().map(|layout| (layout.tab_id.as_str(), layout)).collect();
    let mut tabs: HashMap<String, Vec<Tab>> = HashMap::new();
    for tab in listed.tabs.unwrap_or_default() {
        tabs.entry(tab.workspace_id).or_default().push(Tab {
            name: printable(&tab.label),
            panes: panes.remove(&tab.tab_id).unwrap_or_default(),
            layout: layouts.get(tab.tab_id.as_str()).and_then(|layout| tab_layout(layout)),
            id: TabId(tab.tab_id),
        });
    }
    let workspaces = listed.workspaces.into_iter();
    workspaces
        .map(|workspace| Workspace {
            name: printable(&workspace.label),
            tabs: tabs.remove(&workspace.workspace_id).unwrap_or_default(),
            id: WorkspaceId(workspace.workspace_id),
        })
        .collect()
}

fn pane_agent(name: Option<&str>, status: ChatStatus, session: Option<&AgentSession>) -> PaneAgent {
    PaneAgent {
        name: name.map(chats::agent_name).filter(|name| !name.is_empty()),
        status,
        conversation: session.map(ConversationId::of),
        last_message: None,
    }
}

/// 主機實際使用的名稱;它沒說時是空的。
pub(crate) async fn rename(host: &Host, workspace: &WorkspaceId, name: &str) -> Result<Option<String>, Error> {
    host.may_write()?;
    let (workspace_id, label) = (workspace.0.clone(), checked_name(name)?);
    let rename = |request_id| {
        ClientMessage::WorkspaceRename(WorkspaceRename {
            request_id,
            workspace_id,
            label,
        })
    };
    match host.change(Capability::ChangeWorkspaces, REQUEST_TIMEOUT, Error::WorkspaceGone, rename).await? {
        ServerMessage::WorkspaceRenameResult(renamed) => Ok(renamed.label.map(|label| printable(&label)).filter(|label| !label.is_empty())),
        _ => Err(Error::OutcomeUnknown),
    }
}

/// 沒有關掉的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CloseError {
    pub reason: Error,
    /// 要先關掉的 worktree,照主機的順序,至少一個。只有 [`Error::WorktreesOpen`] 可能有;沒有是主機沒說是哪幾個,主機較舊時也是。
    pub open_worktrees: Option<Vec<OpenWorktree>>,
}

/// 還開著的 worktree。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OpenWorktree {
    /// 它開在哪個 Workspace,和 [`Workspace::id`] 相同。
    pub workspace: WorkspaceId,
    /// 那個 Workspace 的名稱,和 [`Workspace::name`] 相同,可能是空的。
    pub name: String,
}

impl From<purrdr_protocol::Workspace> for OpenWorktree {
    fn from(open: purrdr_protocol::Workspace) -> Self {
        OpenWorktree {
            workspace: WorkspaceId(open.workspace_id),
            name: printable(&open.label),
        }
    }
}

impl CloseError {
    pub(crate) fn of(reason: Error, answer: Option<Box<ErrorMessage>>) -> Self {
        let open_worktrees = answer
            .filter(|_| reason == Error::WorktreesOpen)
            .and_then(|answer| answer.open_worktrees)
            .filter(|open| !open.is_empty())
            .map(|open| open.into_iter().map(OpenWorktree::from).collect());
        CloseError { reason, open_worktrees }
    }
}

impl From<Error> for CloseError {
    fn from(reason: Error) -> Self {
        CloseError { reason, open_worktrees: None }
    }
}

impl std::fmt::Display for CloseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.reason.fmt(formatter)
    }
}

impl std::error::Error for CloseError {}

pub(crate) async fn close(host: &Host, workspace: &WorkspaceId) -> Result<(), CloseError> {
    let workspace_id = workspace.0.clone();
    let close = |request_id| ClientMessage::WorkspaceClose(WorkspaceClose { request_id, workspace_id });
    match host
        .try_change(Capability::ChangeWorkspaces, REQUEST_TIMEOUT, Error::WorkspaceGone, close)
        .await
    {
        Ok(ServerMessage::WorkspaceCloseResult(_)) => Ok(()),
        Ok(_) => Err(Error::OutcomeUnknown.into()),
        Err((reason, answer)) => Err(CloseError::of(reason, answer)),
    }
}

/// Workspace、Tab、Pane 與版面的變化,包含終端機的標題與每個 Agent 的最後一句。放掉就停止。
pub struct WorkspaceUpdates(Feed<Vec<Workspace>>);

impl WorkspaceUpdates {
    pub(crate) fn start(host: Host) -> Self {
        WorkspaceUpdates(Feed::start(host, Watch::default()))
    }

    /// 下一次的完整列表:先是現在的,之後每次有變才再給;最後一句晚一點才補上。錯誤表示暫時讀不到、仍在重試;`None` 是連線不在了。可以取消。
    pub async fn next(&mut self) -> Option<Result<Vec<Workspace>, Error>> {
        self.0.next().await
    }
}

/// 不分 Pane 的事件;Agent 的狀態只能逐一 Pane 訂。
const EVENTS: [&str; 17] = [
    "workspace.created",
    "workspace.closed",
    "workspace.renamed",
    "workspace.moved",
    "workspace.reordered",
    "workspace.updated",
    "tab.created",
    "tab.closed",
    "tab.renamed",
    "tab.moved",
    "pane.created",
    "pane.closed",
    "pane.updated",
    "pane.moved",
    "pane.exited",
    "pane.agent_detected",
    "layout.updated",
];

/// 只有終端機的標題變了時,隔多久才重讀。有的程式一直在換標題。
const TITLES: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Watch {
    workspaces: Vec<Workspace>,
    shown: Option<Vec<Workspace>>,
    previews: Previews,
    /// 標題變了,到這時重讀。
    titles_at: Option<Instant>,
}

/// 等什麼來決定再讀一次列表。
enum Until<'a> {
    Event(&'a mut Stream),
    Time(Instant),
}

/// 收到的事件要做什麼。
enum Heard {
    Read,
    /// 沒有要馬上做的。
    Nothing,
    /// 訂閱沒了。
    Ended,
}

fn panes(workspaces: &[Workspace]) -> impl Iterator<Item = &Pane> {
    workspaces.iter().flat_map(|workspace| &workspace.tabs).flat_map(|tab| &tab.panes)
}

impl Watch {
    /// 讀一次列表;回有 Agent 的 Pane。
    async fn read(&mut self, host: &Host, outlet: &mut Outlet<Vec<Workspace>>) -> Result<BTreeSet<String>, Error> {
        self.titles_at = None;
        self.workspaces = list(host).await?;
        let with_agent = || panes(&self.workspaces).filter_map(|pane| Some((pane.id.as_str(), pane.agent.as_ref()?)));
        let talks: Vec<Talk<'_>> = with_agent()
            .map(|(pane, agent)| Talk {
                pane,
                status: agent.status,
                conversation: agent.conversation.as_ref(),
            })
            .collect();
        self.previews.notice(&talks);
        let watched = with_agent().map(|(pane, _)| pane.to_owned()).collect();
        self.show(outlet).await;
        Ok(watched)
    }

    /// 有變才給使用者。
    async fn show(&mut self, outlet: &mut Outlet<Vec<Workspace>>) {
        let tabs = self.workspaces.iter_mut().flat_map(|workspace| &mut workspace.tabs);
        for pane in tabs.flat_map(|tab| &mut tab.panes) {
            if let Some(agent) = &mut pane.agent {
                agent.last_message = self.previews.message(pane.id.as_str());
            }
        }
        if self.shown.as_ref() != Some(&self.workspaces) || outlet.is_in_trouble() {
            self.shown = Some(self.workspaces.clone());
            outlet.publish(self.workspaces.clone()).await;
        }
    }

    /// 等到該再讀一次列表,途中補上讀到的最後一句;訂閱沒了回 `None`。
    async fn wait(&mut self, host: &Host, outlet: &mut Outlet<Vec<Workspace>>, mut until: Until<'_>) -> Option<()> {
        loop {
            let titles_at = self.titles_at;
            let due = async {
                match &mut until {
                    Until::Event(events) => events.next().await,
                    Until::Time(at) => {
                        host.until(*at).await;
                        None
                    }
                }
            };
            tokio::select! {
                event = due => match &mut until {
                    Until::Event(events) => match self.heard(event?, events) {
                        Heard::Read => return Some(()),
                        Heard::Nothing => {}
                        Heard::Ended => return None,
                    },
                    Until::Time(_) => return Some(()),
                },
                () = sleep_until(titles_at.unwrap_or_else(Instant::now)), if titles_at.is_some() => return Some(()),
                () = self.previews.progress(host) => self.show(outlet).await,
            }
        }
    }

    /// 已經到的事件一起處理;提到的對話可能跑完了一輪又回到原來的狀態,所以都再核對一次。
    fn heard(&mut self, first: ServerMessage, events: &mut Stream) -> Heard {
        let mut heard = Heard::Nothing;
        for event in std::iter::once(first).chain(std::iter::from_fn(|| events.ready())) {
            match event {
                ServerMessage::EventsEnded(_) => return Heard::Ended,
                ServerMessage::SubscribedEvent(event) if matches!(event.event.as_str(), "pane_updated" | "pane.updated") => {
                    let mentioned = event.pane_id.as_deref();
                    let has_agent = panes(&self.workspaces).any(|pane| pane.agent.is_some() && Some(pane.id.as_str()) == mentioned);
                    if !has_agent {
                        self.titles_at.get_or_insert_with(|| Instant::now() + TITLES);
                    }
                }
                ServerMessage::SubscribedEvent(event) => {
                    self.previews.check(event.pane_id.as_deref());
                    heard = Heard::Read;
                }
                _ => heard = Heard::Read,
            }
        }
        heard
    }
}

impl Follow for Watch {
    type Update = Vec<Workspace>;

    async fn follow(&mut self, host: &Host, outlet: &mut Outlet<Vec<Workspace>>) -> Result<(), Error> {
        self.previews.start_over();
        let mut watched = self.read(host, outlet).await?;
        let mut refusals = Refusals::default();
        loop {
            match chats::subscribe(host, &EVENTS, &watched).await {
                Ok(mut events) => {
                    refusals = Refusals::default();
                    self.previews.check_all();
                    let mut panes = self.read(host, outlet).await?;
                    while panes == watched {
                        if self.wait(host, outlet, Until::Event(&mut events)).await.is_none() {
                            return Ok(());
                        }
                        panes = self.read(host, outlet).await?;
                    }
                    watched = panes;
                    continue;
                }
                Err(Refusal::PaneGone) => {
                    if let Some(due) = refusals.again() {
                        self.wait(host, outlet, Until::Time(due)).await;
                    }
                }
                Err(Refusal::NoEvents) => {
                    self.wait(host, outlet, Until::Time(Instant::now() + POLL)).await;
                    self.previews.check_all();
                }
                Err(Refusal::Failed(error)) => return Err(error),
            }
            watched = self.read(host, outlet).await?;
        }
    }
}
