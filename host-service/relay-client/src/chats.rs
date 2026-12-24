//! 主機上的聊天列表。一筆聊天是一個有 Agent 的 Tab,狀態取它的第一個 Agent(與 app 相同)。

use std::collections::{BTreeSet, HashSet};

use purrdr_protocol::{AgentStatus, AgentsList, AgentsListResult, ClientMessage, EventSubscription, EventsSubscribe, EventsUnsubscribe, ServerMessage};

use crate::conversation::ConversationId;
use crate::error::Error;
use crate::host::{Feed, Follow, Host, Outlet, Stream};

/// 主機上的一筆聊天;同一台主機上不會重複。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChatId(pub(crate) String);

/// 一筆聊天。文字都是一行,已去掉控制字元,可以直接印到終端機。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    pub id: ChatId,
    /// Tab 名稱;沒有名稱時是 Workspace 名稱。
    pub name: String,
    pub workspace: String,
    pub status: ChatStatus,
    /// 現在的對話;主機還不知道是哪一個時是空的。Agent 開始新的對話時會換掉。
    pub conversation: Option<ConversationId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatStatus {
    /// Agent 停下來等使用者回答或核准。
    NeedsYou,
    Working,
    Done,
    Idle,
    /// 主機讀不出狀態,或是較新版本才有的狀態。
    Unknown,
}

/// 依主機回報的順序。
pub(crate) fn chats(result: AgentsListResult) -> Vec<Chat> {
    let tabs = result.tabs.unwrap_or_default();
    let mut listed = HashSet::new();
    result
        .agents
        .iter()
        .filter(|agent| listed.insert(agent.tab_id.as_str()))
        .map(|agent| {
            let tab = tabs.iter().find(|tab| tab.tab_id == agent.tab_id);
            let workspace = result.workspaces.iter().find(|workspace| workspace.workspace_id == agent.workspace_id);
            let workspace = workspace.map(|workspace| printable(&workspace.label)).unwrap_or_default();
            let name = tab.map(|tab| printable(&tab.label)).filter(|name| !name.is_empty());
            Chat {
                id: ChatId(agent.pane_id.clone()),
                name: name.unwrap_or_else(|| workspace.clone()),
                workspace,
                status: match agent.status {
                    AgentStatus::Blocked => ChatStatus::NeedsYou,
                    AgentStatus::Working => ChatStatus::Working,
                    AgentStatus::Done => ChatStatus::Done,
                    AgentStatus::Idle => ChatStatus::Idle,
                    AgentStatus::Unknown | AgentStatus::Unrecognized => ChatStatus::Unknown,
                },
                conversation: agent.session.as_ref().map(|session| ConversationId {
                    kind: session.kind.clone(),
                    value: session.value.clone(),
                }),
            }
        })
        .collect()
}

/// 去掉控制字元、換行與會改變文字顯示方向的字元。
fn printable(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|character| {
            !character.is_control() && !matches!(character, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    kept.trim().to_owned()
}

/// 聊天列表的變化。放掉就停止。
pub struct ChatUpdates(Feed<Vec<Chat>>);

impl ChatUpdates {
    pub(crate) fn start(host: Host) -> Self {
        ChatUpdates(Feed::start(host, Watch::default()))
    }

    /// 下一次的完整列表:先是現在的,之後每次有變才再給。錯誤表示暫時讀不到、仍在重試;`None` 是連線不在了。可以取消。
    pub async fn next(&mut self) -> Option<Result<Vec<Chat>, Error>> {
        self.0.next().await
    }
}

/// 不分 Pane 的事件;Agent 的狀態只能逐一 Pane 訂。
const EVENTS: [&str; 7] = [
    "workspace.created",
    "workspace.closed",
    "workspace.renamed",
    "workspace.updated",
    "pane.agent_detected",
    "pane.exited",
    "tab.renamed",
];

#[derive(Default)]
struct Watch {
    shown: Option<Vec<Chat>>,
}

impl Watch {
    /// 讀一次列表,有變才給使用者;回有 Agent 的 Pane。
    async fn read(&mut self, host: &Host, outlet: &mut Outlet<Vec<Chat>>) -> Result<BTreeSet<String>, Error> {
        let listed = list(host).await?;
        let panes = listed.agents.iter().map(|agent| agent.pane_id.clone()).collect();
        let chats = chats(listed);
        if self.shown.as_ref() != Some(&chats) || outlet.is_in_trouble() {
            self.shown = Some(chats.clone());
            outlet.publish(chats).await;
        }
        Ok(panes)
    }
}

impl Follow for Watch {
    type Update = Vec<Chat>;

    async fn follow(&mut self, host: &Host, outlet: &mut Outlet<Vec<Chat>>) -> Result<(), Error> {
        let mut watched = self.read(host, outlet).await?;
        loop {
            let mut events = subscribe(host, &watched).await?;
            // 訂閱成立之前的變化要再讀一次才看得到。
            let mut panes = self.read(host, outlet).await?;
            while panes == watched {
                match events.next().await {
                    None | Some(ServerMessage::EventsEnded(_)) => return Ok(()),
                    Some(_) => {}
                }
                while let Some(event) = events.ready() {
                    if matches!(event, ServerMessage::EventsEnded(_)) {
                        return Ok(());
                    }
                }
                panes = self.read(host, outlet).await?;
            }
            watched = panes;
        }
    }
}

pub(crate) async fn list(host: &Host) -> Result<AgentsListResult, Error> {
    match host.request(|request_id| ClientMessage::AgentsList(AgentsList { request_id })).await? {
        ServerMessage::AgentsListResult(result) => Ok(result),
        ServerMessage::ErrorMessage(error) => Err(Error::of_host(&error)),
        _ => Err(Error::ConnectionFailed),
    }
}

async fn subscribe(host: &Host, panes: &BTreeSet<String>) -> Result<Stream, Error> {
    let everywhere = EVENTS.iter().map(|event| EventSubscription {
        event: (*event).to_owned(),
        pane_id: None,
    });
    let statuses = panes.iter().map(|pane| EventSubscription {
        event: "pane.agent_status_changed".to_owned(),
        pane_id: Some(pane.clone()),
    });
    let subscriptions = everywhere.chain(statuses).collect();
    let (reply, events) = host
        .open(
            |request_id, stream_id| {
                ClientMessage::EventsSubscribe(EventsSubscribe {
                    request_id,
                    stream_id,
                    subscriptions,
                })
            },
            |request_id, stream_id| ClientMessage::EventsUnsubscribe(EventsUnsubscribe { request_id, stream_id }),
        )
        .await?;
    match reply {
        ServerMessage::EventsSubscribeResult(_) => Ok(events),
        ServerMessage::ErrorMessage(error) => Err(Error::of_host(&error)),
        _ => Err(Error::ConnectionFailed),
    }
}
