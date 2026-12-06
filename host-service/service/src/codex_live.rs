//! Codex 即時層(raychiutw/purrdr.host#206、purrdr.ios 的 A6 ADR):接上 Codex TUI 所用的共用 app-server daemon,
//! 把正在生成的回覆以 `conversation.live` 推給 app。對話紀錄仍是正本(ADR-0024),這裡只是上面的一層。
//!
//! 界線:
//! - **絕不啟動任何程式**:只連 `$CODEX_HOME/app-server-control/app-server-control.sock`(daemon 自己開的 control socket,
//!   同一個使用者);找不到就回報 `daemon_not_found`,不自己另開 `codex app-server`(會和 TUI 搶同一個 thread 的寫入)。
//! - **不讓 daemon 載入它沒在跑的 thread**:`thread/resume` 對沒載入的 thread 會從 rollout 載入並成為另一個寫入者
//!   (TUI 以 `--no-daemon` 跑時就是兩個寫入者)。所以先以 `thread/loaded/list` 確認 thread 已在 daemon 裡,不在就回報
//!   `thread_not_in_daemon`。
//! - **草稿只讀**:這個模組送給 daemon 的只有握手、查已載入的 thread 與加入,不回核准與提問;那些由
//!   `codex_requests`(raychiutw/purrdr.host#211)另開一條連線處理,它多送的只有手機的回覆與拒絕理由(`turn/steer`)。
//!   兩者合起來就是 [`CLIENT_METHODS`]。
//! - 草稿文字先遮蔽機密(同對話訊息的 `[REDACTED]` 規則)才送出;每則草稿帶到目前為止的全文,所以機密被 delta 切開也不會漏出片段。

// daemon 的傳輸是 unix socket;其他平台只回報 `unsupported_platform`,轉送草稿的部分只有測試用得到。
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::message_text;
use crate::protocol::{ConversationLive, ConversationLiveDraft, ConversationLiveReason, ConversationLiveState, ServerMessage};
use crate::subscription_queue::SubscriptionQueue;

/// 共用 daemon 的 control socket(相對 `CODEX_HOME`;codex-cli 0.174.0 實測)。
const CONTROL_SOCKET: [&str; 2] = ["app-server-control", "app-server-control.sock"];
/// 有共用 daemon 的最低 Codex 版本(rust-v0.157.0)。
const MINIMUM_VERSION: (u64, u64, u64) = (0, 157, 0);
/// 等 daemon 回應一個請求的上限。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// `thread/loaded/list` 最多翻幾頁。
const MAXIMUM_LOADED_PAGES: usize = 50;
/// 一則草稿最多送多長(bytes);更長的等寫完從對話紀錄出現。
const MAXIMUM_DRAFT_BYTES: usize = 256 << 10;

const INITIALIZE: &str = "initialize";
const INITIALIZED: &str = "initialized";
const LOADED_THREADS: &str = "thread/loaded/list";
const RESUME: &str = "thread/resume";
/// 把手機的拒絕理由送進正在等核准的那一輪(只有 `codex_requests` 用)。
pub(crate) const STEER: &str = "turn/steer";
/// 送給 daemon 的所有 method(守門測試核對):握手、查已載入的 thread、加入,以及拒絕理由。
pub const CLIENT_METHODS: [&str; 5] = [INITIALIZE, INITIALIZED, LOADED_THREADS, RESUME, STEER];

/// 即時層的設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodexLiveOptions {
    /// 接不上或斷線後多久重試。
    pub retry: Duration,
    /// 要不要常駐接上 daemon,把核准與提問轉成 Agent 請求(`codex_requests`,#211);只有只看草稿的測試會關掉。
    pub requests: bool,
}

impl Default for CodexLiveOptions {
    fn default() -> Self {
        CodexLiveOptions {
            retry: Duration::from_secs(5),
            requests: true,
        }
    }
}

/// 共用 daemon 的 control socket 路徑。
pub(crate) fn control_socket(codex_home: &Path) -> PathBuf {
    CONTROL_SOCKET.iter().fold(codex_home.to_owned(), |path, component| path.join(component))
}

/// initialize 回應的 userAgent(`<client 名稱>/<版本> (<平台>) …`)裡的 Codex 版本。
fn version_of(user_agent: &str) -> Option<(String, (u64, u64, u64))> {
    let text = user_agent.split_once('/')?.1.split_whitespace().next()?;
    let core = text.split(['-', '+']).next()?;
    let mut numbers = core.split('.').map(|part| part.parse::<u64>().ok());
    let version = (numbers.next()??, numbers.next()??, numbers.next()??);
    numbers.next().is_none().then(|| (text.to_owned(), version))
}

/// 這個 Agent 的對話要不要接即時層:不是 Codex 時只回報一次 `unsupported_agent`。
pub(crate) async fn unsupported(stream_id: String, queue: SubscriptionQueue) {
    let mut reporter = Reporter::new(stream_id, queue);
    reporter.status(ConversationLiveState::Unavailable, Some(ConversationLiveReason::UnsupportedAgent), None);
}

/// 一段 Codex 對話的即時層:讀 rollout 的 thread id,之後反覆嘗試接上 daemon、轉送草稿,斷了就重試,直到被中止
/// (`conversation.close`、連線結束)。
pub(crate) async fn run(codex_home: PathBuf, rollout: PathBuf, stream_id: String, queue: SubscriptionQueue, options: CodexLiveOptions) {
    let mut reporter = Reporter::new(stream_id, queue);
    let Some(thread_id) = crate::http::blocking(move || crate::transcript::codex_thread_id(&rollout)).await else {
        reporter.status(ConversationLiveState::Unavailable, Some(ConversationLiveReason::Failed), None);
        return;
    };
    let socket = control_socket(&codex_home);
    loop {
        let ended = attach(&socket, &thread_id, &mut reporter).await;
        reporter.status(ConversationLiveState::Unavailable, Some(ended.reason), ended.version);
        tokio::time::sleep(options.retry).await;
    }
}

/// 一次接上的結果:沒有即時層的原因。
pub(crate) struct Ended {
    reason: ConversationLiveReason,
    version: Option<String>,
}

impl Ended {
    fn because(reason: ConversationLiveReason) -> Self {
        Ended { reason, version: None }
    }
}

#[cfg(not(unix))]
async fn attach(_socket: &Path, _thread_id: &str, _reporter: &mut Reporter) -> Ended {
    Ended::because(ConversationLiveReason::UnsupportedPlatform)
}

#[cfg(unix)]
async fn attach(socket: &Path, thread_id: &str, reporter: &mut Reporter) -> Ended {
    match join(socket, thread_id).await {
        Ok((mut daemon, version)) => {
            reporter.status(ConversationLiveState::Live, None, version);
            daemon.forward(thread_id, reporter).await;
            Ended::because(ConversationLiveReason::Disconnected)
        }
        Err(ended) => ended,
    }
}

/// 連上 daemon 並完成握手(不加入任何 thread);回傳連線與 daemon 的 Codex 版本。
#[cfg(unix)]
async fn connect(socket: &Path) -> Result<(Daemon, Option<String>), Ended> {
    use ConversationLiveReason::{CodexTooOld, DaemonNotFound, Disconnected, Failed};

    let Ok(Ok(stream)) = tokio::time::timeout(REQUEST_TIMEOUT, tokio::net::UnixStream::connect(socket)).await else {
        return Err(Ended::because(DaemonNotFound));
    };
    let Ok(Ok((socket, _))) = tokio::time::timeout(REQUEST_TIMEOUT, tokio_tungstenite::client_async("ws://localhost/", stream)).await else {
        return Err(Ended::because(Failed));
    };
    let mut daemon = Daemon {
        socket,
        next_id: 1,
        backlog: VecDeque::new(),
    };
    let hello = json!({
        "clientInfo": {"name": "purrdr-host-service", "title": "Purrdr host service", "version": env!("CARGO_PKG_VERSION")},
        "capabilities": {"experimentalApi": true},
    });
    let Ok(initialized) = daemon.request(INITIALIZE, hello).await else {
        return Err(Ended::because(Failed));
    };
    let version = initialized.get("userAgent").and_then(Value::as_str).and_then(version_of);
    if let Some((text, number)) = &version
        && *number < MINIMUM_VERSION
    {
        return Err(Ended {
            reason: CodexTooOld,
            version: Some(text.clone()),
        });
    }
    if daemon.notify(INITIALIZED).await.is_err() {
        return Err(Ended::because(Disconnected));
    }
    Ok((daemon, version.map(|(text, _)| text)))
}

/// 連上 daemon 並加入已由它載入的 thread;回傳連線與 daemon 的 Codex 版本。
#[cfg(unix)]
pub(crate) async fn join(socket: &Path, thread_id: &str) -> Result<(Daemon, Option<String>), Ended> {
    use ConversationLiveReason::{Failed, ThreadNotInDaemon};

    let (mut daemon, version) = connect(socket).await?;
    match daemon.has_loaded(thread_id).await {
        Ok(true) => {}
        Ok(false) => return Err(Ended::because(ThreadNotInDaemon)),
        Err(()) => return Err(Ended::because(Failed)),
    }
    // excludeTurns:只要加入,不要整段歷史(歷史從對話紀錄讀)。
    if daemon.request(RESUME, json!({"threadId": thread_id, "excludeTurns": true})).await.is_err() {
        return Err(Ended::because(Failed));
    }
    Ok((daemon, version))
}

/// daemon 目前已載入的所有 thread(Pane 標題對應用,ADR-0028);連不上或讀不到回 `None`。
/// 只握手與列清單,不加入任何 thread,不讓 daemon 載入它沒在跑的 thread。
#[cfg(unix)]
pub(crate) async fn loaded_threads(socket: &Path) -> Option<Vec<String>> {
    let (mut daemon, _) = connect(socket).await.ok()?;
    daemon.loaded().await.ok()
}

#[cfg(not(unix))]
pub(crate) async fn loaded_threads(_socket: &Path) -> Option<Vec<String>> {
    None
}

#[cfg(unix)]
pub(crate) struct Daemon {
    socket: tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>,
    next_id: u64,
    /// 等回應時先收到的通知與 server 請求(例如加入時就在等的核准),之後由 `next` 先交出。
    backlog: VecDeque<Value>,
}

#[cfg(unix)]
impl Daemon {
    async fn send(&mut self, message: Value) -> Result<(), ()> {
        use futures_util::SinkExt;
        let text = tokio_tungstenite::tungstenite::Message::text(message.to_string());
        self.socket.send(text).await.map_err(|_| ())
    }

    /// 回覆 daemon 發起的請求(`id` 原樣帶回)。
    pub(crate) async fn respond(&mut self, id: &Value, result: Value) -> Result<(), ()> {
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": result})).await
    }

    /// 送出請求不等回應;回傳請求 id,回應由 `next` 交出。
    pub(crate) async fn start(&mut self, method: &str, params: Value) -> Result<u64, ()> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await?;
        Ok(id)
    }

    async fn notify(&mut self, method: &str) -> Result<(), ()> {
        self.send(json!({"jsonrpc": "2.0", "method": method})).await
    }

    /// 送出請求並等同 id 的回應;途中的通知與 server 請求留在 `backlog`。daemon 回錯誤、斷線或逾時都是 `Err`。
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, ()> {
        let id = self.start(method, params).await?;
        let deadline = tokio::time::Instant::now() + REQUEST_TIMEOUT;
        loop {
            let message = tokio::time::timeout_at(deadline, self.read()).await.map_err(|_| ())?.ok_or(())?;
            if message.get("method").is_none() && message.get("id") == Some(&json!(id)) {
                return message.get("result").cloned().ok_or(());
            }
            if message.get("method").is_some() {
                self.backlog.push_back(message);
            }
        }
    }

    /// 下一則 JSON 訊息(先交出等回應時收到的);連線結束時 `None`。可安全地在 `select!` 裡被取消。
    pub(crate) async fn next(&mut self) -> Option<Value> {
        match self.backlog.pop_front() {
            Some(message) => Some(message),
            None => self.read().await,
        }
    }

    async fn read(&mut self) -> Option<Value> {
        use futures_util::StreamExt;
        loop {
            match self.socket.next().await? {
                Ok(tokio_tungstenite::tungstenite::Message::Text(text)) => {
                    if let Ok(value) = serde_json::from_str(text.as_str()) {
                        return Some(value);
                    }
                }
                Ok(tokio_tungstenite::tungstenite::Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    /// 已載入的所有 thread(翻完所有頁)。
    async fn loaded(&mut self) -> Result<Vec<String>, ()> {
        let mut threads = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAXIMUM_LOADED_PAGES {
            let params = match &cursor {
                Some(cursor) => json!({"cursor": cursor}),
                None => json!({}),
            };
            let page = self.request(LOADED_THREADS, params).await?;
            let data = page.get("data").and_then(Value::as_array).ok_or(())?;
            threads.extend(data.iter().filter_map(Value::as_str).map(str::to_owned));
            match page.get("nextCursor").and_then(Value::as_str) {
                Some(next) => cursor = Some(next.to_owned()),
                None => return Ok(threads),
            }
        }
        Ok(threads)
    }

    /// 已載入的 thread 裡有沒有這一個(翻完所有頁)。
    async fn has_loaded(&mut self, thread_id: &str) -> Result<bool, ()> {
        let mut cursor: Option<String> = None;
        for _ in 0..MAXIMUM_LOADED_PAGES {
            let params = match &cursor {
                Some(cursor) => json!({"cursor": cursor}),
                None => json!({}),
            };
            let page = self.request(LOADED_THREADS, params).await?;
            let data = page.get("data").and_then(Value::as_array).ok_or(())?;
            if data.iter().any(|loaded| loaded.as_str() == Some(thread_id)) {
                return Ok(true);
            }
            match page.get("nextCursor").and_then(Value::as_str) {
                Some(next) => cursor = Some(next.to_owned()),
                None => return Ok(false),
            }
        }
        Ok(false)
    }

    /// 把通知轉成草稿推送,直到連線結束。同時到達的一批通知處理完才送草稿(一批只送每則的最新全文)。
    async fn forward(&mut self, thread_id: &str, reporter: &mut Reporter) {
        use futures_util::FutureExt;
        let mut drafts = Drafts::new(thread_id);
        while let Some(message) = self.next().await {
            let mut events = drafts.receive(&message);
            while let Some(Some(message)) = self.next().now_or_never() {
                events.extend(drafts.receive(&message));
            }
            events.extend(drafts.flush());
            for event in events {
                reporter.event(event);
            }
        }
    }
}

/// 送給 app 的即時事件(狀態以外)。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LiveEvent {
    Draft(ConversationLiveDraft),
    TurnCompleted(String),
}

/// 這段對話正在生成的回覆。只追從 `item/started` 開始看到的 `agentMessage`:接上時已經寫到一半的回覆不送
/// (缺了開頭的草稿會讓 app 顯示不完整的文字),等它寫完從對話紀錄出現。
pub(crate) struct Drafts {
    thread_id: String,
    /// item id → (turn id, 到目前為止的全文)。
    items: HashMap<String, (String, String)>,
    /// 這一批有新 delta、還沒送的 item(依第一次變動的順序)。
    changed: Vec<String>,
}

impl Drafts {
    pub(crate) fn new(thread_id: &str) -> Self {
        Drafts {
            thread_id: thread_id.to_owned(),
            items: HashMap::new(),
            changed: Vec::new(),
        }
    }

    /// 處理 daemon 的一則訊息;寫完的回覆與一輪結束立刻成為事件,delta 留到 `flush`。別的 thread、server 請求、回應都略過。
    pub(crate) fn receive(&mut self, message: &Value) -> Vec<LiveEvent> {
        let (Some(method), Some(params)) = (message.get("method").and_then(Value::as_str), message.get("params")) else {
            return Vec::new();
        };
        if message.get("id").is_some() || params.get("threadId").and_then(Value::as_str) != Some(self.thread_id.as_str()) {
            return Vec::new();
        }
        let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        match method {
            "item/started" => {
                let item = &params["item"];
                if let (Some("agentMessage"), Some(id), Some(turn)) = (item["type"].as_str(), text(item, "id"), text(params, "turnId")) {
                    self.items.insert(id, (turn, text(item, "text").unwrap_or_default()));
                }
                Vec::new()
            }
            "item/agentMessage/delta" => {
                if let (Some(id), Some(delta)) = (text(params, "itemId"), text(params, "delta"))
                    && let Some((_, so_far)) = self.items.get_mut(&id)
                {
                    so_far.push_str(&delta);
                    if !self.changed.contains(&id) {
                        self.changed.push(id);
                    }
                }
                Vec::new()
            }
            "item/completed" => {
                let item = &params["item"];
                let Some(id) = text(item, "id") else {
                    return Vec::new();
                };
                self.changed.retain(|changed| *changed != id);
                let Some((turn, so_far)) = self.items.remove(&id) else {
                    return Vec::new();
                };
                let final_text = text(item, "text").unwrap_or(so_far);
                draft(turn, id, &final_text, true).map(LiveEvent::Draft).into_iter().collect()
            }
            "turn/completed" => {
                let Some(turn) = params.get("turn").and_then(|turn| text(turn, "id")) else {
                    return Vec::new();
                };
                self.items.retain(|_, (item_turn, _)| *item_turn != turn);
                let items = &self.items;
                self.changed.retain(|id| items.contains_key(id));
                vec![LiveEvent::TurnCompleted(turn)]
            }
            _ => Vec::new(),
        }
    }

    /// 這一批有變動的回覆,各送一則最新全文。
    pub(crate) fn flush(&mut self) -> Vec<LiveEvent> {
        std::mem::take(&mut self.changed)
            .into_iter()
            .filter_map(|id| {
                let (turn, so_far) = self.items.get(&id)?;
                draft(turn.clone(), id, so_far, false).map(LiveEvent::Draft)
            })
            .collect()
    }
}

/// 遮蔽機密後的草稿;太長的不送。
fn draft(turn_id: String, item_id: String, text: &str, completed: bool) -> Option<ConversationLiveDraft> {
    (text.len() <= MAXIMUM_DRAFT_BYTES).then(|| ConversationLiveDraft {
        turn_id,
        item_id,
        text: message_text::redact(text),
        completed,
    })
}

/// 推給 app:狀態只在變了才送;狀態、寫完的草稿與一輪結束一定送到,進行中的草稿在 app 跟不上時可以丟(下一則帶全文)。
struct Reporter {
    stream_id: String,
    queue: SubscriptionQueue,
    last: Option<(ConversationLiveState, Option<ConversationLiveReason>)>,
}

impl Reporter {
    fn new(stream_id: String, queue: SubscriptionQueue) -> Self {
        Reporter { stream_id, queue, last: None }
    }

    fn message(&self, state: ConversationLiveState) -> ConversationLive {
        ConversationLive {
            stream_id: self.stream_id.clone(),
            state,
            reason: None,
            codex_version: None,
            draft: None,
            turn_completed: None,
        }
    }

    fn status(&mut self, state: ConversationLiveState, reason: Option<ConversationLiveReason>, codex_version: Option<String>) {
        if self.last == Some((state, reason)) {
            return;
        }
        self.last = Some((state, reason));
        let message = ConversationLive {
            reason,
            codex_version,
            ..self.message(state)
        };
        self.queue.offer(&ServerMessage::ConversationLive(message), true);
    }

    fn event(&mut self, event: LiveEvent) {
        let (message, must_deliver) = match event {
            LiveEvent::Draft(draft) => {
                let must_deliver = draft.completed;
                (
                    ConversationLive {
                        draft: Some(draft),
                        ..self.message(ConversationLiveState::Live)
                    },
                    must_deliver,
                )
            }
            LiveEvent::TurnCompleted(turn) => (
                ConversationLive {
                    turn_completed: Some(turn),
                    ..self.message(ConversationLiveState::Live)
                },
                true,
            ),
        };
        self.queue.offer(&ServerMessage::ConversationLive(message), must_deliver);
    }
}

#[cfg(test)]
mod tests;
