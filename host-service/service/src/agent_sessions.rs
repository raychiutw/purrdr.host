//! 把所有 Agent 來源的對話合成一份,交給各條 app 連線(ADR-0042)。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::agent_source::{AgentSource, ReadRequest, Reading, SourceChange, SourceFailure, SourceSession, Unavailable};
use crate::connection::sendable_status;
use crate::herdr_source::HerdrSource;
use crate::pane_terminal::is_valid_target;
use crate::protocol::{Agent, AgentCapability, AgentSourceState, AgentSourceStatus, AgentsListResult};
use crate::source_attention::{SourceAttention, SourcePushes};
use crate::text_format::hex;
use crate::transcript::TranscriptFailure;

/// 其他來源的 Agent 或來源狀態變了;只有看得懂多來源的連線能訂(`events.subscribe`)。
pub(crate) const AGENT_SOURCES_CHANGED: &str = "agent_sources.changed";

/// 等來源回答一次讀取的上限;超過當成來源不能用。
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub(crate) struct AgentSessions {
    herdr: HerdrSource,
    others: Arc<[WatchedSource]>,
    changes: Arc<watch::Sender<()>>,
}

struct WatchedSource {
    source: Arc<dyn AgentSource>,
    listing: Mutex<Listing>,
}

#[derive(Default)]
struct Listing {
    /// `None` 是沒有設定(或還沒回報),對 app 等於不存在。
    state: Option<AgentSourceState>,
    sessions: Vec<SourceSession>,
}

impl Listing {
    fn apply(&mut self, change: SourceChange) {
        match change {
            SourceChange::NotConfigured => *self = Listing::default(),
            SourceChange::Unavailable(why) => self.state = Some(unavailable_state(why)),
            SourceChange::Listed(sessions) => {
                *self = Listing {
                    state: Some(AgentSourceState::Available),
                    sessions,
                }
            }
            SourceChange::Changed(session) => match self.sessions.iter_mut().find(|known| known.key == session.key) {
                Some(known) => *known = *session,
                None => self.sessions.push(*session),
            },
            SourceChange::Removed { key } => self.sessions.retain(|known| known.key != key),
        }
    }

    fn is_available(&self) -> bool {
        self.state == Some(AgentSourceState::Available)
    }
}

fn unavailable_state(why: Unavailable) -> AgentSourceState {
    match why {
        Unavailable::NotRunning => AgentSourceState::NotRunning,
        Unavailable::ReconnectRequired => AgentSourceState::ReconnectRequired,
        Unavailable::UnsupportedVersion => AgentSourceState::UnsupportedVersion,
    }
}

impl WatchedSource {
    fn listing(&self) -> MutexGuard<'_, Listing> {
        self.listing.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl AgentSessions {
    /// 開始觀看每個來源;回傳的 task 集合 drop 時停止。
    pub(crate) fn start(herdr: HerdrSource, sources: Vec<Arc<dyn AgentSource>>, pushes: Option<SourcePushes>) -> (Self, JoinSet<()>) {
        let sessions = AgentSessions {
            herdr,
            others: sources
                .into_iter()
                .map(|source| WatchedSource {
                    source,
                    listing: Mutex::default(),
                })
                .collect(),
            changes: Arc::new(watch::channel(()).0),
        };
        let mut watching = JoinSet::new();
        for index in 0..sessions.others.len() {
            watching.spawn(sessions.clone().follow(index, pushes.clone()));
        }
        (sessions, watching)
    }

    async fn follow(self, index: usize, pushes: Option<SourcePushes>) {
        let watched = &self.others[index];
        let mut attention = pushes.map(|pushes| SourceAttention::new(watched.source.clone(), pushes));
        let mut checks = tokio::time::interval(attention.as_ref().map_or(Duration::from_secs(60), SourceAttention::check_interval));
        let mut changes = watched.source.watch();
        loop {
            tokio::select! {
                change = changes.next() => {
                    let Some(change) = change else { break };
                    if let Some(attention) = &mut attention {
                        attention.observe(&change);
                    }
                    watched.listing().apply(change);
                    self.changes.send_replace(());
                }
                _ = checks.tick(), if attention.is_some() => {
                    let listing = watched.listing();
                    if let Some(attention) = attention.as_mut().filter(|_| listing.is_available()) {
                        attention.remind(&listing.sessions);
                    }
                }
            }
        }
        watched.listing().apply(SourceChange::Unavailable(Unavailable::NotRunning));
        self.changes.send_replace(());
    }

    pub(crate) fn herdr(&self) -> &HerdrSource {
        &self.herdr
    }

    pub(crate) fn connection(&self) -> ConnectionSessions {
        ConnectionSessions {
            sessions: self.clone(),
            accepts_sources: Arc::default(),
            references: Arc::default(),
        }
    }
}

/// 一條 app 連線看得到的對話;複製後共用同一份參照。
#[derive(Clone)]
pub(crate) struct ConnectionSessions {
    sessions: AgentSessions,
    /// hello 依 accepts_agent_sources 設定。
    accepts_sources: Arc<AtomicBool>,
    /// 發給這條連線的對話參照。
    references: Arc<Mutex<HashMap<String, Target>>>,
}

#[derive(Clone, PartialEq)]
struct Target {
    source: usize,
    key: String,
    conversation: String,
}

impl ConnectionSessions {
    pub(crate) fn accept_sources(&self, accepts: bool) {
        self.accepts_sources.store(accepts, Ordering::Release);
    }

    pub(crate) fn accepts_sources(&self) -> bool {
        self.accepts_sources.load(Ordering::Acquire)
    }

    pub(crate) fn herdr(&self) -> &HerdrSource {
        self.sessions.herdr()
    }

    pub(crate) fn has_other_sources(&self) -> bool {
        self.accepts_sources() && self.sessions.others.iter().any(|watched| watched.listing().state.is_some())
    }

    pub(crate) fn add_other_sources(&self, result: &mut AgentsListResult) {
        if !self.accepts_sources() {
            return;
        }
        let mut references = self.references.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut statuses = Vec::new();
        let mut current = HashMap::new();
        for (index, watched) in self.sessions.others.iter().enumerate() {
            let listing = watched.listing();
            let Some(state) = listing.state else { continue };
            let (id, name) = (watched.source.id(), watched.source.name());
            for session in &listing.sessions {
                let pane_id = format!("{id}:{}", session.key);
                if !is_valid_target(&pane_id) {
                    continue;
                }
                let reference = readable_conversation(session).and_then(|conversation| {
                    let target = Target {
                        source: index,
                        key: session.key.clone(),
                        conversation: conversation.to_owned(),
                    };
                    let issued = references.iter().find(|(_, known)| **known == target).map(|(reference, _)| reference.clone());
                    let reference = issued.or_else(new_reference)?;
                    current.insert(reference.clone(), target);
                    Some(reference)
                });
                let is_available = listing.is_available();
                result.agents.push(Agent {
                    pane_id,
                    workspace_id: String::new(),
                    tab_id: String::new(),
                    agent: session.agent.clone(),
                    status: sendable_status(is_available.then_some(session.status)),
                    title: session.title.clone(),
                    title_is_default: Some(session.title.is_none()),
                    session_title: session.title.clone(),
                    cwd: session.cwd.clone(),
                    session: session.session.clone(),
                    source: Some(id.to_owned()),
                    source_name: Some(name.to_owned()),
                    capabilities: Some(if is_available { session.capabilities.clone() } else { Vec::new() }),
                    conversation: reference.filter(|_| is_available),
                });
            }
            statuses.push(AgentSourceStatus {
                id: id.to_owned(),
                name: name.to_owned(),
                state,
            });
        }
        *references = current;
        if !statuses.is_empty() {
            result.agent_sources = Some(statuses);
        }
    }
}

impl ConnectionSessions {
    /// 參照指的對話;不是發給這條連線、或對話已經換掉、不在清單上、不能讀時拒絕。
    pub(crate) fn conversation(&self, reference: &str) -> Result<SourceConversation, SourceFailure> {
        const REFUSED: SourceFailure = SourceFailure::Conversation(TranscriptFailure::NotAllowed);
        if !self.accepts_sources() {
            return Err(REFUSED);
        }
        let references = self.references.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let target = references.get(reference).ok_or(REFUSED)?;
        let watched = &self.sessions.others[target.source];
        let listing = watched.listing();
        let is_visible = listing
            .sessions
            .iter()
            .any(|session| session.key == target.key && readable_conversation(session) == Some(target.conversation.as_str()));
        if !is_visible {
            return Err(REFUSED);
        }
        if !listing.is_available() {
            return Err(SourceFailure::Unavailable);
        }
        Ok(SourceConversation {
            source: watched.source.clone(),
            conversation: target.conversation.clone(),
        })
    }

    /// 之後的變化;多次變化會合併成一次通知。
    pub(crate) fn source_changes(&self) -> watch::Receiver<()> {
        self.sessions.changes.subscribe()
    }
}

pub(crate) struct SourceConversation {
    source: Arc<dyn AgentSource>,
    conversation: String,
}

impl SourceConversation {
    pub(crate) async fn read(&self, request: ReadRequest) -> Result<Reading, SourceFailure> {
        tokio::time::timeout(READ_TIMEOUT, self.source.read(&self.conversation, request))
            .await
            .unwrap_or(Err(SourceFailure::Unavailable))
    }
}

fn readable_conversation(session: &SourceSession) -> Option<&str> {
    session
        .conversation
        .as_deref()
        .filter(|_| session.capabilities.contains(&AgentCapability::Read))
}

fn new_reference() -> Option<String> {
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random).ok()?;
    Some(hex(&random))
}
