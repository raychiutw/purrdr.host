use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::future::BoxFuture;
use futures_util::stream::{BoxStream, StreamExt, unfold};
use purrdr_host_service::agent_source::{
    AgentSource, ConversationChange, ReadAt, ReadRequest, Reading, SourceChange, SourceFailure, SourceSession, Unavailable,
};
use purrdr_host_service::protocol::{AgentCapability, AgentStatus, ConversationPage, TranscriptStreamEnd};
use purrdr_host_service::transcript::TranscriptFailure;
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

#[derive(Debug, Clone)]
pub struct MemorySource {
    id: &'static str,
    name: &'static str,
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Presence {
    NotConfigured,
    Unavailable(Unavailable),
    Available,
}

#[derive(Debug)]
struct State {
    presence: Presence,
    sessions: Vec<SourceSession>,
    messages: HashMap<String, Vec<String>>,
    watchers: Vec<UnboundedSender<SourceChange>>,
    followers: Vec<(String, UnboundedSender<ConversationChange>)>,
    reads_hang: bool,
}

impl State {
    fn announcement(&self) -> SourceChange {
        match self.presence {
            Presence::NotConfigured => SourceChange::NotConfigured,
            Presence::Unavailable(why) => SourceChange::Unavailable(why),
            Presence::Available => SourceChange::Listed(self.sessions.clone()),
        }
    }

    fn announce(&mut self, change: SourceChange) {
        self.watchers.retain(|watcher| watcher.send(change.clone()).is_ok());
    }

    fn end_followers(&mut self, conversation: &str, why: TranscriptStreamEnd) {
        self.followers.retain(|(followed, follower)| {
            let ends = followed == conversation;
            if ends {
                let _ = follower.send(ConversationChange::Ended(why));
            }
            !ends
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
            for (_, follower) in self.followers.drain(..) {
                let _ = follower.send(ConversationChange::Ended(TranscriptStreamEnd::Unreadable));
            }
        }
        let change = self.announcement();
        self.announce(change);
    }
}

pub fn session(key: &str) -> SourceSession {
    SourceSession {
        key: key.to_owned(),
        conversation: Some(format!("conversation-{key}")),
        agent: Some("claude".to_owned()),
        status: AgentStatus::Idle,
        title: Some(format!("對話 {key}")),
        cwd: Some("/Users/demo/Projects/seed-list".to_owned()),
        session: None,
        capabilities: vec![AgentCapability::Read],
    }
}

impl MemorySource {
    pub fn new(id: &'static str, name: &'static str, sessions: Vec<SourceSession>) -> Arc<MemorySource> {
        Arc::new(MemorySource {
            id,
            name,
            state: Arc::new(Mutex::new(State {
                presence: Presence::Available,
                sessions,
                messages: HashMap::new(),
                watchers: Vec::new(),
                followers: Vec::new(),
                reads_hang: false,
            })),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn not_configured(&self) {
        self.state().move_to(Presence::NotConfigured);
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

    pub fn say(&self, conversation: &str, role: &str, text: &str) {
        let mut state = self.state();
        let messages = state.messages.entry(conversation.to_owned()).or_default();
        let message = message(messages.len() + 1, role, text);
        messages.push(message.clone());
        let page = ConversationPage {
            cursor: Some(messages.len().to_string()),
            ..page(false, vec![message])
        };
        state
            .followers
            .retain(|(followed, follower)| followed != conversation || follower.send(ConversationChange::Page(Box::new(page.clone()))).is_ok());
    }
}

fn message(number: usize, role: &str, text: &str) -> String {
    json!({"id": format!("m{number}"), "role": role, "date": format!("2026-12-23T01:00:{number:02}.000Z"), "isSidechain": false,
           "parts": [{"type": "text", "text": text}]})
    .to_string()
}

fn page(reset: bool, messages: Vec<String>) -> ConversationPage {
    ConversationPage {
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

impl AgentSource for MemorySource {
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
            cursor: (!is_older).then(|| messages.len().to_string()),
            older_cursor: ((reset || is_older) && range.start > 0).then(|| range.start.to_string()),
            ..page(reset, messages[range].to_vec())
        };
        let (sender, receiver) = unbounded_channel();
        state.followers.push((conversation.to_owned(), sender));
        Box::pin(std::future::ready(Ok(Reading {
            page,
            updates: received(receiver),
        })))
    }
}
