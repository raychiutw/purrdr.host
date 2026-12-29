//! 主機上的聊天列表。一筆聊天是一個有 Agent 的 Tab,狀態取它的第一個 Agent(與 app 相同)。

use std::collections::{BTreeSet, HashSet};

use purrdr_protocol::{AgentStatus, AgentsList, AgentsListResult, ClientMessage, EventSubscription, EventsSubscribe, EventsUnsubscribe, ServerMessage};

use crate::agent_names;
use crate::conversation::ConversationId;
use crate::error::Error;
use crate::host::{Feed, Follow, Host, Outlet, Stream};
use crate::previews::Previews;
use crate::workspaces::PaneId;

/// 對一筆聊天做事時用的識別:它的 Agent 現在在哪個 Pane;[`OtherChat`](crate::OtherChat) 的不是 Pane。同一台主機上不會重複。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChatId(pub(crate) String);

impl ChatId {
    /// 聊天的 Agent 所在的 Pane。
    pub fn pane(&self) -> PaneId {
        PaneId(self.0.clone())
    }
}

/// 聊天所在的 Tab;同一台主機上不會重複。Agent 結束後重開、開始新的對話或換了 Pane 都不變,所以可以存起來、下次啟動再對。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TabId(pub(crate) String);

impl TabId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for TabId {
    fn from(text: String) -> Self {
        TabId(text)
    }
}

/// 一筆聊天。文字都是一行,已去掉控制字元,可以直接印到終端機。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    pub id: ChatId,
    /// 要記住這筆聊天(例如釘選、選取)時用它。
    pub tab: TabId,
    /// Agent 的顯示名稱;主機不知道是哪一種時是空的。
    pub agent: Option<String>,
    /// Tab 名稱;沒有名稱時是 Workspace 名稱。
    pub name: String,
    pub workspace: String,
    pub status: ChatStatus,
    /// 現在的對話;主機還不知道是哪一個時是空的。Agent 開始新的對話時會換掉。
    pub conversation: Option<ConversationId>,
    /// 對話的最後一句。只有 [`ChatUpdates`] 會給,而且比列表晚到;主機沒有這項功能或還讀不到時是空的。
    pub last_message: Option<LastMessage>,
}

impl Chat {
    /// 主機據此確認 Pane 裡還是同一段對話;不知道是哪一段時是空的。
    pub(crate) fn session(&self) -> Option<String> {
        self.conversation.as_ref().and_then(|conversation| conversation.session().map(str::to_owned))
    }
}

/// 對話的最後一句,是對話內容:不要寫進檔案或記錄。
#[derive(Clone, PartialEq, Eq)]
pub struct LastMessage {
    /// 一行,主機已去掉標記並截短。
    pub text: String,
    /// UTC 的 RFC 3339;對話紀錄沒有記時是空的。
    pub sent_at: Option<String>,
    pub from_user: bool,
    /// 主機判斷這句像是含有密碼、金鑰等機密,和主機推播是同一個判斷:是的話不要放進通知。主機看的是還沒清掉格式控制字元的內容。
    /// 主機太舊、沒有判斷時是空的,不代表沒有機密。
    pub may_contain_secret: Option<bool>,
}

impl std::fmt::Debug for LastMessage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("LastMessage").finish_non_exhaustive()
    }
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

impl ChatStatus {
    pub(crate) fn of(status: AgentStatus) -> Self {
        match status {
            AgentStatus::Blocked => ChatStatus::NeedsYou,
            AgentStatus::Working => ChatStatus::Working,
            AgentStatus::Done => ChatStatus::Done,
            AgentStatus::Idle => ChatStatus::Idle,
            AgentStatus::Unknown | AgentStatus::Unrecognized => ChatStatus::Unknown,
        }
    }
}

/// 依主機回報的順序。
pub(crate) fn chats(result: AgentsListResult) -> Vec<Chat> {
    let tabs = result.tabs.unwrap_or_default();
    let mut listed = HashSet::new();
    result
        .agents
        .iter()
        .filter(|agent| agent.source.is_none() && listed.insert(agent.tab_id.as_str()))
        .map(|agent| {
            let tab = tabs.iter().find(|tab| tab.tab_id == agent.tab_id);
            let workspace = result.workspaces.iter().find(|workspace| workspace.workspace_id == agent.workspace_id);
            let workspace = workspace.map(|workspace| printable(&workspace.label)).unwrap_or_default();
            let name = tab.map(|tab| printable(&tab.label)).filter(|name| !name.is_empty());
            Chat {
                id: ChatId(agent.pane_id.clone()),
                tab: TabId(agent.tab_id.clone()),
                agent: agent.agent.as_deref().map(agent_name).filter(|name| !name.is_empty()),
                name: name.unwrap_or_else(|| workspace.clone()),
                workspace,
                status: ChatStatus::of(agent.status),
                conversation: agent.session.as_ref().map(ConversationId::of),
                last_message: None,
            }
        })
        .collect()
}

pub(crate) fn agent_name(agent: &str) -> String {
    agent_names::display_name(agent).map_or_else(|| printable(agent), str::to_owned)
}

/// 去掉控制字元、換行與會改變文字顯示方向的字元。
pub(crate) fn printable(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|character| {
            !character.is_control() && !matches!(character, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    kept.trim().to_owned()
}

/// 可以顯示的一行;沒有內容就是沒有。
pub(crate) fn shown(text: Option<String>) -> Option<String> {
    text.map(|text| printable(&text)).filter(|text| !text.is_empty())
}

/// 聊天列表的變化。放掉就停止。
pub struct ChatUpdates(Feed<Vec<Chat>>);

impl ChatUpdates {
    pub(crate) fn start(host: Host) -> Self {
        ChatUpdates(Feed::start(host, Watch::default()))
    }

    /// 下一次的完整列表:先是現在的,之後每次有變才再給;最後一句晚一點才補上。錯誤表示暫時讀不到、仍在重試;`None` 是連線不在了。可以取消。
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
    chats: Vec<Chat>,
    shown: Option<Vec<Chat>>,
    previews: Previews,
}

impl Watch {
    /// 讀一次列表;回有 Agent 的 Pane。
    async fn read(&mut self, host: &Host, outlet: &mut Outlet<Vec<Chat>>) -> Result<BTreeSet<String>, Error> {
        let listed = list(host).await?;
        let in_herdr = listed.agents.iter().filter(|agent| agent.source.is_none());
        let panes = in_herdr.map(|agent| agent.pane_id.clone()).collect();
        self.chats = chats(listed);
        self.previews.notice(&self.chats);
        self.show(outlet).await;
        Ok(panes)
    }

    /// 有變才給使用者。
    async fn show(&mut self, outlet: &mut Outlet<Vec<Chat>>) {
        self.previews.fill(&mut self.chats);
        if self.shown.as_ref() != Some(&self.chats) || outlet.is_in_trouble() {
            self.shown = Some(self.chats.clone());
            outlet.publish(self.chats.clone()).await;
        }
    }

    /// 等到下一個事件,途中補上讀到的最後一句;訂閱沒了回 `None`。
    async fn event(&mut self, host: &Host, events: &mut Stream, outlet: &mut Outlet<Vec<Chat>>) -> Option<()> {
        loop {
            tokio::select! {
                event = events.next() => return event.filter(|event| !matches!(event, ServerMessage::EventsEnded(_))).map(|_| ()),
                () = self.previews.changed(host) => {}
            }
            self.show(outlet).await;
        }
    }
}

impl Follow for Watch {
    type Update = Vec<Chat>;

    async fn follow(&mut self, host: &Host, outlet: &mut Outlet<Vec<Chat>>) -> Result<(), Error> {
        self.previews.start_over();
        let mut watched = self.read(host, outlet).await?;
        loop {
            let mut events = subscribe(host, &EVENTS, &watched).await?;
            // 訂閱成立之前的變化要再讀一次才看得到。
            let mut panes = self.read(host, outlet).await?;
            while panes == watched {
                if self.event(host, &mut events, outlet).await.is_none() {
                    return Ok(());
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

pub(crate) async fn ask(host: &Host) -> Result<ServerMessage, Error> {
    host.request(|request_id| ClientMessage::AgentsList(AgentsList { request_id })).await
}

/// 要求了其他來源的連線,`agents` 也有它們的(帶 `source`)。讀不到 herdr 時主機可能回沒有 herdr 內容的列表並附 `herdr_state`,那不是沒有聊天,是讀不到。
pub(crate) async fn list(host: &Host) -> Result<AgentsListResult, Error> {
    match ask(host).await? {
        ServerMessage::AgentsListResult(result) if result.herdr_state.is_some() => Err(Error::of_herdr(result.herdr_state)),
        ServerMessage::AgentsListResult(result) => Ok(result),
        ServerMessage::ErrorMessage(error) => Err(Error::of_host(&error)),
        _ => Err(Error::ConnectionFailed),
    }
}

pub(crate) async fn subscribe(host: &Host, events: &[&str], panes: &BTreeSet<String>) -> Result<Stream, Error> {
    let everywhere = events.iter().map(|event| EventSubscription {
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
