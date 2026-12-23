use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::{BoxStream, unfold};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::calls::{CallFailure, OrcaCalls};
use super::chats::Chats;
use super::conversation::Conversation;
use super::link::ConnectFailure;
use super::supervisor::{OrcaConnection, OrcaControl, OrcaState};
use crate::agent_source::{
    ActFailure, ActResult, ActTarget, Action, AgentSource, ReadRequest, Reading, SourceChange, SourceFailure, SourceSession, Unavailable,
};
use crate::source_updates::until_gone;
use crate::transcript::TranscriptFailure;

pub(super) const ID: &str = "orca";
const NAME: &str = "Orca";
const LIST_INTERVAL: Duration = Duration::from_secs(30);
const LIST_SPACING: Duration = Duration::from_millis(300);
const RETRY_AFTER: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct OrcaSource {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    current: Option<Current>,
    watchers: Vec<mpsc::UnboundedSender<SourceChange>>,
}

enum Current {
    NotConfigured,
    Unavailable(Unavailable),
    Listed { sessions: Vec<SourceSession>, calls: OrcaCalls },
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

    fn update(&mut self, sessions: Vec<SourceSession>) {
        let Some(Current::Listed { sessions: known, .. }) = &mut self.current else {
            return;
        };
        let previous = std::mem::replace(known, sessions.clone());
        for gone in previous.iter().filter(|session| sessions.iter().all(|kept| kept.key != session.key)) {
            self.announce(&SourceChange::Removed { key: gone.key.clone() });
        }
        for session in sessions {
            if !previous.contains(&session) {
                self.announce(&SourceChange::Changed(Box::new(session)));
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
    pub fn start(control: &OrcaControl) -> (Arc<OrcaSource>, tokio::task::JoinHandle<()>) {
        let source = OrcaSource { state: Arc::default() };
        let following = tokio::spawn(source.clone().follow(control.connection()));
        (Arc::new(source), following)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn follow(self, mut connection: watch::Receiver<OrcaConnection>) {
        loop {
            let OrcaConnection { state, calls } = connection.borrow_and_update().clone();
            match (state, calls) {
                (OrcaState::Connected(features), Some(calls)) if features.chats => {
                    tokio::select! {
                        () = self.follow_chats(&calls) => {}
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

    async fn follow_chats(&self, calls: &OrcaCalls) {
        while !calls.is_closed() {
            let why = match self.list_chats(calls).await {
                CallFailure::Disconnected if calls.is_closed() => return,
                CallFailure::Refused(code) if code == "method_not_found" => Unavailable::UnsupportedVersion,
                _ => Unavailable::NotRunning,
            };
            self.state().move_to(Current::Unavailable(why));
            tokio::time::sleep(RETRY_AFTER).await;
        }
    }

    async fn list_chats(&self, calls: &OrcaCalls) -> CallFailure {
        match self.try_list_chats(calls).await {
            Ok(never) => match never {},
            Err(failure) => failure,
        }
    }

    async fn try_list_chats(&self, calls: &OrcaCalls) -> Result<std::convert::Infallible, CallFailure> {
        let mut statuses = calls.subscribe("agentSession.subscribeStatus", Value::Null, |_| None);
        let mut chats = Chats::default();
        while !chats.apply(&statuses.next().await?) {}
        list(calls, &mut chats).await?;
        self.state().move_to(Current::Listed {
            sessions: chats.sessions(),
            calls: calls.clone(),
        });
        let mut listed_at = Instant::now();
        let mut list_again_at = listed_at + LIST_INTERVAL;
        loop {
            tokio::select! {
                event = statuses.next() => {
                    let event = event?;
                    if event["type"] == "end" {
                        return Err(CallFailure::Disconnected);
                    }
                    if chats.apply(&event) {
                        list_again_at = list_again_at.min(listed_at + LIST_SPACING);
                    }
                }
                () = tokio::time::sleep_until(list_again_at) => {
                    list(calls, &mut chats).await?;
                    listed_at = Instant::now();
                    list_again_at = listed_at + LIST_INTERVAL;
                }
            }
            self.state().update(chats.sessions());
        }
    }

    fn conversation(&self, id: &str) -> Result<(String, Conversation), SourceFailure> {
        match &self.state().current {
            Some(Current::Listed { sessions, calls }) => {
                let listed = sessions.iter().find(|session| session.conversation.as_deref() == Some(id));
                listed
                    .map(|session| (session.key.clone(), Conversation::new(calls.clone(), id)))
                    .ok_or(SourceFailure::Conversation(TranscriptFailure::NotAllowed))
            }
            _ => Err(SourceFailure::Unavailable),
        }
    }
}

async fn list(calls: &OrcaCalls, chats: &mut Chats) -> Result<(), CallFailure> {
    let list = calls.call("agent.list", serde_json::json!({})).await?;
    if chats.set_rows(&list) { Ok(()) } else { Err(CallFailure::NoAnswer) }
}

fn unavailable(failure: ConnectFailure) -> Unavailable {
    match failure {
        ConnectFailure::NotRunning => Unavailable::NotRunning,
        ConnectFailure::PairingRejected | ConnectFailure::NotMobile => Unavailable::ReconnectRequired,
        ConnectFailure::Incompatible => Unavailable::UnsupportedVersion,
    }
}

impl AgentSource for OrcaSource {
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
            let (page, updates) = conversation.read(request).await?;
            Ok(Reading {
                page,
                updates: until_gone(updates, move || source.watch(), id, Some(key)),
            })
        }
        .boxed()
    }

    fn act(&self, _target: ActTarget, _action: Action, _key: &str) -> BoxFuture<'static, ActResult> {
        std::future::ready(Err(ActFailure::Unsupported)).boxed()
    }
}
