use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::future::BoxFuture;
use futures_util::stream::{BoxStream, StreamExt, unfold};
use purrdr_host_service::agent_source::{
    ActFailure, ActResult, ActTarget, Action, AddEnd, AgentControlling, AgentCreating, AgentSource, AgentUsage, Answer, ConversationChange, CreateEnd,
    CreateOptions, NewInSource, Outcome, ReadAt, ReadRequest, Reading, RequestEnd, SessionUsage, SourceChange, SourceFailure, SourcePresence, SourceSession,
    SwitchEnd, Unavailable,
};
use purrdr_host_service::agent_terminal::AgentTerminals;
use purrdr_host_service::protocol::{
    AdeCreatableKind, AdePairingCommands, AdeSetup, AdeState, AgentCapability, AgentControlsState, AgentSourceProject, AgentStatus, AgentSwitchControl,
    ConversationPage, ConversationProgress, ConversationSuggestion, TranscriptContext, TranscriptStreamEnd,
};
use purrdr_host_service::transcript::TranscriptFailure;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::memory_terminal::MemoryTerminal;

#[derive(Debug, Clone)]
pub struct MemorySource {
    id: &'static str,
    name: &'static str,
    state: Arc<Mutex<State>>,
    pub terminal: MemoryTerminal,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Presence {
    Connecting,
    NotConfigured,
    Unavailable(Unavailable),
    Available,
}

/// 這個工具能新增時怎麼回應。
#[derive(Debug, Clone)]
pub struct Creation {
    pub projects: Vec<AgentSourceProject>,
    pub options: CreateOptions,
    pub add: AddEnd,
    pub create: CreateEnd,
}

#[derive(Debug, Clone)]
struct Said {
    message: String,
    /// 看不懂 Agent 訊息的讀者收到的。
    otherwise: Option<String>,
}

#[derive(Debug)]
struct Follower {
    conversation: String,
    agent_messages: bool,
    sender: UnboundedSender<ConversationChange>,
}

#[derive(Debug)]
struct State {
    pairing_commands: Option<AdePairingCommands>,
    presence: Presence,
    sessions: Vec<SourceSession>,
    messages: HashMap<String, Vec<Said>>,
    /// 有這個對話的,`None` 是現在沒有建議。
    suggestions: HashMap<String, Option<String>>,
    watchers: Vec<UnboundedSender<SourceChange>>,
    followers: Vec<Follower>,
    reads_hang: bool,
    done: Vec<Action>,
    results: HashMap<String, Outcome>,
    outcome: Outcome,
    refusal: Option<String>,
    answered: Vec<(String, String, Answer)>,
    holds_changes: bool,
    answered_here: Vec<(String, String)>,
    result_gate: Option<Arc<Notify>>,
    controls: Option<AgentControlsState>,
    switching: Result<SwitchEnd, ActFailure>,
    switched: Vec<(AgentSwitchControl, String)>,
    creation: Option<Creation>,
    asked_options: Vec<(AdeCreatableKind, Option<String>, Option<String>)>,
    added: Vec<PathBuf>,
    created: Vec<NewInSource>,
    usage: SessionUsage,
    usage_fails: bool,
    context: Option<TranscriptContext>,
}

impl State {
    fn announcement(&self) -> SourceChange {
        match self.presence {
            Presence::Connecting | Presence::NotConfigured => SourceChange::NotConfigured,
            Presence::Unavailable(why) => SourceChange::Unavailable(why),
            Presence::Available => SourceChange::Listed(self.sessions.clone()),
        }
    }

    fn announce(&mut self, change: SourceChange) {
        self.watchers.retain(|watcher| watcher.send(change.clone()).is_ok());
    }

    fn end_followers(&mut self, conversation: &str, why: TranscriptStreamEnd) {
        self.followers.retain(|follower| {
            let ends = follower.conversation == conversation;
            if ends {
                let _ = follower.sender.send(ConversationChange::Ended(why));
            }
            !ends
        });
    }

    fn tell_newest(&mut self, conversation: &str) {
        let messages = &self.messages[conversation];
        let newest = &messages[messages.len() - 1..];
        self.followers.retain(|follower| {
            let page = ConversationPage {
                cursor: Some(messages.len().to_string()),
                ..page(false, readable(newest, follower.agent_messages))
            };
            follower.conversation != conversation || follower.sender.send(ConversationChange::Page(Box::new(page))).is_ok()
        });
    }

    fn leave_conversation(&mut self, key: &str, next: Option<&SourceSession>) {
        let left = self.sessions.iter().find(|known| known.key == key).and_then(|known| known.conversation.clone());
        let Some(left) = left.filter(|left| next.is_none_or(|next| next.conversation.as_ref() != Some(left))) else {
            return;
        };
        let why = if next.is_some() {
            TranscriptStreamEnd::Replaced
        } else {
            TranscriptStreamEnd::Absent
        };
        self.end_followers(&left, why);
    }

    fn move_to(&mut self, presence: Presence) {
        self.presence = presence;
        if presence != Presence::Available {
            for Follower { sender: follower, .. } in self.followers.drain(..) {
                let _ = follower.send(ConversationChange::Ended(TranscriptStreamEnd::Unreadable));
            }
        }
        let change = self.announcement();
        self.announce(change);
    }
}

impl State {
    fn resolve(&mut self, key: &str, request: &str, answer: Option<Answer>) {
        let session = self.sessions.iter_mut().find(|session| session.key == key).unwrap();
        session.requests.retain(|open| open.key != request);
        let session = session.clone();
        if let Some(answer) = answer {
            self.answered.push((key.to_owned(), request.to_owned(), answer));
        }
        if !self.holds_changes {
            self.announce(SourceChange::Changed(Box::new(session)));
        }
    }

    fn act(&mut self, target: &ActTarget, action: Action) -> ActResult {
        if self.presence != Presence::Available {
            return Err(ActFailure::Unavailable);
        }
        let session = self.sessions.iter().find(|session| session.key == target.session);
        let Some(session) = session.filter(|session| session.conversation == target.conversation) else {
            return Err(ActFailure::Changed);
        };
        if !session.offers(action.capabilities()) {
            return Err(ActFailure::Unsupported);
        }
        if let Some(reason) = &self.refusal {
            return Err(ActFailure::Refused(reason.clone()));
        }
        if let Action::Answer { request, revision, answer } = &action {
            let answered = self.answered.iter().find(|(key, known, _)| *key == target.session && known == request);
            if let Some((_, _, answer)) = answered {
                return Err(ActFailure::AnsweredElsewhere(Some(answer.clone())));
            }
            let open = session.requests.iter().find(|open| open.key == *request).ok_or(ActFailure::Gone)?;
            if open.revision != *revision {
                return Err(ActFailure::Changed);
            }
            let (request, answer) = (request.clone(), answer.clone());
            self.answered_here.push((target.session.clone(), request.clone()));
            self.resolve(&target.session, &request, Some(answer));
        }
        self.done.push(action);
        Ok(self.outcome)
    }
}

pub fn session(key: &str) -> SourceSession {
    SourceSession {
        key: key.to_owned(),
        conversation: Some(format!("conversation-{key}")),
        agent: Some("claude".to_owned()),
        status: AgentStatus::Idle,
        title: Some(format!("對話 {key}")),
        group_name: None,
        group_member_count: None,
        background_work: None,
        activity: None,
        chat_kind: None,
        cwd: Some("/Users/demo/Projects/seed-list".to_owned()),
        runs_here: true,
        session: None,
        agent_session_id: None,
        has_ended: false,
        capabilities: vec![AgentCapability::Read],
        requests: Vec::new(),
    }
}

impl MemorySource {
    /// 有設定、還在連線:還沒回報清單。
    pub fn connecting(&self) {
        self.state.lock().unwrap().move_to(Presence::Connecting);
    }

    pub fn new(id: &'static str, name: &'static str, sessions: Vec<SourceSession>) -> Arc<MemorySource> {
        Arc::new(MemorySource {
            id,
            name,
            terminal: MemoryTerminal::default(),
            state: Arc::new(Mutex::new(State {
                pairing_commands: None,
                presence: Presence::Available,
                sessions,
                messages: HashMap::new(),
                suggestions: HashMap::new(),
                watchers: Vec::new(),
                followers: Vec::new(),
                reads_hang: false,
                done: Vec::new(),
                results: HashMap::new(),
                outcome: Outcome::Confirmed,
                refusal: None,
                answered: Vec::new(),
                holds_changes: false,
                answered_here: Vec::new(),
                result_gate: None,
                controls: None,
                switching: Ok(SwitchEnd::InEffect),
                switched: Vec::new(),
                creation: None,
                asked_options: Vec::new(),
                added: Vec::new(),
                created: Vec::new(),
                usage: SessionUsage::default(),
                usage_fails: false,
                context: None,
            })),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn not_configured(&self) {
        self.state().move_to(Presence::NotConfigured);
    }

    pub fn is_paired_with(&self, create_link: &str, connect: &str) {
        self.state().pairing_commands = Some(AdePairingCommands {
            create_link: create_link.to_owned(),
            connect: connect.to_owned(),
        });
    }

    pub fn unavailable(&self, why: Unavailable) {
        self.state().move_to(Presence::Unavailable(why));
    }

    pub fn available(&self, sessions: Vec<SourceSession>) {
        let mut state = self.state();
        let keys: Vec<String> = state.sessions.iter().map(|known| known.key.clone()).collect();
        for key in keys {
            state.leave_conversation(&key, sessions.iter().find(|session| session.key == key));
        }
        state.sessions = sessions;
        state.move_to(Presence::Available);
    }

    pub fn change(&self, session: SourceSession) {
        let mut state = self.state();
        state.leave_conversation(&session.key, Some(&session));
        state.sessions.retain(|known| known.key != session.key);
        state.sessions.push(session.clone());
        state.announce(SourceChange::Changed(Box::new(session)));
    }

    pub fn remove(&self, key: &str) {
        let mut state = self.state();
        state.leave_conversation(key, None);
        state.sessions.retain(|known| known.key != key);
        state.announce(SourceChange::Removed { key: key.to_owned() });
    }

    pub fn hang_reads(&self) {
        self.state().reads_hang = true;
    }

    pub fn done(&self) -> Vec<Action> {
        self.state().done.clone()
    }

    pub fn act_with(&self, outcome: Outcome) {
        self.state().outcome = outcome;
    }

    pub fn refuse(&self, reason: &str) {
        self.state().refusal = Some(reason.to_owned());
    }

    /// 這個工具自己管每段對話的設定;沒有呼叫過的由主機讀終端機。
    pub fn manage_controls(&self, controls: AgentControlsState) {
        self.state().controls = Some(controls);
    }

    pub fn switch_with(&self, end: Result<SwitchEnd, ActFailure>) {
        self.state().switching = end;
    }

    pub fn switched(&self) -> Vec<(AgentSwitchControl, String)> {
        self.state().switched.clone()
    }

    /// 沒有呼叫過的不能在裡面新增。
    pub fn create_with(&self, creation: Creation) {
        self.state().creation = Some(creation);
    }

    pub fn asked_options(&self) -> Vec<(AdeCreatableKind, Option<String>, Option<String>)> {
        self.state().asked_options.clone()
    }

    pub fn added(&self) -> Vec<PathBuf> {
        self.state().added.clone()
    }

    pub fn created(&self) -> Vec<NewInSource> {
        self.state().created.clone()
    }

    fn creation(&self) -> Result<Creation, ActFailure> {
        let state = self.state();
        match state.presence {
            Presence::Available => state.creation.clone().ok_or(ActFailure::Unsupported),
            _ => Err(ActFailure::Unavailable),
        }
    }

    /// 之後問用量都沒有回答。
    pub fn fail_usage(&self) {
        self.state().usage_fails = true;
    }

    /// 沒有呼叫過的沒有用量可回報。
    pub fn use_plan(&self, usage: SessionUsage) {
        self.state().usage = usage;
    }

    pub fn fill_context(&self, tokens: i64, limit: Option<i64>) {
        self.state().context = Some(TranscriptContext { tokens, limit });
    }

    pub fn hold_changes(&self) {
        self.state().holds_changes = true;
    }

    /// 動作照做、清單先變,結果等回傳的閘門放行才回。
    pub fn hold_results(&self) -> Arc<Notify> {
        self.state().result_gate.insert(Arc::default()).clone()
    }

    pub fn answer_on_computer(&self, session: &str, request: &str, answer: Answer) {
        self.state().resolve(session, request, Some(answer));
    }

    pub fn withdraw_request(&self, session: &str, request: &str) {
        self.state().resolve(session, request, None);
    }

    pub fn say(&self, conversation: &str, role: &str, text: &str) {
        let mut state = self.state();
        let messages = state.messages.entry(conversation.to_owned()).or_default();
        let message = message(messages.len() + 1, role, &json!({"type": "text", "text": text}));
        messages.push(Said {
            otherwise: Some(message.clone()),
            message,
        });
        state.tell_newest(conversation);
    }

    /// `part` 只給看得懂 Agent 訊息的讀者;其他的收到 `note`,沒有就什麼都不送。
    pub fn say_between_agents(&self, conversation: &str, role: &str, part: &Value, note: Option<&str>) {
        let mut state = self.state();
        let messages = state.messages.entry(conversation.to_owned()).or_default();
        let number = messages.len() + 1;
        messages.push(Said {
            message: message(number, role, part),
            otherwise: note.map(|note| message(number, role, &json!({"type": "note", "text": note}))),
        });
        state.tell_newest(conversation);
    }

    pub fn suggest(&self, conversation: &str, text: Option<&str>) {
        let mut state = self.state();
        let text = text.map(str::to_owned);
        state.suggestions.insert(conversation.to_owned(), text.clone());
        let page = ConversationPage {
            suggestion: Some(ConversationSuggestion { text }),
            ..page(false, Vec::new())
        };
        state
            .followers
            .retain(|follower| follower.conversation != conversation || follower.sender.send(ConversationChange::Page(Box::new(page.clone()))).is_ok());
    }

    /// 改寫 `conversation` 的最後一則;識別不變。
    pub fn rewrite_newest(&self, conversation: &str, role: &str, part: &Value) {
        let mut state = self.state();
        let messages = state.messages.get_mut(conversation).unwrap();
        let number = messages.len();
        messages[number - 1] = Said {
            message: message(number, role, part),
            otherwise: None,
        };
        state.tell_newest(conversation);
    }
}

fn readable(messages: &[Said], agent_messages: bool) -> Vec<String> {
    let readable = messages
        .iter()
        .filter_map(|said| if agent_messages { Some(&said.message) } else { said.otherwise.as_ref() });
    readable.cloned().collect()
}

fn message(number: usize, role: &str, part: &Value) -> String {
    json!({"id": format!("m{number}"), "role": role, "date": format!("2026-12-23T01:00:{number:02}.000Z"), "isSidechain": false,
           "parts": [part]})
    .to_string()
}

fn page(reset: bool, messages: Vec<String>) -> ConversationPage {
    ConversationPage {
        suggestion: None,
        reset,
        messages,
        cursor: None,
        older_cursor: None,
        metadata: None,
        progress: None,
    }
}

fn received<T: Send + 'static>(receiver: UnboundedReceiver<T>) -> BoxStream<'static, T> {
    unfold(receiver, |mut receiver| async move { receiver.recv().await.map(|item| (item, receiver)) }).boxed()
}

impl AgentControlling for MemorySource {
    fn controls(&self, _: ActTarget) -> BoxFuture<'static, Result<Option<AgentControlsState>, ActFailure>> {
        Box::pin(std::future::ready(Ok(self.state().controls.clone())))
    }

    /// 只有推理強度會真的改。
    fn switch(&self, _: ActTarget, control: AgentSwitchControl, value: &str, _: &str) -> BoxFuture<'static, Result<SwitchEnd, ActFailure>> {
        let mut state = self.state();
        let result = state.switching.clone();
        if result.is_ok() {
            state.switched.push((control, value.to_owned()));
            if let Some(controls) = state.controls.as_mut().filter(|_| control == AgentSwitchControl::Effort) {
                controls.effort.value = Some(value.to_owned());
            }
        }
        let gate = state.result_gate.clone();
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.notified().await;
            }
            result
        })
    }
}

impl AgentCreating for MemorySource {
    fn projects(&self) -> BoxFuture<'static, Result<Vec<AgentSourceProject>, ActFailure>> {
        Box::pin(std::future::ready(self.creation().map(|creation| creation.projects)))
    }

    fn options(
        &self,
        kind: AdeCreatableKind,
        agent: Option<String>,
        _model: Option<String>,
        workspace: Option<String>,
    ) -> BoxFuture<'static, Result<CreateOptions, ActFailure>> {
        self.state().asked_options.push((kind, agent, workspace));
        Box::pin(std::future::ready(self.creation().map(|creation| creation.options)))
    }

    fn add_project(&self, folder: &Path) -> BoxFuture<'static, Result<AddEnd, ActFailure>> {
        let creation = self.creation();
        if creation.is_ok() {
            self.state().added.push(folder.to_owned());
        }
        Box::pin(std::future::ready(creation.map(|creation| creation.add)))
    }

    fn create(&self, new: NewInSource, _: &str) -> BoxFuture<'static, Result<CreateEnd, ActFailure>> {
        let creation = self.creation();
        if creation.is_ok() {
            self.state().created.push(new);
        }
        Box::pin(std::future::ready(creation.map(|creation| creation.create)))
    }
}

impl AgentUsage for MemorySource {
    fn usage(&self, _: ActTarget) -> BoxFuture<'static, Result<SessionUsage, SourceFailure>> {
        let state = self.state();
        let usage = if state.usage_fails {
            Err(SourceFailure::Unavailable)
        } else {
            Ok(state.usage.clone())
        };
        Box::pin(std::future::ready(usage))
    }
}

impl AgentSource for MemorySource {
    fn presence(&self) -> BoxFuture<'static, SourcePresence> {
        let presence = SourcePresence {
            pairing_commands: self.state().pairing_commands.clone(),
            ..SourcePresence::new(AdeState::Unknown, None, AdeSetup::Manual)
        };
        Box::pin(std::future::ready(presence))
    }

    fn usage(&self) -> Option<&dyn AgentUsage> {
        Some(self)
    }

    fn creating(&self) -> Option<&dyn AgentCreating> {
        Some(self)
    }

    fn controls(&self) -> Option<&dyn AgentControlling> {
        Some(self)
    }

    fn terminals(&self) -> Option<&dyn AgentTerminals> {
        Some(&self.terminal)
    }

    fn is_pending(&self) -> bool {
        self.state.lock().unwrap().presence == Presence::Connecting
    }

    fn id(&self) -> &str {
        self.id
    }

    fn name(&self) -> &str {
        self.name
    }

    fn watch(&self) -> BoxStream<'static, SourceChange> {
        let (sender, receiver) = unbounded_channel();
        let mut state = self.state();
        sender.send(state.announcement()).unwrap();
        state.watchers.push(sender);
        received(receiver)
    }

    fn read(&self, conversation: &str, request: ReadRequest) -> BoxFuture<'static, Result<Reading, SourceFailure>> {
        let mut state = self.state();
        if state.reads_hang {
            return Box::pin(std::future::pending());
        }
        if state.presence != Presence::Available {
            return Box::pin(std::future::ready(Err(SourceFailure::Unavailable)));
        }
        let Some(messages) = state.messages.get(conversation).cloned() else {
            return Box::pin(std::future::ready(Err(SourceFailure::Conversation(TranscriptFailure::Absent))));
        };
        let position = |cursor: &str| cursor.parse::<usize>().ok().filter(|position| *position <= messages.len());
        let latest = messages.len().saturating_sub(request.limit)..messages.len();
        let (reset, range) = match &request.at {
            ReadAt::Latest => (true, latest),
            ReadAt::After(cursor) => position(cursor).map_or((true, latest), |from| (false, from..messages.len())),
            ReadAt::Before(cursor) => position(cursor).map_or((true, latest), |to| (false, to.saturating_sub(request.limit)..to)),
        };
        let is_older = matches!(request.at, ReadAt::Before(_)) && !reset;
        let page = ConversationPage {
            suggestion: state
                .suggestions
                .get(conversation)
                .filter(|_| !is_older)
                .map(|text| ConversationSuggestion { text: text.clone() }),
            cursor: (!is_older).then(|| messages.len().to_string()),
            older_cursor: ((reset || is_older) && range.start > 0).then(|| range.start.to_string()),
            progress: state.context.clone().map(|context| ConversationProgress {
                context: Some(context),
                todos: None,
                todos_known: None,
                permission_mode: None,
                observed_permission_modes: None,
            }),
            ..page(reset, readable(&messages[range], request.agent_messages))
        };
        let (sender, receiver) = unbounded_channel();
        state.followers.push(Follower {
            conversation: conversation.to_owned(),
            agent_messages: request.agent_messages,
            sender,
        });
        Box::pin(std::future::ready(Ok(Reading {
            page,
            updates: received(receiver),
        })))
    }

    fn act(&self, target: ActTarget, action: Action, key: &str) -> BoxFuture<'static, ActResult> {
        let mut state = self.state();
        let result = match state.results.get(key) {
            Some(outcome) => Ok(*outcome),
            None => state.act(&target, action),
        };
        if let Ok(outcome) = result {
            state.results.insert(key.to_owned(), outcome);
        }
        let gate = state.result_gate.clone();
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.notified().await;
            }
            result
        })
    }

    fn request_end(&self, target: &ActTarget, request: &str) -> BoxFuture<'static, Option<RequestEnd>> {
        let state = self.state();
        let is_this = |session: &String, known: &String| *session == target.session && known == request;
        let end = if state.answered_here.iter().any(|(session, known)| is_this(session, known)) {
            RequestEnd::AnsweredHere
        } else if state.answered.iter().any(|(session, known, _)| is_this(session, known)) {
            RequestEnd::AnsweredElsewhere
        } else {
            RequestEnd::Gone
        };
        let session = state.sessions.iter().find(|session| session.key == target.session);
        let is_open = session.is_some_and(|session| session.requests.iter().any(|open| open.key == request));
        Box::pin(std::future::ready((state.presence == Presence::Available && !is_open).then_some(end)))
    }
}
