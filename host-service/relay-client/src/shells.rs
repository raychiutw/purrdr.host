//! 主機使用者自己的登入 Shell,由主機持有:離開之後繼續跑,之後再接回。只有開它的裝置看得到。

use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_protocol::{ClientMessage, ServerMessage, ShellAttach, ShellClose, ShellClosed, ShellDetach, ShellDetached, ShellInfo, ShellList, ShellOpen};
use tokio::sync::mpsc;

use crate::capability::Capability;
use crate::error::Error;
use crate::host::{Host, REQUEST_TIMEOUT, Stream};
use crate::terminal::{Terminal, TerminalEnd, TerminalEvent, TerminalSize, limited, pieced, size};

/// 主機上一個登入 Shell 的識別碼;離開之後仍然有效,直到它結束。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShellId(pub(crate) String);

impl ShellId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for ShellId {
    fn from(id: String) -> Self {
        ShellId(id)
    }
}

/// 這台裝置開著的一個登入 Shell。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Shell {
    pub id: ShellId,
    /// UTC 的 RFC 3339。
    pub opened_at: String,
    /// 有連線接在上面,包括這一條。
    pub is_attached: bool,
    pub size: Option<TerminalSize>,
}

/// 剛開的登入 Shell。
#[derive(Debug)]
#[non_exhaustive]
pub struct OpenedShell {
    pub id: ShellId,
    pub terminal: Terminal,
}

pub(crate) async fn open(host: &Host, wanted: TerminalSize) -> Result<OpenedShell, Error> {
    host.may_write()?;
    host.require(Capability::LoginShells)?;
    let shown = limited(wanted);
    let open = |request_id, _| {
        ClientMessage::ShellOpen(ShellOpen {
            request_id,
            columns: shown.columns.into(),
            rows: shown.rows.into(),
        })
    };
    match host.open(open, |_, _| None).await? {
        (ServerMessage::ShellOpenResult(opened), pushes) => {
            let id = ShellId(opened.shell_id);
            let terminal = terminal(host, &id, pushes, shown, None);
            Ok(OpenedShell { id, terminal })
        }
        (ServerMessage::ErrorMessage(error), _) => Err(Error::reason(&error)),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn attach(host: &Host, id: &ShellId, wanted: TerminalSize) -> Result<Terminal, Error> {
    host.may_write()?;
    host.require(Capability::LoginShells)?;
    let shown = limited(wanted);
    let open = |request_id, _| {
        ClientMessage::ShellAttach(ShellAttach {
            request_id,
            shell_id: id.0.clone(),
            columns: Some(shown.columns.into()),
            rows: Some(shown.rows.into()),
        })
    };
    let close = |_, _| ClientMessage::ShellDetach(ShellDetach { shell_id: id.0.clone() });
    let attached = host.open_in_parts(open, close).await;
    let (mut messages, pushes) = attached.map_err(|reason| if reason == Error::OutcomeUnknown { Error::ConnectionFailed } else { reason })?;
    if let Some(ServerMessage::ErrorMessage(error)) = messages.last() {
        return Err(Error::reason(error));
    }
    if messages.is_empty() || !matches!(messages.remove(0), ServerMessage::ShellAttachResult(_)) {
        return Err(Error::ConnectionFailed);
    }
    Ok(terminal(host, id, pushes, shown, pieced(messages)))
}

pub(crate) async fn list(host: &Host) -> Result<Vec<Shell>, Error> {
    let ask = |request_id| ClientMessage::ShellList(ShellList { request_id });
    let ServerMessage::ShellListResult(listed) = host.read(Capability::LoginShells, Error::HostTooOld, ask).await? else {
        return Err(Error::ConnectionFailed);
    };
    let shell = |shell: ShellInfo| Shell {
        id: ShellId(shell.shell_id),
        opened_at: shell.opened_at,
        is_attached: shell.attached,
        size: size(shell.columns, shell.rows),
    };
    Ok(listed.shells.into_iter().map(shell).collect())
}

pub(crate) async fn end(host: &Host, id: &ShellId) -> Result<(), Error> {
    let ask = |request_id| {
        ClientMessage::ShellClose(ShellClose {
            request_id,
            shell_id: id.0.clone(),
        })
    };
    match host.change(Capability::LoginShells, REQUEST_TIMEOUT, Error::HostTooOld, ask).await {
        Ok(ServerMessage::ShellCloseResult(_)) | Err(Error::ShellGone) => Ok(()),
        Ok(_) => Err(Error::OutcomeUnknown),
        Err(reason) => Err(reason),
    }
}

fn terminal(host: &Host, id: &ShellId, pushes: Stream, shown: TerminalSize, replay: Option<TerminalEvent>) -> Terminal {
    let shown = Arc::new(Mutex::new(shown));
    let showing = shown.clone();
    Terminal::of_shell(host.clone(), id.clone(), shown, pushes, |pushes, events| show(pushes, events, showing, replay))
}

/// 主機不說這件事,由 [`attached_again`] 告訴原來接著的那一個。
const ATTACHED_AGAIN: &str = "purrdr:attached_again";

/// 同一條連線又接上了這個 Shell,原來的就此結束。
pub(crate) fn attached_again(shell_id: String) -> ServerMessage {
    ServerMessage::ShellDetached(ShellDetached {
        shell_id,
        reason: ATTACHED_AGAIN.to_owned(),
    })
}

/// 把主機的推送交給使用者,直到結束。主機不說輸出是哪個大小,用最近一次要求的。
async fn show(mut pushes: Stream, events: mpsc::Sender<TerminalEvent>, shown: Arc<Mutex<TerminalSize>>, replay: Option<TerminalEvent>) {
    if let Some(replay) = replay
        && events.send(replay).await.is_err()
    {
        return;
    }
    loop {
        let event = match pushes.next().await {
            Some(ServerMessage::ShellOutput(output)) => match STANDARD.decode(&output.bytes) {
                Ok(bytes) => TerminalEvent::Output {
                    size: *shown.lock().unwrap_or_else(PoisonError::into_inner),
                    bytes,
                },
                Err(_) => TerminalEvent::Closed(TerminalEnd::Interrupted),
            },
            Some(ServerMessage::ShellClosed(closed)) => TerminalEvent::Closed(ending(&closed)),
            Some(ServerMessage::ShellDetached(detached)) if detached.reason == ATTACHED_AGAIN => TerminalEvent::Closed(TerminalEnd::TakenOver),
            Some(ServerMessage::ShellDetached(_)) | None => TerminalEvent::Closed(TerminalEnd::Interrupted),
            Some(_) => continue,
        };
        let closed = matches!(event, TerminalEvent::Closed(_));
        if events.send(event).await.is_err() || closed {
            return;
        }
    }
}

fn ending(closed: &ShellClosed) -> TerminalEnd {
    match closed.reason.as_str() {
        "exited" => TerminalEnd::Exited,
        "closed" => TerminalEnd::Ended,
        "idle" => TerminalEnd::Idle,
        "device_revoked" => TerminalEnd::DeviceRevoked,
        "shutdown" => TerminalEnd::HostStopped,
        _ => TerminalEnd::Unknown,
    }
}
