use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use futures_util::future::BoxFuture;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::agent_source::{ActFailure, ActResult, ActTarget, Outcome};
use crate::terminal_keys;
use crate::terminal_model::{Replay, TerminalModel};

const KEPT_UPDATES: usize = 64;
const MAXIMUM_UPDATE_BYTES: usize = 64 * 1024;
const WAITING_TEXTS: usize = 16;
/// 清掉先前的捲動範圍與輸入模式;`screen_frame` 只會打開目前有的模式。
const RESET_MODES: &[u8] = b"\x1b[r\x1b[?6l\x1b[?7h\x1b[?1;1000;1002;1003;1004;1005;1006;1007;2004l\x1b>\x1b[<99u";

pub trait AgentTerminals: Send + Sync {
    /// `target.conversation` 是 `None` 時不核對對話。
    fn attach(&self, target: ActTarget, access: TerminalAccess) -> BoxFuture<'static, Result<AttachedTerminal, ActFailure>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalAccess {
    View,
    Control,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalInput {
    Text(String),
    Keys(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalEnd {
    Exited,
    NotFound,
    Disconnected,
}

impl TerminalEnd {
    pub fn failure(self) -> ActFailure {
        match self {
            TerminalEnd::Exited | TerminalEnd::NotFound => ActFailure::Changed,
            TerminalEnd::Disconnected => ActFailure::Unavailable,
        }
    }
}

#[derive(Clone)]
enum Update {
    Output { size: (usize, usize), bytes: Bytes },
    Redrawn,
}

/// 一個終端機的目前畫面;來源寫入,同時在看的人共用。
pub struct TerminalScreen {
    model: Mutex<TerminalModel>,
    updates: broadcast::Sender<Update>,
    phase: watch::Sender<Phase>,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Opening,
    Live,
    Ended(TerminalEnd),
}

impl Default for TerminalScreen {
    fn default() -> Self {
        TerminalScreen {
            model: Mutex::new(TerminalModel::clamped(80, 24)),
            updates: broadcast::channel(KEPT_UPDATES).0,
            phase: watch::channel(Phase::Opening).0,
        }
    }
}

impl TerminalScreen {
    pub fn redraw(&self, columns: usize, rows: usize, content: &[u8]) {
        let mut model = self.model();
        *model = TerminalModel::clamped(columns, rows);
        model.feed_raw(content);
        let _ = self.updates.send(Update::Redrawn);
        self.phase.send_if_modified(|phase| {
            let is_first = *phase == Phase::Opening;
            if is_first {
                *phase = Phase::Live;
            }
            is_first
        });
    }

    pub fn output(&self, bytes: Bytes) {
        let mut model = self.model();
        model.feed_raw(&bytes);
        let update = if bytes.len() <= MAXIMUM_UPDATE_BYTES {
            Update::Output { size: model.size(), bytes }
        } else {
            Update::Redrawn
        };
        let _ = self.updates.send(update);
    }

    pub fn resize(&self, columns: usize, rows: usize) {
        let mut model = self.model();
        model.resize(columns, rows);
        let _ = self.updates.send(Update::Redrawn);
    }

    pub fn end(&self, end: TerminalEnd) {
        self.phase.send_replace(Phase::Ended(end));
    }

    pub fn ended(&self) -> Option<TerminalEnd> {
        match *self.phase.borrow() {
            Phase::Ended(end) => Some(end),
            Phase::Opening | Phase::Live => None,
        }
    }

    pub fn is_open(&self) -> bool {
        *self.phase.borrow() == Phase::Live
    }

    pub async fn opened(&self) -> Result<(), TerminalEnd> {
        let mut phase = self.phase.subscribe();
        let phase = *phase.wait_for(|phase| *phase != Phase::Opening).await.map_err(|_| TerminalEnd::Disconnected)?;
        match phase {
            Phase::Ended(end) => Err(end),
            Phase::Opening | Phase::Live => Ok(()),
        }
    }

    fn model(&self) -> MutexGuard<'_, TerminalModel> {
        self.model.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 來源要寫進終端機的一段文字;沒有回答就丟掉代表證明不了。
pub struct TerminalWrite {
    pub text: String,
    pub result: oneshot::Sender<ActResult>,
}

pub type TerminalWriter = mpsc::Sender<TerminalWrite>;

pub fn terminal_writes() -> (TerminalWriter, mpsc::Receiver<TerminalWrite>) {
    mpsc::channel(WAITING_TEXTS)
}

/// 接上的終端機。全部放開後,來源的寫入佇列會關閉。
#[derive(Clone)]
pub struct AttachedTerminal {
    screen: Arc<TerminalScreen>,
    writer: TerminalWriter,
    access: TerminalAccess,
}

pub(crate) struct ScreenView {
    pub text: String,
    pub styled: String,
    pub takes_paste: bool,
}

pub(crate) struct TerminalFrame {
    pub width: usize,
    pub height: usize,
    pub is_full: bool,
    pub bytes: Bytes,
}

impl AttachedTerminal {
    pub fn new(screen: Arc<TerminalScreen>, writer: TerminalWriter, access: TerminalAccess) -> Self {
        AttachedTerminal { screen, writer, access }
    }

    pub(crate) async fn opened(&self) -> Result<(), ActFailure> {
        self.screen.opened().await.map_err(TerminalEnd::failure)
    }

    pub(crate) fn frames(&self) -> TerminalFrames {
        TerminalFrames {
            updates: self.screen.updates.subscribe(),
            phase: self.screen.phase.subscribe(),
            screen: self.screen.clone(),
            is_open: false,
            needs_full: true,
        }
    }

    pub(crate) fn access(&self) -> TerminalAccess {
        self.access
    }

    pub(crate) fn view(&self) -> Option<ScreenView> {
        if !self.screen.is_open() {
            return None;
        }
        let model = self.screen.model();
        Some(ScreenView {
            text: model.screen_text().join("\n"),
            styled: model.styled_text(),
            takes_paste: model.input_modes().bracketed_paste,
        })
    }

    pub(crate) fn changes(&self) -> TerminalChanges {
        TerminalChanges {
            updates: self.screen.updates.subscribe(),
            phase: self.screen.phase.subscribe(),
        }
    }

    pub(crate) fn replay(&self) -> Replay {
        self.screen.model().replay()
    }

    pub(crate) async fn write(&self, input: TerminalInput) -> ActResult {
        if self.access == TerminalAccess::View {
            return Err(ActFailure::Unsupported);
        }
        self.opened().await?;
        let text = match input {
            TerminalInput::Text(text) => text,
            TerminalInput::Keys(keys) => {
                let modes = self.screen.model().input_modes();
                terminal_keys::encode(&keys, modes.application_cursor).map_err(ActFailure::Refused)?
            }
        };
        if text.is_empty() {
            return Ok(Outcome::Accepted);
        }
        let (result, written) = oneshot::channel();
        if self.writer.send(TerminalWrite { text, result }).await.is_err() {
            return Err(self.screen.ended().unwrap_or(TerminalEnd::Disconnected).failure());
        }
        written.await.unwrap_or(Ok(Outcome::Unproven))
    }
}

pub(crate) struct TerminalChanges {
    updates: broadcast::Receiver<Update>,
    phase: watch::Receiver<Phase>,
}

impl TerminalChanges {
    pub(crate) async fn changed(&mut self) -> Result<(), TerminalEnd> {
        tokio::select! {
            update = self.updates.recv() => match update {
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {
                    self.updates = self.updates.resubscribe();
                    Ok(())
                }
                Err(broadcast::error::RecvError::Closed) => Err(TerminalEnd::Disconnected),
            },
            end = ended(&mut self.phase) => Err(end),
        }
    }
}

async fn ended(phase: &mut watch::Receiver<Phase>) -> TerminalEnd {
    match phase.wait_for(|phase| matches!(phase, Phase::Ended(_))).await.as_deref() {
        Ok(Phase::Ended(end)) => *end,
        _ => TerminalEnd::Disconnected,
    }
}

pub(crate) struct TerminalFrames {
    screen: Arc<TerminalScreen>,
    updates: broadcast::Receiver<Update>,
    phase: watch::Receiver<Phase>,
    is_open: bool,
    needs_full: bool,
}

impl TerminalFrames {
    /// 跟不上時略過中間的更新,改給目前的完整畫面。
    pub(crate) async fn next(&mut self) -> Result<TerminalFrame, TerminalEnd> {
        if !self.is_open {
            self.screen.opened().await?;
            self.is_open = true;
        }
        loop {
            if self.needs_full {
                self.needs_full = false;
                return Ok(self.full());
            }
            tokio::select! {
                biased;
                update = self.updates.recv() => match update {
                    Ok(Update::Output { size: (width, height), bytes }) => {
                        return Ok(TerminalFrame { width, height, is_full: false, bytes });
                    }
                    Ok(Update::Redrawn) | Err(broadcast::error::RecvError::Lagged(_)) => self.needs_full = true,
                    Err(broadcast::error::RecvError::Closed) => return Err(TerminalEnd::Disconnected),
                },
                end = ended(&mut self.phase) => return Err(end),
            }
        }
    }

    fn full(&mut self) -> TerminalFrame {
        let model = self.screen.model();
        self.updates = self.screen.updates.subscribe();
        let (width, height, screen) = model.screen_frame();
        let buffer: &[u8] = if model.is_alt_screen() { b"\x1b[?1049h" } else { b"\x1b[?1049l" };
        TerminalFrame {
            width,
            height,
            is_full: true,
            bytes: [RESET_MODES, buffer, &screen].concat().into(),
        }
    }
}
