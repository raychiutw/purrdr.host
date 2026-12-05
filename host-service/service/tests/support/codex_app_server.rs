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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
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

/// 錄到 Codex 版本的 fixture 目錄。
pub fn fixture_directory() -> PathBuf {
    super::package_directory().join("../../fixtures/codex-0.174.0")
}

/// 假 server 從 client 收到的一則訊息。
#[derive(Debug)]
pub struct Received {
    /// fixture 裡的連線名(`A`、`B`…)。
    pub client: String,
    pub message: Value,
}

struct Step {
    client: String,
    server_to_client: bool,
    message: Value,
}

pub struct FakeCodexAppServer {
    socket_path: PathBuf,
    replay: JoinHandle<Result<Vec<Received>, String>>,
}

impl FakeCodexAppServer {
    /// 在 `directory` 底下起 unix socket,重播 `fixture`(`fixtures/codex-0.174.0/` 裡的檔名)。
    pub fn start(directory: &Path, fixture: &str) -> Self {
        let path = fixture_directory().join(fixture);
        let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let steps: Vec<Step> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let entry: Value = serde_json::from_str(line).unwrap();
                Step {
                    client: entry["client"].as_str().unwrap().to_string(),
                    server_to_client: entry["dir"] == "s2c",
                    message: entry["msg"].clone(),
                }
            })
            .collect();

        let socket_path = directory.join("codex-app-server.sock");
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path).unwrap();
        // 連線一律先收下並完成握手:測試端可以先連兩條再依序操作,不會卡在握手。
        let (connections_tx, connections_rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                if let Ok(socket) = tokio_tungstenite::accept_async(stream).await {
                    let _ = connections_tx.send(socket);
                }
            }
        });
        Self {
            socket_path,
            replay: tokio::spawn(replay(steps, connections_rx)),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// 等重播走完,回傳假 server 收到的所有訊息;重播偏離 fixture 就 panic。
    pub async fn finish(self) -> Vec<Received> {
        match self.replay.await.expect("重播工作異常結束") {
            Ok(received) => received,
            Err(reason) => panic!("FakeCodexAppServer 重播失敗:{reason}"),
        }
    }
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
        });
        Self { reader, writer }
    }
}

async fn replay(steps: Vec<Step>, mut connections: mpsc::UnboundedReceiver<Socket>) -> Result<Vec<Received>, String> {
    let mut names: Vec<&str> = Vec::new();
    for step in &steps {
        if !names.contains(&step.client.as_str()) {
            names.push(&step.client);
        }
    }
    let mut sockets: HashMap<String, Connection> = HashMap::new();
    // (連線名, 錄到的請求 id) -> client 實際送來的請求 id。
    let mut request_ids: HashMap<(String, String), Value> = HashMap::new();
    let mut received = Vec::new();

    for (index, step) in steps.iter().enumerate() {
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
            let message = next_text(&mut socket.reader).await.map_err(|reason| format!("第 {} 行:{reason}", index + 1))?;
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
            received.push(Received {
                client: step.client.clone(),
                message,
            });
        }
    }
    Ok(received)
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
