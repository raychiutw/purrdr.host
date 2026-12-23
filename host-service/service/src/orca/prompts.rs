use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{Semaphore, mpsc};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::Instant;

use super::calls::OrcaCalls;
use super::terminals::Terminals;
use crate::agent_kind::AgentKind;
use crate::agent_source::SourceRequest;
use crate::agent_terminal::{AttachedTerminal, TerminalAccess};
use crate::screen_prompt::ScreenState;
use crate::terminal_prompt;
use crate::text_format::hex;

const WATCHED_AT_ONCE: usize = 16;
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const REOPEN_AFTER: Duration = Duration::from_secs(5);
const READ_SPACING: Duration = Duration::from_millis(300);
const DRAWING: Duration = Duration::from_secs(1);
const LEAVING: Duration = Duration::from_secs(6);

#[derive(Debug, Clone, PartialEq)]
pub(super) enum TerminalPrompt {
    Reading,
    Unreadable,
    Asking(Box<SourceRequest>),
}

#[derive(Clone, Default)]
pub(super) struct Turns {
    panes: Arc<Mutex<HashMap<String, Turn>>>,
}

pub(super) type Turn = Arc<tokio::sync::Mutex<u64>>;

impl Turns {
    pub fn of(&self, pane_key: &str) -> Turn {
        let mut panes = self.panes.lock().unwrap_or_else(PoisonError::into_inner);
        panes.retain(|known, turn| known == pane_key || Arc::strong_count(turn) > 1);
        panes.entry(pane_key.to_owned()).or_default().clone()
    }
}

type Watched = (String, AgentKind);
type Found = (String, TerminalPrompt);

pub(super) struct PromptWatchers {
    calls: OrcaCalls,
    terminals: Terminals,
    turns: Turns,
    slots: Arc<Semaphore>,
    tasks: JoinSet<()>,
    running: HashMap<Watched, AbortHandle>,
    sender: mpsc::UnboundedSender<Found>,
    found: mpsc::UnboundedReceiver<Found>,
}

impl PromptWatchers {
    pub fn new(calls: OrcaCalls, terminals: Terminals, turns: Turns) -> Self {
        let (sender, found) = mpsc::unbounded_channel();
        PromptWatchers {
            calls,
            terminals,
            turns,
            slots: Arc::new(Semaphore::new(WATCHED_AT_ONCE)),
            tasks: JoinSet::new(),
            running: HashMap::new(),
            sender,
            found,
        }
    }

    pub fn watch_only(&mut self, asking: &[Watched]) {
        self.running.retain(|watched, task| {
            let is_asking = asking.contains(watched);
            if !is_asking {
                task.abort();
            }
            is_asking
        });
        while self.tasks.try_join_next().is_some() {}
        for watched in asking {
            if self.running.contains_key(watched) {
                continue;
            }
            let (pane_key, agent) = watched.clone();
            let watcher = Watcher {
                calls: self.calls.clone(),
                terminals: self.terminals.clone(),
                turn: self.turns.of(&pane_key),
                pane_key,
                agent,
                sender: self.sender.clone(),
            };
            let task = self.tasks.spawn(watcher.run(self.slots.clone()));
            self.running.insert(watched.clone(), task);
        }
    }

    pub async fn next(&mut self) -> Found {
        match self.found.recv().await {
            Some(found) => found,
            None => std::future::pending().await,
        }
    }
}

struct Watcher {
    calls: OrcaCalls,
    terminals: Terminals,
    turn: Turn,
    pane_key: String,
    agent: AgentKind,
    sender: mpsc::UnboundedSender<Found>,
}

struct Announced {
    state: ScreenState,
    answers_before: u64,
}

impl Watcher {
    async fn run(self, slots: Arc<Semaphore>) {
        let _slot = match slots.clone().try_acquire_owned() {
            Ok(slot) => slot,
            Err(_) => {
                self.tell(TerminalPrompt::Unreadable);
                let Ok(slot) = slots.acquire_owned().await else { return };
                slot
            }
        };
        loop {
            let terminal = self.terminals.attach(&self.calls, self.pane_key.clone(), TerminalAccess::View);
            if let Ok(Ok(())) = tokio::time::timeout(OPEN_TIMEOUT, terminal.opened()).await {
                self.follow(&terminal).await;
            }
            drop(terminal);
            self.tell(TerminalPrompt::Unreadable);
            tokio::time::sleep(REOPEN_AFTER).await;
        }
    }

    fn tell(&self, prompt: TerminalPrompt) {
        let _ = self.sender.send((self.pane_key.clone(), prompt));
    }

    async fn follow(&self, terminal: &AttachedTerminal) {
        let mut changes = terminal.changes();
        let mut announced: Option<Announced> = None;
        let mut gives_up_at = Some(Instant::now() + DRAWING);
        loop {
            {
                let answers = self.turn.lock().await;
                let prompt = terminal.view().and_then(|view| terminal_prompt::waiting(&view, self.agent));
                match prompt {
                    Some(prompt) => {
                        let is_known = announced
                            .as_ref()
                            .is_some_and(|known| known.answers_before == *answers && known.state.is_same_prompt(&prompt.state));
                        if !is_known {
                            let request = random_key().and_then(|key| terminal_prompt::request(&prompt, &key));
                            self.tell(request.map_or(TerminalPrompt::Unreadable, |request| TerminalPrompt::Asking(Box::new(request))));
                            announced = Some(Announced {
                                state: prompt.state,
                                answers_before: *answers,
                            });
                        }
                        gives_up_at = None;
                    }
                    None if announced.take().is_some() => {
                        self.tell(TerminalPrompt::Reading);
                        gives_up_at = Some(Instant::now() + LEAVING);
                    }
                    None => {
                        if gives_up_at.is_some_and(|at| at <= Instant::now()) {
                            self.tell(TerminalPrompt::Unreadable);
                            gives_up_at = None;
                        }
                    }
                }
            }
            tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    tokio::time::sleep(READ_SPACING).await;
                }
                () = tokio::time::sleep_until(gives_up_at.unwrap_or_else(Instant::now)), if gives_up_at.is_some() => {}
            }
        }
    }
}

fn random_key() -> Option<String> {
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random).ok()?;
    Some(hex(&random))
}
