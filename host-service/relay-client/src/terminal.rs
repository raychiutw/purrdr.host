//! 終端機:任一個 Pane 的,或登入 Shell 的([`crate::shells`])。畫面由主機推送,輸入不等回應、不重送;連線不連續時結束,由使用者決定要不要重新開啟。

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_protocol::{
    ClientMessage, PaneTerminalClose, PaneTerminalCloseCode, PaneTerminalClosed, PaneTerminalEnding, PaneTerminalInput, PaneTerminalOpen, PaneTerminalReplay,
    PaneTerminalResize, PaneTerminalScroll, ServerMessage, ShellInput, ShellResize, TerminalScrollDirection, TerminalScrollSource,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::capability::Capability;
use crate::error::Error;
use crate::host::{Host, Stream};
use crate::shells::ShellId;
use crate::workspaces::PaneId;

/// 一則輸入最多幾 bytes;主機的上限是 64 KiB。
const INPUT_CHUNK: usize = 48 * 1024;
/// 主機接受的最大格數。
const COLUMNS: u16 = 500;
const ROWS: u16 = 200;
const EVENTS: usize = 16;
/// 等重播的上限;等不到就直接從目前的畫面開始。
const REPLAY_TIMEOUT: Duration = Duration::from_secs(10);

/// 終端機的格數;超過主機的上限(500 欄、200 列)時用上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub columns: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    /// 歷史與目前的畫面:餵進剛建立、`size` 這麼大的終端機。主機留著時在第一個(要有 [`Capability::TerminalReplay`]),第一次開啟可能沒有。
    Replay {
        size: TerminalSize,
        bytes: Vec<u8>,
        /// 全螢幕程式在用,捲動要交給它([`Terminal::scroll`]);歷史是空的。
        full_screen: bool,
    },
    /// 接著餵給終端機的內容,先把終端機改成 `size`。
    Output { size: TerminalSize, bytes: Vec<u8> },
    /// 結束了,之後不再有事件。
    Closed(TerminalEnd),
}

/// 終端機為什麼結束。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TerminalEnd {
    /// 主機上有人把它放開了。
    Detached,
    /// 被別的裝置或終端機接管。
    TakenOver,
    /// 已經有人在操作,要接管才能接上。
    InUse,
    /// 主機上已經沒有這個終端機。
    NotFound,
    /// 裡面的程式結束了;登入 Shell 是使用者離開了它,例如輸入 `exit`。
    Exited,
    /// 登入 Shell 被這台裝置結束了([`Connection::close_shell`](crate::Connection::close_shell))。
    Ended,
    /// 登入 Shell 超過一天沒有人接上,也沒有輸出,主機把它結束了。
    Idle,
    /// 主機移除了這台裝置,它的登入 Shell 一起結束。
    DeviceRevoked,
    /// 主機服務停止或重新啟動,登入 Shell 一起結束。
    HostStopped,
    HerdrMissing,
    /// 連線不連續了,最後的輸入不一定送到;可以重新開啟,登入 Shell 還在主機上跑,可以再接上。
    Interrupted,
    /// 主機不知道原因。
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
}

/// 捲動是怎麼來的;實體的 Page Up 與 Page Down 由主機決定捲歷史還是交給程式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollSource {
    Wheel,
    PageKey,
}

/// 要送的捲動;`column` 與 `row` 是指標所在的格子,從 0 起。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scroll {
    pub direction: ScrollDirection,
    pub lines: u16,
    pub column: u16,
    pub row: u16,
    pub source: ScrollSource,
}

/// 開著的終端機。放掉就關閉,主機把它還原成原本的大小;登入 Shell 的是離開,它繼續在主機上跑。
pub struct Terminal {
    host: Host,
    source: Source,
    stream: u64,
    read_only: bool,
    events: mpsc::Receiver<TerminalEvent>,
    showing: JoinHandle<()>,
}

enum Source {
    Pane,
    Shell { id: ShellId, shown: Arc<Mutex<TerminalSize>> },
}

impl std::fmt::Debug for Terminal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Terminal").field("read_only", &self.read_only).finish_non_exhaustive()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.showing.abort();
    }
}

impl Terminal {
    pub(crate) async fn open(host: Host, pane: &PaneId, size: TerminalSize, takeover: bool) -> Result<Self, Error> {
        let size = limited(size);
        let open = |request_id, _| {
            ClientMessage::PaneTerminalOpen(PaneTerminalOpen {
                request_id,
                target: pane.0.clone(),
                columns: size.columns.into(),
                rows: size.rows.into(),
                takeover: takeover.then_some(true),
                user_opened: None,
            })
        };
        let close = |_, stream_id| ClientMessage::PaneTerminalClose(PaneTerminalClose { stream_id });
        let (opened, pushes) = match host.open(open, close).await? {
            (ServerMessage::PaneTerminalOpenResult(opened), pushes) => (opened, pushes),
            (ServerMessage::ErrorMessage(error), _) => return Err(Error::of_host(&error)),
            _ => return Err(Error::ConnectionFailed),
        };
        let (sender, events) = mpsc::channel(EVENTS);
        let stream = pushes.id();
        let showing = tokio::spawn(show(host.clone(), pane.0.clone(), pushes, sender));
        Ok(Terminal {
            host,
            source: Source::Pane,
            stream,
            read_only: opened.read_only,
            events,
            showing,
        })
    }

    pub(crate) fn of_shell<S: Future<Output = ()> + Send + 'static>(
        host: Host,
        id: ShellId,
        shown: Arc<Mutex<TerminalSize>>,
        pushes: Stream,
        show: impl FnOnce(Stream, mpsc::Sender<TerminalEvent>) -> S,
    ) -> Self {
        let (sender, events) = mpsc::channel(EVENTS);
        let stream = pushes.id();
        Terminal {
            host,
            source: Source::Shell { id, shown },
            stream,
            read_only: false,
            events,
            showing: tokio::spawn(show(pushes, sender)),
        }
    }

    /// 只能看;輸入會被拒絕。
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// 下一個事件;[`TerminalEvent::Closed`] 之後是 `None`。可以取消。
    pub async fn next(&mut self) -> Option<TerminalEvent> {
        self.events.recv().await
    }

    /// 送鍵盤輸入,不等主機。錯誤是這一段全部沒有送;成功只表示排進去了,連線不連續時不會重送。
    pub fn input(&self, bytes: &[u8]) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let inputs = bytes.chunks(INPUT_CHUNK).map(|chunk| {
            let bytes = STANDARD.encode(chunk);
            match &self.source {
                Source::Pane => ClientMessage::PaneTerminalInput(PaneTerminalInput {
                    stream_id: self.stream.to_string(),
                    bytes,
                }),
                Source::Shell { id, .. } => ClientMessage::ShellInput(ShellInput { shell_id: id.0.clone(), bytes }),
            }
        });
        self.tell(inputs.collect())
    }

    pub fn resize(&self, size: TerminalSize) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let size = limited(size);
        let (columns, rows) = (size.columns.into(), size.rows.into());
        match &self.source {
            Source::Pane => self.tell(vec![ClientMessage::PaneTerminalResize(PaneTerminalResize {
                stream_id: self.stream.to_string(),
                columns,
                rows,
            })]),
            Source::Shell { id, shown } => {
                self.tell(vec![ClientMessage::ShellResize(ShellResize {
                    shell_id: id.0.clone(),
                    columns,
                    rows,
                })])?;
                *shown.lock().unwrap_or_else(PoisonError::into_inner) = size;
                Ok(())
            }
        }
    }

    /// 請主機捲動 Pane。登入 Shell 的歷史與程式要的滑鼠模式都在輸出裡,由使用端的終端機自己捲,這裡什麼都不送。
    pub fn scroll(&self, scroll: Scroll) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        if scroll.lines == 0 || matches!(self.source, Source::Shell { .. }) {
            return Ok(());
        }
        self.tell(vec![ClientMessage::PaneTerminalScroll(PaneTerminalScroll {
            stream_id: self.stream.to_string(),
            direction: match scroll.direction {
                ScrollDirection::Up => TerminalScrollDirection::Up,
                ScrollDirection::Down => TerminalScrollDirection::Down,
            },
            lines: scroll.lines.into(),
            column: scroll.column.into(),
            row: scroll.row.into(),
            source: Some(match scroll.source {
                ScrollSource::Wheel => TerminalScrollSource::Wheel,
                ScrollSource::PageKey => TerminalScrollSource::PageKey,
            }),
        })])
    }

    fn tell(&self, messages: Vec<ClientMessage>) -> Result<(), Error> {
        if self.showing.is_finished() {
            return Err(Error::TerminalClosed);
        }
        self.host.tell(self.stream, &messages)
    }
}

pub(crate) fn limited(size: TerminalSize) -> TerminalSize {
    TerminalSize {
        columns: size.columns.clamp(1, COLUMNS),
        rows: size.rows.clamp(1, ROWS),
    }
}

/// 把主機的推送交給使用者,直到結束。重播到了才放出等它的那些,順序才對。
async fn show(host: Host, target: String, mut pushes: Stream, events: mpsc::Sender<TerminalEvent>) {
    let mut held = Vec::new();
    if host.greeting.supports(Capability::TerminalReplay) {
        let mut replaying = std::pin::pin!(timeout(REPLAY_TIMEOUT, replay(&host, target)));
        let mut open = true;
        let replayed = loop {
            tokio::select! {
                replayed = &mut replaying => break replayed,
                push = pushes.next(), if open => match push {
                    Some(push) => held.push(push),
                    None => open = false,
                },
            }
        };
        if let Ok(Some(replay)) = replayed
            && events.send(replay).await.is_err()
        {
            return;
        }
    }
    let mut held = held.into_iter();
    loop {
        let push = match held.next() {
            Some(push) => Some(push),
            None => pushes.next().await,
        };
        let event = match push {
            Some(ServerMessage::PaneTerminalFrame(frame)) => match (size(frame.width, frame.height), STANDARD.decode(&frame.bytes)) {
                (Some(size), Ok(bytes)) => TerminalEvent::Output { size, bytes },
                _ => TerminalEvent::Closed(TerminalEnd::Interrupted),
            },
            Some(ServerMessage::PaneTerminalClosed(closed)) => TerminalEvent::Closed(end(&closed)),
            Some(_) => continue,
            None => TerminalEvent::Closed(TerminalEnd::Interrupted),
        };
        let closed = matches!(event, TerminalEvent::Closed(_));
        if events.send(event).await.is_err() || closed {
            return;
        }
    }
}

/// 主機留著的歷史與畫面;沒有或不完整時是空的,直接從之後的畫面開始。
async fn replay(host: &Host, target: String) -> Option<TerminalEvent> {
    let replay = |request_id| ClientMessage::PaneTerminalReplay(PaneTerminalReplay { request_id, target });
    pieced(host.gather(replay).await.ok()?)
}

/// 分段送來的重播,最後一則是結束;少了任何一段就是空的。
pub(crate) fn pieced(mut messages: Vec<ServerMessage>) -> Option<TerminalEvent> {
    let ServerMessage::PaneTerminalReplayEnd(end) = messages.pop()? else {
        return None;
    };
    let mut bytes = Vec::new();
    let mut chunks = 0;
    for message in messages {
        let ServerMessage::PaneTerminalReplayChunk(chunk) = message else {
            return None;
        };
        if chunk.index != chunks {
            return None;
        }
        chunks += 1;
        bytes.extend(STANDARD.decode(&chunk.bytes).ok()?);
    }
    (chunks == end.chunks).then_some(TerminalEvent::Replay {
        size: size(end.width, end.height)?,
        bytes,
        full_screen: end.alt_screen,
    })
}

pub(crate) fn size(columns: i64, rows: i64) -> Option<TerminalSize> {
    Some(TerminalSize {
        columns: u16::try_from(columns).ok()?,
        rows: u16::try_from(rows).ok()?,
    })
}

fn end(closed: &PaneTerminalClosed) -> TerminalEnd {
    if closed.ending == PaneTerminalEnding::Disconnected {
        return TerminalEnd::Interrupted;
    }
    match closed.code {
        Some(PaneTerminalCloseCode::Detached) => TerminalEnd::Detached,
        Some(PaneTerminalCloseCode::TakenOver) => TerminalEnd::TakenOver,
        Some(PaneTerminalCloseCode::AlreadyAttached) => TerminalEnd::InUse,
        Some(PaneTerminalCloseCode::NotFound) => TerminalEnd::NotFound,
        Some(PaneTerminalCloseCode::Exited) => TerminalEnd::Exited,
        Some(PaneTerminalCloseCode::HerdrNotInstalled) => TerminalEnd::HerdrMissing,
        _ => TerminalEnd::Unknown,
    }
}
