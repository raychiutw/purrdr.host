//! herdr 以外的工具裡的聊天(ADR-0042)。能做什麼只看主機給的能力,不看是哪一個工具。

use std::collections::BTreeSet;

use purrdr_protocol::{Agent, AgentActivity, AgentBackgroundWork, AgentCapability, AgentSourceState, AgentsListResult, ErrorCode, ServerMessage};

use crate::capability::Capability;
use crate::chats::{self, ChatId, ChatStatus, LastMessage, printable, shown};
use crate::conversation::ConversationId;
use crate::error::Error;
use crate::host::{Feed, Follow, Host, Outlet};
use crate::new_chat::AgentKind;
use crate::previews::{Previews, Talk};
use crate::refresh::{Refresher, Refreshes, refreshing};

/// herdr 以外的來源與它們的聊天,都依主機回報的順序。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct OtherChats {
    /// 主機上設定過的來源;沒有設定的不在裡面。主機服務剛啟動、來源還沒回報時也不在裡面,回報後才連同聊天出現。
    pub sources: Vec<ChatSource>,
    pub chats: Vec<OtherChat>,
}

/// 聊天來自哪一個工具。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChatSource {
    pub id: SourceId,
    /// 顯示名稱。
    pub name: String,
    pub state: SourceState,
}

/// 來源的識別;只用來對應與記住,不用來判斷能做什麼。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceId(String);

impl SourceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for SourceId {
    fn from(text: String) -> Self {
        SourceId(text)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceState {
    Available,
    /// 工具沒有啟動。
    NotRunning,
    /// 配對失效了,要在主機上重新連接。
    ReconnectRequired,
    /// 工具的版本不支援。
    UnsupportedVersion,
    /// 較新版本才有的狀態。
    Unknown,
}

/// herdr 以外的一段聊天。文字都是一行,已去掉控制字元。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OtherChat {
    /// 同一台主機上不會重複,可以存起來。它不在 herdr 裡,不能當成 Pane 用。
    pub id: ChatId,
    pub source: SourceId,
    /// 來源的顯示名稱。
    pub source_name: String,
    /// Agent 的顯示名稱;主機不知道是哪一種時是空的。
    pub agent: Option<String>,
    /// Agent 的種類;主機不知道時是空的。兩份方案用量是不是同一個方案,要連同它一起比。
    pub kind: Option<AgentKind>,
    /// 沒有標題時是空的。
    pub name: Option<String>,
    /// 來源不能用時是 [`ChatStatus::Unknown`]。
    pub status: ChatStatus,
    /// 現在做得到的;來源不能用時是空的。沒有列的不要顯示入口。這個版本不認得的不在裡面。
    pub abilities: Vec<Ability>,
    /// 所屬群組的名稱。
    pub group: Option<String>,
    /// 所屬群組現在有幾個 Bot;不是群組、主機不知道或太舊時是空的,不要當成 0。
    pub group_members: Option<u64>,
    /// 還在跑的背景工作;主機不知道或太舊時是空的,和 [`BackgroundWork::total`] 是 0 的「確定沒有」不同。
    pub background: Option<BackgroundWork>,
    /// 這一輪正在用的工具;不知道時是空的。
    pub activity: Option<Activity>,
    /// 工作資料夾的完整路徑;主機不知道,或路徑含有不能直接顯示的字元時是空的。
    pub folder: Option<String>,
    /// 用來開啟對話;沒有 [`Ability::Read`] 時是空的。只在這條連線有效,重新連線後以新的列表為準,不要存起來。
    /// 同一條連線上也可能變:換了一段對話,或來源中斷後恢復。值變了就用新的重新開啟。
    pub conversation: Option<ConversationId>,
    /// 對話的最後一句,和 herdr 的 [`Chat::last_message`](crate::Chat::last_message) 相同。只有 [`OtherChatUpdates`] 會給,而且比列表晚到。
    /// 來源不能用、對話不能讀、主機太舊或這次讀不到時是空的,不留舊的。
    pub last_message: Option<LastMessage>,
    pub(crate) session: Option<String>,
    is_source_available: bool,
}

impl OtherChat {
    pub fn can(&self, ability: Ability) -> bool {
        self.abilities.contains(&ability)
    }

    pub(crate) fn require(&self, ability: Ability) -> Result<(), Error> {
        if self.can(ability) {
            return Ok(());
        }
        self.require_source()?;
        Err(Error::ActionUnsupported)
    }

    pub(crate) fn require_source(&self) -> Result<(), Error> {
        if self.is_source_available { Ok(()) } else { Err(Error::SourceUnavailable) }
    }
}

/// 背景工作的數量,分種類。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BackgroundWork {
    /// 子 Agent;主 Agent 正在等的也算。
    pub agents: u64,
    /// 在背景跑的指令。
    pub commands: u64,
    /// 其他的,例如 workflow 與監看。
    pub others: u64,
}

impl BackgroundWork {
    /// 數字不合理時當成不知道。
    pub(crate) fn of(work: &AgentBackgroundWork) -> Option<Self> {
        let count = |count: i64| u64::try_from(count).ok();
        Some(BackgroundWork {
            agents: count(work.agents)?,
            commands: count(work.shells)?,
            others: count(work.others)?,
        })
    }

    pub fn total(&self) -> u64 {
        self.agents.saturating_add(self.commands).saturating_add(self.others)
    }
}

/// Agent 正在用的工具;兩個工具之間是剛用完的那一個。文字都是一行,已去掉控制字元。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Activity {
    /// 工具名稱的原文。
    pub tool: String,
    /// 工具內容的摘要,例如指令,主機已遮蔽機密;來源沒說時是空的。
    pub detail: Option<String>,
}

impl Activity {
    fn of(activity: AgentActivity) -> Option<Self> {
        Some(Activity {
            tool: shown(Some(activity.tool))?,
            detail: shown(activity.detail),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Ability {
    /// 讀對話。
    Read,
    /// 送訊息,只有這段對話的 Agent 收到。
    Send,
    /// 回答提問與核准。
    Answer,
    /// 停止;背景工作可能會一起停,見 [`Connection::stop_other`](crate::Connection::stop_other)。
    Stop,
    /// 看終端機的即時畫面,可以寫入的裝置也能操作。終端機結束後就沒有這一項,不必打開才知道。
    Terminal,
    /// 在所屬的群組發言;整個群組都看得到。
    PostToGroup,
}

impl Ability {
    fn of(capability: AgentCapability) -> Option<Self> {
        Some(match capability {
            AgentCapability::Read => Ability::Read,
            AgentCapability::Send => Ability::Send,
            AgentCapability::Answer => Ability::Answer,
            AgentCapability::Stop => Ability::Stop,
            AgentCapability::Terminal => Ability::Terminal,
            AgentCapability::PostToGroup => Ability::PostToGroup,
            // 中繼 client 還不能附加檔案。
            AgentCapability::Attach | AgentCapability::Unrecognized => return None,
        })
    }
}

impl SourceState {
    fn of(state: AgentSourceState) -> Self {
        match state {
            AgentSourceState::Available => SourceState::Available,
            AgentSourceState::NotRunning => SourceState::NotRunning,
            AgentSourceState::ReconnectRequired => SourceState::ReconnectRequired,
            AgentSourceState::UnsupportedVersion => SourceState::UnsupportedVersion,
            AgentSourceState::Unrecognized => SourceState::Unknown,
        }
    }
}

/// 主機讀不到 herdr 又沒有設定其他來源時,整個列表以錯誤回應;那在這裡是沒有其他來源。
pub(crate) async fn list(host: &Host) -> Result<OtherChats, Error> {
    host.require(Capability::OtherSources)?;
    match chats::ask(host).await? {
        ServerMessage::AgentsListResult(listed) => Ok(other_chats(listed)),
        ServerMessage::ErrorMessage(error)
            if matches!(
                error.code,
                ErrorCode::HerdrUnavailable | ErrorCode::HerdrError | ErrorCode::HerdrCapabilityMissing
            ) =>
        {
            Ok(OtherChats::default())
        }
        ServerMessage::ErrorMessage(error) => Err(Error::of_host(&error)),
        _ => Err(Error::ConnectionFailed),
    }
}

fn other_chats(listed: AgentsListResult) -> OtherChats {
    let sources = listed.agent_sources.unwrap_or_default().into_iter().map(|source| ChatSource {
        id: SourceId(source.id),
        name: printable(&source.name),
        state: SourceState::of(source.state),
    });
    let sources: Vec<_> = sources.collect();
    let chats = listed.agents.into_iter().filter_map(|agent| other_chat(agent, &sources)).collect();
    OtherChats { chats, sources }
}

/// herdr 的 Agent 是空的。
fn other_chat(agent: Agent, sources: &[ChatSource]) -> Option<OtherChat> {
    let source = agent.source?;
    let state = sources.iter().find(|known| known.id.0 == source).map(|known| known.state);
    Some(OtherChat {
        id: ChatId(agent.pane_id),
        source_name: shown(agent.source_name).unwrap_or_else(|| printable(&source)),
        source: SourceId(source),
        agent: agent.agent.as_deref().map(chats::agent_name).filter(|name| !name.is_empty()),
        kind: agent.agent.filter(|kind| !kind.is_empty()).map(AgentKind::from),
        name: shown(agent.session_title).or_else(|| shown(agent.title)),
        status: ChatStatus::of(agent.status),
        abilities: agent.capabilities.unwrap_or_default().into_iter().filter_map(Ability::of).collect(),
        group: shown(agent.group_name),
        group_members: agent.group_member_count.and_then(|count| u64::try_from(count).ok()),
        background: agent.background_work.and_then(|work| BackgroundWork::of(&work)),
        activity: agent.activity.and_then(Activity::of),
        folder: agent.cwd.filter(|folder| !folder.is_empty() && printable(folder) == *folder),
        conversation: agent.conversation.map(ConversationId::of_reference),
        last_message: None,
        session: agent.session.map(|session| session.value),
        is_source_available: state.is_none_or(|state| state == SourceState::Available),
    })
}

/// 其他來源與它們的聊天的變化。放掉就停止。
pub struct OtherChatUpdates {
    updates: Feed<OtherChats>,
    refresher: Refresher,
}

impl OtherChatUpdates {
    pub(crate) fn start(host: Host) -> Self {
        let (refresher, refreshes) = refreshing();
        OtherChatUpdates {
            updates: Feed::start(host, Watch::new(refreshes)),
            refresher,
        }
    }

    /// 下一次的完整列表:先是現在的,之後每次有變才再給;最後一句晚一點才補上。錯誤表示暫時讀不到、仍在重試;`None` 是連線不在了。可以取消。
    pub async fn next(&mut self) -> Option<Result<OtherChats, Error>> {
        self.updates.next().await
    }

    /// 要求立刻重讀列表與每一個最後一句。
    pub fn refresher(&self) -> Refresher {
        self.refresher.clone()
    }
}

struct Watch {
    /// 最近一次的列表,不含最後一句。
    listed: Option<OtherChats>,
    shown: Option<OtherChats>,
    previews: Previews,
    refreshes: Refreshes,
}

impl Watch {
    fn new(refreshes: Refreshes) -> Self {
        Watch {
            listed: None,
            shown: None,
            previews: Previews::default(),
            refreshes,
        }
    }

    /// 讀一次列表,核對變了的聊天。
    async fn read(&mut self, host: &Host, outlet: &mut Outlet<OtherChats>) -> Result<(), Error> {
        let listed = list(host).await?;
        let talks: Vec<Talk<'_>> = listed
            .chats
            .iter()
            .map(|chat| Talk {
                pane: &chat.id.0,
                status: chat.status,
                conversation: chat.conversation.as_ref(),
            })
            .collect();
        self.previews.notice(&talks);
        if let Some(before) = &self.listed {
            for chat in listed.chats.iter().filter(|chat| !before.chats.contains(chat)) {
                self.previews.check(Some(&chat.id.0));
            }
        }
        self.listed = Some(listed);
        self.show(outlet).await;
        Ok(())
    }

    /// 有變才給使用者。
    async fn show(&mut self, outlet: &mut Outlet<OtherChats>) {
        let Some(mut listed) = self.listed.clone() else { return };
        for chat in &mut listed.chats {
            chat.last_message = self.previews.message(&chat.id.0);
        }
        if self.shown.as_ref() != Some(&listed) || outlet.is_in_trouble() {
            self.shown = Some(listed.clone());
            outlet.publish(listed).await;
        }
    }

    async fn keep_watching(&mut self, host: &Host, outlet: &mut Outlet<OtherChats>) -> Result<(), Error> {
        host.require(Capability::OtherSources)?;
        self.previews.start_over();
        let mut events = chats::subscribe(host, &["agent_sources.changed"], &BTreeSet::new()).await?;
        self.read(host, outlet).await?;
        loop {
            if self.refreshes.is_waiting()
                && let Some(read) = self.previews.settled(host)
            {
                self.refreshes.finish(read);
            }
            tokio::select! {
                first = events.next() => {
                    let Some(first) = first else { return Ok(()) };
                    let mut changes = std::iter::once(first).chain(std::iter::from_fn(|| events.ready()));
                    if changes.any(|change| matches!(change, ServerMessage::EventsEnded(_))) {
                        return Ok(());
                    }
                    self.read(host, outlet).await?;
                    self.previews.check_all_later();
                }
                () = self.refreshes.requested() => {
                    self.previews.check_all();
                    self.read(host, outlet).await?;
                }
                () = self.previews.progress(host) => self.show(outlet).await,
            }
        }
    }
}

impl Follow for Watch {
    type Update = OtherChats;

    async fn follow(&mut self, host: &Host, outlet: &mut Outlet<OtherChats>) -> Result<(), Error> {
        let result = self.keep_watching(host, outlet).await;
        if let Err(error) = result {
            self.refreshes.finish(Err(error));
        }
        result
    }

    async fn hurried(&mut self) {
        self.refreshes.hurried().await;
    }
}
