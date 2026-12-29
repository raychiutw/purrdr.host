//! 主機上舊的 session,給接續用。

use purrdr_protocol::{ClientMessage, ResumableAgentKind, ServerMessage, SessionsList, SessionsListResult};

use crate::capability::Capability;
use crate::chats::{self, printable};
use crate::error::Error;
use crate::host::Host;
use crate::new_chat::AgentKind;
use crate::workspaces::Workspace;

/// 主機一次最多列幾筆;剛好這麼多時分不出後面還有沒有。
const LISTED: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionId(pub(crate) String);

impl SessionId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for SessionId {
    fn from(text: String) -> Self {
        SessionId(text)
    }
}

/// 舊的 session,最近改過的在前面。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PastSessions {
    pub sessions: Vec<PastSession>,
    /// 清單到了主機的上限,可能還有更舊的沒列出來。
    pub may_have_more: bool,
    /// 主機沒有排除正在執行的 session,清單裡可能有;以 [`PastSession::is_open_in`] 比對。
    /// 比對不到不代表沒在執行:Orca 等其他來源的 Agent 不在 Workspace 列表裡。
    pub may_include_running: bool,
}

/// 可以用 [`AgentLaunch::resume`](crate::AgentLaunch::resume) 接續的 session。
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PastSession {
    pub id: SessionId,
    pub agent: AgentKind,
    /// Agent 的顯示名稱。
    pub agent_name: String,
    /// 工作資料夾在主機上的完整路徑;路徑含有不能直接顯示的字元時是空的。
    pub folder: Option<String>,
    /// 最後修改時間,UTC 的 RFC 3339。
    pub modified_at: String,
    /// 使用者的第一則訊息,一行,主機已截短;是對話內容,不要寫進檔案或記錄。
    pub summary: Option<String>,
}

impl std::fmt::Debug for PastSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("PastSession").field("id", &self.id).finish_non_exhaustive()
    }
}

impl PastSession {
    /// [`Connection::workspaces`](crate::Connection::workspaces) 的列表裡有 Agent 正在執行這個 session。
    pub fn is_open_in(&self, workspaces: &[Workspace]) -> bool {
        let tabs = workspaces.iter().flat_map(|workspace| &workspace.tabs);
        let mut agents = tabs.flat_map(|tab| &tab.panes).filter_map(|pane| pane.agent.as_ref());
        agents.any(|agent| {
            agent
                .conversation
                .as_ref()
                .is_some_and(|conversation| conversation.session() == Some(&self.id.0))
        })
    }
}

pub(crate) async fn recent(host: &Host) -> Result<PastSessions, Error> {
    let listed = ask(host, Capability::AllSessions, None, None).await?;
    Ok(PastSessions {
        may_have_more: listed.sessions.len() >= LISTED,
        may_include_running: listed.running_unknown.unwrap_or_default(),
        sessions: past_sessions(listed, None, None),
    })
}

pub(crate) async fn in_folder(host: &Host, folder: &str) -> Result<PastSessions, Error> {
    let mut found = PastSessions {
        sessions: Vec::new(),
        may_have_more: false,
        may_include_running: true,
    };
    for kind in [ResumableAgentKind::Claude, ResumableAgentKind::Codex] {
        let listed = ask(host, Capability::FolderSessions, Some(folder), Some(kind)).await?;
        found.may_have_more |= listed.sessions.len() >= LISTED;
        found.sessions.extend(past_sessions(listed, Some(folder), Some(kind)));
    }
    found.sessions.sort_by(|left, right| right.modified_at.cmp(&left.modified_at));
    Ok(found)
}

async fn ask(host: &Host, capability: Capability, folder: Option<&str>, agent_kind: Option<ResumableAgentKind>) -> Result<SessionsListResult, Error> {
    let list = |request_id| {
        ClientMessage::SessionsList(SessionsList {
            request_id,
            cwd: folder.map(str::to_owned),
            agent_kind,
        })
    };
    let rejected = if folder.is_some() { Error::InvalidFolder } else { Error::HostTooOld };
    match host.read(capability, rejected, list).await? {
        ServerMessage::SessionsListResult(listed) => Ok(listed),
        _ => Err(Error::ConnectionFailed),
    }
}

/// 較舊的主機不說種類與資料夾,用問的時候給的。
fn past_sessions(listed: SessionsListResult, folder: Option<&str>, asked: Option<ResumableAgentKind>) -> Vec<PastSession> {
    let sessions = listed.sessions.into_iter();
    sessions
        .filter_map(|session| {
            let kind = match session.agent_kind.or(asked)? {
                ResumableAgentKind::Claude => "claude",
                ResumableAgentKind::Codex => "codex",
                ResumableAgentKind::Unrecognized => return None,
            };
            let folder = session.cwd.or_else(|| folder.map(str::to_owned));
            Some(PastSession {
                id: SessionId(session.id),
                agent: AgentKind::from(kind.to_owned()),
                agent_name: chats::agent_name(kind),
                folder: folder.filter(|folder| printable(folder) == *folder),
                modified_at: session.modified,
                summary: session.summary.map(|summary| printable(&summary)).filter(|summary| !summary.is_empty()),
            })
        })
        .collect()
}
