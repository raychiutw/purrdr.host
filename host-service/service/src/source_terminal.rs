use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::agent_sessions::ConnectionSessions;
use crate::agent_source::{ActFailure, Outcome};
use crate::agent_terminal::{AttachedTerminal, TerminalAccess, TerminalEnd, TerminalFrames, TerminalInput, TerminalScroll, Viewport};
use crate::protocol::{PaneTerminalCloseCode, PaneTerminalClosed, PaneTerminalEnding, PaneTerminalFrame, ServerMessage};

const WAITING_INPUTS: usize = 64;
const END_GRACE: Duration = Duration::from_millis(500);
const NOT_DELIVERED: &str = "input was not delivered";
const UNPROVEN: &str = "input may not have been delivered";
const TOO_FAST: &str = "input arrived faster than the terminal takes it";
const NOT_TEXT: &str = "input is not valid UTF-8 text";

/// 一條 app 連線開著的其他來源終端機;drop 時放開。
pub(crate) struct SourceTerminal {
    /// `None` 是輸入來得太快,已停止收。
    inputs: Option<mpsc::Sender<Gesture>>,
    viewport: watch::Sender<Viewport>,
    task: JoinHandle<()>,
}

enum Gesture {
    Typed(Vec<u8>),
    Scrolled(TerminalScroll),
}

impl SourceTerminal {
    pub(crate) fn open(
        sessions: ConnectionSessions,
        pane_id: String,
        stream_id: String,
        access: TerminalAccess,
        viewport: Viewport,
        outgoing: mpsc::Sender<ServerMessage>,
    ) -> Self {
        let (inputs, waiting) = mpsc::channel(WAITING_INPUTS);
        let (viewport, viewports) = watch::channel(viewport);
        let task = tokio::spawn(async move {
            let closing = run(&sessions, &pane_id, &stream_id, access, viewports, waiting, &outgoing).await;
            let _ = outgoing.send(ServerMessage::PaneTerminalClosed(closing.message(stream_id))).await;
        });
        SourceTerminal {
            inputs: Some(inputs),
            viewport,
            task,
        }
    }

    pub(crate) fn input(&mut self, bytes: Vec<u8>) {
        if self.inputs.as_ref().is_some_and(|inputs| inputs.try_send(Gesture::Typed(bytes)).is_err()) {
            self.inputs = None;
        }
    }

    pub(crate) fn resize(&self, columns: usize, rows: usize) {
        self.viewport.send_modify(|viewport| viewport.size = (columns, rows));
    }

    /// 捲動趕不上時丟掉這一次,不像打字那樣結束串流。
    pub(crate) fn scroll(&self, scroll: TerminalScroll) {
        if let Some(inputs) = &self.inputs {
            let _ = inputs.try_send(Gesture::Scrolled(scroll));
        }
    }
}

impl Drop for SourceTerminal {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum Closing {
    Ended(TerminalEnd),
    Input(&'static str),
    Refused(ActFailure),
}

impl Closing {
    fn message(self, stream_id: String) -> PaneTerminalClosed {
        let (ending, code, reason) = match self {
            Closing::Ended(TerminalEnd::Exited) => (PaneTerminalEnding::Closed, Some(PaneTerminalCloseCode::Exited), Some("the terminal ended")),
            Closing::Ended(TerminalEnd::NotFound) | Closing::Refused(ActFailure::Changed) => (
                PaneTerminalEnding::Closed,
                Some(PaneTerminalCloseCode::NotFound),
                Some("the terminal is not in the agent source"),
            ),
            Closing::Input(reason) => (PaneTerminalEnding::Closed, Some(PaneTerminalCloseCode::Unknown), Some(reason)),
            Closing::Refused(ActFailure::Unsupported) => (
                PaneTerminalEnding::Closed,
                Some(PaneTerminalCloseCode::Unknown),
                Some("the agent no longer offers its terminal"),
            ),
            Closing::Ended(TerminalEnd::Disconnected) | Closing::Refused(_) => (PaneTerminalEnding::Disconnected, None, None),
        };
        PaneTerminalClosed {
            stream_id,
            ending,
            reason: reason.map(str::to_owned),
            code,
            exit_code: None,
            message: None,
        }
    }
}

async fn run(
    sessions: &ConnectionSessions,
    pane_id: &str,
    stream_id: &str,
    access: TerminalAccess,
    mut viewports: watch::Receiver<Viewport>,
    inputs: mpsc::Receiver<Gesture>,
    outgoing: &mpsc::Sender<ServerMessage>,
) -> Closing {
    let viewport = *viewports.borrow_and_update();
    let terminal = match sessions.attach_terminal(pane_id, None, access, Some(viewport)).await {
        Ok(terminal) => terminal,
        Err(failure) => return Closing::Refused(failure),
    };
    let mut showing = std::pin::pin!(show(terminal.frames(), stream_id, outgoing));
    tokio::select! {
        biased;
        end = &mut showing => Closing::Ended(end),
        end = unlisted(sessions, pane_id) => Closing::Ended(end),
        () = fit_all(&terminal, viewports) => Closing::Ended(TerminalEnd::Disconnected),
        why = type_all(&terminal, inputs) => match tokio::time::timeout(END_GRACE, showing).await {
            Ok(end) => Closing::Ended(end),
            Err(_) => Closing::Input(why),
        },
    }
}

async fn show(mut frames: TerminalFrames, stream_id: &str, outgoing: &mpsc::Sender<ServerMessage>) -> TerminalEnd {
    let mut seq = 0;
    loop {
        let frame = match frames.next().await {
            Ok(frame) => frame,
            Err(end) => return end,
        };
        seq += 1;
        let message = ServerMessage::PaneTerminalFrame(PaneTerminalFrame {
            stream_id: stream_id.to_owned(),
            seq,
            width: frame.width as i64,
            height: frame.height as i64,
            full: frame.is_full,
            bytes: BASE64.encode(&frame.bytes),
        });
        if outgoing.send(message).await.is_err() {
            return TerminalEnd::Disconnected;
        }
    }
}

async fn unlisted(sessions: &ConnectionSessions, pane_id: &str) -> TerminalEnd {
    let mut changes = sessions.source_changes();
    loop {
        match sessions.check_terminal(pane_id) {
            Ok(()) => {}
            Err(ActFailure::Unavailable) => return TerminalEnd::Disconnected,
            Err(_) => return TerminalEnd::Exited,
        }
        if changes.changed().await.is_err() {
            return TerminalEnd::Disconnected;
        }
    }
}

async fn fit_all(terminal: &AttachedTerminal, mut viewports: watch::Receiver<Viewport>) {
    while viewports.changed().await.is_ok() {
        let (columns, rows) = viewports.borrow_and_update().size;
        terminal.fit(columns, rows);
    }
    std::future::pending().await
}

async fn type_all(terminal: &AttachedTerminal, mut inputs: mpsc::Receiver<Gesture>) -> &'static str {
    let mut partial = Vec::new();
    while let Some(gesture) = inputs.recv().await {
        let bytes = match gesture {
            Gesture::Typed(bytes) => bytes,
            // 捲動丟了無妨,結果不影響串流;只看的裝置寫不進去。
            Gesture::Scrolled(scroll) => {
                let _ = terminal.scroll(scroll).await;
                continue;
            }
        };
        partial.extend_from_slice(&bytes);
        let text = match std::str::from_utf8(&partial) {
            Ok(text) => text.to_owned(),
            Err(error) if error.error_len().is_none() => String::from_utf8_lossy(&partial[..error.valid_up_to()]).into_owned(),
            Err(_) => return NOT_TEXT,
        };
        partial.drain(..text.len());
        match terminal.write(TerminalInput::Text(text)).await {
            Ok(Outcome::Confirmed | Outcome::StoppedWith(_) | Outcome::Accepted) => {}
            Ok(Outcome::Unproven) => return UNPROVEN,
            Err(_) => return NOT_DELIVERED,
        }
    }
    TOO_FAST
}
