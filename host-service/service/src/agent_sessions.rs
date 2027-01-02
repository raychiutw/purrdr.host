//! 把所有 Agent 來源的對話合成一份,交給各條 app 連線(ADR-0042)。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinSet;

use crate::agent_kind::AgentKind;
use crate::agent_observer::{self, AgentObserver, QueuedDelivery};
use crate::agent_requests::Change;
use crate::agent_source::{
    ActFailure, ActResult, ActTarget, Action, AgentCreating, AgentSource, Answer, BackgroundWork, Outcome, ReadRequest, Reading, RequestEnd, SENDS,
    SessionUsage, SourceActivity, SourceChange, SourceFailure, SourceSession, SwitchEnd, Unavailable,
};
use crate::agent_terminal::{AgentTerminals, AttachedTerminal, TerminalAccess, TerminalInput, TerminalTurn, Viewport};
use crate::connection::sendable_status;
use crate::herdr_client::HerdrFailure;
use crate::herdr_snapshot::HerdrSnapshot;
use crate::herdr_source::HerdrSource;
use crate::message_text::redact;
use crate::pane_lock::{PaneLocks, PaneTurn};
use crate::pane_terminal::is_valid_target;
use crate::protocol::{
    Ade, AdeSetup, AdeState, Agent, AgentActivity, AgentCapability, AgentControlsState, AgentRequest, AgentRequestOutcome, AgentSourceState, AgentSourceStatus,
    AgentStatus, AgentSwitchControl, AgentsListResult, PermissionAnswer, QuestionActualAnswer, QuestionAnswer,
};
use crate::random_key::random_key;
use crate::source_attention::{SourceAttention, SourcePushes};
use crate::source_requests::{Asked, Given, ReplyDraft, SourceRequests};
use crate::switch_observations::SwitchObservations;
use crate::terminal_model::Replay;
use crate::text_format::hex;
use crate::transcript::TranscriptFailure;
use crate::transcript_json::truncated;

/// 其他來源的 Agent 或來源狀態變了;只有看得懂多來源的連線能訂(`events.subscribe`)。
pub(crate) const AGENT_SOURCES_CHANGED: &str = "agent_sources.changed";

pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(20);

const ACTIVITY_TOOL_LIMIT: usize = 100;
const ACTIVITY_DETAIL_LIMIT: usize = 200;
const ACT_TIMEOUT: Duration = Duration::from_secs(30);

const REQUEST_END_TIMEOUT: Duration = Duration::from_secs(5);

/// 一個來源目前占用的東西;herdr 與其他來源回答的是同一組。
#[derive(Debug, Default)]
pub(crate) struct Occupancy {
    /// 這台主機上 Agent 對話所在的資料夾。
    folders: Vec<String>,
    is_working: bool,
    /// 正在執行的 Agent 自己的 session id。
    session_ids: Vec<String>,
    /// 有可續接的 Agent 在執行,卻說不出它的 session id。
    has_unidentified_session: bool,
}

impl Occupancy {
    pub(crate) fn of_herdr(snapshot: &HerdrSnapshot) -> Self {
        Occupancy {
            folders: local_folders(snapshot.agents.iter().filter_map(|agent| agent.cwd.clone()), cfg!(windows)),
            is_working: snapshot.has_working_agent(),
            session_ids: snapshot.agents.iter().filter_map(|agent| agent.session_id().map(str::to_owned)).collect(),
            has_unidentified_session: false,
        }
    }

    fn of_sessions(sessions: &[SourceSession]) -> Self {
        let here = || sessions.iter().filter(|session| session.runs_here && !session.has_ended);
        let resumable = |session: &&SourceSession| {
            matches!(
                session.agent.as_deref().and_then(AgentKind::from_source),
                Some(AgentKind::Claude | AgentKind::Codex)
            )
        };
        Occupancy {
            folders: local_folders(here().filter_map(|session| session.cwd.clone()), cfg!(windows)),
            is_working: sessions.iter().any(|session| session.status == AgentStatus::Working),
            session_ids: here().filter_map(|session| session.agent_session_id.clone()).collect(),
            has_unidentified_session: here().filter(resumable).any(|session| session.agent_session_id.is_none()),
        }
    }
}

/// 能放行的資料夾:本機的絕對路徑。Windows 的 UNC 路徑一解析就會對外送認證,不收。
fn local_folders(folders: impl Iterator<Item = String>, windows: bool) -> Vec<String> {
    folders.filter(|folder| crate::host_files::is_absolute_form_on(folder, windows)).collect()
}

#[derive(Debug)]
pub(crate) enum InUse {
    /// 沒有裝或沒有設定:等於不存在。
    Absent,
    /// herdr 有裝但沒在執行。
    NotRunning(HerdrFailure),
    /// 讀不到,不知道它在做什麼。
    Unknown(Option<HerdrFailure>),
    Read(Occupancy),
}

/// Agent 對話所在的資料夾。
pub(crate) struct Folders {
    /// herdr 回報的(規則照舊)。
    pub herdr: Vec<String>,
    /// 其他來源回報的;呼叫端要擋太寬的資料夾。
    pub sources: Vec<String>,
    /// herdr 有裝但讀不到。
    pub herdr_failure: Option<HerdrFailure>,
}

#[derive(Clone)]
pub(crate) struct AgentSessions {
    herdr: HerdrSource,
    others: Arc<[WatchedSource]>,
    changes: Arc<watch::Sender<()>>,
    requests: SourceRequests,
    observer: Option<AgentObserver>,
    pane_locks: PaneLocks,
    pushes: Option<SourcePushes>,
    switch_observations: SwitchObservations,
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
            SourceChange::Changed(session) | SourceChange::CaughtUp(session) => match self.sessions.iter_mut().find(|known| known.key == session.key) {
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

fn has_finished(before: Option<AgentStatus>, now: AgentStatus) -> bool {
    match before {
        Some(AgentStatus::Working) => agent_observer::is_finished(now),
        Some(AgentStatus::Blocked) => now == AgentStatus::Done,
        _ => false,
    }
}

fn unavailable_state(why: Unavailable) -> AgentSourceState {
    match why {
        Unavailable::NotRunning => AgentSourceState::NotRunning,
        Unavailable::ReconnectRequired => AgentSourceState::ReconnectRequired,
        Unavailable::UnsupportedVersion => AgentSourceState::UnsupportedVersion,
    }
}

async fn ade(source: &dyn AgentSource, listed: Option<AgentSourceState>) -> Ade {
    let presence = source.presence().await;
    let state = listed.map_or(presence.state, ade_state);
    let is_available = state == AdeState::Available;
    let needs_pairing = matches!(state, AdeState::NotPaired | AdeState::ReconnectRequired);
    Ade {
        id: source.id().to_owned(),
        name: source.name().to_owned(),
        state,
        version: presence.version,
        creates: is_available.then_some(presence.creates),
        cannot_create: Some(presence.cannot_create).filter(|kinds| is_available && !kinds.is_empty()),
        setup: Some(if is_available { AdeSetup::NotNeeded } else { presence.setup }),
        pairing_commands: presence.pairing_commands.filter(|_| needs_pairing),
    }
}

fn ade_state(state: AgentSourceState) -> AdeState {
    match state {
        AgentSourceState::Available => AdeState::Available,
        AgentSourceState::NotRunning => AdeState::NotRunning,
        AgentSourceState::ReconnectRequired => AdeState::ReconnectRequired,
        AgentSourceState::UnsupportedVersion => AdeState::UnsupportedVersion,
        AgentSourceState::Unrecognized => AdeState::Unknown,
    }
}

impl WatchedSource {
    fn listing(&self) -> MutexGuard<'_, Listing> {
        self.listing.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn pane_id(&self, session: &SourceSession) -> Option<String> {
        pane_id(self.source.as_ref(), session)
    }
}

pub(crate) fn pane_id(source: &dyn AgentSource, session: &SourceSession) -> Option<String> {
    Some(format!("{}:{}", source.id(), session.key)).filter(|pane_id| is_valid_target(pane_id))
}

impl AgentSessions {
    /// 各來源把為了在看的人改過的終端機尺寸還原。
    pub(crate) async fn restore_terminals(&self) {
        let restoring = self
            .others
            .iter()
            .filter_map(|watched| watched.source.terminals())
            .map(AgentTerminals::restore_sizes);
        futures_util::future::join_all(restoring).await;
    }

    pub(crate) fn start(
        herdr: HerdrSource,
        sources: Vec<Arc<dyn AgentSource>>,
        observer: Option<AgentObserver>,
        pane_locks: PaneLocks,
        pushes: Option<SourcePushes>,
    ) -> (Self, JoinSet<()>) {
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
            requests: SourceRequests::default(),
            observer,
            pane_locks,
            pushes,
            switch_observations: SwitchObservations::default(),
        };
        let mut watching = JoinSet::new();
        for index in 0..sessions.others.len() {
            watching.spawn(sessions.clone().follow(index));
        }
        (sessions, watching)
    }

    async fn follow(self, index: usize) {
        let watched = &self.others[index];
        let mut attention = self.pushes.clone().map(|pushes| SourceAttention::new(watched.source.clone(), pushes));
        let mut checks = tokio::time::interval(attention.as_ref().map_or(Duration::from_secs(60), SourceAttention::check_interval));
        let mut changes = watched.source.watch();
        loop {
            tokio::select! {
                change = changes.next() => {
                    let Some(change) = change else { break };
                    if let Some(attention) = &mut attention {
                        attention.observe(&change);
                    }
                    self.apply(index, change);
                }
                _ = checks.tick(), if attention.is_some() => {
                    let listing = watched.listing();
                    if let Some(attention) = attention.as_mut().filter(|_| listing.is_available()) {
                        attention.remind(&listing.sessions);
                    }
                }
            }
        }
        self.apply(index, SourceChange::Unavailable(Unavailable::NotRunning));
    }

    fn apply(&self, index: usize, change: SourceChange) {
        let watched = &self.others[index];
        let (sessions, finished) = {
            let mut listing = watched.listing();
            let before: HashMap<String, AgentStatus> = listing.sessions.iter().map(|session| (session.key.clone(), session.status)).collect();
            listing.apply(change);
            let sessions = if listing.is_available() { listing.sessions.clone() } else { Vec::new() };
            let finished: Vec<(String, SourceSession)> = sessions
                .iter()
                .filter(|session| has_finished(before.get(&session.key).copied(), session.status))
                .filter_map(|session| Some((watched.pane_id(session)?, session.clone())))
                .collect();
            (sessions, finished)
        };
        for asked in self.requests.reconcile(index, &sessions, |session| watched.pane_id(session)) {
            tokio::spawn(self.clone().close_leaving(asked));
        }
        self.changes.send_replace(());
        if let Some(observer) = &self.observer {
            for (pane_id, session) in finished {
                let turn = self.pane_locks.enqueue(&pane_id);
                tokio::spawn(self.clone().send_queued(observer.clone(), index, pane_id, session, turn));
            }
        }
    }

    async fn close_leaving(self, asked: Arc<Asked>) {
        let id = &asked.shown.agent_request_id;
        drop(asked.given.lock().await);
        if !self.requests.is_leaving(id) {
            return;
        }
        let end = self.others[asked.source].source.request_end(&asked.target, &asked.request.key);
        let outcome = match tokio::time::timeout(REQUEST_END_TIMEOUT, end).await {
            Ok(Some(RequestEnd::AnsweredHere)) => AgentRequestOutcome::Answered,
            Ok(Some(RequestEnd::AnsweredElsewhere)) => AgentRequestOutcome::AnsweredOnTerminal,
            Ok(Some(RequestEnd::Gone) | None) | Err(_) => AgentRequestOutcome::Gone,
        };
        self.requests.close_leaving(id, outcome);
    }

    /// 和 app 的寫入排同一個順位:主機替終端機裡的 Agent 切換設定時,送的字會被當成按鍵。等過的,輪到時又在忙就等它下次做完。
    async fn send_queued(self, observer: AgentObserver, index: usize, pane_id: String, session: SourceSession, mut turn: PaneTurn) {
        let (sessions, pane) = (&self, pane_id.as_str());
        if turn.wait().await && !sessions.listed(pane).is_ok_and(|(_, session)| agent_observer::is_finished(session.status)) {
            return;
        }
        let newly_paused = agent_observer::send_first(&observer, pane, |item| async move {
            let sent = match sessions.current(pane, Some(&item.expected_session)) {
                Ok((source, target)) => sessions.act(source, target, Action::Send { text: item.text }, &item.item_id).await,
                Err(failure) => Err(failure),
            };
            match sent {
                Ok(Outcome::Confirmed | Outcome::StoppedWith(_) | Outcome::Accepted) => QueuedDelivery::Sent,
                Ok(Outcome::Unproven) => QueuedDelivery::Unconfirmed,
                Err(ActFailure::Changed) => QueuedDelivery::SessionChanged,
                Err(_) => QueuedDelivery::NotSent,
            }
        })
        .await;
        if newly_paused && let Some(pushes) = &self.pushes {
            pushes.send(&self.others[index].source, &session, "queue_paused", None);
        }
    }

    fn owner<'a>(&self, pane_id: &'a str) -> Option<(usize, &'a str)> {
        let (id, key) = pane_id.split_once(':')?;
        let index = self.others.iter().position(|watched| watched.source.id() == id)?;
        Some((index, key))
    }

    fn listed(&self, pane_id: &str) -> Result<(usize, SourceSession), ActFailure> {
        let (source, key) = self.owner(pane_id).ok_or(ActFailure::Changed)?;
        let listing = self.others[source].listing();
        if !listing.is_available() {
            return Err(ActFailure::Unavailable);
        }
        let session = listing.sessions.iter().find(|session| session.key == key).ok_or(ActFailure::Changed)?;
        Ok((source, session.clone()))
    }

    fn current(&self, pane_id: &str, expected_session: Option<&str>) -> Result<(usize, ActTarget), ActFailure> {
        let (source, session) = self.listed(pane_id)?;
        let value = session.session.as_ref().map(|session| session.value.as_str());
        if expected_session.is_some_and(|expected| value != Some(expected)) {
            return Err(ActFailure::Changed);
        }
        let target = ActTarget {
            session: session.key,
            conversation: session.conversation,
        };
        Ok((source, target))
    }

    fn check(&self, source: usize, target: &ActTarget, any_of: &[AgentCapability]) -> Result<(), ActFailure> {
        let listing = self.others[source].listing();
        if !listing.is_available() {
            return Err(ActFailure::Unavailable);
        }
        let session = listing
            .sessions
            .iter()
            .find(|session| session.key == target.session && session.conversation == target.conversation)
            .ok_or(ActFailure::Changed)?;
        if session.offers(any_of) { Ok(()) } else { Err(ActFailure::Unsupported) }
    }

    async fn act(&self, source: usize, target: ActTarget, action: Action, key: &str) -> ActResult {
        self.check(source, &target, action.capabilities())?;
        let acting = tokio::spawn(self.others[source].source.act(target, action, key));
        match tokio::time::timeout(ACT_TIMEOUT, acting).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) | Err(_) => Ok(Outcome::Unproven),
        }
    }

    async fn answer(self, asked: Arc<Asked>, device_id: String, draft: ReplyDraft) -> Result<Answered, ActFailure> {
        let mut given = asked.given.lock().await;
        let outcome = match given.as_ref() {
            Some(given) if given.device_id == device_id && given.answer == draft.answer => given.outcome,
            Some(given) => return Err(ActFailure::AnsweredElsewhere(Some(given.answer.clone()))),
            None => {
                let action = asked.action(draft.answer.clone());
                let key = random_key().ok_or_else(|| ActFailure::Refused("cannot create a request key".to_owned()))?;
                let result = self.act(asked.source, asked.target.clone(), action, &key).await;
                let settled = match &result {
                    Ok(Outcome::Confirmed | Outcome::StoppedWith(_) | Outcome::Accepted) => Some(AgentRequestOutcome::Answered),
                    Err(ActFailure::AnsweredElsewhere(_)) => Some(AgentRequestOutcome::AnsweredOnTerminal),
                    Err(ActFailure::Gone) => Some(AgentRequestOutcome::Gone),
                    _ => None,
                };
                if let Ok(outcome @ (Outcome::Confirmed | Outcome::StoppedWith(_) | Outcome::Accepted)) = result {
                    *given = Some(Given {
                        device_id,
                        answer: draft.answer,
                        outcome,
                    });
                }
                if let Some(settled) = settled {
                    self.requests.settle(&asked.shown.agent_request_id, settled);
                }
                result?
            }
        };
        Ok(Answered {
            outcome,
            message_delivered: draft.message_delivered,
        })
    }

    pub(crate) fn herdr(&self) -> &HerdrSource {
        &self.herdr
    }

    fn others_in_use(&self) -> impl Iterator<Item = InUse> {
        self.others.iter().map(|watched| {
            let listing = watched.listing();
            match listing.state {
                None if watched.source.is_pending() => InUse::Unknown(None),
                None => InUse::Absent,
                Some(AgentSourceState::Available) => InUse::Read(Occupancy::of_sessions(&listing.sessions)),
                Some(_) => InUse::Unknown(None),
            }
        })
    }

    pub(crate) async fn working_folders(&self) -> Folders {
        let (herdr, herdr_failure) = match self.herdr.occupied().await {
            InUse::Read(occupancy) => (occupancy.folders, None),
            InUse::Absent => (Vec::new(), None),
            InUse::NotRunning(failure) => (Vec::new(), Some(failure)),
            InUse::Unknown(failure) => (Vec::new(), failure),
        };
        let sources = self
            .others_in_use()
            .flat_map(|in_use| match in_use {
                InUse::Read(occupancy) => occupancy.folders,
                _ => Vec::new(),
            })
            .collect();
        Folders { herdr, sources, herdr_failure }
    }

    /// 有沒有 Agent 正在工作。其他來源讀不到就是不知道,不當成閒置;
    /// herdr 照舊:連不上或回應看不懂視為閒置。
    pub(crate) async fn agents_working(&self) -> bool {
        if matches!(self.herdr.occupied().await, InUse::Read(occupancy) if occupancy.is_working) {
            return true;
        }
        self.others_in_use().any(|in_use| match in_use {
            InUse::Read(occupancy) => occupancy.is_working,
            InUse::Unknown(_) => true,
            InUse::Absent | InUse::NotRunning(_) => false,
        })
    }

    /// 正在執行的 session id;第二個值是有來源讀不到,清單可能不完整。
    pub(crate) async fn running_sessions(&self) -> (HashSet<String>, bool) {
        let herdr = self.herdr.occupied().await;
        let mut running = HashSet::new();
        let mut unknown = false;
        for in_use in std::iter::once(herdr).chain(self.others_in_use()) {
            match in_use {
                InUse::Read(occupancy) => {
                    unknown |= occupancy.has_unidentified_session;
                    running.extend(occupancy.session_ids);
                }
                InUse::NotRunning(_) | InUse::Unknown(_) => unknown = true,
                InUse::Absent => {}
            }
        }
        (running, unknown)
    }

    pub(crate) fn connection(&self) -> ConnectionSessions {
        ConnectionSessions {
            sessions: self.clone(),
            accepts_sources: Arc::default(),
            reads_source_controls: Arc::default(),
            reads_agent_messages: Arc::default(),
            references: Arc::default(),
        }
    }
}

/// 一條 app 連線看得到的對話;複製後共用同一份參照。
#[derive(Clone)]
pub(crate) struct ConnectionSessions {
    sessions: AgentSessions,
    accepts_sources: Arc<AtomicBool>,
    reads_source_controls: Arc<AtomicBool>,
    reads_agent_messages: Arc<AtomicBool>,
    references: Arc<Mutex<HashMap<String, Target>>>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Answered {
    pub outcome: Outcome,
    pub message_delivered: Option<bool>,
}

pub(crate) enum AnswerRefusal {
    NotFromSources,
    Invalid(String),
    AnsweredElsewhere(Option<Actual>),
    Act(ActFailure),
}

pub(crate) enum Actual {
    Option(String),
    Questions(Vec<QuestionActualAnswer>),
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

    pub(crate) fn accept_source_controls(&self, accepts: bool) {
        self.reads_source_controls.store(accepts, Ordering::Release);
    }

    pub(crate) fn reads_source_controls(&self) -> bool {
        self.accepts_sources() && self.reads_source_controls.load(Ordering::Acquire)
    }

    pub(crate) fn accept_agent_messages(&self, accepts: bool) {
        self.reads_agent_messages.store(accepts, Ordering::Release);
    }

    pub(crate) fn reads_agent_messages(&self) -> bool {
        self.reads_agent_messages.load(Ordering::Acquire)
    }

    pub(crate) fn herdr(&self) -> &HerdrSource {
        self.sessions.herdr()
    }

    /// 看不懂其他來源的 app 看不到那些 Agent,也就不替它放行他們的資料夾。
    pub(crate) async fn working_folders(&self) -> Folders {
        let mut folders = self.sessions.working_folders().await;
        if !self.accepts_sources() {
            folders.sources.clear();
        }
        folders
    }

    pub(crate) async fn agents_working(&self) -> bool {
        self.sessions.agents_working().await
    }

    pub(crate) async fn running_sessions(&self) -> (HashSet<String>, bool) {
        self.sessions.running_sessions().await
    }

    /// herdr 在最前面,其他來源依固定順序;沒有設定的也列。
    pub(crate) async fn ades(&self) -> Vec<Ade> {
        let others = self.sessions.others.iter().map(|watched| ade(watched.source.as_ref(), watched.listing().state));
        let reading = std::iter::once(ade(self.herdr(), None)).chain(others);
        futures_util::future::join_all(reading.collect::<Vec<_>>()).await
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
                let Some(pane_id) = watched.pane_id(session) else { continue };
                let reference = readable_conversation(session).and_then(|conversation| {
                    let target = Target {
                        source: index,
                        key: session.key.clone(),
                        conversation: conversation.to_owned(),
                    };
                    let issued = references.iter().find(|(_, known)| **known == target).map(|(reference, _)| reference.clone());
                    let reference = issued.or_else(random_key)?;
                    current.insert(reference.clone(), target);
                    Some(reference)
                });
                let is_available = listing.is_available();
                result.agents.push(Agent {
                    pane_id,
                    workspace_id: String::new(),
                    tab_id: String::new(),
                    agent: session.agent.clone(),
                    status: sendable_status(is_available.then(|| session.shown_status())),
                    title: session.title.clone(),
                    title_is_default: Some(session.title.is_none()),
                    session_title: session.title.clone(),
                    cwd: session.cwd.clone(),
                    session: session.session.clone(),
                    source: Some(id.to_owned()),
                    source_name: Some(name.to_owned()),
                    chat_kind: session.chat_kind,
                    group_name: session.group_name.clone(),
                    group_member_count: session.group_member_count.filter(|_| is_available).and_then(|count| i64::try_from(count).ok()),
                    background_work: session.background_work.filter(|_| is_available).map(BackgroundWork::to_protocol),
                    activity: session.activity.as_ref().filter(|_| is_available).map(shown_activity),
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
    pub(crate) fn is_from_source(&self, pane_id: &str) -> bool {
        self.sessions.owner(pane_id).is_some()
    }

    pub(crate) fn listed(&self, pane_id: &str) -> Result<SourceSession, ActFailure> {
        self.sessions.listed(pane_id).map(|(_, session)| session)
    }

    /// 這個 Pane 的來源回報它用哪個帳號;來源不知道這件事就是 `None`。
    pub(crate) fn usage(&self, pane_id: &str) -> Option<BoxFuture<'static, Result<SessionUsage, SourceFailure>>> {
        let (source, target) = self.sessions.current(pane_id, None).ok()?;
        Some(self.sessions.others[source].source.usage()?.usage(target))
    }

    /// 能在裡面新增的來源;`id` 不是任何一個來源,或 app 沒有要求看其他來源時是 `Unsupported`。
    pub(crate) fn creating(&self, id: &str) -> Result<&dyn AgentCreating, ActFailure> {
        let known = self.sessions.others.iter().find(|other| self.accepts_sources() && other.source.id() == id);
        known.and_then(|other| other.source.creating()).ok_or(ActFailure::Unsupported)
    }

    pub(crate) fn may_see(&self, pane_id: &str) -> bool {
        self.accepts_sources() || !self.is_from_source(pane_id)
    }

    pub(crate) async fn act(&self, pane_id: &str, expected_session: Option<&str>, action: Action, key: &str) -> ActResult {
        let (source, target) = self.sessions.current(pane_id, expected_session)?;
        self.sessions.act(source, target, action, key).await
    }

    pub(crate) fn check_terminal(&self, pane_id: &str) -> Result<(), ActFailure> {
        let (source, target) = self.sessions.current(pane_id, None)?;
        self.sessions.check(source, &target, &[AgentCapability::Terminal])
    }

    pub(crate) async fn attach_terminal(
        &self,
        pane_id: &str,
        expected_session: Option<&str>,
        access: TerminalAccess,
        viewport: Option<Viewport>,
    ) -> Result<AttachedTerminal, ActFailure> {
        let (source, mut target) = self.sessions.current(pane_id, expected_session)?;
        self.sessions.check(source, &target, &[AgentCapability::Terminal])?;
        if expected_session.is_none() {
            target.conversation = None;
        }
        let terminals = self.sessions.others[source].source.terminals().ok_or(ActFailure::Unsupported)?;
        tokio::time::timeout(ACT_TIMEOUT, terminals.attach(target, access, viewport))
            .await
            .unwrap_or(Err(ActFailure::Unavailable))
    }

    /// 來源自己回報的模型、推理強度與權限模式;`None` 要由主機讀終端機。
    pub(crate) async fn reported_controls(&self, pane_id: &str, expected_session: Option<&str>) -> Result<Option<AgentControlsState>, ActFailure> {
        let (source, target) = self.sessions.current(pane_id, expected_session)?;
        let Some(controls) = self.sessions.others[source].source.controls() else {
            return Ok(None);
        };
        tokio::time::timeout(ACT_TIMEOUT, controls.controls(target))
            .await
            .unwrap_or(Err(ActFailure::Unavailable))
    }

    pub(crate) async fn switch_reported(
        &self,
        pane_id: &str,
        expected_session: Option<&str>,
        control: AgentSwitchControl,
        value: &str,
        key: &str,
    ) -> Result<SwitchEnd, ActFailure> {
        let (source, target) = self.sessions.current(pane_id, expected_session)?;
        let controls = self.sessions.others[source].source.controls().ok_or(ActFailure::Unsupported)?;
        let switching = tokio::spawn(controls.switch(target, control, value, key));
        match tokio::time::timeout(ACT_TIMEOUT, switching).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) | Err(_) => Ok(SwitchEnd::Unproven),
        }
    }

    /// 終端機裡的 Agent 已確認的切換。
    pub(crate) fn switch_observations(&self) -> &SwitchObservations {
        &self.sessions.switch_observations
    }

    pub(crate) async fn terminal_turn(&self, pane_id: &str, expected_session: Option<&str>) -> Result<TerminalTurn, ActFailure> {
        let (source, target) = self.sessions.current(pane_id, expected_session)?;
        let terminals = self.sessions.others[source].source.terminals().ok_or(ActFailure::Unsupported)?;
        tokio::time::timeout(ACT_TIMEOUT, terminals.turn(target))
            .await
            .unwrap_or(Err(ActFailure::Unavailable))
    }

    pub(crate) async fn open_terminal(&self, pane_id: &str, expected_session: Option<&str>, access: TerminalAccess) -> Result<AttachedTerminal, ActFailure> {
        let terminal = self.attach_terminal(pane_id, expected_session, access, None).await?;
        tokio::time::timeout(ACT_TIMEOUT, terminal.opened())
            .await
            .unwrap_or(Err(ActFailure::Unavailable))?;
        Ok(terminal)
    }

    pub(crate) async fn read_terminal(&self, pane_id: &str, access: TerminalAccess) -> Result<Replay, ActFailure> {
        Ok(self.open_terminal(pane_id, None, access).await?.replay())
    }

    pub(crate) async fn write_terminal(&self, pane_id: &str, expected_session: Option<&str>, input: TerminalInput) -> ActResult {
        let terminal = self.open_terminal(pane_id, expected_session, TerminalAccess::Control).await?;
        tokio::time::timeout(ACT_TIMEOUT, terminal.write(input)).await.unwrap_or(Ok(Outcome::Unproven))
    }

    pub(crate) fn check_send(&self, pane_id: &str, expected_session: &str) -> Result<(), ActFailure> {
        let (source, target) = self.sessions.current(pane_id, Some(expected_session))?;
        self.sessions.check(source, &target, SENDS)
    }

    pub(crate) fn pending_requests(&self) -> Vec<AgentRequest> {
        if self.accepts_sources() {
            self.sessions.requests.pending()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn request_changes(&self) -> Option<broadcast::Receiver<Change>> {
        self.accepts_sources().then(|| self.sessions.requests.subscribe())
    }

    fn asked(&self, agent_request_id: &str) -> Option<Arc<Asked>> {
        self.sessions.requests.find(agent_request_id).filter(|_| self.accepts_sources())
    }

    pub(crate) fn request_pane(&self, agent_request_id: &str) -> Option<String> {
        self.asked(agent_request_id).map(|asked| asked.shown.pane_id.clone())
    }

    pub(crate) async fn answer_permission(&self, device_id: &str, answer: &PermissionAnswer) -> Result<Answered, AnswerRefusal> {
        let asked = self.asked(&answer.agent_request_id).ok_or(AnswerRefusal::NotFromSources)?;
        let draft = asked.permission_reply(answer).map_err(AnswerRefusal::Invalid)?;
        self.answer(asked, device_id, draft, |asked, answer| asked.option_label(answer).map(Actual::Option))
            .await
    }

    pub(crate) async fn answer_question(&self, device_id: &str, answer: &QuestionAnswer) -> Result<Answered, AnswerRefusal> {
        let asked = self.asked(&answer.agent_request_id).ok_or(AnswerRefusal::NotFromSources)?;
        let draft = asked.question_reply(answer).map_err(AnswerRefusal::Invalid)?;
        self.answer(asked, device_id, draft, |asked, answer| asked.question_labels(answer).map(Actual::Questions))
            .await
    }

    async fn answer(
        &self,
        asked: Arc<Asked>,
        device_id: &str,
        draft: ReplyDraft,
        actual: impl Fn(&Asked, &Answer) -> Option<Actual>,
    ) -> Result<Answered, AnswerRefusal> {
        let message_delivered = draft.message_delivered;
        let answering = tokio::spawn(self.sessions.clone().answer(asked.clone(), device_id.to_owned(), draft));
        let unproven = Answered {
            outcome: Outcome::Unproven,
            message_delivered,
        };
        answering.await.unwrap_or(Ok(unproven)).map_err(|failure| match failure {
            ActFailure::AnsweredElsewhere(answer) => AnswerRefusal::AnsweredElsewhere(answer.and_then(|answer| actual(&asked, &answer))),
            failure => AnswerRefusal::Act(failure),
        })
    }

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

fn shown_activity(activity: &SourceActivity) -> AgentActivity {
    AgentActivity {
        tool: truncated(&redact(&activity.tool), ACTIVITY_TOOL_LIMIT),
        detail: activity.detail.as_deref().map(|detail| truncated(&redact(detail), ACTIVITY_DETAIL_LIMIT)),
    }
}

fn readable_conversation(session: &SourceSession) -> Option<&str> {
    session
        .conversation
        .as_deref()
        .filter(|_| session.capabilities.contains(&AgentCapability::Read))
}

pub(crate) fn request_key(device_id: &str, idempotency_key: Option<&str>) -> Option<String> {
    match idempotency_key {
        Some(key) => Some(hex(&Sha256::digest(format!("{device_id}\n{key}")))),
        None => random_key(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_drive_letter_folders_are_taken_from_windows_reports() {
        let reported = [r"\\server\share\project", "//server/share", r"\\?\C:\work", r"C:\work", "relative"];

        let kept = super::local_folders(reported.iter().map(|&folder| folder.to_owned()), true);

        assert_eq!(kept, [r"C:\work"]);
    }

    use futures_util::future::BoxFuture;
    use futures_util::stream::{self, BoxStream};

    use super::*;
    use crate::agent_observer::ObserverOptions;
    use crate::herdr_socket::{HerdrSocket, Platform};
    use crate::transcript::TranscriptEnvironment;

    #[derive(Debug)]
    struct SilentSource;

    impl AgentSource for SilentSource {
        fn id(&self) -> &str {
            "silent"
        }

        fn name(&self) -> &str {
            "silent"
        }

        fn watch(&self) -> BoxStream<'static, SourceChange> {
            let session = SourceSession {
                key: "a".to_owned(),
                conversation: None,
                agent: None,
                status: AgentStatus::Idle,
                title: None,
                group_name: None,
                group_member_count: None,
                background_work: None,
                activity: None,
                chat_kind: None,
                cwd: None,
                runs_here: true,
                session: None,
                agent_session_id: None,
                has_ended: false,
                capabilities: vec![AgentCapability::Send],
                requests: Vec::new(),
            };
            stream::iter([SourceChange::Listed(vec![session])]).chain(stream::pending()).boxed()
        }

        fn read(&self, _: &str, _: ReadRequest) -> BoxFuture<'static, Result<Reading, SourceFailure>> {
            Box::pin(std::future::pending())
        }

        fn act(&self, _: ActTarget, _: Action, _: &str) -> BoxFuture<'static, ActResult> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_action_the_source_never_finishes_is_unproven() {
        let herdr = HerdrSource::new(
            HerdrSocket::at_path(Platform::current(), "/nonexistent/herdr.sock"),
            crate::herdr_cli::HerdrCli::at_path("/nonexistent/herdr".into(), Vec::new()),
            TranscriptEnvironment::default(),
            &ObserverOptions::default(),
        );
        let (sessions, _watching) = AgentSessions::start(herdr, vec![Arc::new(SilentSource)], None, PaneLocks::default(), None);
        let mut changes = sessions.changes.subscribe();
        while sessions.current("silent:a", None).is_err() {
            changes.changed().await.unwrap();
        }

        let action = Action::Send { text: "繼續".to_owned() };
        assert_eq!(sessions.connection().act("silent:a", None, action, "key").await, Ok(Outcome::Unproven));
    }
}
