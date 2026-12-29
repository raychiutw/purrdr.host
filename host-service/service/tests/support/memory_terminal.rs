//! 虛構工具的一個終端機:電腦上原本是 80 欄 24 列,寫進去的字與大小都記得。

use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Bytes;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use purrdr_host_service::agent_source::{ActFailure, ActTarget, Outcome};
use purrdr_host_service::agent_terminal::{
    AgentTerminals, AttachedTerminal, TerminalAccess, TerminalEnd, TerminalScreen, TerminalWrite, Viewport, terminal_writes,
};

pub const DESKTOP: (usize, usize) = (80, 24);

#[derive(Debug, Clone, Default)]
pub struct MemoryTerminal(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    screen: Option<Arc<TerminalScreen>>,
    text: Vec<u8>,
    typed: String,
    size: Option<(usize, usize)>,
    /// 電腦上的人把大小拿回去了。
    is_taken_back: bool,
    refusal: Option<ActFailure>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("State").finish_non_exhaustive()
    }
}

impl State {
    fn fit(&mut self, wanted: Option<(usize, usize)>) {
        let size = wanted.filter(|_| !self.is_taken_back).unwrap_or(DESKTOP);
        if self.size.replace(size) != Some(size)
            && let Some(screen) = &self.screen
        {
            screen.resize(size.0, size.1);
        }
    }
}

impl MemoryTerminal {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn print(&self, text: &str) {
        let mut state = self.state();
        state.text.extend(text.as_bytes());
        if let Some(screen) = &state.screen {
            screen.output(Bytes::copy_from_slice(text.as_bytes()));
        }
    }

    pub fn typed(&self) -> String {
        self.state().typed.clone()
    }

    pub fn size(&self) -> (usize, usize) {
        self.state().size.unwrap_or(DESKTOP)
    }

    pub fn take_back(&self) {
        let mut state = self.state();
        state.is_taken_back = true;
        state.fit(None);
    }

    pub fn refuse(&self, failure: ActFailure) {
        self.state().refusal = Some(failure);
    }

    pub fn exit(&self) {
        if let Some(screen) = self.state().screen.take() {
            screen.end(TerminalEnd::Exited);
        }
    }

    fn screen(&self) -> Arc<TerminalScreen> {
        let mut state = self.state();
        if let Some(screen) = &state.screen {
            return screen.clone();
        }
        let screen = Arc::new(TerminalScreen::default());
        let (columns, rows) = state.size.unwrap_or(DESKTOP);
        screen.redraw(columns, rows, &state.text);
        state.screen = Some(screen.clone());
        let (terminal, mut wanted, mut claims) = (self.clone(), screen.wanted_size(), screen.claims());
        tokio::spawn(async move {
            loop {
                let is_claimed = tokio::select! {
                    changed = wanted.changed() => match changed { Ok(()) => false, Err(_) => return },
                    changed = claims.changed() => match changed { Ok(()) => true, Err(_) => return },
                };
                let mut state = terminal.state();
                state.is_taken_back &= !is_claimed;
                let size = *wanted.borrow_and_update();
                state.fit(size);
            }
        });
        screen
    }
}

impl AgentTerminals for MemoryTerminal {
    fn attach(&self, _: ActTarget, access: TerminalAccess, viewport: Option<Viewport>) -> BoxFuture<'static, Result<AttachedTerminal, ActFailure>> {
        if let Some(failure) = self.state().refusal.clone() {
            return std::future::ready(Err(failure)).boxed();
        }
        let screen = self.screen();
        let (writer, mut writes) = terminal_writes();
        let attached = AttachedTerminal::new(screen.clone(), writer, access);
        if let Some(Viewport {
            size: (columns, rows),
            is_user_opened,
        }) = viewport
        {
            attached.fit(columns, rows);
            if is_user_opened && access == TerminalAccess::Control {
                screen.claim();
            }
        }
        let terminal = self.clone();
        tokio::spawn(async move {
            while let Some(TerminalWrite { text, result }) = writes.recv().await {
                terminal.state().typed.push_str(&text);
                let _ = result.send(Ok(Outcome::Accepted));
            }
        });
        std::future::ready(Ok(attached)).boxed()
    }
}
