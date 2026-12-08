//! `FakeCodexAppServer`(raychiutw/purrdr.host#197):重播真實 Codex 共用 app-server daemon 的 JSON-RPC 往來。
//!
//! 這支測試同時驗證兩件事:fixture(`fixtures/codex-0.174.0/`)含驗收要求的往來;
//! 假 server 能依 fixture 重播,並接受 client 的回覆(含另一端搶先回答後的遲到回覆)。

use crate::support;

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use support::codex_app_server::{FakeCodexAppServer, fixture_directory};
use support::control_socket::{self, Stream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, client_async};

struct Client {
    socket: WebSocketStream<Stream>,
}

impl Client {
    async fn connect(server: &FakeCodexAppServer) -> Self {
        let stream = control_socket::connect(server.socket_path()).await;
        let (socket, _) = client_async("ws://localhost/", stream).await.unwrap();
        Self { socket }
    }

    async fn send(&mut self, message: Value) {
        self.socket.send(Message::text(message.to_string())).await.unwrap();
    }

    async fn receive(&mut self) -> Value {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), self.socket.next())
                .await
                .expect("等不到假 server 的訊息")
                .expect("連線被關閉")
                .unwrap();
            if let Message::Text(text) = frame {
                return serde_json::from_str(text.as_str()).unwrap();
            }
        }
    }

    /// 送出請求並讀到同 id 的回應,途中的通知與 server 請求一併回傳。
    async fn request(&mut self, id: u64, method: &str, params: Value) -> (Value, Vec<Value>) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await;
        let mut others = Vec::new();
        loop {
            let message = self.receive().await;
            if message["id"] == json!(id) && message.get("method").is_none() {
                return (message, others);
            }
            others.push(message);
        }
    }

    async fn receive_until(&mut self, method: &str) -> (Value, Vec<Value>) {
        let mut before = Vec::new();
        loop {
            let message = self.receive().await;
            if message["method"] == json!(method) {
                return (message, before);
            }
            before.push(message);
        }
    }
}

fn methods(messages: &[Value]) -> Vec<&str> {
    messages.iter().filter_map(|message| message["method"].as_str()).collect()
}

#[test]
fn fixture_directory_states_the_codex_version_and_the_agy_conclusion() {
    let readme = std::fs::read_to_string(fixture_directory().join("README.md")).unwrap();
    assert!(readme.contains("codex-cli 0.174.0"), "fixture 說明要標明錄製時的 Codex 版本");
    assert!(readme.contains("agy acp"), "fixture 說明要記錄 agy acp 能否接手 --conversation 的結論");
    assert!(readme.contains("--conversation"));
}

#[tokio::test]
async fn replays_thread_start_agent_message_deltas_and_thread_resume() {
    let directory = tempfile::tempdir().unwrap();
    let server = FakeCodexAppServer::start(directory.path(), "01-thread-resume-and-agent-message.ndjson");

    let mut a = Client::connect(&server).await;
    let (initialized, _) = a
        .request(
            1,
            "initialize",
            json!({"clientInfo": {"name": "test", "version": "0"}, "capabilities": {"experimentalApi": true}}),
        )
        .await;
    assert_eq!(initialized["result"]["platformFamily"], "unix");
    a.send(json!({"jsonrpc": "2.0", "method": "initialized"})).await;
    let (started, _) = a.request(2, "thread/start", json!({"cwd": "/tmp/codex-fixture-work"})).await;
    let thread_id = started["result"]["thread"]["id"].as_str().unwrap().to_string();
    let (turn, notices) = a.request(3, "turn/start", json!({"threadId": thread_id, "input": []})).await;
    assert_eq!(turn["result"]["turn"]["status"], "inProgress");
    let _ = notices;
    let (_completed, streamed) = a.receive_until("turn/completed").await;
    let deltas: Vec<&str> = streamed
        .iter()
        .filter(|message| message["method"] == "item/agentMessage/delta")
        .map(|message| message["params"]["delta"].as_str().unwrap())
        .collect();
    assert!(!deltas.is_empty(), "要重播 item/agentMessage/delta;收到 {:?}", methods(&streamed));

    let mut b = Client::connect(&server).await;
    b.request(1, "initialize", json!({"clientInfo": {"name": "test", "version": "0"}})).await;
    b.send(json!({"jsonrpc": "2.0", "method": "initialized"})).await;
    let (resumed, _) = b.request(7, "thread/resume", json!({"threadId": thread_id})).await;
    assert_eq!(resumed["result"]["thread"]["id"], json!(thread_id));
    assert_eq!(resumed["result"]["thread"]["turns"][0]["items"][1]["type"], "agentMessage");

    let received = server.finish().await;
    let sent: Vec<&str> = received.iter().filter_map(|entry| entry.message["method"].as_str()).collect();
    assert_eq!(
        sent,
        [
            "initialize",
            "initialized",
            "thread/start",
            "turn/start",
            "initialize",
            "initialized",
            "thread/resume"
        ]
    );
}

#[tokio::test]
async fn replays_approval_request_and_user_input_answered_first_by_the_other_client() {
    let directory = tempfile::tempdir().unwrap();
    let server = FakeCodexAppServer::start(directory.path(), "02-approval-user-input-and-preempt.ndjson");
    let hello = json!({"clientInfo": {"name": "test", "version": "0"}, "capabilities": {"experimentalApi": true}});

    let mut a = Client::connect(&server).await;
    let mut b = Client::connect(&server).await;
    a.request(1, "initialize", hello.clone()).await;
    a.send(json!({"jsonrpc": "2.0", "method": "initialized"})).await;
    b.request(1, "initialize", hello).await;
    b.send(json!({"jsonrpc": "2.0", "method": "initialized"})).await;
    let thread_id = "00000000-0000-4000-8000-000000000002";
    a.request(2, "thread/resume", json!({"threadId": thread_id})).await;
    b.request(7, "thread/resume", json!({"threadId": thread_id})).await;

    // 核准:兩端都收到同一筆請求,A 回覆 accept。
    a.send(json!({"jsonrpc": "2.0", "id": 3, "method": "turn/start", "params": {"threadId": thread_id, "input": []}}))
        .await;
    let (approval, _) = a.receive_until("item/commandExecution/requestApproval").await;
    assert_eq!(approval["params"]["command"], "/bin/zsh -lc 'echo hello'");
    let (approval_on_b, _) = b.receive_until("item/commandExecution/requestApproval").await;
    assert_eq!(approval_on_b["id"], approval["id"]);
    a.send(json!({"jsonrpc": "2.0", "id": approval["id"], "result": {"decision": "accept"}})).await;
    let (resolved, _) = a.receive_until("serverRequest/resolved").await;
    assert_eq!(resolved["params"]["requestId"], approval["id"]);
    a.receive_until("turn/completed").await;

    // 提問:B 搶先回答,A 收到 resolved 之後的回覆被假 server 接受、不影響後續重播。
    a.send(json!({"jsonrpc": "2.0", "id": 4, "method": "turn/start", "params": {"threadId": thread_id, "input": []}}))
        .await;
    let (question, _) = a.receive_until("item/tool/requestUserInput").await;
    let question_id = question["params"]["questions"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(question["params"]["isBlocking"], true);
    let (question_on_b, _) = b.receive_until("item/tool/requestUserInput").await;
    b.send(json!({"jsonrpc": "2.0", "id": question_on_b["id"], "result": {"answers": {question_id.clone(): {"answers": ["Red"]}}}}))
        .await;
    let (preempted, _) = a.receive_until("serverRequest/resolved").await;
    assert_eq!(preempted["params"]["requestId"], question["id"]);
    a.receive_until("turn/completed").await;
    a.send(json!({"jsonrpc": "2.0", "id": question["id"], "result": {"answers": {question_id: {"answers": ["Red"]}}}}))
        .await;

    let received = server.finish().await;
    let answers: Vec<(&str, &Value)> = received
        .iter()
        .filter(|entry| entry.message.get("result").is_some())
        .map(|entry| (entry.client.as_str(), &entry.message["result"]))
        .collect();
    assert_eq!(answers.len(), 3, "收到 A 的核准回覆、B 的提問回覆、A 遲到的提問回覆:{answers:?}");
    assert_eq!(answers[0], ("A", &json!({"decision": "accept"})));
    assert_eq!(answers[1].0, "B");
    assert_eq!(answers[2].0, "A");
}

#[tokio::test]
async fn reports_a_client_that_departs_from_the_recorded_exchange() {
    let directory = tempfile::tempdir().unwrap();
    let server = FakeCodexAppServer::start(directory.path(), "01-thread-resume-and-agent-message.ndjson");
    let mut a = Client::connect(&server).await;
    a.send(json!({"jsonrpc": "2.0", "id": 1, "method": "thread/start", "params": {}})).await;
    let failure = tokio::spawn(server.finish()).await;
    assert!(failure.is_err(), "第一個請求不是錄到的 initialize,重播要失敗而不是默默放行");
}
