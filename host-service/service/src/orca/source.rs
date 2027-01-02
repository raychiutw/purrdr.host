use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::{BoxStream, unfold};
use serde_json::Value;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::actions;
use super::answers;
use super::attachments;
use super::background::{self, Background};
use super::calls::{CallFailure, OrcaCalls, Reply, Subscription};
use super::chats::{AwaitingAnswer, Chats, FolderChats, KnownBots, is_naming_only, is_terminal};
use super::controls;
use super::conversation::Conversation;
use super::creating;
use super::groups;
use super::items;
use super::link::{ConnectFailure, OrcaFeatures};
use super::new_groups::{self, NewGroup};
use super::prompts::{PromptWatchers, TerminalPrompt, Turns};
use super::requests;
use super::supervisor::{OrcaConnection, OrcaControl, OrcaState};
use super::terminal_conversation::{TerminalConversation, TranscriptAccess, find_transcripts};
use super::terminals::Terminals;
use super::usage;
use crate::agent_kind::AgentKind;
use crate::agent_source::{
    AWAITS_ANSWER, ActFailure, ActOnce, ActResult, ActTarget, Action, AddEnd, AgentControlling, AgentCreating, AgentSource, AgentUsage, CreateEnd,
    CreateOptions, NewInSource, Outcome, ReadRequest, Reading, RequestEnd, SessionUsage, SourceChange, SourceFailure, SourcePresence, SourceRequest,
    SourceSession, SwitchEnd, Unavailable,
};
use crate::agent_terminal::{AgentTerminals, AttachedTerminal, TerminalAccess, TerminalTurn, Viewport};
use crate::protocol::{AdeCreatableKind, AgentCapability, AgentControlsState, AgentSourceProject, AgentStatus, AgentSwitchControl, TranscriptStreamEnd};
use crate::source_updates::until_gone;
use crate::terminal_agent::{self, Performed, TerminalAction};
use crate::transcript::TranscriptFailure;

pub(super) const ID: &str = "orca";
const NAME: &str = "Orca";
const LIST_INTERVAL: Duration = Duration::from_secs(30);
const TERMINALS_INTERVAL: Duration = Duration::from_secs(5);
const CHATS_NOT_OPENED: &str = "structured_agent_session_unsupported";
const LIST_SPACING: Duration = Duration::from_millis(300);
const REQUESTS_INTERVAL: Duration = Duration::from_secs(3);
const RETRY_AFTER: Duration = Duration::from_secs(5);
const TURN_TIMEOUT: Duration = Duration::from_secs(8);
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const BUSY: &str = "another action is still running in this terminal";

#[derive(Clone)]
pub struct OrcaSource {
    control: OrcaControl,
    state: Arc<Mutex<State>>,
    acts: ActOnce,
    terminals: Terminals,
    turns: Turns,
    list_again: Arc<Notify>,
}

#[derive(Default)]
struct State {
    current: Option<Current>,
    watchers: Vec<mpsc::UnboundedSender<SourceChange>>,
    /// 上次問到的 Bot 與項目上的提問,跨連線保留。
    bots: KnownBots,
    /// 啟動時就有對話列著、項目還沒讀成功過的 Bot:第一次讀到的是原本就在等的提問。
    /// `None` 是還沒問到 Bot 清單。
    unread_at_start: Option<HashSet<String>>,
    /// 上次問到的新群組,跨連線保留。
    new_groups: Vec<NewGroup>,
}

enum Current {
    NotConfigured,
    Unavailable(Unavailable),
    Listed {
        sessions: Vec<SourceSession>,
        awaiting_answer: AwaitingAnswer,
        running_permission_modes: HashMap<String, String>,
        calls: OrcaCalls,
        features: OrcaFeatures,
        takes_answers: watch::Sender<bool>,
        transcripts: TranscriptAccess,
    },
}

enum Found {
    Chat(Conversation),
    Terminal(TerminalConversation),
}

/// 在背景逐一問對話的某一樣東西,同一段對話同時只有一個在途。
struct Reads<T> {
    running: JoinSet<(String, T)>,
    /// 值是讀的途中又有變化,要再讀一次。
    sessions: HashMap<String, bool>,
}

impl<T: Send + 'static> Reads<T> {
    fn new() -> Self {
        Reads {
            running: JoinSet::new(),
            sessions: HashMap::new(),
        }
    }

    fn start<F: Future<Output = T> + Send + 'static>(&mut self, session_id: String, read: impl FnOnce(String) -> F) {
        if let Some(is_outdated) = self.sessions.get_mut(&session_id) {
            *is_outdated = true;
            return;
        }
        self.sessions.insert(session_id.clone(), false);
        let reading = read(session_id.clone());
        self.running.spawn(async move { (session_id, reading.await) });
    }

    /// 第二項是讀的途中有沒有變。
    async fn next(&mut self) -> (String, bool, T) {
        loop {
            match self.running.join_next().await {
                Some(Ok((session_id, read))) => {
                    let is_outdated = self.sessions.remove(&session_id) == Some(true);
                    return (session_id, is_outdated, read);
                }
                Some(Err(_)) => {}
                None => std::future::pending().await,
            }
        }
    }
}

fn read_requests(calls: &OrcaCalls, session_id: String, awaited: Option<String>) -> impl Future<Output = Option<Vec<SourceRequest>>> + Send + use<> {
    let calls = calls.clone();
    async move { requests::read(&calls, &session_id, awaited.as_deref()).await.ok() }
}

fn read_background(calls: &OrcaCalls, session_id: String) -> impl Future<Output = Background> + Send + use<> {
    let calls = calls.clone();
    async move { background::read(&calls, &session_id).await }
}

/// 在背景問一件事:Orca 回得慢也不擋清單與狀態。同時只有一個在途;跟著連線丟掉。
struct OneRead<T> {
    running: JoinSet<T>,
    /// 問的途中又該問了:在途的答案可能是舊的,回來後接著再問。
    is_outdated: bool,
}

impl<T: Send + 'static> Default for OneRead<T> {
    fn default() -> Self {
        OneRead {
            running: JoinSet::new(),
            is_outdated: false,
        }
    }
}

impl<T: Send + 'static> OneRead<T> {
    fn is_running(&self) -> bool {
        !self.running.is_empty()
    }

    async fn next(&mut self) -> T {
        loop {
            match self.running.join_next().await {
                Some(Ok(read)) => return read,
                Some(Err(_)) => {}
                None => std::future::pending().await,
            }
        }
    }
}

type BotsRead = (Instant, FolderChats, Result<Value, CallFailure>);

impl OneRead<BotsRead> {
    fn start_if_due(&mut self, calls: &OrcaCalls, chats: &Chats, max_age: Duration, timeout: Duration) {
        if self.is_running() {
            return;
        }
        let Some(folder_chats) = chats.bots_due(max_age) else { return };
        let calls = calls.clone();
        self.running.spawn(async move {
            let asked_at = Instant::now();
            let list = calls.call_within("bots.list", Value::Null, timeout).await;
            (asked_at, folder_chats, list)
        });
    }
}

fn is_absent(code: &str) -> bool {
    matches!(code, "not_found" | "method_not_found" | "method_not_supported" | "unauthorized")
}

/// 每個 Bot 項目上還沒回答的提問;`None` 是這次沒讀到。
type ItemsRead = Vec<(String, Option<items::Asked>)>;

impl OneRead<ItemsRead> {
    fn start(&mut self, calls: &OrcaCalls, features: OrcaFeatures, chats: &Chats, timeout: Duration) {
        let bots = chats.bots_with_chats();
        if !features.items || self.is_running() || bots.is_empty() {
            return;
        }
        let calls = calls.clone();
        self.running.spawn(async move {
            let mut read = Vec::new();
            for bot in bots {
                let asked = match items::open(&calls, &bot, timeout).await {
                    Ok(asked) => Some(asked),
                    // Bot 不見了或不給讀就是沒有;其他失敗可能只是一時的,收掉提問會再推播一次。
                    Err(CallFailure::Refused(code)) if is_absent(&code) => Some(Vec::new()),
                    Err(_) => None,
                };
                read.push((bot, asked));
            }
            read
        });
    }
}

type NewGroupsRead = Result<Vec<NewGroup>, CallFailure>;

impl OneRead<NewGroupsRead> {
    fn start(&mut self, calls: &OrcaCalls, features: OrcaFeatures, chats: &Chats, timeout: Duration) {
        if !features.groups {
            return;
        }
        self.is_outdated = self.is_running();
        if self.is_outdated {
            return;
        }
        let (calls, known) = (calls.clone(), chats.known_groups());
        self.running.spawn(async move { new_groups::read(&calls, &known, timeout).await });
    }
}

impl Current {
    fn announcement(&self) -> SourceChange {
        match self {
            Current::NotConfigured => SourceChange::NotConfigured,
            Current::Unavailable(why) => SourceChange::Unavailable(*why),
            Current::Listed { sessions, .. } => SourceChange::Listed(sessions.clone()),
        }
    }
}

impl State {
    fn announce(&mut self, change: &SourceChange) {
        self.watchers.retain(|watcher| watcher.send(change.clone()).is_ok());
    }

    fn move_to(&mut self, next: Current) {
        let change = next.announcement();
        if self.current.as_ref().is_some_and(|current| current.announcement() == change) && !matches!(next, Current::Listed { .. }) {
            return;
        }
        self.current = Some(next);
        self.announce(&change);
    }

    fn update(&mut self, chats: &Chats, is_catching_up: bool) {
        chats.new_groups().clone_into(&mut self.new_groups);
        let Some(Current::Listed {
            sessions: known,
            awaiting_answer,
            running_permission_modes,
            ..
        }) = &mut self.current
        else {
            return;
        };
        *awaiting_answer = chats.awaiting_answer();
        *running_permission_modes = chats.running_permission_modes();
        let sessions = chats.sessions();
        let previous = std::mem::replace(known, sessions.clone());
        for gone in previous.iter().filter(|session| sessions.iter().all(|kept| kept.key != session.key)) {
            self.announce(&SourceChange::Removed { key: gone.key.clone() });
        }
        for session in sessions {
            if !previous.contains(&session) {
                let session = Box::new(session);
                self.announce(&if is_catching_up {
                    SourceChange::CaughtUp(session)
                } else {
                    SourceChange::Changed(session)
                });
            }
        }
    }
}

impl std::fmt::Debug for OrcaSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("OrcaSource").finish_non_exhaustive()
    }
}

impl OrcaSource {
    pub fn start(control: &OrcaControl, state_directory: &Path) -> (Arc<OrcaSource>, tokio::task::JoinHandle<()>) {
        let source = OrcaSource {
            control: control.clone(),
            state: Arc::default(),
            acts: ActOnce::default(),
            terminals: Terminals::new(state_directory),
            turns: Turns::default(),
            list_again: Arc::default(),
        };
        let following = tokio::spawn(source.clone().follow(control.connection()));
        (Arc::new(source), following)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn follow(self, mut connection: watch::Receiver<OrcaConnection>) {
        loop {
            let OrcaConnection { state, calls, .. } = connection.borrow_and_update().clone();
            match (state, calls) {
                (OrcaState::Connected(features), Some(calls)) if features.chats => {
                    let (terminals, restoring) = (self.terminals.clone(), calls.clone());
                    tokio::spawn(async move { terminals.restore_left(&restoring).await });
                    tokio::select! {
                        () = self.follow_chats(&calls, features) => {}
                        changed = connection.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            continue;
                        }
                    }
                }
                (OrcaState::Connecting, _) => {
                    let mut state = self.state();
                    if state.current.is_some() {
                        state.move_to(Current::NotConfigured);
                    }
                }
                (OrcaState::NotConfigured, _) => self.state().move_to(Current::NotConfigured),
                (OrcaState::Connected(_), _) => self.state().move_to(Current::Unavailable(Unavailable::UnsupportedVersion)),
                (OrcaState::Failed(failure), _) => self.state().move_to(Current::Unavailable(unavailable(failure))),
            }
            if connection.changed().await.is_err() {
                return;
            }
        }
    }

    async fn follow_chats(&self, calls: &OrcaCalls, features: OrcaFeatures) {
        let takes_answers = watch::channel(features.answers).0;
        let transcripts = TranscriptAccess::default();
        while !calls.is_closed() {
            let why = match self.list_chats(calls, features, &takes_answers, &transcripts).await {
                CallFailure::Disconnected | CallFailure::NotSent if calls.is_closed() => return,
                CallFailure::Refused(code) if code == "method_not_found" => Unavailable::UnsupportedVersion,
                _ => Unavailable::NotRunning,
            };
            self.state().move_to(Current::Unavailable(why));
            tokio::time::sleep(RETRY_AFTER).await;
        }
    }

    async fn list_chats(&self, calls: &OrcaCalls, features: OrcaFeatures, takes_answers: &watch::Sender<bool>, transcripts: &TranscriptAccess) -> CallFailure {
        match self.try_list_chats(calls, features, takes_answers, transcripts).await {
            Ok(never) => match never {},
            Err(failure) => failure,
        }
    }

    async fn try_list_chats(
        &self,
        calls: &OrcaCalls,
        features: OrcaFeatures,
        takes_answers: &watch::Sender<bool>,
        transcripts: &TranscriptAccess,
    ) -> Result<std::convert::Infallible, CallFailure> {
        let mut chats = Chats::new(features);
        chats.remember_bots(self.state().bots.clone());
        chats.set_new_groups(self.state().new_groups.clone());
        let mut answering = takes_answers.subscribe();
        if !*answering.borrow_and_update() {
            chats.stop_answering();
        }
        let mut statuses = follow_statuses(calls, &mut chats).await?;
        list_with_transcripts(calls, &mut chats, transcripts).await?;
        self.state().move_to(Current::Listed {
            sessions: chats.sessions(),
            awaiting_answer: chats.awaiting_answer(),
            running_permission_modes: chats.running_permission_modes(),
            calls: calls.clone(),
            features,
            takes_answers: takes_answers.clone(),
            transcripts: transcripts.clone(),
        });
        let mut bots = OneRead::<BotsRead>::default();
        bots.start_if_due(calls, &chats, self.control.bots_max_age(), self.control.bots_timeout());
        let mut item_asks = OneRead::<ItemsRead>::default();
        item_asks.start(calls, features, &chats, self.control.bots_timeout());
        let mut new_groups = OneRead::<NewGroupsRead>::default();
        new_groups.start(calls, features, &chats, self.control.bots_timeout());
        let interval = if features.terminal_screen { TERMINALS_INTERVAL } else { LIST_INTERVAL };
        let mut listed_at = Instant::now();
        let mut list_again_at = listed_at + interval;
        let mut reads = Reads::new();
        let mut backgrounds = Reads::new();
        let mut read_again = tokio::time::interval(REQUESTS_INTERVAL);
        let mut asking: Vec<String> = Vec::new();
        let mut prompts = PromptWatchers::new(calls.clone(), self.terminals.clone(), self.turns.clone());
        loop {
            let mut changed = None;
            let mut is_time_to_read = false;
            let mut is_catching_up = false;
            tokio::select! {
                event = next_status(&mut statuses) => {
                    let event = event?;
                    if event["type"] == "end" {
                        return Err(CallFailure::Disconnected);
                    }
                    if chats.apply(&event) {
                        list_again_at = list_again_at.min(listed_at + LIST_SPACING);
                    }
                    changed = event["session"]["sessionId"].as_str().map(str::to_owned);
                }
                () = tokio::time::sleep_until(list_again_at) => {
                    if statuses.is_none() {
                        statuses = follow_statuses(calls, &mut chats).await?;
                    }
                    list_with_transcripts(calls, &mut chats, transcripts).await?;
                    listed_at = Instant::now();
                    list_again_at = listed_at + interval;
                    bots.start_if_due(calls, &chats, self.control.bots_max_age(), self.control.bots_timeout());
                    new_groups.start(calls, features, &chats, self.control.bots_timeout());
                }
                read = new_groups.next() => {
                    if let Ok(read) = read {
                        chats.set_new_groups(read);
                    }
                    if new_groups.is_outdated {
                        new_groups.start(calls, features, &chats, self.control.bots_timeout());
                    }
                }
                (asked_at, folder_chats, list) = bots.next() => {
                    if let Ok(_) | Err(CallFailure::Refused(_)) = &list {
                        chats.set_bots(asked_at, folder_chats, list.as_ref().ok());
                        self.state().unread_at_start.get_or_insert_with(|| chats.bots_with_chats().into_iter().collect());
                        item_asks.start(calls, features, &chats, self.control.bots_timeout());
                        // 問的途中資料夾工作區的對話變了,接著再問。
                        bots.start_if_due(calls, &chats, Duration::MAX, self.control.bots_timeout());
                    }
                }
                read = item_asks.next() => {
                    if let Some(unread) = &mut self.state().unread_at_start {
                        for (bot, _) in read.iter().filter(|(_, asked)| asked.is_some()) {
                            is_catching_up |= unread.remove(bot);
                        }
                    }
                    for (bot, asked) in read {
                        chats.set_item_asks(bot, asked);
                    }
                }
                (session_id, is_outdated, requests) = reads.next() => {
                    if is_outdated {
                        changed = Some(session_id.clone());
                    }
                    chats.set_requests(session_id, requests);
                }
                (session_id, is_outdated, background) = backgrounds.next() => {
                    chats.set_background(&session_id, background);
                    if is_outdated {
                        backgrounds.start(session_id, |id| read_background(calls, id));
                    }
                }
                (pane_key, prompt) = prompts.next() => {
                    if prompt == TerminalPrompt::Reading {
                        list_again_at = list_again_at.min(Instant::now() + LIST_SPACING);
                    }
                    chats.set_prompt(pane_key, prompt);
                }
                () = self.list_again.notified() => {
                    list_again_at = list_again_at.min(Instant::now() + LIST_SPACING);
                    item_asks.start(calls, features, &chats, self.control.bots_timeout());
                }
                _ = read_again.tick() => is_time_to_read = true,
                Ok(()) = answering.changed() => chats.stop_answering(),
            }
            let still_asking = chats.asking();
            let awaiting = chats.awaiting_answer();
            for session_id in &still_asking {
                if is_time_to_read || changed.as_ref() == Some(session_id) || !asking.contains(session_id) {
                    let awaited = awaiting.get(session_id).cloned().flatten();
                    reads.start(session_id.clone(), |id| read_requests(calls, id, awaited));
                }
            }
            if is_time_to_read {
                item_asks.start(calls, features, &chats, self.control.bots_timeout());
            }
            for session_id in chats.backgrounds_due(is_time_to_read) {
                backgrounds.start(session_id, |id| read_background(calls, id));
            }
            asking = still_asking;
            prompts.watch_only(&chats.asking_terminals());
            self.state().bots = chats.known_bots();
            self.state().update(&chats, is_catching_up);
        }
    }

    fn chat(&self, target: &ActTarget) -> Result<(OrcaCalls, SourceSession, String), ActFailure> {
        let state = self.state();
        let Some(Current::Listed { sessions, calls, .. }) = &state.current else {
            return Err(ActFailure::Unavailable);
        };
        let mut sessions = sessions.iter();
        let session = sessions.find(|session| session.key == target.session && session.conversation == target.conversation);
        let session = session.ok_or(ActFailure::Changed)?;
        let id = session.conversation.clone().ok_or(ActFailure::Changed)?;
        Ok((calls.clone(), session.clone(), id))
    }

    fn running_permission_mode(&self, conversation: &str) -> Option<String> {
        match &self.state().current {
            Some(Current::Listed { running_permission_modes, .. }) => running_permission_modes.get(conversation).cloned(),
            _ => None,
        }
    }

    async fn terminal_of(&self, target: &ActTarget) -> Result<(OrcaCalls, String, AgentStatus), ActFailure> {
        let (calls, features) = match &self.state().current {
            Some(Current::Listed { calls, features, .. }) => (calls.clone(), *features),
            _ => return Err(ActFailure::Unavailable),
        };
        let mut chats = Chats::new(features);
        list(&calls, &mut chats).await.map_err(|_| ActFailure::Unavailable)?;
        let session = chats.sessions().into_iter().find(|session| session.key == target.session);
        let session = session
            .filter(|session| target.conversation.is_none() || session.conversation == target.conversation)
            .ok_or(ActFailure::Changed)?;
        if !session.capabilities.contains(&AgentCapability::Terminal) {
            return Err(ActFailure::Unsupported);
        }
        let pane_key = chats.pane_key(&session.key).ok_or(ActFailure::Changed)?.to_owned();
        Ok((calls, pane_key, session.status))
    }

    fn awaits_answer(&self, conversation: &str) -> bool {
        matches!(&self.state().current, Some(Current::Listed { awaiting_answer, .. }) if awaiting_answer.contains_key(conversation))
    }

    fn awaits_answer_to(&self, conversation: &str, question: &str) -> bool {
        let state = self.state();
        let Some(Current::Listed { awaiting_answer, .. }) = &state.current else {
            return false;
        };
        awaiting_answer.get(conversation).is_some_and(|awaited| awaited.as_deref() == Some(question))
    }

    async fn act_now(self, target: ActTarget, action: Action, key: String) -> ActResult {
        let (calls, features, takes_answers) = match &self.state().current {
            Some(Current::Listed {
                calls,
                features,
                takes_answers,
                ..
            }) => (calls.clone(), *features, takes_answers.clone()),
            _ => return Err(ActFailure::Unavailable),
        };
        let mut chats = Chats::new(features);
        chats.set_new_groups(self.state().new_groups.clone());
        if !*takes_answers.borrow() {
            chats.stop_answering();
        }
        list(&calls, &mut chats).await.map_err(|_| ActFailure::Unavailable)?;
        // 項目上的提問不在這份清單裡:這裡只認對話還在,問題由 `items` 自己核對。
        if let Action::Answer { request, revision, answer } = &action
            && items::is_item(request)
        {
            let is_listed = chats
                .sessions()
                .iter()
                .any(|session| session.key == target.session && session.conversation == target.conversation);
            if !is_listed {
                return Err(ActFailure::Changed);
            }
            let result = items::answer(&calls, request, revision, answer, &key, features.dedupes_item_replies).await;
            self.list_again.notify_one();
            return result;
        }
        let session = capable(&chats, &target, &action)?;
        if let Some(pane_key) = chats.pane_key(&session.key) {
            let result = self.act_in_terminal(&calls, features, pane_key, &target, &action).await;
            self.list_again.notify_one();
            return result;
        }
        let posts_to_group = session.capabilities.contains(&AgentCapability::PostToGroup);
        let id = session.conversation.ok_or(ActFailure::Changed)?;
        match action {
            Action::Send { text } if posts_to_group => groups::post(&calls, &id, &text, &[], &key, |member| self.awaits_answer(member)).await,
            Action::SendAttached { text, attachments } if posts_to_group => {
                let outgoing = attachments::hand_over(&calls, &id, &text, &attachments).await?;
                groups::post(&calls, &id, &outgoing.text, &outgoing.images, &key, |member| self.awaits_answer(member)).await
            }
            Action::Send { .. } | Action::SendAttached { .. } if self.awaits_answer(&id) => Err(ActFailure::Refused(AWAITS_ANSWER.to_owned())),
            Action::Send { text } => actions::send(&calls, &id, &text, &[], &key).await,
            Action::SendAttached { text, attachments } => {
                let outgoing = attachments::hand_over(&calls, &id, &text, &attachments).await?;
                // 傳檔要時間,這期間 Agent 可能開始提問。
                if self.awaits_answer(&id) {
                    return Err(ActFailure::Refused(AWAITS_ANSWER.to_owned()));
                }
                actions::send(&calls, &id, &outgoing.text, &outgoing.images, &key).await
            }
            Action::Stop => actions::stop(&calls, &id, &key).await,
            Action::Answer { request, revision, answer } if self.awaits_answer_to(&id, &request) => {
                answers::answer_by_message(&calls, &id, &request, &revision, &answer, &key).await
            }
            Action::Answer { request, revision, answer } => {
                let result = answers::answer(&calls, &id, &request, &revision, &answer, &key).await;
                if result == Err(ActFailure::Unsupported) {
                    takes_answers.send_replace(false);
                }
                result
            }
        }
    }

    async fn act_in_terminal(&self, calls: &OrcaCalls, features: OrcaFeatures, pane_key: &str, target: &ActTarget, action: &Action) -> ActResult {
        let turn = self.turns.of(pane_key);
        let mut answers = tokio::time::timeout(TURN_TIMEOUT, turn.lock())
            .await
            .map_err(|_| ActFailure::Refused(BUSY.to_owned()))?;
        for access in [TerminalAccess::View, TerminalAccess::Control] {
            let terminal = self.terminals.attach(calls, pane_key.to_owned(), access, None);
            tokio::time::timeout(OPEN_TIMEOUT, terminal.opened())
                .await
                .unwrap_or(Err(ActFailure::Unavailable))?;
            let mut chats = Chats::new(features);
            list(calls, &mut chats).await.map_err(|_| ActFailure::Unavailable)?;
            let session = capable(&chats, target, action)?;
            let agent = chats.terminal_agent(&session.key).ok_or(ActFailure::Unsupported)?;
            let step = match action {
                Action::Answer { request, revision, answer } => TerminalAction::Answer {
                    is_current: self.is_asking(target, request),
                    revision,
                    answer,
                },
                Action::Send { text } => TerminalAction::Send { text },
                // 終端機對話沒有 attach,上面的 capable 就擋掉了。
                Action::SendAttached { .. } => return Err(ActFailure::Unsupported),
                Action::Stop => TerminalAction::Stop,
            };
            if let Performed::Done(result) = terminal_agent::perform(terminal, agent, session.status, &step).await {
                if matches!((action, &result), (Action::Answer { .. }, Ok(Outcome::Confirmed))) {
                    *answers += 1;
                }
                return result;
            }
        }
        Err(ActFailure::Unavailable)
    }

    fn is_asking(&self, target: &ActTarget, request: &str) -> bool {
        let state = self.state();
        let Some(Current::Listed { sessions, .. }) = &state.current else {
            return false;
        };
        let session = sessions.iter().find(|session| session.key == target.session);
        session.is_some_and(|session| session.requests.iter().any(|asked| asked.key == request))
    }

    fn conversation(&self, id: &str) -> Result<(String, Found), SourceFailure> {
        match &self.state().current {
            Some(Current::Listed {
                sessions,
                calls,
                features,
                transcripts,
                ..
            }) => {
                let readable = |session: &&SourceSession| session.capabilities.contains(&AgentCapability::Read);
                let listed = sessions.iter().filter(readable).find(|session| session.conversation.as_deref() == Some(id));
                listed
                    .map(|session| {
                        let found = if is_terminal(&session.key) {
                            Found::Terminal(TerminalConversation {
                                calls: calls.clone(),
                                features: *features,
                                access: transcripts.clone(),
                                key: session.key.clone(),
                                id: id.to_owned(),
                                context_poll: self.control.context_poll(),
                            })
                        } else {
                            Found::Chat(Conversation::new(calls.clone(), id, features.suggests))
                        };
                        (session.key.clone(), found)
                    })
                    .ok_or(SourceFailure::Conversation(TranscriptFailure::NotAllowed))
            }
            _ => Err(SourceFailure::Unavailable),
        }
    }
}

fn capable(chats: &Chats, target: &ActTarget, action: &Action) -> Result<SourceSession, ActFailure> {
    let session = chats.sessions().into_iter().find(|session| session.key == target.session);
    let session = session
        .filter(|session| session.conversation == target.conversation)
        .ok_or(ActFailure::Changed)?;
    if session.offers(action.capabilities()) {
        Ok(session)
    } else {
        Err(ActFailure::Unsupported)
    }
}

async fn follow_statuses(calls: &OrcaCalls, chats: &mut Chats) -> Result<Option<Subscription>, CallFailure> {
    chats.forget_statuses();
    let mut statuses = calls.subscribe("agentSession.subscribeStatus", Value::Null, |_| None);
    loop {
        match statuses.next().await {
            Ok(event) if chats.apply(&event) && !is_naming_only(&event) => return Ok(Some(statuses)),
            Ok(_) => {}
            Err(CallFailure::Refused(code)) if code == CHATS_NOT_OPENED => return Ok(None),
            Err(failure) => return Err(failure),
        }
    }
}

async fn next_status(statuses: &mut Option<Subscription>) -> Reply {
    match statuses {
        Some(statuses) => statuses.next().await,
        None => std::future::pending().await,
    }
}

async fn list_with_transcripts(calls: &OrcaCalls, chats: &mut Chats, transcripts: &TranscriptAccess) -> Result<(), CallFailure> {
    let readable = chats.readable_terminals();
    list(calls, chats).await?;
    let _ = find_transcripts(calls, chats, transcripts).await;
    let is_out_of_step = readable
        .iter()
        .any(|(key, conversation)| chats.transcript(key, conversation) == Err(TranscriptStreamEnd::Unreadable));
    if is_out_of_step {
        list(calls, chats).await?;
        let _ = find_transcripts(calls, chats, transcripts).await;
    }
    Ok(())
}

pub(super) async fn list(calls: &OrcaCalls, chats: &mut Chats) -> Result<(), CallFailure> {
    let list = calls.call("agent.list", serde_json::json!({})).await?;
    if !chats.set_rows(&list) {
        return Err(CallFailure::NoAnswer);
    }
    if !chats.has_group_members() {
        return Ok(());
    }
    // 問不到群組只影響群組發言;其他對話照常。
    match groups::rooms(calls).await {
        Ok(rooms) => chats.set_rooms(rooms),
        Err(CallFailure::Refused(_) | CallFailure::NoAnswer) => chats.forget_member_counts(),
        Err(failure @ (CallFailure::NotSent | CallFailure::Disconnected)) => return Err(failure),
    }
    Ok(())
}

fn unavailable(failure: ConnectFailure) -> Unavailable {
    match failure {
        ConnectFailure::NotRunning => Unavailable::NotRunning,
        ConnectFailure::PairingRejected | ConnectFailure::NotMobile => Unavailable::ReconnectRequired,
        ConnectFailure::Incompatible => Unavailable::UnsupportedVersion,
    }
}

impl AgentSource for OrcaSource {
    fn is_pending(&self) -> bool {
        self.control.is_configured()
    }

    fn presence(&self) -> BoxFuture<'static, SourcePresence> {
        self.control.clone().presence().boxed()
    }

    fn id(&self) -> &str {
        ID
    }

    fn name(&self) -> &str {
        NAME
    }

    fn watch(&self) -> BoxStream<'static, SourceChange> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut state = self.state();
        if let Some(current) = &state.current {
            let _ = sender.send(current.announcement());
        }
        state.watchers.push(sender);
        unfold(receiver, |mut receiver| async move { receiver.recv().await.map(|change| (change, receiver)) }).boxed()
    }

    fn read(&self, conversation: &str, request: ReadRequest) -> BoxFuture<'static, Result<Reading, SourceFailure>> {
        let found = self.conversation(conversation);
        let (source, id) = (self.clone(), conversation.to_owned());
        async move {
            let (key, conversation) = found?;
            let (page, updates) = match conversation {
                Found::Chat(conversation) => conversation.read(request).await?,
                Found::Terminal(conversation) => conversation.read(request).await?,
            };
            Ok(Reading {
                page,
                updates: until_gone(updates, move || source.watch(), id, Some(key)),
            })
        }
        .boxed()
    }

    fn is_between_agents(&self, conversation: &str) -> BoxFuture<'static, bool> {
        let found = self.conversation(conversation);
        async move {
            match found {
                Ok((_, Found::Chat(conversation))) => conversation.is_between_agents().await,
                _ => false,
            }
        }
        .boxed()
    }

    fn act(&self, target: ActTarget, action: Action, key: &str) -> BoxFuture<'static, ActResult> {
        self.acts.run(key, self.clone().act_now(target, action, key.to_owned()))
    }

    fn request_end(&self, target: &ActTarget, request: &str) -> BoxFuture<'static, Option<RequestEnd>> {
        let calls = match &self.state().current {
            Some(Current::Listed { calls, .. }) if !is_terminal(&target.session) => Some(calls.clone()),
            _ => None,
        };
        let (conversation, request) = (target.conversation.clone(), request.to_owned());
        async move {
            let calls = calls?;
            if items::is_item(&request) {
                return items::request_end(&calls, &request).await;
            }
            answers::request_end(&calls, &conversation?, &request).await
        }
        .boxed()
    }

    fn terminals(&self) -> Option<&dyn AgentTerminals> {
        Some(self)
    }

    fn creating(&self) -> Option<&dyn AgentCreating> {
        Some(self)
    }

    fn usage(&self) -> Option<&dyn AgentUsage> {
        Some(self)
    }

    fn controls(&self) -> Option<&dyn AgentControlling> {
        Some(self)
    }
}

impl AgentControlling for OrcaSource {
    fn controls(&self, target: ActTarget) -> BoxFuture<'static, Result<Option<AgentControlsState>, ActFailure>> {
        let source = self.clone();
        async move {
            if is_terminal(&target.session) {
                return Ok(None);
            }
            let (calls, session, id) = source.chat(&target)?;
            let options = controls::read(&calls, &id).await?;
            let running = source.running_permission_mode(&id);
            Ok(Some(controls::shown(&options, session.agent.as_deref(), running.as_deref())))
        }
        .boxed()
    }

    fn switch(&self, target: ActTarget, control: AgentSwitchControl, value: &str, key: &str) -> BoxFuture<'static, Result<SwitchEnd, ActFailure>> {
        let (source, value, key) = (self.clone(), value.to_owned(), key.to_owned());
        async move {
            let (calls, _, id) = source.chat(&target)?;
            controls::switch(&calls, &id, control, &value, &key, || source.running_permission_mode(&id)).await
        }
        .boxed()
    }
}

impl OrcaSource {
    fn connected(&self) -> Result<(OrcaCalls, OrcaFeatures), ActFailure> {
        match &self.state().current {
            Some(Current::Listed { calls, features, .. }) => Ok((calls.clone(), *features)),
            _ => Err(ActFailure::Unavailable),
        }
    }
}

impl AgentCreating for OrcaSource {
    fn projects(&self) -> BoxFuture<'static, Result<Vec<AgentSourceProject>, ActFailure>> {
        let connected = self.connected();
        async move { creating::projects(&connected?.0).await }.boxed()
    }

    fn options(&self, kind: AdeCreatableKind, agent: Option<String>, workspace: Option<String>) -> BoxFuture<'static, Result<CreateOptions, ActFailure>> {
        let connected = self.connected();
        async move {
            let (calls, features) = connected?;
            creating::options(&calls, features, kind, agent, workspace).await
        }
        .boxed()
    }

    fn add_project(&self, folder: &Path) -> BoxFuture<'static, Result<AddEnd, ActFailure>> {
        let (connected, folder) = (self.connected(), folder.to_owned());
        async move { creating::add_project(&connected?.0, &folder).await }.boxed()
    }

    fn create(&self, new: NewInSource, key: &str) -> BoxFuture<'static, Result<CreateEnd, ActFailure>> {
        let (connected, key, list_again) = (self.connected(), key.to_owned(), self.list_again.clone());
        let makes_group = matches!(new, NewInSource::BotGroup(_));
        async move {
            let (calls, features) = connected?;
            let created = creating::create(&calls, features, new, &key).await;
            if makes_group {
                list_again.notify_one();
            }
            created
        }
        .boxed()
    }
}

impl AgentUsage for OrcaSource {
    fn usage(&self, target: ActTarget) -> BoxFuture<'static, Result<SessionUsage, SourceFailure>> {
        let found = match &self.state().current {
            Some(Current::Listed { sessions, .. }) => sessions.iter().find(|session| session.key == target.session).cloned(),
            _ => None,
        };
        let conversation = target.conversation.as_deref().map(|id| self.conversation(id));
        async move {
            let (Some(session), Some(conversation)) = (found, conversation) else {
                return Ok(SessionUsage::default());
            };
            let Some(agent) = session.agent.as_deref().and_then(AgentKind::from_source) else {
                return Ok(SessionUsage::default());
            };
            match conversation?.1 {
                Found::Chat(chat) => usage::of_chat(chat.calls(), chat.session_id(), agent, session.runs_here).await,
                Found::Terminal(terminal) => {
                    let Some(path) = terminal.transcript_path().await?.filter(|_| session.runs_here) else {
                        return Ok(SessionUsage::default());
                    };
                    match agent {
                        AgentKind::Claude => usage::of_claude_terminal(&terminal.calls, &path).await,
                        AgentKind::Codex => usage::of_codex_terminal(&terminal.calls, &path).await,
                        _ => Ok(SessionUsage::default()),
                    }
                }
            }
        }
        .boxed()
    }
}

impl AgentTerminals for OrcaSource {
    fn restore_sizes(&self) -> BoxFuture<'static, ()> {
        let terminals = self.terminals.clone();
        async move { terminals.restore_all().await }.boxed()
    }

    fn attach(&self, target: ActTarget, access: TerminalAccess, viewport: Option<Viewport>) -> BoxFuture<'static, Result<AttachedTerminal, ActFailure>> {
        let source = self.clone();
        async move {
            let (calls, pane_key, _) = source.terminal_of(&target).await?;
            Ok(source.terminals.attach(&calls, pane_key, access, viewport))
        }
        .boxed()
    }

    fn turn(&self, target: ActTarget) -> BoxFuture<'static, Result<TerminalTurn, ActFailure>> {
        let source = self.clone();
        async move {
            let (_, pane_key, _) = source.terminal_of(&target).await?;
            let turn = tokio::time::timeout(TURN_TIMEOUT, source.turns.of(&pane_key).lock_owned()).await;
            let turn = turn.map_err(|_| ActFailure::Refused(BUSY.to_owned()))?;
            let (_, _, status) = source.terminal_of(&target).await?;
            Ok(TerminalTurn::holding(turn, Some(status)))
        }
        .boxed()
    }
}
