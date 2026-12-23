use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::calls::{CallFailure, Event, OrcaCalls, Subscription};
use super::terminal_frame::{Opcode, TerminalStreamFrame};
use crate::agent_source::{ActFailure, ActResult, Outcome};
use crate::agent_terminal::{AttachedTerminal, TerminalAccess, TerminalEnd, TerminalScreen, TerminalWrite, terminal_writes};
use crate::text_format::hex;

const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
const LISTED_TERMINALS: u32 = 10_000;
const MAXIMUM_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
const GONE: [&str; 4] = ["terminal_handle_stale", "terminal_exited", "terminal_gone", "terminal_not_writable"];
const UNDECIDED: [&str; 4] = ["runtime_error", "request_aborted", "timeout", ""];
const NOT_TAKEN: &str = "Orca did not take the input";

type Feeds = HashMap<(String, TerminalAccess), (Arc<TerminalScreen>, mpsc::WeakSender<TerminalWrite>)>;

/// 同一個終端機、同一種權限的人共用一條 Orca 訂閱:Orca 只記最後一條手機訂閱,各開一條時先離開的會帶走別人的輸入資格。
#[derive(Clone, Default)]
pub(super) struct Terminals {
    feeds: Arc<Mutex<Feeds>>,
}

impl Terminals {
    pub fn attach(&self, calls: &OrcaCalls, pane_key: String, access: TerminalAccess) -> AttachedTerminal {
        let mut feeds = self.feeds.lock().unwrap_or_else(PoisonError::into_inner);
        feeds.retain(|_, (screen, writer)| screen.ended().is_none() && writer.strong_count() > 0);
        let key = (pane_key, access);
        if let Some((screen, writer)) = feeds.get(&key)
            && let Some(writer) = writer.upgrade()
        {
            return AttachedTerminal::new(screen.clone(), writer, access);
        }
        let screen = Arc::new(TerminalScreen::default());
        let (writer, writes) = terminal_writes();
        tokio::spawn(follow(calls.clone(), key.0.clone(), access, screen.clone(), writes));
        feeds.insert(key, (screen.clone(), writer.downgrade()));
        AttachedTerminal::new(screen, writer, access)
    }
}

async fn follow(calls: OrcaCalls, pane_key: String, access: TerminalAccess, screen: Arc<TerminalScreen>, mut writes: mpsc::Receiver<TerminalWrite>) {
    let end = match open(&calls, &pane_key, access).await {
        Ok((handle, client, mut stream)) => {
            tokio::select! {
                end = show(&mut stream, &screen) => match end {
                    TerminalEnd::Exited if is_connected(&calls, &handle).await => TerminalEnd::Disconnected,
                    end => end,
                },
                () = write_all(&calls, &handle, &client, &screen, &mut writes) => TerminalEnd::Disconnected,
            }
        }
        Err(end) => end,
    };
    screen.end(end);
    writes.close();
    while let Ok(write) = writes.try_recv() {
        let _ = write.result.send(Err(end.failure()));
    }
}

async fn open(calls: &OrcaCalls, pane_key: &str, access: TerminalAccess) -> Result<(String, String, Subscription), TerminalEnd> {
    let handle = find(calls, |terminal| {
        let (tab, leaf) = (terminal["tabId"].as_str(), terminal["leafId"].as_str());
        tab.zip(leaf).is_some_and(|(tab, leaf)| format!("{tab}:{leaf}") == pane_key)
    })
    .await
    .map_err(|_| TerminalEnd::Disconnected)?
    .and_then(|terminal| terminal["handle"].as_str().map(str::to_owned))
    .ok_or(TerminalEnd::NotFound)?;
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random).map_err(|_| TerminalEnd::Disconnected)?;
    let client = format!("purrdr-{}", hex(&random));
    let kind = match access {
        TerminalAccess::View => "desktop",
        TerminalAccess::Control => "mobile",
    };
    let params = json!({
        "terminal": handle,
        "client": { "id": client, "type": kind },
        "capabilities": { "terminalBinaryStream": 1 },
    });
    let subscription_id = format!("{handle}:{client}");
    let stream = calls.subscribe("terminal.subscribe", params, |request_id| {
        Some(("terminal.unsubscribe", json!({ "subscriptionId": subscription_id, "requestId": request_id })))
    });
    Ok((handle, client, stream))
}

async fn find(calls: &OrcaCalls, is_wanted: impl Fn(&Value) -> bool) -> Result<Option<Value>, CallFailure> {
    let params = json!({ "limit": LISTED_TERMINALS, "includePreview": false, "includeVisualLayouts": false });
    let mut list = calls.call("terminal.list", params).await?;
    let terminals = match list["terminals"].take() {
        Value::Array(terminals) => terminals,
        _ => return Err(CallFailure::NoAnswer),
    };
    Ok(terminals.into_iter().find(is_wanted))
}

async fn is_connected(calls: &OrcaCalls, handle: &str) -> bool {
    !matches!(
        find(calls, |terminal| terminal["handle"] == handle && terminal["connected"] == true).await,
        Ok(None)
    )
}

async fn show(stream: &mut Subscription, screen: &TerminalScreen) -> TerminalEnd {
    let mut snapshot: Option<Snapshot> = None;
    loop {
        let event = if screen.is_open() {
            stream.next_event().await
        } else {
            match tokio::time::timeout(OPEN_TIMEOUT, stream.next_event()).await {
                Ok(event) => event,
                Err(_) => return TerminalEnd::Disconnected,
            }
        };
        let frame = match event {
            Event::Reply(Ok(reply)) if reply["type"] == "end" => return TerminalEnd::Exited,
            Event::Reply(Ok(reply)) if reply["type"] == "subscribed" && reply["streamId"].is_null() => return TerminalEnd::NotFound,
            Event::Reply(Ok(_)) => continue,
            Event::Reply(Err(CallFailure::Refused(code))) if GONE.contains(&code.as_str()) => return TerminalEnd::NotFound,
            Event::Reply(Err(_)) => return TerminalEnd::Disconnected,
            Event::Binary(bytes) => match TerminalStreamFrame::read(bytes) {
                Some(frame) => frame,
                None => continue,
            },
        };
        match frame.opcode {
            Opcode::Output => screen.output(frame.payload),
            Opcode::SnapshotStart => snapshot = Snapshot::start(&frame.payload),
            Opcode::SnapshotChunk => {
                if let Some(snapshot) = &mut snapshot {
                    if snapshot.content.len() + frame.payload.len() > MAXIMUM_SNAPSHOT_BYTES {
                        return TerminalEnd::Disconnected;
                    }
                    snapshot.content.extend_from_slice(&frame.payload);
                }
            }
            Opcode::SnapshotEnd => {
                if let Some(Snapshot {
                    columns,
                    rows,
                    mut content,
                    tail,
                }) = snapshot.take()
                {
                    content.extend_from_slice(tail.as_bytes());
                    screen.redraw(columns, rows, &content);
                }
            }
            Opcode::Resized => {
                if let Some((columns, rows)) = serde_json::from_slice(&frame.payload).ok().as_ref().and_then(size) {
                    screen.resize(columns, rows);
                }
            }
        }
    }
}

struct Snapshot {
    columns: usize,
    rows: usize,
    content: Vec<u8>,
    tail: String,
}

impl Snapshot {
    fn start(payload: &Bytes) -> Option<Self> {
        let meta: Value = serde_json::from_slice(payload).ok()?;
        let (columns, rows) = size(&meta)?;
        Some(Snapshot {
            columns,
            rows,
            content: Vec::new(),
            tail: meta["pendingEscapeTailAnsi"].as_str().unwrap_or_default().to_owned(),
        })
    }
}

fn size(meta: &Value) -> Option<(usize, usize)> {
    let count = |field: &str| meta[field].as_u64().and_then(|count| usize::try_from(count).ok()).filter(|count| *count > 0);
    Some((count("cols")?, count("rows")?))
}

async fn write_all(calls: &OrcaCalls, handle: &str, client: &str, screen: &TerminalScreen, writes: &mut mpsc::Receiver<TerminalWrite>) {
    if screen.opened().await.is_err() {
        return std::future::pending().await;
    }
    while let Some(TerminalWrite { text, result }) = writes.recv().await {
        let _ = result.send(write(calls, handle, client, &text).await);
    }
}

async fn write(calls: &OrcaCalls, handle: &str, client: &str, text: &str) -> ActResult {
    let params = json!({
        "terminal": handle,
        "text": text,
        "client": { "id": client, "type": "mobile" },
        "requireWriteSettlement": true,
    });
    match calls.call("terminal.send", params).await {
        Ok(reply) => {
            let sent = &reply["send"];
            let settlement = &sent["writeSettlement"];
            match sent["accepted"].as_bool() {
                Some(true) => Ok(Outcome::Accepted),
                Some(false) if settlement["outcome"] == "unverifiable" && settlement["bytesHandedToTransport"] != false => Ok(Outcome::Unproven),
                Some(false) => Err(ActFailure::Refused(NOT_TAKEN.to_owned())),
                None => Ok(Outcome::Unproven),
            }
        }
        Err(CallFailure::NotSent) => Err(ActFailure::Unavailable),
        Err(CallFailure::Refused(code)) if GONE.contains(&code.as_str()) => Err(ActFailure::Changed),
        Err(CallFailure::Refused(code)) if !UNDECIDED.contains(&code.as_str()) => Err(ActFailure::Refused(NOT_TAKEN.to_owned())),
        Err(_) => Ok(Outcome::Unproven),
    }
}
