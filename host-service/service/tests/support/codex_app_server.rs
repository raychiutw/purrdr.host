//! 假的 Codex app-server(raychiutw/purrdr.host#197):Codex 即時層唯一新測試切面。
//!
//! 真實的共用 app-server daemon 在 unix socket 上講 WebSocket 承載的 JSON-RPC。這裡在 unix socket 上起同樣的
//! 傳輸,依 `fixtures/codex-0.174.0/` 錄到的往來**依檔案順序**重播:
//!
//! - fixture 的每一行是 `{client, dir, msg}`。`client` 是錄製時的連線名(`A`、`B`…),依第一次出現的順序,
//!   對應到測試端依序連上來的第 1、第 2…條連線。
//! - `s2c`(server 到 client)的行由假 server 送出;回應(有 `id`、無 `method`)的 `id` 換成 client 實際送來的請求 id。
//!   server 發起的請求(核准、`item/tool/requestUserInput`)沿用錄到的 id。
//! - `c2s`(client 到 server)的行是**期望**:假 server 等該連線送來下一則訊息,method(或回應的 id)必須與錄到的一致,
//!   否則重播失敗。回覆內容不比對(例如另一端搶先回答後,這一端遲到的回覆照樣收下),但全部記在 [`Received`]。
//! - 測試端的動作順序必須與 fixture 一致;`finish()` 等重播走完並回傳收到的訊息,有任何偏離就 panic。
//! - **補答**([`Supplement`],raychiutw/purrdr.host#206):基底 fixture 沒錄到、但另一份 fixture 錄到的請求
//!   (例如主機服務在 `thread/resume` 前先送的 `thread/loaded/list`,錄在 `03-…`)。期望下一則訊息時 client 送來的
//!   是補答清單裡的 method,就用那份錄到的回應(id 換成實際的)回覆,再接著等期望的訊息。只補請求;補答的往來也記在 [`Received`]。
//! - `start_at()` 依錄到的時間(`t`)把 server 送出的訊息分段送(段與段之間最多停 [`PACE_LIMIT`]),
//!   跟真的 daemon 一樣一陣一陣到達;`start()` 不停頓。
//! - `shut_down()` 模擬 daemon 結束:停止重播與接受連線、關掉所有連線並刪除 socket。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream::SplitStream;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

const STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// 分段送出時,錄到的間隔超過這個值才停頓。
const PACE_GAP: f64 = 0.01;
/// 分段送出時每段最多停多久。
pub const PACE_LIMIT: Duration = Duration::from_millis(50);

/// 錄到 Codex 版本的 fixture 目錄。
pub fn fixture_directory() -> PathBuf {
    super::package_directory().join("../../fixtures/codex-0.174.0")
}

/// 假 server 從 client 收到的一則訊息。
#[derive(Debug, Clone)]
pub struct Received {
    /// fixture 裡的連線名(`A`、`B`…)。
    pub client: String,
    pub message: Value,
}

struct Step {
    /// 錄到的相對秒數。
    time: f64,
    client: String,
    server_to_client: bool,
    message: Value,
}

/// 補答:用 `fixture` 裡 `client` 錄到的 `method` 請求的回應,回覆基底 fixture 沒錄到的同名請求。
#[derive(Debug, Clone, Copy)]
pub struct Supplement<'a> {
    pub fixture: &'a str,
    pub client: &'a str,
    pub method: &'a str,
}

/// 主機服務在 `thread/resume` 前先確認 thread 已由 daemon 載入:`03-…` 錄到 B2 那次(列出 thread `…0002`,
/// 與 01、02 的 thread 同一個清洗後的 id)。
pub const LOADED_THREAD_LIST: Supplement<'static> = Supplement {
    fixture: "03-loaded-thread-check-before-resume.ndjson",
    client: "B2",
    method: "thread/loaded/list",
};

pub struct FakeCodexAppServer {
    socket_path: PathBuf,
    replay: JoinHandle<Result<(), String>>,
    accept: JoinHandle<()>,
    received: Arc<Mutex<Vec<Received>>>,
}

impl FakeCodexAppServer {
    /// 在 `directory` 底下起 unix socket,重播 `fixture`(`fixtures/codex-0.174.0/` 裡的檔名)。
    pub fn start(directory: &Path, fixture: &str) -> Self {
        Self::start_with(&directory.join("codex-app-server.sock"), fixture, &[], false, |_| {})
    }

    /// 在 `socket_path` 起 unix socket(例如 `$CODEX_HOME/app-server-control/app-server-control.sock`),重播 `fixture`,
    /// 基底沒錄到的請求以 `supplements` 補答。
    pub fn start_at(socket_path: &Path, fixture: &str, supplements: &[Supplement]) -> Self {
        Self::start_with(socket_path, fixture, supplements, true, |_| {})
    }

    /// 同 `start_at`,但 server 送出的訊息先經 `rewrite` 改寫:只用在錄不到的情境(例如版本太舊的 daemon),
    /// 測試要寫明改了什麼。
    pub fn start_rewritten(socket_path: &Path, fixture: &str, supplements: &[Supplement], rewrite: fn(&mut Value)) -> Self {
        Self::start_with(socket_path, fixture, supplements, true, rewrite)
    }

    /// 同 `start_at`,但把錄製裡的幾步改成由另一條連線扮演(`(行號, 連線名)`,行號從 1 起),並以手工寫的回應回答
    /// 錄不到的請求(`(method, 回應)`)。只用在「錄到的是另一端回答,測試要主機服務回答」的情境,測試要寫明改了什麼。
    pub fn start_reassigned(
        socket_path: &Path,
        fixture: &str,
        supplements: &[Supplement],
        reassigned: &[(usize, &str)],
        handwritten: &[(&str, Value)],
    ) -> Self {
        let mut steps = read_steps(fixture);
        for (line, client) in reassigned {
            steps[line - 1].client = (*client).to_string();
        }
        let mut answers: HashMap<String, Value> = supplements
            .iter()
            .map(|supplement| (supplement.method.to_string(), recorded_answer(supplement)))
            .collect();
        for (method, answer) in handwritten {
            answers.insert((*method).to_string(), answer.clone());
        }
        Self::serve(socket_path, steps, answers, true)
    }

    fn start_with(socket_path: &Path, fixture: &str, supplements: &[Supplement], paced: bool, rewrite: fn(&mut Value)) -> Self {
        let mut steps = read_steps(fixture);
        for step in steps.iter_mut().filter(|step| step.server_to_client) {
            rewrite(&mut step.message);
        }
        let answers: HashMap<String, Value> = supplements
            .iter()
            .map(|supplement| (supplement.method.to_string(), recorded_answer(supplement)))
            .collect();
        Self::serve(socket_path, steps, answers, paced)
    }

    fn serve(socket_path: &Path, steps: Vec<Step>, answers: HashMap<String, Value>, paced: bool) -> Self {
        std::fs::create_dir_all(socket_path.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(socket_path);
        let listener = UnixListener::bind(socket_path).unwrap();
        // 連線一律先收下並完成握手:測試端可以先連兩條再依序操作,不會卡在握手。
        let (connections_tx, connections_rx) = mpsc::unbounded_channel();
        let accept = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                if let Ok(socket) = tokio_tungstenite::accept_async(stream).await {
                    let _ = connections_tx.send(socket);
                }
            }
        });
        let received = Arc::new(Mutex::new(Vec::new()));
        Self {
            socket_path: socket_path.to_owned(),
            replay: tokio::spawn(replay(steps, answers, connections_rx, received.clone(), paced)),
            accept,
            received,
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// 到目前為止收到的訊息(重播還沒走完也可以看)。
    pub fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    /// 等重播走完,回傳假 server 收到的所有訊息;重播偏離 fixture 就 panic。
    pub async fn finish(self) -> Vec<Received> {
        let result = self.replay.await.expect("重播工作異常結束");
        self.accept.abort();
        match result {
            Ok(()) => self.received.lock().unwrap().clone(),
            Err(reason) => panic!("FakeCodexAppServer 重播失敗:{reason}"),
        }
    }

    /// 模擬 daemon 結束:不再接受連線、關掉所有連線、刪除 socket。回傳到目前為止收到的訊息。
    pub async fn shut_down(self) -> Vec<Received> {
        self.accept.abort();
        self.replay.abort();
        let _ = self.replay.await;
        let _ = self.accept.await;
        let _ = std::fs::remove_file(&self.socket_path);
        self.received.lock().unwrap().clone()
    }
}

fn read_steps(fixture: &str) -> Vec<Step> {
    let path = fixture_directory().join(fixture);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let entry: Value = serde_json::from_str(line).unwrap();
            Step {
                time: entry["t"].as_f64().unwrap_or(0.0),
                client: entry["client"].as_str().unwrap().to_string(),
                server_to_client: entry["dir"] == "s2c",
                message: entry["msg"].clone(),
            }
        })
        .collect()
}

/// 補答用的回應:`client` 送出 `method` 請求後,同一個連線收到的同 id 回應。
fn recorded_answer(supplement: &Supplement) -> Value {
    let steps = read_steps(supplement.fixture);
    let request = steps
        .iter()
        .find(|step| !step.server_to_client && step.client == supplement.client && step.message["method"] == supplement.method)
        .unwrap_or_else(|| panic!("{} 沒有 {} 的 {} 請求", supplement.fixture, supplement.client, supplement.method));
    steps
        .iter()
        .find(|step| {
            step.server_to_client && step.client == supplement.client && step.message.get("method").is_none() && step.message["id"] == request.message["id"]
        })
        .unwrap_or_else(|| panic!("{} 沒有 {} 的 {} 回應", supplement.fixture, supplement.client, supplement.method))
        .message
        .clone()
}

type Socket = WebSocketStream<UnixStream>;

/// 一條連線:讀走原本的串流;寫入丟進無上限佇列由另一個工作送出,
/// 這樣測試端暫時不讀某條連線(socket 緩衝滿了)也不會卡住整個重播。
struct Connection {
    reader: SplitStream<Socket>,
    writer: mpsc::UnboundedSender<Message>,
}

impl Connection {
    fn new(socket: Socket) -> Self {
        let (mut sink, reader) = socket.split();
        let (writer, mut queue) = mpsc::unbounded_channel::<Message>();
        tokio::spawn(async move {
            while let Some(message) = queue.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
            // 佇列關了(重播結束或被中止):關掉連線,client 看得到斷線。
            let _ = sink.close().await;
        });
        Self { reader, writer }
    }
}

async fn replay(
    steps: Vec<Step>,
    answers: HashMap<String, Value>,
    mut connections: mpsc::UnboundedReceiver<Socket>,
    received: Arc<Mutex<Vec<Received>>>,
    paced: bool,
) -> Result<(), String> {
    let mut names: Vec<&str> = Vec::new();
    for step in &steps {
        if !names.contains(&step.client.as_str()) {
            names.push(&step.client);
        }
    }
    let mut sockets: HashMap<String, Connection> = HashMap::new();
    // (連線名, 錄到的請求 id) -> client 實際送來的請求 id。
    let mut request_ids: HashMap<(String, String), Value> = HashMap::new();
    let mut last_time = steps.first().map_or(0.0, |step| step.time);

    for (index, step) in steps.iter().enumerate() {
        if paced && step.server_to_client && step.time - last_time > PACE_GAP {
            tokio::time::sleep(Duration::from_secs_f64(step.time - last_time).min(PACE_LIMIT)).await;
        }
        last_time = step.time;
        while !sockets.contains_key(&step.client) {
            let socket = tokio::time::timeout(STEP_TIMEOUT, connections.recv())
                .await
                .map_err(|_| format!("第 {} 行:等不到 {} 的連線", index + 1, step.client))?
                .ok_or("連線來源已關閉")?;
            let name = names.get(sockets.len()).ok_or("連線數超過 fixture 的 client 數")?;
            sockets.insert((*name).to_string(), Connection::new(socket));
        }
        let socket = sockets.get_mut(&step.client).unwrap();
        let recorded = &step.message;
        let is_response = recorded.get("method").is_none();
        if step.server_to_client {
            let mut outgoing = recorded.clone();
            if is_response {
                let live = request_ids
                    .get(&(step.client.clone(), recorded["id"].to_string()))
                    .ok_or_else(|| format!("第 {} 行:回應 id {} 沒有對應的請求", index + 1, recorded["id"]))?;
                outgoing["id"] = live.clone();
            }
            socket.writer.send(Message::text(outgoing.to_string())).map_err(|error| error.to_string())?;
        } else {
            let message = loop {
                let message = next_text(&mut socket.reader).await.map_err(|reason| format!("第 {} 行:{reason}", index + 1))?;
                let supplemented = message["method"]
                    .as_str()
                    .filter(|method| message.get("id").is_some() && recorded["method"] != *method)
                    .and_then(|method| answers.get(method));
                let Some(answer) = supplemented else {
                    break message;
                };
                let mut outgoing = answer.clone();
                outgoing["id"] = message["id"].clone();
                socket.writer.send(Message::text(outgoing.to_string())).map_err(|error| error.to_string())?;
                received.lock().unwrap().push(Received {
                    client: step.client.clone(),
                    message,
                });
            };
            if is_response {
                if message.get("method").is_some() || message["id"] != recorded["id"] {
                    return Err(format!("第 {} 行:預期 id {} 的回覆,收到 {message}", index + 1, recorded["id"]));
                }
            } else {
                if message["method"] != recorded["method"] {
                    return Err(format!("第 {} 行:預期 {},收到 {message}", index + 1, recorded["method"]));
                }
                if recorded.get("id").is_some() {
                    request_ids.insert((step.client.clone(), recorded["id"].to_string()), message["id"].clone());
                }
            }
            received.lock().unwrap().push(Received {
                client: step.client.clone(),
                message,
            });
        }
    }
    Ok(())
}

/// 扮演 fixture 裡 Codex TUI 那一端(`A`)的測試 client。
pub struct CodexClient {
    socket: Socket,
}

impl CodexClient {
    pub async fn connect(socket_path: &Path) -> Self {
        let stream = UnixStream::connect(socket_path).await.unwrap();
        let (socket, _) = tokio_tungstenite::client_async("ws://localhost/", stream).await.unwrap();
        Self { socket }
    }

    pub async fn send(&mut self, message: Value) {
        self.socket.send(Message::text(message.to_string())).await.unwrap();
    }

    pub async fn receive(&mut self) -> Value {
        loop {
            let frame = tokio::time::timeout(STEP_TIMEOUT, self.socket.next())
                .await
                .expect("等不到假 server 的訊息")
                .expect("連線被關閉")
                .unwrap();
            if let Message::Text(text) = frame {
                return serde_json::from_str(text.as_str()).unwrap();
            }
        }
    }

    /// 送出請求並讀到同 id 的回應。
    pub async fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let message = self.receive().await;
            if message["id"] == serde_json::json!(id) && message.get("method").is_none() {
                return message;
            }
        }
    }

    /// 讀到 `method` 為止。
    pub async fn receive_until(&mut self, method: &str) -> Value {
        loop {
            let message = self.receive().await;
            if message["method"] == serde_json::json!(method) {
                return message;
            }
        }
    }

    /// `initialize` + `initialized`。
    pub async fn initialize(&mut self) {
        let hello = serde_json::json!({"clientInfo": {"name": "test", "version": "0"}, "capabilities": {"experimentalApi": true}});
        self.request(1, "initialize", hello).await;
        self.send(serde_json::json!({"jsonrpc": "2.0", "method": "initialized"})).await;
    }
}

async fn next_text(socket: &mut SplitStream<Socket>) -> Result<Value, String> {
    loop {
        let frame = tokio::time::timeout(STEP_TIMEOUT, socket.next())
            .await
            .map_err(|_| "等不到 client 的訊息".to_string())?
            .ok_or("client 已斷線")?
            .map_err(|error| error.to_string())?;
        if let Message::Text(text) = frame {
            return serde_json::from_str(text.as_str()).map_err(|error| error.to_string());
        }
    }
}
