use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::calls::{CallFailure, Event, OrcaCalls, Subscription};
use super::terminal_frame::{Opcode, TerminalStreamFrame};
use crate::agent_source::{ActFailure, ActResult, Outcome};
use crate::agent_terminal::{AttachedTerminal, TerminalAccess, TerminalEnd, TerminalScreen, TerminalWrite, terminal_writes};
use crate::random_key::random_key;

const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
const LISTED_TERMINALS: u32 = 10_000;
const MAXIMUM_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
const GONE: [&str; 4] = ["terminal_handle_stale", "terminal_exited", "terminal_gone", "terminal_not_writable"];
const UNDECIDED: [&str; 4] = ["runtime_error", "request_aborted", "timeout", ""];
const NOT_TAKEN: &str = "Orca did not take the input";

type Feeds = HashMap<(String, TerminalAccess), (Arc<TerminalScreen>, mpsc::WeakSender<TerminalWrite>)>;

/// Orca 的 `terminal.updateViewport` 收的範圍。
const COLUMNS: (usize, usize) = (20, 1024);
const ROWS: (usize, usize) = (8, 500);
/// 狀態資料夾裡記著哪些 Pane 還排成手機尺寸。
const FITTED_FILE: &str = "orca-fitted-terminals.json";

#[derive(Clone)]
pub(super) struct Terminals {
    feeds: Arc<Mutex<Feeds>>,
    fitted: Fitted,
    /// 主機服務要結束了;每個訂閱留著一個接收端,全部放掉才算還原完。
    closing: Arc<watch::Sender<bool>>,
}

impl Terminals {
    pub fn new(state_directory: &Path) -> Self {
        Terminals {
            feeds: Arc::default(),
            fitted: Fitted::load(state_directory.join(FITTED_FILE)),
            closing: Arc::new(watch::channel(false).0),
        }
    }

    pub async fn restore_all(&self) {
        self.closing.send_replace(true);
        self.closing.closed().await;
    }

    /// 上一次沒還原成(Orca 斷線、主機服務被強制結束)的 Pane,連上後補還原。
    pub async fn restore_left(&self, calls: &OrcaCalls) {
        for pane_key in self.fitted.all() {
            if self.is_watched(&pane_key) {
                continue;
            }
            let Ok(found) = find(calls, |terminal| is_pane(terminal, &pane_key)).await else {
                continue;
            };
            let handle = found.as_ref().and_then(|terminal| terminal["handle"].as_str());
            let is_restored = match handle {
                Some(handle) => set_display_mode(calls, handle, "desktop").await && set_display_mode(calls, handle, "auto").await,
                None => true,
            };
            if is_restored {
                self.fitted.remove(&pane_key);
            }
        }
    }

    fn is_watched(&self, pane_key: &str) -> bool {
        let feeds = self.feeds.lock().unwrap_or_else(PoisonError::into_inner);
        feeds.iter().any(|((watched, access), (screen, writer))| {
            watched == pane_key && *access == TerminalAccess::Control && screen.ended().is_none() && writer.strong_count() > 0
        })
    }

    pub fn attach(&self, calls: &OrcaCalls, pane_key: String, access: TerminalAccess, size: Option<(usize, usize)>) -> AttachedTerminal {
        let mut feeds = self.feeds.lock().unwrap_or_else(PoisonError::into_inner);
        feeds.retain(|_, (screen, writer)| screen.ended().is_none() && writer.strong_count() > 0);
        let key = (pane_key, access);
        if let Some((screen, writer)) = feeds.get(&key)
            && let Some(writer) = writer.upgrade()
        {
            return sized(AttachedTerminal::new(screen.clone(), writer, access), size);
        }
        let screen = Arc::new(TerminalScreen::default());
        let (writer, writes) = terminal_writes();
        // 先記下格數再開始訂閱,訂閱才帶得到。
        let terminal = sized(AttachedTerminal::new(screen.clone(), writer.clone(), access), size);
        feeds.insert(key.clone(), (screen.clone(), writer.downgrade()));
        tokio::spawn(follow(self.clone(), self.closing.subscribe(), calls.clone(), key, screen, writes));
        terminal
    }
}

fn sized(terminal: AttachedTerminal, size: Option<(usize, usize)>) -> AttachedTerminal {
    if let Some((columns, rows)) = size {
        terminal.fit(columns, rows);
    }
    terminal
}

async fn follow(
    terminals: Terminals,
    mut closing: watch::Receiver<bool>,
    calls: OrcaCalls,
    (pane_key, access): (String, TerminalAccess),
    screen: Arc<TerminalScreen>,
    mut writes: mpsc::Receiver<TerminalWrite>,
) {
    let mut wanted = screen.wanted_size();
    let size = wanted.borrow_and_update().map(clamped);
    let end = match open(&terminals.fitted, &calls, &pane_key, access, size).await {
        Ok((handle, client, mut stream)) => {
            let mut fit = Fit {
                calls: &calls,
                handle: &handle,
                client: &client,
                pane_key: &pane_key,
                fitted: &terminals.fitted,
                sent: size,
                is_desktop: false,
            };
            let end = tokio::select! {
                end = show(&mut stream, &screen) => match end {
                    TerminalEnd::Exited if is_connected(&calls, &handle).await => TerminalEnd::Disconnected,
                    end => end,
                },
                () = write_all(&calls, &handle, &client, &screen, &mut writes) => TerminalEnd::Disconnected,
                () = fit.follow(&screen, &mut wanted) => TerminalEnd::Disconnected,
                () = is_closing(&mut closing) => TerminalEnd::Disconnected,
            };
            screen.end(end);
            if fit.sent.is_some() {
                let is_gone = matches!(end, TerminalEnd::Exited | TerminalEnd::NotFound);
                let is_restored = is_gone || fit.restore().await;
                drop(stream);
                // 解除訂閱後才改回 auto,不然 Orca 會照這支手機的尺寸再排一次。
                if is_restored && (is_gone || set_display_mode(&calls, &handle, "auto").await) && !terminals.is_watched(&pane_key) {
                    terminals.fitted.remove(&pane_key);
                }
            }
            end
        }
        Err(end) => end,
    };
    screen.end(end);
    writes.close();
    while let Ok(write) = writes.try_recv() {
        let _ = write.result.send(Err(end.failure()));
    }
}

async fn is_closing(closing: &mut watch::Receiver<bool>) {
    let _ = closing.wait_for(|is_closing| *is_closing).await;
}

/// 一個訂閱要 Orca 排的尺寸。格數怎麼還原交給 Orca,這裡不記舊尺寸。
struct Fit<'a> {
    calls: &'a OrcaCalls,
    handle: &'a str,
    client: &'a str,
    pane_key: &'a str,
    fitted: &'a Fitted,
    /// 最後送給 Orca 的格數;`None` 是沒改過尺寸。
    sent: Option<(usize, usize)>,
    /// 已經叫 Orca 換回電腦尺寸(顯示模式停在 desktop)。
    is_desktop: bool,
}

impl Fit<'_> {
    async fn follow(&mut self, screen: &TerminalScreen, wanted: &mut watch::Receiver<Option<(usize, usize)>>) {
        if screen.opened().await.is_ok() {
            while wanted.changed().await.is_ok() {
                let size = wanted.borrow_and_update().map(clamped);
                match size {
                    Some(size) => self.resize(size).await,
                    None if self.sent.is_some() => {
                        self.restore().await;
                    }
                    None => {}
                }
            }
        }
        std::future::pending().await
    }

    /// 不帶 `claim`:電腦收回控制後 Orca 不會套用。
    async fn resize(&mut self, size: (usize, usize)) {
        if self.sent == Some(size) && !self.is_desktop {
            return;
        }
        self.fitted.add(self.pane_key);
        self.sent = Some(size);
        if self.is_desktop && set_display_mode(self.calls, self.handle, "auto").await {
            self.is_desktop = false;
        }
        let params = json!({
            "terminal": self.handle,
            "client": { "id": self.client, "type": "mobile" },
            "viewport": { "cols": size.0, "rows": size.1 },
        });
        let _ = self.calls.call("terminal.updateViewport", params).await;
    }

    async fn restore(&mut self) -> bool {
        if !self.is_desktop {
            self.is_desktop = set_display_mode(self.calls, self.handle, "desktop").await;
        }
        self.is_desktop
    }
}

async fn set_display_mode(calls: &OrcaCalls, handle: &str, mode: &str) -> bool {
    calls.call("terminal.setDisplayMode", json!({ "terminal": handle, "mode": mode })).await.is_ok()
}

fn clamped((columns, rows): (usize, usize)) -> (usize, usize) {
    (columns.clamp(COLUMNS.0, COLUMNS.1), rows.clamp(ROWS.0, ROWS.1))
}

/// 排成手機尺寸、還沒還原的 Pane;寫進檔案,主機服務重啟後才補得回來。
#[derive(Clone)]
struct Fitted {
    path: PathBuf,
    panes: Arc<Mutex<BTreeSet<String>>>,
}

impl Fitted {
    fn load(path: PathBuf) -> Self {
        let panes = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Fitted {
            path,
            panes: Arc::new(Mutex::new(panes)),
        }
    }

    fn all(&self) -> Vec<String> {
        self.panes.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect()
    }

    fn add(&self, pane_key: &str) {
        self.change(|panes| panes.insert(pane_key.to_owned()));
    }

    fn remove(&self, pane_key: &str) {
        self.change(|panes| panes.remove(pane_key));
    }

    fn change(&self, change: impl FnOnce(&mut BTreeSet<String>) -> bool) {
        let mut panes = self.panes.lock().unwrap_or_else(PoisonError::into_inner);
        if change(&mut panes) {
            let contents = json!(*panes).to_string();
            let _ = crate::atomic_file::write_atomically(&self.path, contents.as_bytes());
        }
    }
}

fn is_pane(terminal: &Value, pane_key: &str) -> bool {
    let (tab, leaf) = (terminal["tabId"].as_str(), terminal["leafId"].as_str());
    tab.zip(leaf).is_some_and(|(tab, leaf)| format!("{tab}:{leaf}") == pane_key)
}

async fn open(
    fitted: &Fitted,
    calls: &OrcaCalls,
    pane_key: &str,
    access: TerminalAccess,
    size: Option<(usize, usize)>,
) -> Result<(String, String, Subscription), TerminalEnd> {
    // 結束的終端機訂閱要等十秒 Orca 才回,清單上看得出來就不訂。
    let handle = find(calls, |terminal| is_pane(terminal, pane_key))
        .await
        .map_err(|_| TerminalEnd::Disconnected)?
        .filter(|terminal| terminal["connected"] != false)
        .and_then(|terminal| terminal["handle"].as_str().map(str::to_owned))
        .ok_or(TerminalEnd::NotFound)?;
    let client = format!("purrdr-{}", random_key().ok_or(TerminalEnd::Disconnected)?);
    let kind = match access {
        TerminalAccess::View => "desktop",
        TerminalAccess::Control => "mobile",
    };
    let mut params = json!({
        "terminal": handle,
        "client": { "id": client, "type": kind },
        "capabilities": { "terminalBinaryStream": 1 },
    });
    if let Some((columns, rows)) = size {
        fitted.add(pane_key);
        params["viewport"] = json!({ "cols": columns, "rows": rows });
        // 使用者在手機上打開:解除電腦先前收回控制的狀態。
        params["intent"] = json!("user");
    }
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
