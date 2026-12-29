use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::calls::{CallFailure, Event, OrcaCalls, Subscription};
use super::fitted::{Debt, Fitted, Report, Standing, standing};
use super::terminal_frame::{Opcode, TerminalStreamFrame};
use crate::agent_source::{ActFailure, ActResult, Outcome};
use crate::agent_terminal::{AttachedTerminal, TerminalAccess, TerminalEnd, TerminalScreen, TerminalWrite, Viewport, terminal_writes};
use crate::random_key::random_key;
use crate::service_log::ServiceLog;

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
            fitted: Fitted::load(state_directory.join(FITTED_FILE), ServiceLog::under(state_directory)),
            closing: Arc::new(watch::channel(false).0),
        }
    }

    pub async fn restore_all(&self) {
        self.closing.send_replace(true);
        self.closing.closed().await;
    }

    /// 上一次沒還原成(Orca 斷線、主機服務被強制結束)的 Pane,連上後補還原;沒做成再試一次。
    pub async fn restore_left(&self, calls: &OrcaCalls) {
        let _running = self.closing.subscribe();
        for pane_key in self.fitted.panes() {
            self.settle_pane(calls, &pane_key).await;
            self.settle_pane(calls, &pane_key).await;
        }
    }

    fn feeds(&self) -> MutexGuard<'_, Feeds> {
        self.feeds.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_watched(&self, pane_key: &str) -> bool {
        is_watched(&self.feeds(), pane_key)
    }

    /// 欠的還原做完了(或不欠了)。有新的手機在看時紀錄留給它;拿著 `feeds` 的鎖,新的訂閱插不進來。
    fn forget(&self, pane_key: &str) {
        let feeds = self.feeds();
        if !is_watched(&feeds, pane_key) {
            self.fitted.remove(pane_key);
        }
    }

    /// 訂閱結束:沒有別的手機在看時,把欠的還原做掉。做不成(或 handle 換了)照 Pane 重新找一次。
    async fn leave(&self, calls: &OrcaCalls, pane_key: &str, handle: &str, stream: Subscription, end: TerminalEnd) {
        if self.is_watched(pane_key) {
            return;
        }
        let Some(debt) = self.fitted.debt(pane_key) else { return };
        let now = standing(&debt);
        if matches!(end, TerminalEnd::Exited | TerminalEnd::NotFound) || now == Standing::Unknown {
            drop(stream);
        } else if self.execute(calls, pane_key, handle, stream, now).await {
            return;
        }
        self.settle_pane(calls, pane_key).await;
    }

    /// 沒有訂閱在看的 Pane:先看它現在的樣子再決定。查不到、看不到就留著紀錄。
    async fn settle_pane(&self, calls: &OrcaCalls, pane_key: &str) {
        if self.is_watched(pane_key) || self.fitted.debt(pane_key).is_none() {
            return;
        }
        let Ok(found) = find(calls, |terminal| is_pane(terminal, pane_key)).await else {
            return;
        };
        let found = found.filter(|terminal| terminal["connected"] != false);
        let Some(handle) = found.as_ref().and_then(|terminal| terminal["handle"].as_str()) else {
            return self.forget(pane_key);
        };
        let Some((report, stream)) = look(calls, handle).await else { return };
        if self.is_watched(pane_key) {
            return;
        }
        let mut now = Standing::Unknown;
        self.fitted.update(pane_key, |debt| now = debt.looked(report));
        self.execute(calls, pane_key, handle, stream, now).await;
    }

    /// 唯一送 desktop、解除訂閱、改回 auto 的地方。回傳有沒有做完。
    async fn execute(&self, calls: &OrcaCalls, pane_key: &str, handle: &str, stream: Subscription, settlement: Standing) -> bool {
        let is_done = match settlement {
            Standing::Theirs => true,
            Standing::Unknown => false,
            // 解除訂閱後才改回 auto,不然 Orca 會照這支手機的尺寸再排一次。
            Standing::Pinned => {
                drop(stream);
                set_display_mode(calls, handle, "auto").await.is_ok()
            }
            Standing::Ours => {
                let is_restored = pin_to_desktop(calls, handle, &self.fitted, pane_key).await;
                drop(stream);
                is_restored && set_display_mode(calls, handle, "auto").await.is_ok()
            }
        };
        if is_done {
            if settlement != Standing::Theirs {
                self.fitted.update(pane_key, Debt::unpin);
            }
            self.forget(pane_key);
        }
        is_done
    }

    pub fn attach(&self, calls: &OrcaCalls, pane_key: String, access: TerminalAccess, viewport: Option<Viewport>) -> AttachedTerminal {
        let mut feeds = self.feeds();
        let closing = self.closing.subscribe();
        // 要結束了:新的訂閱不接,接了也來不及還原。
        if *closing.borrow() {
            let screen = Arc::new(TerminalScreen::default());
            screen.end(TerminalEnd::Disconnected);
            return AttachedTerminal::new(screen, terminal_writes().0, access);
        }
        feeds.retain(|_, (screen, writer)| screen.ended().is_none() && writer.strong_count() > 0);
        let key = (pane_key, access);
        if let Some((screen, writer)) = feeds.get(&key)
            && let Some(writer) = writer.upgrade()
        {
            let terminal = sized(AttachedTerminal::new(screen.clone(), writer, access), viewport);
            // 已經在訂閱:使用者打開或接管時,由那條訂閱拿回控制。
            if viewport.is_some_and(|viewport| viewport.is_user_opened) {
                screen.claim();
            }
            return terminal;
        }
        let screen = Arc::new(TerminalScreen::default());
        let (writer, writes) = terminal_writes();
        // 先記下格數再開始訂閱,訂閱才帶得到。
        let terminal = sized(AttachedTerminal::new(screen.clone(), writer.clone(), access), viewport);
        feeds.insert(key.clone(), (screen.clone(), writer.downgrade()));
        let opening = Opening {
            is_user_opened: viewport.is_some_and(|viewport| viewport.is_user_opened),
            claims: screen.claims(),
        };
        tokio::spawn(follow(self.clone(), closing, calls.clone(), key, screen, writes, opening));
        terminal
    }
}

fn is_watched(feeds: &Feeds, pane_key: &str) -> bool {
    feeds.iter().any(|((watched, access), (screen, writer))| {
        watched == pane_key && *access == TerminalAccess::Control && screen.ended().is_none() && writer.strong_count() > 0
    })
}

fn sized(terminal: AttachedTerminal, viewport: Option<Viewport>) -> AttachedTerminal {
    if let Some(Viewport { size: (columns, rows), .. }) = viewport {
        terminal.fit(columns, rows);
    }
    terminal
}

struct Opening {
    is_user_opened: bool,
    claims: watch::Receiver<u64>,
}

async fn follow(
    terminals: Terminals,
    mut closing: watch::Receiver<bool>,
    calls: OrcaCalls,
    (pane_key, access): (String, TerminalAccess),
    screen: Arc<TerminalScreen>,
    mut writes: mpsc::Receiver<TerminalWrite>,
    Opening { is_user_opened, mut claims }: Opening,
) {
    let mut wanted = screen.wanted_size();
    let size = wanted.borrow_and_update().map(clamped);
    let end = match open(&terminals.fitted, &calls, &pane_key, access, size, is_user_opened).await {
        Ok((handle, client, mut stream)) => {
            let mut fit = Fit {
                calls: &calls,
                handle: &handle,
                client: &client,
                pane_key: &pane_key,
                fitted: &terminals.fitted,
                sent: size,
            };
            // 只有這條(手機的)訂閱看到的尺寸算數:唯讀的訂閱不欠任何東西。
            let observe = |report| {
                if access == TerminalAccess::Control {
                    terminals.fitted.update(&pane_key, |debt| debt.observe(report));
                }
            };
            let end = tokio::select! {
                end = show(&mut stream, &screen, observe) => {
                    if access == TerminalAccess::Control {
                        terminals.fitted.update(&pane_key, Debt::lost_sight);
                    }
                    match end {
                        TerminalEnd::Exited | TerminalEnd::NotFound if is_connected(&calls, &pane_key).await => TerminalEnd::Disconnected,
                        end => end,
                    }
                }
                () = write_all(&calls, &handle, &client, &screen, &mut writes) => TerminalEnd::Disconnected,
                () = fit.follow(&screen, &mut wanted, &mut claims) => TerminalEnd::Disconnected,
                () = is_closing(&mut closing) => TerminalEnd::Disconnected,
            };
            screen.end(end);
            if access == TerminalAccess::Control {
                terminals.leave(&calls, &pane_key, &handle, stream, end).await;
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
    /// 最後送給 Orca 的格數。
    sent: Option<(usize, usize)>,
}

impl Fit<'_> {
    async fn follow(&mut self, screen: &TerminalScreen, wanted: &mut watch::Receiver<Option<(usize, usize)>>, claims: &mut watch::Receiver<u64>) {
        if screen.opened().await.is_ok() {
            loop {
                let is_claim = tokio::select! {
                    changed = wanted.changed() => if changed.is_ok() { false } else { break },
                    changed = claims.changed() => if changed.is_ok() { true } else { break },
                };
                let size = wanted.borrow_and_update().map(clamped);
                match size {
                    Some(size) if is_claim => self.resize(size, true).await,
                    Some(size) => self.resize(size, false).await,
                    // 全部離開時留給 `leave`;還有人(不帶格數)在用才在這裡換回電腦尺寸。
                    None if screen.has_seats() => self.restore().await,
                    None => {}
                }
            }
        }
        std::future::pending().await
    }

    fn is_pinned(&self) -> bool {
        self.fitted.debt(self.pane_key).is_some_and(|debt| debt.is_pinned())
    }

    /// 平常不帶 `claim`:電腦收回控制後 Orca 不會套用。`is_claim` 是使用者要拿回控制。
    async fn resize(&mut self, size: (usize, usize), is_claim: bool) {
        let is_pinned = self.is_pinned();
        if self.sent == Some(size) && !is_pinned && !is_claim {
            return;
        }
        // 先記下再送,送到一半被取消也補得回來。
        self.fitted.change(self.pane_key, |debt| debt.ask(size));
        self.sent = Some(size);
        if is_pinned && set_display_mode(self.calls, self.handle, "auto").await.is_ok() {
            self.fitted.update(self.pane_key, Debt::unpin);
        }
        // Orca 在電腦沒有收回控制時不理帶 `claim` 的格數,要再照平常送一次。
        if is_claim && self.update_viewport(size, true).await != Some(false) {
            return;
        }
        if self.update_viewport(size, false).await == Some(false) {
            self.fitted.update(self.pane_key, |debt| debt.refused(size));
        }
    }

    /// Orca 有沒有套用;出錯是不知道。
    async fn update_viewport(&self, (columns, rows): (usize, usize), is_claim: bool) -> Option<bool> {
        let mut params = json!({
            "terminal": self.handle,
            "client": { "id": self.client, "type": "mobile" },
            "viewport": { "cols": columns, "rows": rows },
        });
        if is_claim {
            params["claim"] = json!(true);
        }
        self.calls.call("terminal.updateViewport", params).await.ok()?["applied"].as_bool()
    }

    async fn restore(&mut self) {
        let Some(debt) = self.fitted.debt(self.pane_key) else { return };
        let mut now = standing(&debt);
        if now == Standing::Unknown
            && let Some((report, _stream)) = look(self.calls, self.handle).await
        {
            self.fitted.update(self.pane_key, |debt| now = debt.looked(report));
        }
        if now == Standing::Ours {
            pin_to_desktop(self.calls, self.handle, self.fitted, self.pane_key).await;
        }
    }
}

async fn set_display_mode(calls: &OrcaCalls, handle: &str, mode: &str) -> Result<(), CallFailure> {
    calls
        .call("terminal.setDisplayMode", json!({ "terminal": handle, "mode": mode }))
        .await
        .map(drop)
}

/// 換回電腦尺寸。先記下是我們停的;Orca 明說沒做就收回,沒回覆的當成可能做了。
async fn pin_to_desktop(calls: &OrcaCalls, handle: &str, fitted: &Fitted, pane_key: &str) -> bool {
    fitted.update(pane_key, Debt::pin);
    let failure = match set_display_mode(calls, handle, "desktop").await {
        Ok(()) => return true,
        Err(failure) => failure,
    };
    if matches!(failure, CallFailure::Refused(_) | CallFailure::NotSent) {
        fitted.update(pane_key, Debt::unpin);
    }
    false
}

fn clamped((columns, rows): (usize, usize)) -> (usize, usize) {
    (columns.clamp(COLUMNS.0, COLUMNS.1), rows.clamp(ROWS.0, ROWS.1))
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
    is_user_opened: bool,
) -> Result<(String, String, Subscription), TerminalEnd> {
    // 結束的終端機訂閱要等十秒 Orca 才回,清單上看得出來就不訂。
    let handle = find(calls, |terminal| is_pane(terminal, pane_key))
        .await
        .map_err(|_| TerminalEnd::Disconnected)?
        .filter(|terminal| terminal["connected"] != false)
        .and_then(|terminal| terminal["handle"].as_str().map(str::to_owned))
        .ok_or(TerminalEnd::NotFound)?;
    let client = client_id().ok_or(TerminalEnd::Disconnected)?;
    let kind = match access {
        TerminalAccess::View => "desktop",
        TerminalAccess::Control => "mobile",
    };
    let mut params = json!({ "type": kind });
    if let Some((columns, rows)) = size {
        fitted.change(pane_key, |debt| debt.ask((columns, rows)));
        params = json!({ "type": kind, "viewport": { "cols": columns, "rows": rows } });
        // 使用者自己打開(或按接管)才解除電腦先前收回控制的狀態;自動重接不搶。
        if is_user_opened {
            params["intent"] = json!("user");
        }
    }
    let stream = subscribe(calls, &handle, &client, params);
    Ok((handle, client, stream))
}

fn client_id() -> Option<String> {
    Some(format!("purrdr-{}", random_key()?))
}

/// `options` 是 `client.type` 加上要的尺寸。
fn subscribe(calls: &OrcaCalls, handle: &str, client: &str, mut options: Value) -> Subscription {
    let kind = options["type"].take();
    options.as_object_mut().map(|options| options.remove("type"));
    options["terminal"] = json!(handle);
    options["client"] = json!({ "id": client, "type": kind });
    options["capabilities"] = json!({ "terminalBinaryStream": 1 });
    let subscription_id = format!("{handle}:{client}");
    calls.subscribe("terminal.subscribe", options, |request_id| {
        Some(("terminal.unsubscribe", json!({ "subscriptionId": subscription_id, "requestId": request_id })))
    })
}

/// 只看一眼終端機現在的樣子,不帶尺寸、不影響它。
async fn look(calls: &OrcaCalls, handle: &str) -> Option<(Report, Subscription)> {
    let mut stream = subscribe(calls, handle, &client_id()?, json!({ "type": "desktop" }));
    let report = tokio::time::timeout(OPEN_TIMEOUT, async {
        loop {
            match stream.next_event().await {
                Event::Reply(Ok(reply)) if reply["type"] == "end" => return None,
                Event::Reply(Ok(_)) => {}
                Event::Reply(Err(_)) => return None,
                Event::Binary(bytes) => {
                    let frame = TerminalStreamFrame::read(bytes);
                    if let Some(frame) = frame.filter(|frame| matches!(frame.opcode, Opcode::SnapshotStart | Opcode::Resized)) {
                        return report(&frame.payload);
                    }
                }
            }
        }
    })
    .await
    .ok()??;
    Some((report, stream))
}

fn report(payload: &[u8]) -> Option<Report> {
    let meta: Value = serde_json::from_slice(payload).ok()?;
    Some(Report {
        is_desktop: meta["displayMode"] == "desktop",
        size: size(&meta)?,
    })
}

async fn find(calls: &OrcaCalls, is_wanted: impl Fn(&Value) -> bool) -> Result<Option<Value>, CallFailure> {
    let params = json!({ "limit": LISTED_TERMINALS, "includePreview": false, "includeVisualLayouts": false });
    let mut list = calls.call("terminal.list", params).await?;
    let terminals = match list["terminals"].take() {
        Value::Array(terminals) => terminals,
        _ => return Err(CallFailure::NoAnswer),
    };
    let is_partial = list["truncated"] == true;
    match terminals.into_iter().find(is_wanted) {
        // 清單不全時找不到不代表沒有。
        None if is_partial => Err(CallFailure::NoAnswer),
        found => Ok(found),
    }
}

/// Pane 還有沒有連著的終端機(handle 換了也算)。
async fn is_connected(calls: &OrcaCalls, pane_key: &str) -> bool {
    !matches!(
        find(calls, |terminal| is_pane(terminal, pane_key) && terminal["connected"] == true).await,
        Ok(None)
    )
}

async fn show(stream: &mut Subscription, screen: &TerminalScreen, observe: impl Fn(Report)) -> TerminalEnd {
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
            Opcode::SnapshotStart => {
                if let Some(report) = report(&frame.payload) {
                    observe(report);
                }
                snapshot = Snapshot::start(&frame.payload);
            }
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
                if let Some(report) = report(&frame.payload) {
                    observe(report);
                    screen.resize(report.size.0, report.size.1);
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
