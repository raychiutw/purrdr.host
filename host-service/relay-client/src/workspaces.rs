//! 主機上的 Workspace、Tab 與 Pane,包含沒有 Agent 的。

use std::collections::HashMap;

use purrdr_protocol::{Agent, AgentsListResult, ShellActivity};

use crate::capability::Capability;
use crate::chats::{self, ChatStatus, TabId, printable};
use crate::error::Error;
use crate::host::Host;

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

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Tab {
    pub id: TabId,
    /// 沒有命名時 herdr 給順序號。
    pub name: String,
    pub panes: Vec<Pane>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Pane {
    pub id: PaneId,
    /// 沒有 Agent 的是終端機。
    pub agent: Option<PaneAgent>,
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
            Some(agent) => Some(pane_agent(agent.agent.as_deref(), ChatStatus::of(agent.status))),
            None => pane.agent.as_deref().map(|name| pane_agent(Some(name), ChatStatus::of(pane.agent_status))),
        };
        panes.entry(pane.tab_id).or_default().push(Pane {
            id: PaneId(pane.pane_id),
            agent,
            terminal: pane.terminal_id,
            runs_command: pane.shell_activity == Some(ShellActivity::Working),
            folder: pane.cwd.filter(|folder| !folder.is_empty() && printable(folder) == *folder),
        });
    }
    let mut tabs: HashMap<String, Vec<Tab>> = HashMap::new();
    for tab in listed.tabs.unwrap_or_default() {
        tabs.entry(tab.workspace_id).or_default().push(Tab {
            name: printable(&tab.label),
            panes: panes.remove(&tab.tab_id).unwrap_or_default(),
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

fn pane_agent(name: Option<&str>, status: ChatStatus) -> PaneAgent {
    PaneAgent {
        name: name.map(chats::agent_name).filter(|name| !name.is_empty()),
        status,
    }
}
