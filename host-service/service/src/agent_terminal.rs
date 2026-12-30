use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::agent_source::{ActFailure, ActResult, ActTarget, Outcome};
use crate::protocol::AgentStatus;
use crate::terminal_keys;
use crate::terminal_model::{Replay, TerminalModel};

const KEPT_UPDATES: usize = 64;
const MAXIMUM_UPDATE_BYTES: usize = 64 * 1024;
const WAITING_TEXTS: usize = 16;
/// 一次捲動最多送幾格滾輪。
const MAXIMUM_SCROLL_LINES: usize = 100;
/// 舊式滑鼠回報一個座標只有一個 byte;超過就要不是 ASCII,當文字送會變樣。
const MAXIMUM_BYTE_COORDINATE: usize = 94;
/// 清掉先前的捲動範圍與輸入模式;`screen_frame` 只會打開目前有的模式。
const RESET_MODES: &[u8] = b"\x1b[r\x1b[?6l\x1b[?7h\x1b[?1;1000;1002;1003;1004;1005;1006;1007;2004l\x1b>\x1b[<99u";

pub trait AgentTerminals: Send + Sync {
    /// `target.conversation` 是 `None` 時不核對對話。
    /// `size` 是在看的人要的格數(欄、列),只有 `Control` 算數;沒給就不動終端機的尺寸。
    fn attach(&self, target: ActTarget, access: TerminalAccess, viewport: Option<Viewport>) -> BoxFuture<'static, Result<AttachedTerminal, ActFailure>>;

    /// 等別的動作在這個終端機做完,之後的由拿著的人先做。
    fn turn(&self, _target: ActTarget) -> BoxFuture<'static, Result<TerminalTurn, ActFailure>> {
        std::future::ready(Ok(TerminalTurn::holding((), None))).boxed()
    }

    /// 把為了在看的人改過的尺寸還原;主機服務結束前呼叫,做完才回來。
    fn restore_sizes(&self) -> BoxFuture<'static, ()> {
        std::future::ready(()).boxed()
    }
}

/// 在一個終端機打字的順位;放開就輪到下一個。
pub struct TerminalTurn {
    /// 輪到時重新看的 Agent 狀態;不必重看的來源是 `None`,用清單上的。
    pub status: Option<AgentStatus>,
    _holding: Box<dyn Send>,
}

impl TerminalTurn {
    pub fn holding(turn: impl Send + 'static, status: Option<AgentStatus>) -> Self {
        TerminalTurn {
            status,
            _holding: Box::new(turn),
        }
    }
}

/// 開著終端機畫面的 app 要的格數。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewport {
    pub size: (usize, usize),
    /// 使用者自己打開或按接管(不是自動重接):可以把電腦收回的控制拿回來。
    pub is_user_opened: bool,
}

/// app 在終端機畫面上的一次捲動;`column`、`row` 從 0 起算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalScroll {
    pub is_up: bool,
    pub lines: usize,
    pub column: usize,
    pub row: usize,
    /// 來自實體鍵盤的 Page Up/Down。
    pub is_page_key: bool,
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
    /// 在看的人要的格數,依最後要求的先後。
    seats: Mutex<Vec<(u64, (usize, usize))>>,
    next_seat: AtomicU64,
    /// 使用者在手機上又打開或接管了幾次。
    claims: watch::Sender<u64>,
    /// 接著這個畫面的人數,包括沒要格數的。
    attached: AtomicUsize,
    wanted: watch::Sender<Option<(usize, usize)>>,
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
            seats: Mutex::default(),
            next_seat: AtomicU64::new(0),
            attached: AtomicUsize::new(0),
            wanted: watch::channel(None).0,
            claims: watch::channel(0).0,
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

    /// 來源要把終端機排成的格數:最後要求的人決定,他離開就退回上一個;沒有人要時是 `None`。
    pub fn wanted_size(&self) -> watch::Receiver<Option<(usize, usize)>> {
        self.wanted.subscribe()
    }

    fn seat(&self, id: u64, size: Option<(usize, usize)>) {
        let mut seats = self.seats.lock().unwrap_or_else(PoisonError::into_inner);
        seats.retain(|(seated, _)| *seated != id);
        seats.extend(size.map(|size| (id, size)));
        let latest = seats.last().map(|(_, size)| *size);
        self.wanted.send_if_modified(|wanted| std::mem::replace(wanted, latest) != latest);
    }

    /// 使用者要拿回電腦收回的控制。
    pub fn claim(&self) {
        self.claims.send_modify(|claims| *claims += 1);
    }

    pub fn claims(&self) -> watch::Receiver<u64> {
        self.claims.subscribe()
    }

    pub fn has_seats(&self) -> bool {
        self.attached.load(Ordering::SeqCst) > 0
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
    seat: Arc<Seat>,
}

/// 一個在看的人要的格數;放開時拿掉。
struct Seat {
    screen: Arc<TerminalScreen>,
    id: u64,
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.screen.attached.fetch_sub(1, Ordering::SeqCst);
        self.screen.seat(self.id, None);
    }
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
        let id = screen.next_seat.fetch_add(1, Ordering::Relaxed);
        screen.attached.fetch_add(1, Ordering::SeqCst);
        let seat = Arc::new(Seat { screen: screen.clone(), id });
        AttachedTerminal { screen, writer, access, seat }
    }

    /// 要終端機排成這個格數;只看的人不算。
    pub fn fit(&self, columns: usize, rows: usize) {
        if self.access == TerminalAccess::Control {
            self.screen.seat(self.seat.id, Some((columns, rows)));
        }
    }

    /// 程式自己處理捲動(alternate screen 或開了滑鼠回報)時送滾輪或按鍵進去;其他情況由 app 自己捲。
    pub(crate) async fn scroll(&self, scroll: TerminalScroll) -> ActResult {
        self.opened().await?;
        let modes = self.screen.model().input_modes();
        let has_mouse = modes.mouse_mode != "none";
        if !has_mouse && !modes.alt_screen {
            return Ok(Outcome::Accepted);
        }
        let times = scroll.lines.clamp(1, MAXIMUM_SCROLL_LINES);
        if scroll.is_page_key {
            let key = if scroll.is_up { "pageup" } else { "pagedown" };
            return self.write(TerminalInput::Keys(vec![key.to_owned()])).await;
        }
        if has_mouse {
            let report = wheel_report(modes.mouse_encoding, scroll);
            return self.write(TerminalInput::Text(report.repeat(times))).await;
        }
        if !modes.alternate_scroll {
            return Ok(Outcome::Accepted);
        }
        let key = if scroll.is_up { "up" } else { "down" };
        self.write(TerminalInput::Keys(vec![key.to_owned(); times])).await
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

fn wheel_report(encoding: &str, scroll: TerminalScroll) -> String {
    let button: u8 = if scroll.is_up { 64 } else { 65 };
    let (column, row) = (scroll.column.saturating_add(1), scroll.row.saturating_add(1));
    if encoding == "sgr" {
        return format!("\x1b[<{button};{column};{row}M");
    }
    let byte = |value: usize| char::from(32 + value.min(MAXIMUM_BYTE_COORDINATE) as u8);
    format!("\x1b[M{}{}{}", char::from(32 + button), byte(column), byte(row))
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
