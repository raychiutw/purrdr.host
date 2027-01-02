//! 測試共用：假的 herdr socket 與 WebSocket client。

#![allow(dead_code)]

pub mod codex_app_server;
pub mod control_socket;
pub mod doorway;
pub mod fake_orca;
pub mod fake_relay;
#[cfg(unix)]
pub mod fake_ssh;
pub mod frozen_protocol;
pub mod https_app;
pub mod memory_source;
pub mod memory_terminal;
pub mod orca_usage;
pub mod relay_app;
pub mod relay_host;

mod bridge_round;
mod limits;
pub use limits::{APPROVAL_POLL, HANG_LIMIT, quiet_window};

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::HerdrVersionDeadline;
use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::antigravity_models::AntigravityModels;
use purrdr_host_service::claude_cli::ClaudeCli;
use purrdr_host_service::codex_live::CodexLiveOptions;
use purrdr_host_service::codex_usage::CodexCli;
use purrdr_host_service::device_approval::ApprovalPush;
use purrdr_host_service::device_store::{ApprovalDecision, DeviceStore, IssuedDevice};
use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_host_service::herdr_setup::{FetchError, HerdrSetupOptions, InstallerSource};
use purrdr_host_service::herdr_socket::{HerdrSocket, Platform};
use purrdr_host_service::herdr_update::{HerdrReleases, ReleaseList};
use purrdr_host_service::login_shell::LoginShellOptions;
use purrdr_host_service::protocol::TEMPORARY_FILE_LOCATIONS;
use purrdr_host_service::remote_management::ServiceManagement;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_host_service::{Heartbeat, HostServiceConfig, RunningHostService};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;

static NEXT_SOCKET: AtomicU32 = AtomicU32::new(0);

/// `host-service/service` 資料夾;交叉編譯到別台執行時以 `PURRDR_HOST_SERVICE_PACKAGE_DIR` 指定。
pub fn package_directory() -> PathBuf {
    std::env::var_os("PURRDR_HOST_SERVICE_PACKAGE_DIR").map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from)
}

/// 測試檔案的暫存區;交叉編譯到別台執行時以 `PURRDR_TEST_TMPDIR` 指定。
///
/// 不能在系統暫存目錄(`TEMPORARY_FILE_LOCATIONS`)底下：取檔規則放行 Agent 提到的暫存路徑，假家目錄放在那裡會整個被放行。
/// 例如 `CARGO_TARGET_DIR=/tmp/…` 時直接停下，要求以 `PURRDR_TEST_TMPDIR` 指到別處。
pub fn test_files_directory() -> PathBuf {
    let configured = std::env::var_os("PURRDR_TEST_TMPDIR").map_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")), PathBuf::from);
    assert!(
        !is_under_system_temporary_location(&configured),
        "測試檔案的暫存區 {} 在系統暫存目錄({TEMPORARY_FILE_LOCATIONS:?})底下：取檔規則會放行 Agent 提到的暫存路徑，假家目錄因此整個被放行。請設 PURRDR_TEST_TMPDIR 指到系統暫存目錄以外的資料夾。",
        configured.display()
    );
    configured
}

/// 建立資料夾後以實際路徑比對(macOS 的 `/var` 是 `/private/var` 的 symlink)。
fn is_under_system_temporary_location(directory: &Path) -> bool {
    std::fs::create_dir_all(directory).unwrap();
    let resolved = std::fs::canonicalize(directory).unwrap();
    TEMPORARY_FILE_LOCATIONS.iter().any(|location| resolved.starts_with(location))
}

thread_local! {
    static HERDR_REQUEST_TIMEOUT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// 存活期間,這個測試啟動的主機服務改用指定的 herdr 請求逾時。
pub struct HerdrRequestTimeout(());

impl Drop for HerdrRequestTimeout {
    fn drop(&mut self) {
        HERDR_REQUEST_TIMEOUT.set(None);
    }
}

pub fn herdr_requests_time_out_after(timeout: Duration) -> HerdrRequestTimeout {
    HERDR_REQUEST_TIMEOUT.set(Some(timeout));
    HerdrRequestTimeout(())
}

/// 不讓 herdr 請求逾時。`wait_for_request` 需要它:否則卡住的請求 10 秒就逾時,主機之後的重讀會讓它誤判為有發。
pub fn patient_herdr_requests() -> HerdrRequestTimeout {
    herdr_requests_time_out_after(HANG_LIMIT * 2)
}

fn herdr_request_timeout() -> Duration {
    HERDR_REQUEST_TIMEOUT
        .get()
        .unwrap_or(purrdr_host_service::herdr_client::DEFAULT_REQUEST_TIMEOUT)
}

/// 從真實主機錄下的 herdr 回應(repo 根目錄的 `fixtures/herdr-0.9.5/`)。
pub fn recorded(name: &str) -> Value {
    let path = package_directory().join("../../fixtures/herdr-0.9.5").join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(text.lines().next().unwrap()).unwrap()
}

/// 每個測試自己的 socket 路徑(Unix 在暫存資料夾，Windows 是 pipe 名稱)。
pub fn unique_socket() -> HerdrSocket {
    let name = format!("purrdr-host-service-test-{}-{}", std::process::id(), NEXT_SOCKET.fetch_add(1, Ordering::SeqCst));
    if cfg!(windows) {
        HerdrSocket::at_path(Platform::Windows, name)
    } else {
        HerdrSocket::at_path(Platform::Unix, std::env::temp_dir().join(format!("{name}.sock")).to_string_lossy().into_owned())
    }
}

/// 假的 herdr socket:每行請求依 method 回放一行錄製回應(換上請求的 id),並記下收到的請求。
///
/// `events.subscribe` 被接受(回應有 `result`)後連線保持開著，之後用 `push_event` 推事件、`end_subscriptions` 結束。
/// 跟 herdr 0.9.5 一樣:`pane.agent_status_changed` 沒帶 `pane_id` 的訂閱回 `invalid_request`(raychiutw/purrdr.host#71),
/// 事件只推給訂閱了那個類型(與那個 pane)的連線。
pub struct FakeHerdr {
    pub socket: HerdrSocket,
    shared: Arc<FakeHerdrState>,
}

struct FakeHerdrState {
    /// method → (回應, 回應前等多久)。
    replies: Mutex<HashMap<String, (Value, Duration)>>,
    requests: Mutex<Vec<Value>>,
    /// 被 `hold_next` 卡住、還沒回應就被對方關閉的請求數。
    abandoned: std::sync::atomic::AtomicUsize,
    subscriptions: Mutex<Vec<Subscription>>,
    /// 推給訂閱的事件行數(`push_event` 真的送出去的);觀察者每收到一行就處理一個事件。
    delivered_lines: std::sync::atomic::AtomicUsize,
    /// method → 只回一次的回應(先進先出，用完回到 `replies`)。
    once: Mutex<HashMap<String, std::collections::VecDeque<Value>>>,
    /// 畫面腳本:`pane.read` 回第(已收到的 send_keys／send_text 次數)張，超過就停在最後一張。
    screens: Mutex<Vec<String>>,
    /// method → 閘門(先進先出):收到該 method 的請求並記下後，等閘門放行才回應(測試明確指定交錯，不靠 sleep)。
    holds: Mutex<HashMap<String, std::collections::VecDeque<tokio::sync::oneshot::Receiver<()>>>>,
}

/// `FakeHerdr::hold_next` 回的閘門:丟掉或呼叫 `release` 就放行被擋住的那一個請求。
pub struct HoldGate {
    release: Option<tokio::sync::oneshot::Sender<()>>,
}

impl HoldGate {
    pub fn release(mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
    }
}

/// 一條開著的訂閱：訂了哪些(類型, pane)與推送的管道。
struct Subscription {
    filters: Vec<(String, Option<String>)>,
    pushes: tokio::sync::mpsc::UnboundedSender<Push>,
    /// herdr 已結束(`end_subscriptions`);連線可能還沒真的關，但不再算開著。
    ended: bool,
}

impl Subscription {
    /// herdr 的事件名稱有 `pane.agent_status_changed` 與 `workspace_closed` 兩種寫法，比對時把 `.` 當成 `_`。
    fn wants(&self, line: &Value) -> bool {
        let Some(event) = line["event"].as_str() else {
            return true;
        };
        let data = &line["data"];
        let pane = data["pane_id"].as_str().or_else(|| data["pane"]["pane_id"].as_str());
        let normalize = |name: &str| name.replace('.', "_");
        self.filters
            .iter()
            .any(|(kind, pane_id)| normalize(kind) == normalize(event) && pane_id.as_deref().is_none_or(|wanted| Some(wanted) == pane))
    }
}

/// 訂閱的 (類型, pane);`pane.agent_status_changed` 沒帶 `pane_id` 時回 None(herdr 拒絕)。
fn subscription_filters(params: &Value) -> Option<Vec<(String, Option<String>)>> {
    params["subscriptions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let kind = entry["type"].as_str().unwrap_or_default().to_owned();
            let pane_id = entry["pane_id"].as_str().map(str::to_owned);
            (kind != "pane.agent_status_changed" || pane_id.is_some()).then_some((kind, pane_id))
        })
        .collect()
}

/// 推給訂閱連線的東西。
enum Push {
    Line(Value),
    Close,
}

impl FakeHerdr {
    /// 依 method 回應;沒列到的 method 不回應而直接關閉連線。
    pub async fn start(replies: Vec<(&str, Value)>) -> FakeHerdr {
        FakeHerdr::start_delayed(replies.into_iter().map(|(method, reply)| (method, reply, Duration::ZERO)).collect()).await
    }

    /// 同 `start`,但每個 method 等指定的時間才回應(模擬 herdr 等待 agent)。
    pub async fn start_delayed(replies: Vec<(&str, Value, Duration)>) -> FakeHerdr {
        FakeHerdr::start_at(unique_socket(), replies).await
    }

    /// 在指定的 socket 開始聽(模擬 herdr 伺服器在主機服務之後才啟動)。
    pub async fn start_at(socket: HerdrSocket, replies: Vec<(&str, Value, Duration)>) -> FakeHerdr {
        let shared = Arc::new(FakeHerdrState {
            replies: Mutex::new(replies.into_iter().map(|(method, reply, delay)| (method.to_owned(), (reply, delay))).collect()),
            requests: Mutex::new(Vec::new()),
            abandoned: Default::default(),
            subscriptions: Mutex::new(Vec::new()),
            delivered_lines: std::sync::atomic::AtomicUsize::new(0),
            once: Mutex::new(HashMap::new()),
            screens: Mutex::new(Vec::new()),
            holds: Mutex::new(HashMap::new()),
        });
        listen(&socket, shared.clone());
        FakeHerdr { socket, shared }
    }

    /// 之後的 `method` 請求改回 `reply`(模擬 herdr 的狀態在測試中途改變)。
    pub fn set_reply(&self, method: &str, reply: Value) {
        self.shared.replies.lock().unwrap().insert(method.to_owned(), (reply, Duration::ZERO));
    }

    /// 之後收到 `method` 就關閉連線,不回應(模擬 herdr 收到之後才停)。
    pub fn drops(&self, method: &str) {
        self.shared.replies.lock().unwrap().remove(method);
    }

    /// 不再接受新的連線(模擬 herdr 停止);開著的連線不動。
    #[cfg(unix)]
    pub fn stop_listening(&self) {
        std::fs::remove_file(self.socket.native_name()).unwrap();
    }

    /// 停止之後在同一個 socket 重新開始聽。
    #[cfg(unix)]
    pub fn listen_again(&self) {
        listen(&self.socket, self.shared.clone());
    }

    /// 下一個 `method` 請求回 `reply`(只一次),之後回到原本的回應。
    pub fn reply_once(&self, method: &str, reply: Value) {
        self.shared.once.lock().unwrap().entry(method.to_owned()).or_default().push_back(reply);
    }

    /// 之後的 `pane.read` 依「已收到幾次 send_keys／send_text」回腳本裡對應的畫面(模擬每送一批鍵畫面變一次)。
    pub fn script_screens(&self, screens: Vec<String>) {
        *self.shared.screens.lock().unwrap() = screens;
    }

    /// 下一個 `method` 請求收到(已記進 `requests`)後先不回應，等回傳的閘門放行(或被丟掉)才回。
    pub fn hold_next(&self, method: &str) -> HoldGate {
        let (release, wait) = tokio::sync::oneshot::channel();
        self.shared.holds.lock().unwrap().entry(method.to_owned()).or_default().push_back(wait);
        HoldGate { release: Some(release) }
    }

    /// 卡住期間被主機關掉連線的請求數。
    pub fn abandoned_requests(&self) -> usize {
        self.shared.abandoned.load(Ordering::SeqCst)
    }

    /// 收到的請求(整行 JSON),依收到順序。
    pub fn requests(&self) -> Vec<Value> {
        self.shared.requests.lock().unwrap().clone()
    }

    /// 可以搬到別的 task 的「讀目前收到的請求」。
    pub fn requests_source(&self) -> Box<dyn Fn() -> Vec<Value> + Send + Sync> {
        let shared = self.shared.clone();
        Box::new(move || shared.requests.lock().unwrap().clone())
    }

    /// 收到的請求的 method,依收到順序。
    pub fn methods(&self) -> Vec<String> {
        self.requests()
            .iter()
            .map(|request| request["method"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// 對每條開著的訂閱推一行(事件或錯誤 envelope)。
    pub fn push_event(&self, line: Value) {
        for subscription in self.shared.subscriptions.lock().unwrap().iter() {
            // 已結束的訂閱收不到,不計:觀察者端只數讀到的行。
            if subscription.wants(&line) && subscription.pushes.send(Push::Line(line.clone())).is_ok() {
                self.shared.delivered_lines.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// 推給訂閱的事件行數(送出端的計數;觀察者端對應的是 `MarkKind::HerdrLine`,兩邊都以「行」計、一對一)。
    pub fn delivered_lines(&self) -> u64 {
        self.shared.delivered_lines.load(Ordering::SeqCst) as u64
    }

    /// 最後一次被接受的訂閱內容(類型, pane),依請求順序。
    pub fn last_subscription(&self) -> Vec<(String, Option<String>)> {
        self.shared
            .subscriptions
            .lock()
            .unwrap()
            .last()
            .map(|subscription| subscription.filters.clone())
            .unwrap_or_default()
    }

    /// herdr 結束每條訂閱：先送 `last_line`(例如 `events_lost`),再關閉連線。
    pub fn end_subscriptions(&self, last_line: Option<Value>) {
        for subscription in self.shared.subscriptions.lock().unwrap().iter_mut() {
            if let Some(line) = &last_line {
                let _ = subscription.pushes.send(Push::Line(line.clone()));
            }
            let _ = subscription.pushes.send(Push::Close);
            subscription.ended = true;
        }
    }

    /// 還開著的訂閱連線數(主機服務關掉的、herdr 已結束的不算)。
    pub fn open_subscriptions(&self) -> usize {
        self.shared
            .subscriptions
            .lock()
            .unwrap()
            .iter()
            .filter(|subscription| !subscription.ended && !subscription.pushes.is_closed())
            .count()
    }

    /// 目前收到幾次 `method`。
    pub fn count(&self, method: &str) -> usize {
        self.requests().iter().filter(|request| request["method"] == method).count()
    }

    /// 等第 `count` 次 `method`;等不到代表主機沒有向 herdr 發這個請求(測試要的就是「有發」)就失敗。
    /// 呼叫端要在啟動主機服務前持有 [`patient_herdr_requests`]。
    pub async fn wait_for_request(&self, method: &str, count: usize, message: &str) {
        assert!(
            HERDR_REQUEST_TIMEOUT.get().is_some_and(|timeout| timeout > HANG_LIMIT),
            "wait_for_request 需要先 patient_herdr_requests()"
        );
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while self.count(method) < count {
            assert!(tokio::time::Instant::now() < deadline, "{message}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// 等到條件成立。逾時只是「卡死」的保險(給很寬的 2 分鐘,CI 負載下也不會誤判);行為上的時間不在這裡斷言(#354)。
    pub async fn wait_until(&self, condition: impl Fn(&FakeHerdr) -> bool) {
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while !condition(self) {
            assert!(tokio::time::Instant::now() < deadline, "等假 herdr 的狀態逾時");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

async fn serve_connection<S: AsyncRead + AsyncWrite + Unpin>(stream: S, shared: Arc<FakeHerdrState>) {
    let (reading, mut writing) = tokio::io::split(stream);
    let mut reader = BufReader::new(reading);
    let (pushes, mut pushed) = tokio::sync::mpsc::unbounded_channel();
    let mut pushes = Some(pushes);
    let mut line = String::new();
    // 被 `hold_next` 卡住的請求:只有它的回覆等閘門,這條連線的推送照常送出(閘門放行後才接著處理它)。
    // 卡住期間照讀,只為了發現對方關了連線(主機一條連線只送一個請求)。
    let mut held: Option<(Value, tokio::sync::oneshot::Receiver<()>)> = None;
    loop {
        tokio::select! {
            read = reader.read_line(&mut line) => {
                if read.unwrap_or(0) == 0 {
                    if held.is_some() {
                        shared.abandoned.fetch_add(1, Ordering::SeqCst);
                    }
                    return;
                }
                let request: Value = serde_json::from_str(&line).unwrap();
                line.clear();
                shared.requests.lock().unwrap().push(request.clone());
                let method = request["method"].as_str().unwrap_or_default();
                let gate = shared.holds.lock().unwrap().get_mut(method).and_then(std::collections::VecDeque::pop_front);
                if let Some(gate) = gate {
                    held = Some((request, gate));
                    continue;
                }
                if !reply_to(&request, &shared, &mut writing, &mut pushes).await {
                    return;
                }
            }
            _ = async { let (_, gate) = held.as_mut().unwrap(); let _ = gate.await; }, if held.is_some() => {
                let (request, _) = held.take().unwrap();
                if !reply_to(&request, &shared, &mut writing, &mut pushes).await {
                    return;
                }
            }
            Some(push) = pushed.recv() => match push {
                Push::Line(line) => write_line(&mut writing, &line).await,
                Push::Close => return,
            },
        }
    }
}

/// `pane.read` 要求了 `lines` 就只回最下面那幾列,同真的 herdr。
fn cut_to_requested_lines(request: &Value, reply: &mut Value) {
    let Some(lines) = request["params"]["lines"].as_u64().filter(|_| request["method"] == "pane.read") else {
        return;
    };
    let Some(text) = reply["result"]["read"]["text"].as_str() else {
        return;
    };
    let rows: Vec<&str> = text.split_inclusive('\n').collect();
    let Some(cut) = rows.len().checked_sub(lines as usize).filter(|cut| *cut > 0) else {
        return;
    };
    let kept = rows[cut..].concat();
    reply["result"]["read"]["text"] = Value::String(kept);
    reply["result"]["read"]["truncated"] = Value::Bool(true);
}

/// 回應一個請求;回 false 表示這條連線該結束(沒有設定這個 method 的回應)。
async fn reply_to<W: AsyncWrite + Unpin>(
    request: &Value,
    shared: &Arc<FakeHerdrState>,
    writing: &mut W,
    pushes: &mut Option<tokio::sync::mpsc::UnboundedSender<Push>>,
) -> bool {
    let method = request["method"].as_str().unwrap_or_default();
    if method == "pane.read"
        && let Some(text) = scripted_screen(shared)
    {
        let delay = shared.replies.lock().unwrap().get("pane.read").map_or(Duration::ZERO, |(_, delay)| *delay);
        wait_before_reply(delay).await;
        let mut reply = serde_json::json!({"result": {"type": "pane_read", "read": {"pane_id": "w1:pB", "source": "visible", "format": "text", "text": text, "truncated": false}}});
        reply["id"] = request["id"].clone();
        cut_to_requested_lines(request, &mut reply);
        write_line(writing, &reply).await;
        return true;
    }
    let once = shared.once.lock().unwrap().get_mut(method).and_then(std::collections::VecDeque::pop_front);
    let Some((reply, delay)) = once
        .map(|reply| (reply, Duration::ZERO))
        .or_else(|| shared.replies.lock().unwrap().get(method).cloned())
    else {
        return false;
    };
    wait_before_reply(delay).await;
    let mut reply = reply;
    let filters = (method == "events.subscribe").then(|| subscription_filters(&request["params"]));
    if let Some(None) = filters {
        reply = serde_json::json!({"error": {"code": "invalid_request", "message": "invalid request: missing field `pane_id`"}});
    }
    reply["id"] = request["id"].clone();
    cut_to_requested_lines(request, &mut reply);
    write_line(writing, &reply).await;
    if let Some(Some(filters)) = filters
        && reply.get("result").is_some()
        && let Some(pushes) = pushes.take()
    {
        shared.subscriptions.lock().unwrap().push(Subscription { filters, pushes, ended: false });
    }
    true
}

async fn wait_before_reply(delay: Duration) {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
}

/// 畫面腳本目前該回的畫面;沒設腳本回 None。
fn scripted_screen(shared: &FakeHerdrState) -> Option<String> {
    let screens = shared.screens.lock().unwrap();
    if screens.is_empty() {
        return None;
    }
    let sent = shared
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| matches!(request["method"].as_str(), Some("pane.send_keys" | "pane.send_text")))
        .count();
    Some(screens[sent.min(screens.len() - 1)].clone())
}

async fn write_line<W: AsyncWrite + Unpin>(writing: &mut W, line: &Value) {
    let mut bytes = serde_json::to_vec(line).unwrap();
    bytes.push(b'\n');
    let _ = writing.write_all(&bytes).await;
}

#[cfg(unix)]
fn listen(socket: &HerdrSocket, shared: Arc<FakeHerdrState>) {
    let _ = std::fs::remove_file(socket.native_name());
    let listener = tokio::net::UnixListener::bind(socket.native_name()).unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve_connection(stream, shared.clone()));
        }
    });
}

#[cfg(windows)]
fn listen(socket: &HerdrSocket, shared: Arc<FakeHerdrState>) {
    use tokio::net::windows::named_pipe::ServerOptions;
    let name = socket.native_name();
    let mut server = ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
    tokio::spawn(async move {
        loop {
            if server.connect().await.is_err() {
                return;
            }
            let connected = server;
            server = ServerOptions::new().create(&name).unwrap();
            tokio::spawn(serve_connection(connected, shared.clone()));
        }
    });
}

/// 把檔案時間設成 `seconds` 秒前,先後明確(`sh` 的 `-nt` 可能只比到秒),不必真的等。
pub fn set_written_seconds_ago(path: &std::path::Path, seconds: u64) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(seconds))
        .unwrap();
}

/// 協定測試的位元組通道：直連的 TCP 或橋接程序的 stdio。
pub trait ByteStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> ByteStream for T {}

/// `PURRDR_TEST_TRANSPORT=bridge` 時，協定測試改經主機橋接連線(raychiutw/purrdr.host#119)。
/// 每個會走橋接的測試都要問這裡,所以順便確認橋接那一輪會重跑它;不會就讓測試失敗。
pub fn connects_through_bridge() -> bool {
    bridge_round::assert_repeats_this_test();
    std::env::var("PURRDR_TEST_TRANSPORT").is_ok_and(|transport| transport == "bridge")
}

/// 執行 `purrdr-host-service bridge <arguments>`,stdin／stdout 接成一條位元組通道。
pub fn spawn_bridge(arguments: &[&str]) -> (tokio::process::Child, Box<dyn ByteStream>) {
    let mut bridge = tokio::process::Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .arg("bridge")
        .args(arguments)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("啟動橋接");
    let output = bridge.stdout.take().unwrap();
    let input = bridge.stdin.take().unwrap();
    (bridge, Box::new(tokio::io::join(output, input)))
}

/// 以真正的 WebSocket client 連上主機服務。
pub struct TestClient {
    stream: WebSocketStream<Box<dyn ByteStream>>,
    /// 經橋接連線時的橋接程序;drop 時一併結束。
    pub bridge: Option<tokio::process::Child>,
}

impl TestClient {
    /// 已升級好的 WebSocket(測試自己控制請求標頭時用)。
    pub fn from_stream(stream: WebSocketStream<Box<dyn ByteStream>>) -> TestClient {
        TestClient { stream, bridge: None }
    }

    /// 以記憶體接上同一套 HTTP 與 WebSocket 處理。**暫停時鐘(`start_paused`)的測試只能用這個**:
    /// 等真的 I/O(TCP、橋接子行程)時,暫停時鐘的 runtime 會把虛擬時間瞬間推進,逾時、心跳、期限
    /// 都在資料真的送達前就到了(`paused_time_guard.rs` 守住)。
    pub async fn connect_websocket_in_memory(service: &TestHostService) -> TestClient {
        let stream = service.service.connect_websocket_in_memory();
        TestClient::handshake(service, Some(&service.device_token), Box::new(stream), None).await
    }

    /// 一律以 TCP 直連(不看 `PURRDR_TEST_TRANSPORT`),用指定的裝置權杖。
    pub async fn connect_with_token_in_process(service: &TestHostService, device_token: &str) -> TestClient {
        let tcp = TcpStream::connect(service.local_addr()).await.expect("連上主機服務");
        TestClient::handshake(service, Some(device_token), Box::new(tcp), None).await
    }

    /// 帶這個主機服務預先配對好的(可寫入)裝置權杖。
    pub async fn connect(service: &TestHostService) -> TestClient {
        TestClient::connect_with_token(service, Some(&service.device_token)).await
    }

    /// `device_token` 為 None 時不帶 Authorization。
    pub async fn connect_with_token(service: &TestHostService, device_token: Option<&str>) -> TestClient {
        if connects_through_bridge() {
            return TestClient::connect_through_bridge(service, device_token).await;
        }
        let tcp = TcpStream::connect(service.local_addr()).await.expect("連上主機服務");
        TestClient::handshake(service, device_token, Box::new(tcp), None).await
    }

    /// 經 `purrdr-host-service bridge --port <埠>` 連線，上面照跑 WebSocket。
    pub async fn connect_through_bridge(service: &TestHostService, device_token: Option<&str>) -> TestClient {
        let port = service.local_addr().port().to_string();
        let state = service.state_path.to_string_lossy().into_owned();
        let (bridge, byte_stream) = spawn_bridge(&["--port", &port, "--state-dir", &state]);
        TestClient::handshake(service, device_token, byte_stream, Some(bridge)).await
    }

    /// 在已接上的位元組通道上完成 WebSocket 升級。
    pub async fn handshake(
        service: &TestHostService,
        device_token: Option<&str>,
        byte_stream: Box<dyn ByteStream>,
        bridge: Option<tokio::process::Child>,
    ) -> TestClient {
        let mut request = format!("ws://{}/v1/ws", service.local_addr()).into_client_request().unwrap();
        if let Some(device_token) = device_token {
            request.headers_mut().insert(AUTHORIZATION, format!("Bearer {device_token}").parse().unwrap());
        }
        let (stream, _) = tokio_tungstenite::client_async(request, byte_stream).await.expect("連上主機服務");
        TestClient { stream, bridge }
    }

    /// 等到主機服務關閉連線，回傳 close code 與原因。
    pub async fn closed(&mut self) -> Option<(u16, String)> {
        loop {
            let message = tokio::time::timeout(HANG_LIMIT, self.stream.next()).await.expect("等關閉逾時");
            match message {
                Some(Ok(Message::Close(frame))) => return frame.map(|frame| (u16::from(frame.code), frame.reason.to_string())),
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return None,
            }
        }
    }

    pub async fn send(&mut self, message: Value) {
        self.stream.send(Message::text(message.to_string())).await.unwrap();
    }

    /// 送出;主機服務已關閉連線時忽略錯誤。
    pub async fn try_send(&mut self, message: Value) {
        let _ = self.stream.send(Message::text(message.to_string())).await;
    }

    /// 讀到下一則文字訊息就停:後面的 close frame 留著不處理,tungstenite 不會代回。
    pub async fn result_without_replying_close(&mut self) {
        while !matches!(self.stream.next().await.expect("連線關閉").unwrap(), Message::Text(_)) {}
    }

    /// 略過 WebSocket 直接讀底層連線到 EOF(或 RST),證明主機端的 socket 已經關閉。
    /// 要在時鐘沒停住時呼叫:關閉到用戶端看得到要走作業系統的真實時間。
    pub async fn read_until_closed(&mut self) {
        let stream = self.stream.get_mut();
        let drain = async {
            let mut buffer = [0_u8; 4096];
            loop {
                match tokio::io::AsyncReadExt::read(stream, &mut buffer).await {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
                    Err(error) => panic!("讀取失敗:{error}"),
                }
            }
        };
        tokio::time::timeout(limits::HANG_LIMIT, drain).await.expect("主機沒有關閉 socket");
    }

    /// 送一個 ping 而不讀取(不回應主機服務的任何 frame);主機服務已關閉連線時回 `false`。
    pub async fn try_ping(&mut self) -> bool {
        self.stream.send(Message::Ping(Vec::new().into())).await.is_ok()
    }

    pub async fn send_text(&mut self, text: &str) {
        self.stream.send(Message::text(text.to_owned())).await.unwrap();
    }

    /// 下一個文字訊息(JSON);逾時只是「卡死」的保險,給很寬(60 秒),負載下不會誤判(#354)。
    pub async fn receive(&mut self) -> Value {
        self.receive_within(HANG_LIMIT).await
    }

    /// 下一個文字訊息(JSON),最多等 `limit`。
    pub async fn receive_within(&mut self, limit: Duration) -> Value {
        serde_json::from_str(&self.receive_text(limit).await).unwrap()
    }

    /// 同 `receive_within`,回收到的原文。
    pub async fn receive_text(&mut self, limit: Duration) -> String {
        loop {
            let message = tokio::time::timeout(limit, self.stream.next())
                .await
                .expect("等回應逾時")
                .expect("連線關閉")
                .unwrap();
            if let Message::Text(text) = message {
                return text.to_string();
            }
        }
    }

    pub async fn request(&mut self, message: Value) -> Value {
        self.send(message).await;
        self.receive().await
    }

    /// 持續讀 `duration`(讀的同時自動回 pong),回傳收到的 frame 與連線是否已結束。
    pub async fn read_for(&mut self, duration: Duration) -> (Vec<Message>, bool) {
        let deadline = tokio::time::Instant::now() + duration;
        let mut frames = Vec::new();
        loop {
            match tokio::time::timeout_at(deadline, self.stream.next()).await {
                Err(_) => return (frames, false),
                Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) => return (frames, true),
                Ok(Some(Ok(frame))) => frames.push(frame),
            }
        }
    }
}

/// 測試用的主機服務：自己的暫存資料夾，並預先配對好一支可寫入的裝置。
pub struct TestHostService {
    pub service: RunningHostService,
    /// 主機服務資料夾(`--state-dir`)。
    pub state_path: PathBuf,
    _state_root: TempDir,
    pub device_token: String,
}

impl TestHostService {
    pub fn local_addr(&self) -> SocketAddr {
        self.service.local_addr()
    }

    /// 觀察者已處理完 herdr 的訂閱成功(一筆 `Event`);之後推的事件才是「測試推的事件」(#354)。
    pub async fn observer_subscribed(&self) {
        self.work_signal().reached(purrdr_host_service::work_signal::RootKind::Event, 1).await;
    }

    /// 請求驅動的背景送出(用量通知等)都做完:派出動作在回覆之前,所以收到回覆之後等這個就夠(#354)。
    pub async fn background_sends_settled(&self) {
        self.work_signal()
            .idle(purrdr_host_service::work_signal::RootKind::RequestedUsageNotification)
            .await;
    }

    /// FakeHerdr 送出的每一行,觀察者的事件追蹤端都讀進來處理了(行數對行數),
    /// 而且它們產生的事件(含因此重新訂閱的 `Subscribed`、`Lost`)連同派出去的推播與用量查詢都做完(#354)。
    /// 不推測「事件數」:事件的 guard 在追蹤端產生事件時就開始,所以「已產生、還沒處理」一定算進行中。
    pub async fn observer_caught_up(&self, herdr: &FakeHerdr) {
        use purrdr_host_service::work_signal::{MarkKind, RootKind};
        let signal = self.work_signal();
        signal.reached(MarkKind::HerdrLine, herdr.delivered_lines()).await;
        signal.settled(RootKind::Event, 0).await;
    }

    /// 主機服務背景工作的完成訊號(#354):觸發之後等它「做完了」再斷言「沒有送出」,不靠 sleep。
    pub fn work_signal(&self) -> purrdr_host_service::work_signal::WorkSignal {
        self.service.work_signal()
    }

    pub fn store(&self) -> DeviceStore {
        DeviceStore::new(&self.state_path)
    }

    /// 產生配對碼(與主機上的配對指令相同)。
    pub fn pairing_code(&self, read_only: bool) -> String {
        self.store().create_pairing_code(read_only, SystemTime::now()).unwrap().code
    }

    /// 配對一支新裝置，回傳權杖。
    pub fn pair_device(&self, name: &str, read_only: bool) -> IssuedDevice {
        let code = self.pairing_code(read_only);
        self.store().redeem_pairing_code(&code, name, SystemTime::now()).unwrap()
    }

    /// 以驗證碼核准 `POST /v1/pair` 回應裡待核准的裝置。
    pub fn approve(&self, paired: &Value) {
        let decision = ApprovalDecision::Approve {
            verification_code: paired["approval"]["verification_code"].as_str().unwrap().to_owned(),
        };
        self.store()
            .answer_approval(paired["device_id"].as_str().unwrap(), &decision, SystemTime::now())
            .unwrap();
    }

    /// 稽核紀錄的全部內容。
    pub fn audit_log(&self) -> String {
        std::fs::read_to_string(self.state_path.join("logs").join("audit.log")).unwrap_or_default()
    }

    /// 主機服務資料夾裡所有檔案的內容(檢查有沒有存明文)。
    pub fn stored_files(&self) -> String {
        // 資料夾底下的檔案(含 logs/ 裡的 audit.log 與服務 log);其他子資料夾讀不成文字,略過。
        [self.state_path.clone(), self.state_path.join("logs")]
            .iter()
            .filter_map(|directory| std::fs::read_dir(directory).ok())
            .flatten()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// 以假 herdr 啟動主機服務(埠 0:由系統挑)。對話紀錄的家目錄不存在(讀不到任何對話紀錄)。
pub async fn start_service(herdr_socket: HerdrSocket) -> TestHostService {
    start_service_with(herdr_socket, HerdrCli::search(None), Heartbeat::default(), TranscriptEnvironment::default()).await
}

/// 指定心跳間隔與逾時(測試心跳用很短的時間)。
pub async fn start_service_with_heartbeat(herdr_socket: HerdrSocket, heartbeat: Heartbeat) -> TestHostService {
    start_service_with(herdr_socket, HerdrCli::search(None), heartbeat, TranscriptEnvironment::default()).await
}

/// 主機上已有一支能核准別人的裝置(不帶 `--wait` 的 `purrdr pair` 需要)。
pub fn pair_first_device(state_directory: &Path) {
    DeviceStore::new(state_directory)
        .issue_device("已配對的手機", false, SystemTime::now())
        .unwrap();
}

/// 以假 herdr 與指定的對話紀錄位置啟動主機服務。
pub async fn start_service_with_transcripts(herdr_socket: HerdrSocket, transcripts: TranscriptEnvironment) -> TestHostService {
    start_service_with(herdr_socket, HerdrCli::search(None), Heartbeat::default(), transcripts).await
}

/// 同 `start_service`,Pane 終端機執行 `herdr_cli`(假的 herdr CLI)。
pub async fn start_service_with_herdr_cli(herdr_socket: HerdrSocket, herdr_cli: HerdrCli) -> TestHostService {
    start_service_with(herdr_socket, herdr_cli, Heartbeat::default(), TranscriptEnvironment::default()).await
}

/// 推播外掛的測試：herdr CLI 是假的，家目錄(`~/.purrdr/push-*`)是暫存資料夾。
pub async fn start_service_with_herdr_cli_and_home(herdr_socket: HerdrSocket, herdr_cli: HerdrCli, home: PathBuf) -> TestHostService {
    let transcripts = TranscriptEnvironment {
        home: Some(home),
        ..TranscriptEnvironment::default()
    };
    start_service_with(herdr_socket, herdr_cli, Heartbeat::default(), transcripts).await
}

/// `agents.list` 的測試:herdr 版本的到期由測試決定。
pub async fn start_service_with_herdr_version_deadline(herdr_socket: HerdrSocket, deadline: HerdrVersionDeadline) -> TestHostService {
    let state_root = tempfile::tempdir().unwrap();
    let config = HostServiceConfig {
        herdr_version_deadline: deadline,
        ..test_config(herdr_socket, state_root.path().to_owned())
    };
    start_and_pair(config, state_root).await
}

/// 主機取檔的測試：對話紀錄位置、主機的暫存目錄(`TMPDIR`／`TEMP`)與主機服務資料夾都可指定。
pub struct FileServiceOptions {
    pub transcripts: TranscriptEnvironment,
    pub temporary_directory: Option<PathBuf>,
    /// 沒指定時用暫存資料夾。
    pub state_directory: Option<PathBuf>,
}

pub async fn start_file_service(herdr_socket: HerdrSocket, options: FileServiceOptions) -> TestHostService {
    start_service_with_options(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        options.transcripts,
        options.temporary_directory,
        options.state_directory,
        None,
        None,
        UsageClis::none(),
    )
    .await
}

async fn start_service_with(herdr_socket: HerdrSocket, herdr_cli: HerdrCli, heartbeat: Heartbeat, transcripts: TranscriptEnvironment) -> TestHostService {
    start_service_with_options(herdr_socket, herdr_cli, heartbeat, transcripts, None, None, None, None, UsageClis::none()).await
}

/// 從 app 管理主機服務的測試：指定安裝位置(暫存家目錄加假系統);None 代表不是安裝好的那份。
pub async fn start_service_with_management(herdr_socket: HerdrSocket, service_management: Option<ServiceManagement>) -> TestHostService {
    start_service_with_options(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        TranscriptEnvironment::default(),
        None,
        None,
        service_management,
        None,
        UsageClis::none(),
    )
    .await
}

/// Codex 方案用量的測試：指定 codex 執行檔(假的 codex)。
pub async fn start_service_with_codex_cli(herdr_socket: HerdrSocket, codex_cli: CodexCli) -> TestHostService {
    start_service_with_options(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        TranscriptEnvironment::default(),
        None,
        None,
        None,
        None,
        UsageClis {
            codex: codex_cli,
            ..UsageClis::none()
        },
    )
    .await
}

/// Codex 用量通知的測試：同 `start_service_with_codex_cli`,另外指定家目錄(推播配對所在)。
pub async fn start_service_with_codex_cli_and_home(herdr_socket: HerdrSocket, home: PathBuf, codex_cli: CodexCli) -> TestHostService {
    start_service_with_options(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        TranscriptEnvironment {
            home: Some(home),
            ..TranscriptEnvironment::default()
        },
        None,
        None,
        None,
        None,
        UsageClis {
            codex: codex_cli,
            ..UsageClis::none()
        },
    )
    .await
}

/// 「Agent 做完一輪就查用量」的測試：觀察者開著(沒有任何 app 連線),家目錄放推播配對，查用量的 claude／codex 是假的。
pub async fn start_service_with_observer_and_usage(
    herdr_socket: HerdrSocket,
    home: PathBuf,
    observer: ObserverOptions,
    usage_clis: UsageClis,
) -> TestHostService {
    start_service_with_options(
        herdr_socket,
        HerdrCli::at_path(PathBuf::from("purrdr-test-no-such-herdr"), Vec::new()),
        Heartbeat::default(),
        TranscriptEnvironment {
            home: Some(home),
            ..TranscriptEnvironment::default()
        },
        None,
        None,
        None,
        Some(observer),
        usage_clis,
    )
    .await
}

/// 觀察者開著、對話紀錄環境自訂。
pub async fn start_service_with_observer_and_transcripts(
    herdr_socket: HerdrSocket,
    transcripts: TranscriptEnvironment,
    observer: ObserverOptions,
) -> TestHostService {
    start_service_with_options(
        herdr_socket,
        HerdrCli::at_path(PathBuf::from("purrdr-test-no-such-herdr"), Vec::new()),
        Heartbeat::default(),
        transcripts,
        None,
        None,
        None,
        Some(observer),
        UsageClis::none(),
    )
    .await
}

/// Claude 方案用量的測試：指定 claude 執行檔(假的 claude)與家目錄。
pub async fn start_service_with_claude_cli(herdr_socket: HerdrSocket, home: PathBuf, claude_cli: ClaudeCli) -> TestHostService {
    start_service_with_options(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        TranscriptEnvironment {
            home: Some(home),
            ..TranscriptEnvironment::default()
        },
        None,
        None,
        None,
        None,
        UsageClis {
            claude: claude_cli,
            ..UsageClis::none()
        },
    )
    .await
}

/// 新增聊天可選模型的測試:指定 Antigravity 的 agy(假的 agy)與對話紀錄／設定位置(家目錄)。
pub async fn start_service_with_launch_sources(
    herdr_socket: HerdrSocket,
    transcripts: TranscriptEnvironment,
    antigravity: AntigravityModels,
) -> TestHostService {
    start_service_with_options(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        transcripts,
        None,
        None,
        None,
        None,
        UsageClis {
            antigravity,
            ..UsageClis::none()
        },
    )
    .await
}

/// 方案用量執行的 claude 與 codex。測試預設都是不存在的程式，絕不碰這台電腦真的帳號。
pub struct UsageClis {
    pub codex: CodexCli,
    pub claude: ClaudeCli,
    pub antigravity: AntigravityModels,
}

impl UsageClis {
    pub fn none() -> UsageClis {
        UsageClis {
            codex: CodexCli::at_path(PathBuf::from("purrdr-test-no-such-codex"), Vec::new()),
            claude: ClaudeCli::at_path(PathBuf::from("purrdr-test-no-such-claude"), Vec::new()),
            antigravity: AntigravityModels::at_path(PathBuf::from("purrdr-test-no-such-agy"), Vec::new()),
        }
    }
}

/// 手機核准的測試:權限請求等裝置回答的上限可以縮短。
pub async fn start_approval_service(herdr_socket: HerdrSocket, transcripts: TranscriptEnvironment, approval_wait: Duration) -> TestHostService {
    start_question_service(
        herdr_socket,
        transcripts,
        approval_wait,
        purrdr_host_service::agent_requests::DEFAULT_CONFIRMATION_WAIT,
    )
    .await
}

/// 提問的測試:另外可縮短回答送出後等對話紀錄結果的上限。
pub async fn start_question_service(
    herdr_socket: HerdrSocket,
    transcripts: TranscriptEnvironment,
    approval_wait: Duration,
    confirmation_wait: Duration,
) -> TestHostService {
    start_service_configured(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        transcripts,
        None,
        None,
        None,
        None,
        UsageClis::none(),
        approval_wait,
        confirmation_wait,
        LoginShellOptions::default(),
        ApprovalPush::default(),
    )
    .await
}

/// Antigravity 提問的測試:觀察者開著(從 herdr 狀態發現提問)，家目錄放對話紀錄，另可縮短等結果的上限。
pub async fn start_antigravity_question_service(
    herdr_socket: HerdrSocket,
    home: PathBuf,
    observer: ObserverOptions,
    confirmation_wait: Duration,
) -> TestHostService {
    start_service_configured(
        herdr_socket,
        HerdrCli::at_path(PathBuf::from("purrdr-test-no-such-herdr"), Vec::new()),
        Heartbeat::default(),
        TranscriptEnvironment {
            home: Some(home),
            ..TranscriptEnvironment::default()
        },
        None,
        None,
        None,
        Some(observer),
        UsageClis::none(),
        purrdr_host_service::agent_requests::DEFAULT_WAIT,
        confirmation_wait,
        LoginShellOptions::default(),
        ApprovalPush::default(),
    )
    .await
}

/// 登入 Shell 的測試(#208):指定 Shell 程式(`/bin/sh` 加乾淨環境)與時鐘，其餘同 `start_service`。
pub async fn start_service_with_login_shell(herdr_socket: HerdrSocket, login_shell: LoginShellOptions) -> TestHostService {
    start_service_configured(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        TranscriptEnvironment::default(),
        None,
        None,
        None,
        None,
        UsageClis::none(),
        purrdr_host_service::agent_requests::DEFAULT_WAIT,
        purrdr_host_service::agent_requests::DEFAULT_CONFIRMATION_WAIT,
        login_shell,
        ApprovalPush::default(),
    )
    .await
}

/// 待核准通知的推播測試:家目錄(`~/.purrdr/push-*`)是暫存資料夾，推播送進記錄用的 transport。
pub async fn start_service_with_approval_push(herdr_socket: HerdrSocket, home: PathBuf, push: ApprovalPush) -> TestHostService {
    start_service_configured(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        TranscriptEnvironment {
            home: Some(home),
            ..TranscriptEnvironment::default()
        },
        None,
        None,
        None,
        None,
        UsageClis::none(),
        purrdr_host_service::agent_requests::DEFAULT_WAIT,
        purrdr_host_service::agent_requests::DEFAULT_CONFIRMATION_WAIT,
        LoginShellOptions::default(),
        push,
    )
    .await
}

// 測試內部的組合點：各個 start_service_* 只是挑不同的參數組合呼叫它。
#[allow(clippy::too_many_arguments)]
async fn start_service_with_options(
    herdr_socket: HerdrSocket,
    herdr_cli: HerdrCli,
    heartbeat: Heartbeat,
    transcripts: TranscriptEnvironment,
    temporary_directory: Option<PathBuf>,
    state_directory: Option<PathBuf>,
    service_management: Option<ServiceManagement>,
    observer: Option<ObserverOptions>,
    usage_clis: UsageClis,
) -> TestHostService {
    start_service_configured(
        herdr_socket,
        herdr_cli,
        heartbeat,
        transcripts,
        temporary_directory,
        state_directory,
        service_management,
        observer,
        usage_clis,
        purrdr_host_service::agent_requests::DEFAULT_WAIT,
        purrdr_host_service::agent_requests::DEFAULT_CONFIRMATION_WAIT,
        LoginShellOptions::default(),
        ApprovalPush::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn start_service_configured(
    herdr_socket: HerdrSocket,
    herdr_cli: HerdrCli,
    heartbeat: Heartbeat,
    transcripts: TranscriptEnvironment,
    temporary_directory: Option<PathBuf>,
    state_directory: Option<PathBuf>,
    service_management: Option<ServiceManagement>,
    observer: Option<ObserverOptions>,
    usage_clis: UsageClis,
    approval_wait: Duration,
    confirmation_wait: Duration,
    login_shell: LoginShellOptions,
    approval_push: ApprovalPush,
) -> TestHostService {
    start_service_with_codex_live(
        herdr_socket,
        herdr_cli,
        heartbeat,
        transcripts,
        (temporary_directory, state_directory),
        service_management,
        observer,
        usage_clis,
        (approval_wait, confirmation_wait),
        login_shell,
        approval_push,
        CodexLiveOptions::default(),
        purrdr_host_service::relay::RelayRuntime::default(),
    )
    .await
}

/// Codex 即時層的測試(#206):重試間隔縮短。
pub async fn start_codex_live_service(herdr_socket: HerdrSocket, transcripts: TranscriptEnvironment, retry: Duration) -> TestHostService {
    start_service_with_codex_live(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        transcripts,
        (None, None),
        None,
        None,
        UsageClis::none(),
        (
            purrdr_host_service::agent_requests::DEFAULT_WAIT,
            purrdr_host_service::agent_requests::DEFAULT_CONFIRMATION_WAIT,
        ),
        LoginShellOptions::default(),
        ApprovalPush::default(),
        CodexLiveOptions { retry, requests: false },
        purrdr_host_service::relay::RelayRuntime::default(),
    )
    .await
}

/// Codex 即時層的常駐核准連線關掉的服務(Pane 標題對應只讀 daemon 的已載入清單,不需要核准連線)。
pub async fn start_service_without_codex_requests(herdr_socket: HerdrSocket, transcripts: TranscriptEnvironment) -> TestHostService {
    start_service_with_codex_live(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        transcripts,
        (None, None),
        None,
        None,
        UsageClis::none(),
        (purrdr_host_service::agent_requests::DEFAULT_WAIT, Duration::from_millis(800)),
        LoginShellOptions::default(),
        ApprovalPush::default(),
        CodexLiveOptions {
            retry: Duration::from_millis(200),
            requests: false,
        },
        purrdr_host_service::relay::RelayRuntime::default(),
    )
    .await
}

/// Codex 核准與提問的測試(#211):常駐的 daemon 連線開著，重試間隔與回答確認上限縮短。
pub async fn start_codex_requests_service(
    herdr_socket: HerdrSocket,
    transcripts: TranscriptEnvironment,
    retry: Duration,
    confirmation_wait: Duration,
) -> TestHostService {
    start_service_with_codex_live(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        transcripts,
        (None, None),
        None,
        None,
        UsageClis::none(),
        (purrdr_host_service::agent_requests::DEFAULT_WAIT, confirmation_wait),
        LoginShellOptions::default(),
        ApprovalPush::default(),
        CodexLiveOptions { retry, requests: true },
        purrdr_host_service::relay::RelayRuntime::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn start_service_with_codex_live(
    herdr_socket: HerdrSocket,
    herdr_cli: HerdrCli,
    heartbeat: Heartbeat,
    transcripts: TranscriptEnvironment,
    (temporary_directory, state_directory): (Option<PathBuf>, Option<PathBuf>),
    service_management: Option<ServiceManagement>,
    observer: Option<ObserverOptions>,
    usage_clis: UsageClis,
    (approval_wait, confirmation_wait): (Duration, Duration),
    login_shell: LoginShellOptions,
    approval_push: ApprovalPush,
    codex_live: CodexLiveOptions,
    relay: purrdr_host_service::relay::RelayRuntime,
) -> TestHostService {
    let state_root = tempfile::tempdir().unwrap();
    let state_path = state_directory.unwrap_or_else(|| state_root.path().to_owned());
    let config = HostServiceConfig {
        herdr_cli,
        heartbeat,
        transcripts,
        temporary_directory,
        service_management,
        observer,
        codex_cli: usage_clis.codex,
        claude_cli: usage_clis.claude,
        antigravity_models: usage_clis.antigravity,
        approval_wait,
        question_confirmation_wait: confirmation_wait,
        login_shell,
        approval_push,
        codex_live,
        relay,
        ..test_config(herdr_socket, state_path)
    };
    start_and_pair(config, state_root).await
}

/// 測試共用的設定:埠 0、找不到的 CLI 與 agy、其他都是預設;各個 `start_service_*` 以 `..test_config(..)` 只改需要的欄位。
fn test_config(herdr_socket: HerdrSocket, state_directory: PathBuf) -> HostServiceConfig {
    HostServiceConfig {
        port: 0,
        herdr_socket,
        herdr_cli: HerdrCli::search(None),
        state_directory,
        heartbeat: Heartbeat::default(),
        herdr_request_timeout: herdr_request_timeout(),
        // 不到期:慢的機器上正向測試也不會漏掉 herdr 版本;要到期的測試自己決定時機。
        herdr_version_deadline: HerdrVersionDeadline(std::sync::Arc::new(|| Box::pin(std::future::pending()))),
        transcripts: TranscriptEnvironment::default(),
        temporary_directory: None,
        service_management: None,
        observer: None,
        codex_cli: UsageClis::none().codex,
        claude_cli: UsageClis::none().claude,
        antigravity_models: AntigravityModels::at_path(PathBuf::from("purrdr-test-no-such-agy"), Vec::new()),
        approval_wait: purrdr_host_service::agent_requests::DEFAULT_WAIT,
        question_confirmation_wait: purrdr_host_service::agent_requests::DEFAULT_CONFIRMATION_WAIT,
        login_shell: LoginShellOptions::default(),
        approval_push: ApprovalPush::default(),
        codex_live: CodexLiveOptions::default(),
        relay: purrdr_host_service::relay::RelayRuntime::default(),
        orca: Default::default(),
        agent_sources: Vec::new(),
        agent_setup: None,
        herdr_setup: no_herdr_installer(),
        work_signal: Default::default(),
        https: Default::default(),
    }
}

pub async fn start_service_with_orca(herdr_socket: HerdrSocket, orca: purrdr_host_service::orca::OrcaOptions) -> TestHostService {
    start_service_with_orca_and_herdr_cli(herdr_socket, orca, HerdrCli::search(None)).await
}

pub async fn start_service_with_orca_and_herdr_cli(
    herdr_socket: HerdrSocket,
    orca: purrdr_host_service::orca::OrcaOptions,
    herdr_cli: HerdrCli,
) -> TestHostService {
    let state_root = tempfile::tempdir().unwrap();
    let config = HostServiceConfig {
        orca,
        herdr_cli,
        ..test_config(herdr_socket, state_root.path().to_owned())
    };
    start_and_pair(config, state_root).await
}

/// 配對了 Orca、方案用量用假的 claude 與 codex;家目錄是 `home`。
pub async fn start_service_paired_with_orca_and_usage(
    herdr_socket: HerdrSocket,
    orca: &fake_orca::FakeOrca,
    home: PathBuf,
    usage_clis: UsageClis,
) -> TestHostService {
    use purrdr_host_service::orca::{OrcaOptions, Pairing, PairingStore};
    let state_root = tempfile::tempdir().unwrap();
    PairingStore::new(state_root.path()).save(&Pairing::from_link(&orca.link()).unwrap()).unwrap();
    let config = HostServiceConfig {
        herdr_cli: HerdrCli::at_path(PathBuf::from("/nonexistent/herdr"), Vec::new()),
        transcripts: TranscriptEnvironment {
            home: Some(home),
            ..TranscriptEnvironment::default()
        },
        codex_cli: usage_clis.codex,
        claude_cli: usage_clis.claude,
        orca: OrcaOptions {
            backoff_start: Duration::from_millis(20),
            backoff_max: Duration::from_millis(80),
            poll: Duration::from_millis(20),
            ..OrcaOptions::default()
        },
        ..test_config(herdr_socket, state_root.path().to_owned())
    };
    start_and_pair(config, state_root).await
}

pub async fn start_service_paired_with_orca(
    herdr_socket: HerdrSocket,
    orca: &fake_orca::FakeOrca,
    home: Option<PathBuf>,
    observer: Option<ObserverOptions>,
) -> TestHostService {
    start_service_paired_with_orca_tuned(herdr_socket, orca, home, observer, |_| {}).await
}

pub async fn start_service_paired_with_orca_tuned(
    herdr_socket: HerdrSocket,
    orca: &fake_orca::FakeOrca,
    home: Option<PathBuf>,
    observer: Option<ObserverOptions>,
    tune: impl FnOnce(&mut purrdr_host_service::orca::OrcaOptions),
) -> TestHostService {
    use purrdr_host_service::orca::{OrcaOptions, Pairing, PairingStore};
    let state_root = tempfile::tempdir().unwrap();
    PairingStore::new(state_root.path()).save(&Pairing::from_link(&orca.link()).unwrap()).unwrap();
    let mut config = HostServiceConfig {
        herdr_cli: HerdrCli::at_path(PathBuf::from("/nonexistent/herdr"), Vec::new()),
        transcripts: TranscriptEnvironment {
            home,
            ..TranscriptEnvironment::default()
        },
        observer,
        orca: OrcaOptions {
            backoff_start: Duration::from_millis(20),
            backoff_max: Duration::from_millis(80),
            poll: Duration::from_millis(20),
            context_poll: Duration::from_millis(10),
            ..OrcaOptions::default()
        },
        ..test_config(herdr_socket, state_root.path().to_owned())
    };
    tune(&mut config.orca);
    start_and_pair(config, state_root).await
}

/// 上傳檔案放在 `temporary_directory` 底下的、配對了 Orca 的主機服務。
pub async fn start_service_paired_with_orca_taking_uploads(
    herdr_socket: HerdrSocket,
    orca: &fake_orca::FakeOrca,
    temporary_directory: PathBuf,
) -> TestHostService {
    use purrdr_host_service::orca::{OrcaOptions, Pairing, PairingStore};
    let state_root = tempfile::tempdir().unwrap();
    PairingStore::new(state_root.path()).save(&Pairing::from_link(&orca.link()).unwrap()).unwrap();
    let config = HostServiceConfig {
        herdr_cli: HerdrCli::at_path(PathBuf::from("/nonexistent/herdr"), Vec::new()),
        temporary_directory: Some(temporary_directory),
        orca: OrcaOptions {
            backoff_start: Duration::from_millis(20),
            backoff_max: Duration::from_millis(80),
            poll: Duration::from_millis(20),
            context_poll: Duration::from_millis(10),
            ..OrcaOptions::default()
        },
        ..test_config(herdr_socket, state_root.path().to_owned())
    };
    start_and_pair(config, state_root).await
}

pub struct AgentSourceServiceOptions {
    pub agent_sources: Vec<std::sync::Arc<dyn purrdr_host_service::agent_source::AgentSource>>,
    pub transcripts: TranscriptEnvironment,
}

pub async fn start_service_with_agent_sources(herdr_socket: HerdrSocket, options: AgentSourceServiceOptions) -> TestHostService {
    let state_root = tempfile::tempdir().unwrap();
    let config = HostServiceConfig {
        herdr_cli: HerdrCli::at_path(PathBuf::from("/nonexistent/herdr"), Vec::new()),
        agent_sources: options.agent_sources,
        transcripts: options.transcripts,
        ..test_config(herdr_socket, state_root.path().to_owned())
    };
    start_and_pair(config, state_root).await
}

pub async fn start_service_with_agent_sources_and_observer(
    herdr_socket: HerdrSocket,
    agent_sources: Vec<std::sync::Arc<dyn purrdr_host_service::agent_source::AgentSource>>,
    observer: purrdr_host_service::agent_observer::ObserverOptions,
) -> TestHostService {
    let state_root = tempfile::tempdir().unwrap();
    let config = HostServiceConfig {
        herdr_cli: HerdrCli::at_path(PathBuf::from("/nonexistent/herdr"), Vec::new()),
        agent_sources,
        observer: Some(observer),
        ..test_config(herdr_socket, state_root.path().to_owned())
    };
    start_and_pair(config, state_root).await
}

/// 指定這台主機裝了哪些 Agent 工具:herdr 的 socket 與 CLI、其他來源與家目錄。觀察者照正式執行開著。
pub async fn start_service_for_host(
    herdr_socket: HerdrSocket,
    herdr_cli: HerdrCli,
    agent_sources: Vec<std::sync::Arc<dyn purrdr_host_service::agent_source::AgentSource>>,
    home: PathBuf,
) -> TestHostService {
    let state_root = tempfile::tempdir().unwrap();
    let config = HostServiceConfig {
        herdr_cli,
        agent_sources,
        transcripts: TranscriptEnvironment {
            home: Some(home),
            ..TranscriptEnvironment::default()
        },
        observer: Some(Default::default()),
        ..test_config(herdr_socket, state_root.path().to_owned())
    };
    start_and_pair(config, state_root).await
}

/// 啟動主機服務並配對一個測試裝置。
async fn start_and_pair(config: HostServiceConfig, state_root: TempDir) -> TestHostService {
    let state_path = config.state_directory.clone();
    let service = purrdr_host_service::start(config).await.expect("啟動主機服務");
    let code = DeviceStore::new(&state_path).create_pairing_code(false, SystemTime::now()).unwrap().code;
    let device_token = DeviceStore::new(&state_path)
        .redeem_pairing_code(&code, "測試裝置", SystemTime::now())
        .unwrap()
        .device_token;
    TestHostService {
        service,
        state_path,
        _state_root: state_root,
        device_token,
    }
}

/// 對主機服務送一個 HTTP/1.1 請求，回傳狀態碼與本文(JSON;沒有本文是 Null)。
pub async fn http_request(service: &TestHostService, method: &str, path: &str, device_token: Option<&str>, body: Option<Value>) -> (u16, Value) {
    let stream = TcpStream::connect(service.local_addr()).await.unwrap();
    http_request_over(stream, method, path, device_token, body).await
}

/// 同 `http_request`,經 `purrdr-host-service bridge`(SSH 橋接)的通道送。
pub async fn http_request_over_bridge(service: &TestHostService, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let port = service.local_addr().port().to_string();
    let (_bridge, stream) = spawn_bridge(&["--port", &port]);
    http_request_over(stream, method, path, None, body).await
}

async fn http_request_over(
    mut stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    method: &str,
    path: &str,
    device_token: Option<&str>,
    body: Option<Value>,
) -> (u16, Value) {
    let body = body.map(|body| body.to_string()).unwrap_or_default();
    let authorization = device_token.map(|token| format!("Authorization: Bearer {token}\r\n")).unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\n{authorization}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(HANG_LIMIT, stream.read_to_end(&mut response))
        .await
        .expect("等 HTTP 回應逾時")
        .unwrap();
    let response = String::from_utf8(response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").expect("HTTP 回應有標頭");
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = if body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap_or(Value::String(body.to_owned()))
    };
    (status, body)
}

/// 同 `start_service`,另外啟動常駐的 Agent 觀察者;`state_directory` 給定時用它(重啟測試),`home` 是推播配對所在的家目錄。
///
/// herdr CLI 固定成找不到的程式:觀察者問「外掛裝了沒」時不會碰到這台機器真的 herdr(查不到就不直接送推播)。
pub async fn start_service_with_observer(
    herdr_socket: HerdrSocket,
    state_directory: Option<PathBuf>,
    home: Option<PathBuf>,
    observer: ObserverOptions,
) -> TestHostService {
    start_service_with_observer_and_cli(
        herdr_socket,
        HerdrCli::at_path(PathBuf::from("purrdr-test-no-such-herdr"), Vec::new()),
        state_directory,
        home,
        observer,
    )
    .await
}

/// 同 `start_service_with_observer`,另外指定 herdr CLI(測試的假 herdr CLI,回報外掛裝了沒、什麼版本)。
pub async fn start_service_with_observer_and_cli(
    herdr_socket: HerdrSocket,
    herdr_cli: HerdrCli,
    state_directory: Option<PathBuf>,
    home: Option<PathBuf>,
    observer: ObserverOptions,
) -> TestHostService {
    start_service_with_options(
        herdr_socket,
        herdr_cli,
        Heartbeat::default(),
        TranscriptEnvironment {
            home,
            ..TranscriptEnvironment::default()
        },
        None,
        state_directory,
        None,
        Some(observer),
        UsageClis::none(),
    )
    .await
}

/// 中繼模式的測試(#219):指定資料夾與中繼設定(假 relay、握手層)。
pub async fn start_service_with_relay(herdr_socket: HerdrSocket, state_directory: PathBuf, relay: purrdr_host_service::relay::RelayRuntime) -> TestHostService {
    start_service_with_codex_live(
        herdr_socket,
        HerdrCli::search(None),
        Heartbeat::default(),
        TranscriptEnvironment::default(),
        (None, Some(state_directory)),
        None,
        None,
        UsageClis::none(),
        (
            purrdr_host_service::agent_requests::DEFAULT_WAIT,
            purrdr_host_service::agent_requests::DEFAULT_CONFIRMATION_WAIT,
        ),
        LoginShellOptions::default(),
        ApprovalPush::default(),
        CodexLiveOptions::default(),
        relay,
    )
    .await
}

/// 啟用 Agent 的測試(#378):安裝與還原交給記錄呼叫的替身,不動任何真的設定。
pub async fn start_service_with_agent_setup(
    herdr_socket: HerdrSocket,
    executor: std::sync::Arc<dyn purrdr_host_service::agent_setup::AgentSetupExecutor>,
) -> TestHostService {
    let state_root = tempfile::tempdir().unwrap();
    let state_path = state_root.path().to_owned();
    start_agent_setup_service(herdr_socket, state_root, state_path, TranscriptEnvironment::default(), executor).await
}

/// 同 `start_service_with_agent_setup`,另外指定對話紀錄位置(家目錄;舊訊息 `claude_hooks.*` 用同一個家目錄)。
pub async fn start_service_with_agent_setup_and_transcripts(
    herdr_socket: HerdrSocket,
    transcripts: TranscriptEnvironment,
    executor: std::sync::Arc<dyn purrdr_host_service::agent_setup::AgentSetupExecutor>,
) -> TestHostService {
    let state_root = tempfile::tempdir().unwrap();
    let state_path = state_root.path().to_owned();
    start_agent_setup_service(herdr_socket, state_root, state_path, transcripts, executor).await
}

/// 同 `start_service_with_agent_setup`,但沿用既有的狀態資料夾(模擬主機服務重啟;裝置檔與啟用紀錄都在裡面)。
pub async fn start_service_in_state_directory_with_agent_setup(
    herdr_socket: HerdrSocket,
    state_path: PathBuf,
    executor: std::sync::Arc<dyn purrdr_host_service::agent_setup::AgentSetupExecutor>,
) -> TestHostService {
    start_agent_setup_service(
        herdr_socket,
        tempfile::tempdir().unwrap(),
        state_path,
        TranscriptEnvironment::default(),
        executor,
    )
    .await
}

async fn start_agent_setup_service(
    herdr_socket: HerdrSocket,
    state_root: TempDir,
    state_path: PathBuf,
    transcripts: TranscriptEnvironment,
    executor: std::sync::Arc<dyn purrdr_host_service::agent_setup::AgentSetupExecutor>,
) -> TestHostService {
    let config = HostServiceConfig {
        transcripts,
        agent_setup: Some(executor),
        ..test_config(herdr_socket, state_path)
    };
    start_and_pair(config, state_root).await
}

/// TLS 對外監聽的測試:綁回送位址、設定檔重讀間隔縮短;沿用既有的狀態資料夾(模擬重啟)。
pub async fn start_service_with_https(herdr_socket: HerdrSocket, state_path: PathBuf) -> TestHostService {
    start_service_with_https_options(
        herdr_socket,
        state_path,
        purrdr_host_service::https::HttpsOptions {
            bind: vec![std::net::Ipv4Addr::LOCALHOST.into()],
            reload_interval: Duration::from_millis(50),
            ..Default::default()
        },
    )
    .await
}

/// 同上,防護參數(hello 時限、連線上限、限速)與綁定位址由測試指定。
pub async fn start_service_with_https_options(
    herdr_socket: HerdrSocket,
    state_path: PathBuf,
    https: purrdr_host_service::https::HttpsOptions,
) -> TestHostService {
    let config = HostServiceConfig {
        https,
        ..test_config(herdr_socket, state_path)
    };
    start_and_pair(config, tempfile::tempdir().unwrap()).await
}

/// 測試預設:絕不下載或執行真的安裝程式。
#[derive(Debug)]
struct NoInstaller;

impl InstallerSource for NoInstaller {
    fn fetch(&self, _platform: Platform) -> Result<Vec<u8>, FetchError> {
        Err(FetchError::Network("tests never download the real installer".into()))
    }
}

/// 固定的版本清單;沒給的查不到。測試不連真的網址。
#[derive(Debug, Default)]
pub struct FakeReleases {
    pub herdr: Option<&'static str>,
    pub homebrew: Option<&'static str>,
}

impl HerdrReleases for FakeReleases {
    fn fetch(&self, list: ReleaseList) -> Result<Vec<u8>, FetchError> {
        let content = match list {
            ReleaseList::Herdr => self.herdr,
            ReleaseList::Homebrew => self.homebrew,
        };
        let missing = || FetchError::Network("tests never ask for the real releases".into());
        content.map(|content| content.as_bytes().to_vec()).ok_or_else(missing)
    }
}

pub fn no_herdr_installer() -> HerdrSetupOptions {
    HerdrSetupOptions {
        installer: Arc::new(NoInstaller),
        releases: Arc::new(FakeReleases::default()),
        systemd_run: false,
        ..HerdrSetupOptions::default()
    }
}

/// herdr 安裝與啟動的測試:socket、查找位置與安裝程式都是假的。
pub async fn start_service_with_herdr_setup(herdr_socket: HerdrSocket, herdr_cli: HerdrCli, herdr_setup: HerdrSetupOptions) -> TestHostService {
    let state_root = tempfile::tempdir().unwrap();
    let config = HostServiceConfig {
        herdr_cli,
        herdr_setup,
        ..test_config(herdr_socket, state_root.path().join("state"))
    };
    start_and_pair(config, state_root).await
}

/// 執行一支會自己結束的程式,餵 `input` 給 stdin。到 `HANG_LIMIT` 還沒結束就殺掉它並讓測試失敗。
pub async fn run_to_end(command: std::process::Command, input: String) -> std::process::Output {
    let mut child = tokio::process::Command::from(command).kill_on_drop(true).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // 程式可能不讀 stdin 就結束,寫入失敗不算錯。
    let _ = tokio::io::AsyncWriteExt::write_all(&mut stdin, input.as_bytes()).await;
    drop(stdin);
    tokio::time::timeout(HANG_LIMIT, child.wait_with_output()).await.expect("程式沒有結束").unwrap()
}

/// 停住 tokio 時鐘,drop 時恢復。只呼叫 `tokio::time::pause` 不夠:執行期閒下來等 I/O 時會自動快轉到
/// 下一個計時器,真實 socket 的資料晚到(作業系統重送可達數百毫秒)就會讓虛擬時間跑掉一大段。
/// 這裡放一個一直讓出的 task,執行期不閒,時間只由 `tokio::time::advance` 推進;真實時間到 `HANG_LIMIT` 才放手,讓卡住的等待逾時。
pub struct FrozenClock(BusyRuntime);

impl FrozenClock {
    pub fn freeze() -> Self {
        tokio::time::pause();
        Self(BusyRuntime::start())
    }
}

impl Drop for FrozenClock {
    fn drop(&mut self) {
        self.0.stop();
        tokio::time::resume();
    }
}

struct BusyRuntime(tokio::task::JoinHandle<()>);

impl BusyRuntime {
    fn start() -> Self {
        Self(tokio::spawn(async {
            let deadline = std::time::Instant::now() + HANG_LIMIT;
            while std::time::Instant::now() < deadline {
                tokio::task::yield_now().await;
            }
        }))
    }

    fn stop(&self) {
        self.0.abort();
    }
}

impl Drop for BusyRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

pub async fn without_time_passing<F: Future>(work: F) -> F::Output {
    let _busy = BusyRuntime::start();
    work.await
}

/// 讓已經就緒的 task 與到期的計時器跑完(單執行緒執行期;每次讓出都會輪詢一次 I/O 與計時器)。
pub async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

/// `protocol/agent-stop-screens/codex-menu` 上的兩個子 Agent。
pub const CODEX_ALPHA: &str = "01a2c420-529e-75c3-ae0b-e80764ab3db1";
pub const CODEX_BETA: &str = "01a2c420-52f2-72d2-a0dc-7356cfdff577";

/// Codex 的一段對話 `main`,啟動過兩個還在跑的子 Agent。
pub fn launch_codex_agents(home: &Path, main: &str, version: &str) {
    let activity = |id: &str, path: &str| {
        let item = json!({"type": "SubAgentActivity", "kind": "started", "agent_thread_id": id, "agent_path": path});
        json!({"type": "event_msg", "payload": {"type": "item_completed", "item": item}})
    };
    let started = json!({"type": "event_msg", "payload": {"type": "task_started"}});
    let write = |id: &str, events: &[Value]| {
        std::fs::create_dir_all(codex_rollout(home, id).parent().unwrap()).unwrap();
        std::fs::write(codex_rollout(home, id), "").unwrap();
        append_line(
            &codex_rollout(home, id),
            &json!({"type": "session_meta", "payload": {"id": id, "cli_version": version}}),
        );
        for event in events {
            append_line(&codex_rollout(home, id), event);
        }
    };
    write(main, &[activity(CODEX_ALPHA, "/root/alpha"), activity(CODEX_BETA, "/root/beta")]);
    write(CODEX_ALPHA, std::slice::from_ref(&started));
    write(CODEX_BETA, &[started]);
}

pub fn codex_rollout(home: &Path, id: &str) -> PathBuf {
    home.join(format!(".codex/sessions/2026/12/30/rollout-2026-12-30T07-26-00-{id}.jsonl"))
}

pub fn append_line(path: &Path, record: &Value) {
    use std::io::Write;
    let mut file = std::fs::File::options().append(true).open(path).unwrap();
    writeln!(file, "{record}").unwrap();
}
