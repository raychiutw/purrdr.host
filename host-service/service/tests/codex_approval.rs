//! Codex 的核准與提問(raychiutw/purrdr.host#211):主機服務常駐接上 Codex TUI 所用的共用 daemon,把 daemon 送來的
//! 請求轉成既有的 Agent 請求，手機的回答回給 daemon。
//! 切面:真正的 WebSocket client 連主機服務，daemon 是重播真實錄製的 `FakeCodexAppServer`
//! (`fixtures/codex-0.174.0/02-…`)。主機服務在錄製裡是第二條連線(`B`),測試扮演 Codex TUI(`A`)。

use crate::support;

use std::path::PathBuf;
use std::time::Duration;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::codex_app_server::{CodexClient, FakeCodexAppServer, LOADED_THREAD_LIST, Received};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_codex_requests_service};
use tempfile::TempDir;

const HERDR_SESSION: &str = "019a5b2c-0000-7000-8000-000000000211";
const THREAD: &str = "00000000-0000-4000-8000-000000000002";
const TURN: &str = "00000000-0000-4000-8000-000000000006";
const QUESTION_CALL: &str = "call_59797264ad764f90b239f1b357425c6c";
const RECORDING: &str = "02-approval-user-input-and-preempt.ndjson";
/// 02 錄製裡 TUI(A)回答核准的那一行;改由主機服務(B)扮演才能測手機回答。
const APPROVAL_REPLY_LINE: usize = 69;
const RETRY: Duration = Duration::from_millis(200);
const WAIT: Duration = Duration::from_secs(15);

struct Fixture {
    _home: TempDir,
    codex: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start() -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let codex = support::control_socket::short_temp_dir();
        let snapshot = json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
            "workspaces": [{"workspace_id": "w1", "label": "demo"}],
            "agents": [{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": "codex", "agent_status": "blocked",
                        "cwd": "/tmp/codex-fixture-work",
                        "agent_session": {"source": "herdr:codex", "agent": "codex", "kind": "id", "value": HERDR_SESSION}}]
        }}});
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot)]).await;
        let transcripts = TranscriptEnvironment {
            home: Some(home.path().to_owned()),
            codex_home: Some(codex.path().to_owned()),
            ..TranscriptEnvironment::default()
        };
        let service = start_codex_requests_service(herdr.socket.clone(), transcripts, RETRY, Duration::from_millis(800)).await;
        Fixture {
            _home: home,
            codex,
            _herdr: herdr,
            service,
        }
    }

    fn control_socket(&self) -> PathBuf {
        self.codex.path().join("app-server-control").join("app-server-control.sock")
    }

    fn append_rollout(&self, line: &Value) {
        use std::io::Write;
        let path = self
            .codex
            .path()
            .join(format!("sessions/2026/12/05/rollout-2026-12-05T00-00-00-{HERDR_SESSION}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        file.write_all((line.to_string() + "\n").as_bytes()).unwrap();
    }

    /// 裝置訂閱 Agent 請求。
    async fn watch(&self, token: Option<&str>) -> TestClient {
        let mut client = match token {
            Some(token) => TestClient::connect_with_token(&self.service, Some(token)).await,
            None => TestClient::connect(&self.service).await,
        };
        let welcome = client
            .request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1, "app_version": "0.58.0"}))
            .await;
        assert_eq!(welcome["type"], "welcome");
        let subscribed = client
            .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "a1", "kinds": ["permission", "question"]}))
            .await;
        assert_eq!(subscribed["pending"], json!([]), "{subscribed}");
        client
    }

    /// TUI(A)先連上 daemon;之後才寫 rollout,主機服務(B)才找得到 thread 並連上。接著 TUI 開始一輪。
    async fn tui_starts_a_turn(&self) -> CodexClient {
        let mut tui = CodexClient::connect(&self.control_socket()).await;
        tui.initialize().await;
        self.append_rollout(&json!({"timestamp": "2026-12-05T00:00:00.000Z", "type": "session_meta",
            "payload": {"id": THREAD, "timestamp": "2026-12-05T00:00:00.000Z", "cwd": "/tmp/codex-fixture-work"}}));
        tui.request(2, "thread/resume", json!({"threadId": THREAD})).await;
        tui.send(json!({"jsonrpc": "2.0", "id": 3, "method": "turn/start", "params": {"threadId": THREAD, "input": []}}))
            .await;
        tui
    }
}

async fn next_of(client: &mut TestClient, kind: &str) -> Value {
    let message = client.receive_within(WAIT).await;
    assert_eq!(message["type"], kind, "{message}");
    message
}

async fn tui_approves(tui: &mut CodexClient) {
    let approval = tui.receive_until("item/commandExecution/requestApproval").await;
    tui.send(json!({"jsonrpc": "2.0", "id": approval["id"], "result": {"decision": "accept"}}))
        .await;
}

/// 主機服務送給 daemon 的訊息。
fn host_messages(received: &[Received]) -> Vec<Value> {
    received.iter().filter(|entry| entry.client == "B").map(|entry| entry.message.clone()).collect()
}

fn host_replies(received: &[Received]) -> Vec<Value> {
    host_messages(received).into_iter().filter(|message| message.get("result").is_some()).collect()
}

fn answer(id: &Value, decision: &str, message: Option<&str>) -> Value {
    let mut answer = json!({"type": "permission.answer", "request_id": "p1", "agent_request_id": id, "decision": decision});
    if let Some(message) = message {
        answer["message"] = json!(message);
    }
    answer
}

#[tokio::test]
async fn welcome_declares_the_codex_approval_feature() {
    let fixture = Fixture::start().await;
    let mut client = TestClient::connect(&fixture.service).await;

    let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let features = welcome["features"].as_array().unwrap();
    assert!(features.contains(&json!("codex_approval")), "{features:?}");
}

#[tokio::test]
async fn an_approval_becomes_a_permission_card_and_is_withdrawn_when_the_tui_answers_first() {
    let fixture = Fixture::start().await;
    let server = FakeCodexAppServer::start_at(&fixture.control_socket(), RECORDING, &[LOADED_THREAD_LIST]);
    let mut phone = fixture.watch(None).await;
    let mut tui = fixture.tui_starts_a_turn().await;

    let opened = next_of(&mut phone, "agent_request.opened").await;
    let request = &opened["agent_request"];
    assert_eq!(request["kind"], "permission", "{request}");
    assert_eq!(request["pane_id"], "w1:p1");
    assert_eq!(request["session_id"], HERDR_SESSION);
    assert_eq!(request["permission"]["tool_name"], "Bash");
    let input: Value = serde_json::from_str(request["permission"]["tool_input_json"].as_str().unwrap()).unwrap();
    assert_eq!(input, json!({"command": "/bin/zsh -lc 'echo hello'", "cwd": "/tmp/codex-fixture-work"}));
    assert_eq!(request["permission"]["options"], json!([]));
    // 核准預覽由主機排版(#349):指令與工作目錄。
    assert_eq!(
        request["permission"]["preview"],
        json!({"state": "found", "kind": "command", "text": "/bin/zsh -lc 'echo hello'", "working_directory": "/tmp/codex-fixture-work"}),
        "{request}"
    );

    tui_approves(&mut tui).await;
    let closed = next_of(&mut phone, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], request["agent_request_id"]);
    assert_eq!(closed["outcome"], "answered_on_terminal");

    // 遲到的手機回答被拒，不回給 daemon。
    let late = phone.request(answer(&request["agent_request_id"], "allow_once", None)).await;
    assert_eq!(late["code"], "agent_request_unknown", "{late}");
    assert_eq!(host_replies(&server.received()), Vec::<Value>::new(), "主機服務沒有自己回答核准");
}

#[tokio::test]
async fn allowing_on_the_phone_replies_accept_to_the_daemon() {
    let fixture = Fixture::start().await;
    let server = FakeCodexAppServer::start_reassigned(&fixture.control_socket(), RECORDING, &[LOADED_THREAD_LIST], &[(APPROVAL_REPLY_LINE, "B")], &[]);
    let mut phone = fixture.watch(None).await;
    let mut tui = fixture.tui_starts_a_turn().await;
    let request = next_of(&mut phone, "agent_request.opened").await["agent_request"].clone();

    phone.send(answer(&request["agent_request_id"], "allow_once", None)).await;
    let replied = two_messages_but_closed(&mut phone).await;
    assert_eq!(
        replied,
        json!({"type": "permission.answer.result", "request_id": "p1", "agent_request_id": request["agent_request_id"]})
    );
    tui.receive_until("serverRequest/resolved").await;

    let replies = host_replies(&server.received());
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["id"], 0);
    assert_eq!(replies[0]["result"], json!({"decision": "accept"}));
}

/// 回答之後會收到結果與 `agent_request.closed`(`answered`),順序不保證;回結果那一則。
async fn two_messages_but_closed(phone: &mut TestClient) -> Value {
    let mut result = Value::Null;
    for _ in 0..2 {
        let message = phone.receive_within(WAIT).await;
        if message["type"] == "agent_request.closed" {
            assert_eq!(message["outcome"], "answered", "{message}");
        } else {
            result = message;
        }
    }
    result
}

/// daemon 的核准回覆沒有理由欄位:主機服務回 `decline`,理由另以 `turn/steer` 送進同一輪。
/// `turn/steer` 的回應是手寫的(錄製裡沒有)。
async fn deny_with_reason(steer_answer: Value) -> (Value, Vec<Value>) {
    let fixture = Fixture::start().await;
    let server = FakeCodexAppServer::start_reassigned(
        &fixture.control_socket(),
        RECORDING,
        &[LOADED_THREAD_LIST],
        &[(APPROVAL_REPLY_LINE, "B")],
        &[("turn/steer", steer_answer)],
    );
    let mut phone = fixture.watch(None).await;
    let mut tui = fixture.tui_starts_a_turn().await;
    let request = next_of(&mut phone, "agent_request.opened").await["agent_request"].clone();

    phone.send(answer(&request["agent_request_id"], "deny", Some("  改用 printf  "))).await;
    let result = two_messages_but_closed(&mut phone).await;
    tui.receive_until("serverRequest/resolved").await;
    (result, host_messages(&server.received()))
}

#[tokio::test]
async fn denying_with_a_reason_declines_and_steers_the_reason_into_the_same_turn() {
    let (result, sent) = deny_with_reason(json!({"id": 0, "result": {"turnId": TURN}})).await;

    assert_eq!(result["type"], "permission.answer.result", "{result}");
    assert_eq!(result["message_delivered"], true, "{result}");
    let steer = sent.iter().find(|m| m["method"] == "turn/steer").expect("要送 turn/steer");
    assert_eq!(
        steer["params"],
        json!({"threadId": THREAD, "expectedTurnId": TURN, "input": [{"type": "text", "text": "改用 printf"}]})
    );
    let reply = sent.iter().find(|m| m.get("result").is_some()).unwrap();
    assert_eq!(reply["result"], json!({"decision": "decline"}));
}

#[tokio::test]
async fn a_reason_codex_rejects_is_reported_as_not_delivered_and_the_denial_still_goes_through() {
    let (result, sent) = deny_with_reason(json!({"id": 0, "error": {"code": -32600, "message": "no active turn"}})).await;

    assert_eq!(result["message_delivered"], false, "{result}");
    assert!(sent.iter().any(|m| m["result"] == json!({"decision": "decline"})), "{sent:?}");
}

/// 拒絕理由超過 2000 字元(#211):回 invalid_message,不回 daemon、不送 `turn/steer`,卡片還在等。
#[tokio::test]
async fn a_reason_over_the_limit_is_rejected_without_answering_the_daemon() {
    let fixture = Fixture::start().await;
    let server = FakeCodexAppServer::start_at(&fixture.control_socket(), RECORDING, &[LOADED_THREAD_LIST]);
    let mut phone = fixture.watch(None).await;
    let _tui = fixture.tui_starts_a_turn().await;
    let request = next_of(&mut phone, "agent_request.opened").await["agent_request"].clone();

    let rejected = phone.request(answer(&request["agent_request_id"], "deny", Some(&"字".repeat(2001)))).await;

    assert_eq!(rejected["code"], "invalid_message", "{rejected}");
    let sent = host_messages(&server.received());
    assert!(sent.iter().all(|m| m["method"] != "turn/steer" && m.get("result").is_none()), "{sent:?}");
}

#[tokio::test]
async fn a_read_only_device_sees_the_card_but_cannot_answer() {
    let fixture = Fixture::start().await;
    let server = FakeCodexAppServer::start_at(&fixture.control_socket(), RECORDING, &[LOADED_THREAD_LIST]);
    let read_only = fixture.service.pair_device("唯讀裝置", true);
    let mut watcher = fixture.watch(Some(&read_only.device_token)).await;
    let _tui = fixture.tui_starts_a_turn().await;
    let request = next_of(&mut watcher, "agent_request.opened").await["agent_request"].clone();

    let rejected = watcher.request(answer(&request["agent_request_id"], "allow_once", None)).await;

    assert_eq!(rejected["code"], "read_only_device", "{rejected}");
    assert_eq!(host_replies(&server.received()), Vec::<Value>::new());
}

#[tokio::test]
async fn cards_are_withdrawn_when_the_daemon_goes_away() {
    let fixture = Fixture::start().await;
    let server = FakeCodexAppServer::start_at(&fixture.control_socket(), RECORDING, &[LOADED_THREAD_LIST]);
    let mut phone = fixture.watch(None).await;
    let _tui = fixture.tui_starts_a_turn().await;
    let request = next_of(&mut phone, "agent_request.opened").await["agent_request"].clone();

    server.shut_down().await;

    let closed = next_of(&mut phone, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], request["agent_request_id"]);
    assert_eq!(closed["outcome"], "gone");
}

/// 走到錄製的第二段:`requestUserInput`,`B` 回答 Red(錄製本身就是 B 回的)。
async fn ask_the_question(fixture: &Fixture, phone: &mut TestClient) -> (CodexClient, Value) {
    let mut tui = fixture.tui_starts_a_turn().await;
    next_of(phone, "agent_request.opened").await;
    tui_approves(&mut tui).await;
    next_of(phone, "agent_request.closed").await;
    tui.receive_until("turn/completed").await;
    tui.send(json!({"jsonrpc": "2.0", "id": 4, "method": "turn/start", "params": {"threadId": THREAD, "input": []}}))
        .await;
    let opened = next_of(phone, "agent_request.opened").await["agent_request"].clone();
    (tui, opened)
}

fn question_answer(id: &Value, action: &str, answers: Value) -> Value {
    json!({"type": "question.answer", "request_id": "q1", "agent_request_id": id, "action": action, "answers": answers})
}

#[tokio::test]
async fn request_user_input_becomes_a_question_card_and_the_answer_goes_back_to_the_daemon() {
    let fixture = Fixture::start().await;
    let server = FakeCodexAppServer::start_at(&fixture.control_socket(), RECORDING, &[LOADED_THREAD_LIST]);
    let mut phone = fixture.watch(None).await;
    let (mut tui, request) = ask_the_question(&fixture, &mut phone).await;

    assert_eq!(request["kind"], "question", "{request}");
    assert_eq!(
        request["question"],
        json!({"discuss_available": false, "questions": [{"question": "Which colour do you prefer?", "header": "Colour", "multi_select": false,
            "options": [{"label": "Red", "description": "Choose red."}, {"label": "Blue", "description": "Choose blue."}]}]})
    );

    // 先討論與取消沒有對應的 daemon 回覆:拒絕，請求仍在等。
    for action in ["discuss", "cancel"] {
        let rejected = phone.request(question_answer(&request["agent_request_id"], action, json!([]))).await;
        assert_eq!(rejected["code"], "invalid_message", "{rejected}");
    }

    phone
        .send(question_answer(&request["agent_request_id"], "answer", json!([{"selected": ["Red"]}])))
        .await;
    assert_eq!(next_of(&mut phone, "agent_request.closed").await["outcome"], "answered");
    tui.receive_until("serverRequest/resolved").await;
    // rollout 的結果行是依 Codex 的寫法手寫的(錄製沒有 rollout)。
    fixture.append_rollout(&json!({"timestamp": "2026-12-05T00:00:05.000Z", "type": "response_item",
        "payload": {"type": "function_call_output", "call_id": QUESTION_CALL,
                    "output": json!({"answers": {"colour_preference": {"answers": ["Red"]}}}).to_string()}}));

    let result = next_of(&mut phone, "question.answer.result").await;
    assert_eq!(result["outcome"], "adopted", "{result}");
    let replies = host_replies(&server.received());
    let reply = replies.last().expect("要回覆 daemon");
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"], json!({"answers": {"colour_preference": {"answers": ["Red"]}}}));
}

#[tokio::test]
async fn without_a_result_in_the_rollout_the_answer_is_unconfirmed() {
    let fixture = Fixture::start().await;
    let _server = FakeCodexAppServer::start_at(&fixture.control_socket(), RECORDING, &[LOADED_THREAD_LIST]);
    let mut phone = fixture.watch(None).await;
    let (_tui, request) = ask_the_question(&fixture, &mut phone).await;

    phone
        .send(question_answer(&request["agent_request_id"], "answer", json!([{"selected": ["Red"]}])))
        .await;
    next_of(&mut phone, "agent_request.closed").await;

    assert_eq!(next_of(&mut phone, "question.answer.result").await["outcome"], "unconfirmed");
}
