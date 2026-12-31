//! 提問與回答(Claude,raychiutw/purrdr.host#151、purrdr.ios#ADR-0020 2026-12-02):`AskUserQuestion` 經 `PermissionRequest` hook 變成
//! `kind: question` 的請求，裝置以 `question.answer` 整組回答，結果以對話紀錄為準。
//!
//! 測試扮演 hook 行程(HTTP 長連線)與 Claude 寫的對話紀錄；herdr 是假的，家目錄是暫存資料夾。

use crate::support;
use crate::support::HANG_LIMIT;

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use purrdr_host_service::claude_hook::input_digest;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_question_service};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SESSION: &str = "00000000-0000-0000-0000-000000000001";
const PROJECT_FOLDER: &str = "-Users-demo-Projects-garden-journal";
const PERMISSION_PATH: &str = "/v1/hook/permission";
const EVENT_PATH: &str = "/v1/hook";
const SECRET_QUESTION: &str = "Which secret-garden fruit do you want?";
const SECRET_ANSWER: &str = "my-private-write-in-answer";

struct Fixture {
    home: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start() -> Fixture {
        Fixture::start_with(Duration::from_secs(3600), Duration::from_secs(10)).await
    }

    async fn start_with(approval_wait: Duration, confirmation_wait: Duration) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await;
        let service = start_question_service(
            herdr.socket.clone(),
            TranscriptEnvironment {
                home: Some(home.path().to_owned()),
                ..TranscriptEnvironment::default()
            },
            approval_wait,
            confirmation_wait,
        )
        .await;
        Fixture { home, _herdr: herdr, service }
    }

    fn transcript_path(&self) -> PathBuf {
        [".claude", "projects", PROJECT_FOLDER, &format!("{SESSION}.jsonl")]
            .iter()
            .fold(self.home.path().to_owned(), |path, component| path.join(component))
    }

    fn hook_token(&self) -> String {
        std::fs::read_to_string(self.service.state_path.join("hook-token")).unwrap().trim().to_owned()
    }

    /// 扮演 Claude 寫對話紀錄:附加一行。
    fn append_transcript(&self, line: &Value) {
        let path = self.transcript_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        writeln!(file, "{line}").unwrap();
    }

    /// 扮演 PermissionRequest hook:送出 `AskUserQuestion` 後不等回應。
    async fn ask(&self, tool_input: &Value) -> HookCall {
        self.ask_in("w1:p6", SESSION, tool_input).await
    }

    async fn ask_in(&self, pane_id: &str, session_id: &str, tool_input: &Value) -> HookCall {
        let body = json!({
            "event": "PermissionRequest",
            "session_id": session_id,
            "transcript_path": self.transcript_path().to_string_lossy(),
            "cwd": "/Users/demo/Projects/garden-journal",
            "pane_id": pane_id,
            "tool_name": "AskUserQuestion",
            "tool_input": tool_input,
            "permission_suggestions": [],
        });
        HookCall::start(&self.service, Some(&self.hook_token()), PERMISSION_PATH, &body).await
    }

    async fn permission(&self, tool_input: Value) -> HookCall {
        let body = json!({
            "event": "PermissionRequest",
            "session_id": SESSION,
            "transcript_path": self.transcript_path().to_string_lossy(),
            "pane_id": "w1:p6",
            "tool_name": "Bash",
            "tool_input": tool_input,
            "permission_suggestions": [],
        });
        HookCall::start(&self.service, Some(&self.hook_token()), PERMISSION_PATH, &body).await
    }

    async fn event(&self, event: &str, tool_use_id: &str, tool_input: Option<&Value>) -> u16 {
        let mut body = json!({
            "event": event,
            "session_id": SESSION,
            "transcript_path": self.transcript_path().to_string_lossy(),
            "cwd": "/Users/demo/Projects/garden-journal",
            "pane_id": "w1:p6",
            "tool_name": "AskUserQuestion",
            "tool_use_id": tool_use_id,
        });
        if let Some(tool_input) = tool_input {
            body["tool_input_digest"] = json!(input_digest(tool_input));
        }
        HookCall::start(&self.service, Some(&self.hook_token()), EVENT_PATH, &body)
            .await
            .response()
            .await
            .0
    }

    /// 已握手並訂閱(含提問)的裝置。
    async fn device(&self) -> TestClient {
        self.device_with_app_version(Some("0.56.0")).await
    }

    async fn device_with_app_version(&self, app_version: Option<&str>) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        let mut hello = json!({"type": "hello", "request_id": "h1", "protocol_version": 1});
        if let Some(app_version) = app_version {
            hello["app_version"] = json!(app_version);
        }
        client.request(hello).await;
        let reply = client
            .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "requests-1", "kinds": ["permission", "question"]}))
            .await;
        assert_eq!(reply["type"], "agent_requests.subscribe.result", "{reply}");
        client
    }
}

/// 等主機服務登記好這些等待中的請求(提問 `questions` 個、權限 `permissions` 個):以訂閱的 `pending` 當條件輪詢,
/// 不靠 sleep 猜(#354)。
async fn wait_until_registered(fixture: &Fixture, questions: usize, permissions: usize) {
    loop {
        let mut client = TestClient::connect(&fixture.service).await;
        handshake(&mut client).await;
        let reply = client
            .request(json!({"type": "agent_requests.subscribe", "request_id": "w1", "stream_id": "wait", "kinds": ["permission", "question"]}))
            .await;
        let pending = reply["pending"].as_array().unwrap();
        let count = |kind: &str| pending.iter().filter(|request| request["kind"] == kind).count();
        if count("question") == questions && count("permission") == permissions {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn handshake(client: &mut TestClient) -> Value {
    client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await
}

pub(crate) struct HookCall {
    stream: TcpStream,
}

impl HookCall {
    pub(crate) async fn start(service: &TestHostService, token: Option<&str>, path: &str, body: &Value) -> HookCall {
        let mut stream = TcpStream::connect(service.local_addr()).await.unwrap();
        let body = body.to_string();
        let authorization = token.map(|token| format!("Authorization: Bearer {token}\r\n")).unwrap_or_default();
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\n{authorization}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        HookCall { stream }
    }

    pub(crate) async fn response(mut self) -> (u16, String) {
        self.response_within(HANG_LIMIT).await.expect("等 hook 的回應逾時")
    }

    async fn response_within(&mut self, limit: Duration) -> Option<(u16, String)> {
        let mut bytes = Vec::new();
        tokio::time::timeout(limit, self.stream.read_to_end(&mut bytes)).await.ok()?.unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").expect("HTTP 回應有標頭");
        Some((head.split_whitespace().nth(1).unwrap().parse().unwrap(), body.to_owned()))
    }
}

pub(crate) fn two_questions() -> Value {
    json!({"questions": [
        {"question": "Which fruits?", "header": "Fruit", "multiSelect": true, "options": [
            {"label": "Apple", "description": "red"},
            {"label": "Banana", "description": "yellow", "preview": "```\nbanana\n```"},
            {"label": "Cherry", "description": "small"},
        ]},
        {"question": "Which drink?", "header": "Drink", "multiSelect": false, "options": [
            {"label": "Tea", "description": "hot"},
            {"label": "Coffee", "description": "hotter"},
        ]},
    ]})
}

fn one_question(question: &str) -> Value {
    json!({"questions": [{"question": question, "header": "Q", "multiSelect": false, "options": [
        {"label": "Yes", "description": "go"},
        {"label": "No", "description": "stop"},
    ]}]})
}

pub(crate) fn hook_decision(body: &str) -> Value {
    let output: Value = serde_json::from_str(body).unwrap_or_else(|error| panic!("hook 輸出不是 JSON:{error}:{body}"));
    assert_eq!(output["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
    output["hookSpecificOutput"]["decision"].clone()
}

async fn next_message_of_type(client: &mut TestClient, wanted: &str) -> Value {
    loop {
        let message = client.receive().await;
        if message["type"] == wanted {
            return message;
        }
    }
}

async fn opened_id(device: &mut TestClient) -> String {
    let opened = next_message_of_type(device, "agent_request.opened").await;
    opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned()
}

async fn reply_to(client: &mut TestClient, request_id: &str, message: Value) -> Value {
    client.send(message).await;
    loop {
        let reply = client.receive_within(HANG_LIMIT).await;
        if reply["request_id"] == request_id {
            return reply;
        }
    }
}

fn answer_message(agent_request_id: &str, answers: Value) -> Value {
    json!({"type": "question.answer", "request_id": "q1", "agent_request_id": agent_request_id, "action": "answer", "answers": answers})
}

async fn answer(client: &mut TestClient, agent_request_id: &str, answers: Value) -> Value {
    reply_to(client, "q1", answer_message(agent_request_id, answers)).await
}

fn fruit_and_tea() -> Value {
    json!([{"selected": ["Apple", "Cherry"]}, {"selected": ["Tea"]}])
}

/// Claude 在使用者答完後寫的結果行(`toolUseResult.answers`)。
pub(crate) fn answered_line(tool_use_id: &str, answers: &Value) -> Value {
    json!({
        "type": "user", "uuid": format!("result-{tool_use_id}"), "timestamp": "2026-12-02T03:00:00.000Z",
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tool_use_id, "content": "User has answered your questions."}]},
        "toolUseResult": {"questions": [], "answers": answers},
    })
}

/// 使用者按 Esc 或「先討論」:結果是錯誤，沒有 answers。
fn declined_line(tool_use_id: &str) -> Value {
    json!({
        "type": "user", "uuid": format!("declined-{tool_use_id}"), "timestamp": "2026-12-02T03:00:00.000Z",
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tool_use_id, "is_error": true, "content": "The user doesn't want to proceed."}]},
        "toolUseResult": "Error: The user doesn't want to proceed.",
    })
}

pub(crate) fn fruit_and_tea_answers() -> Value {
    json!({"Which fruits?": "Apple, Cherry", "Which drink?": "Tea"})
}

// MARK: - 能力宣告與訂閱

#[tokio::test(flavor = "multi_thread")]
async fn welcome_declares_the_question_feature_beside_agent_requests() {
    let fixture = Fixture::start().await;
    let mut client = TestClient::connect(&fixture.service).await;

    let welcome = handshake(&mut client).await;

    assert_eq!(
        welcome["features"],
        json!([
            "agent_requests",
            "agent_questions",
            "herdr_theme",
            "codex_launcher",
            "workflow_parsed",
            "conversation_channel",
            "agent_integration",
            "agent_activation",
            "codex_pane_title",
            "directory_list_files",
            "you_should_know_actions",
            "folder_upload",
            "pane_presence",
            "slash_list_context",
            "slash_list_agents",
            "slash_list_sources",
            "authorized_key_restore",
            "device_revoke_self",
            "update_channel",
            "deny_reason",
            "terminal_replay",
            "login_shell",
            "paged_tool_output",
            "delegation_info",
            "device_approval",
            "push_status_key_hash",
            "push_preview",
            "push_shell_done",
            "shell_input_modes",
            "codex_live",
            "codex_approval",
            "antigravity_approval",
            "file_management",
            "file_conflicts",
            "large_folder_upload",
            "folder_upload_staging",
            "question_answers",
            "agent_controls",
            "herdr_setup",
            "herdr_update",
            "agent_controls_switch",
            "agent_controls_ultracode",
            "agent_stop",
            "agent_stop_one",
            "workflow_stop",
            "running_tool_output",
            "ade_status",
            "ade_creates",
            "git_renames",
            "agent_controls_switch_working",
            "screen_requests",
            "pane_screen_state",
            "pane_screen_agents_status",
            "uploads",
            "agent_messages",
            "conversation_suggestion",
            "tool_display_name",
            "model_display",
            "title_is_default",
            "approval_preview",
            "approval_completeness",
            "pane_terminal_close_codes",
            "sessions_list_all",
            "agent_launch_options",
            "launch_permission_modes",
            "paired_device_details",
            "relay_mode",
            "relay_access",
            "host_identity"
        ])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_reaches_the_device_with_every_question_option_description_and_preview() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;

    let _hook = fixture.ask(&two_questions()).await;

    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let request = &opened["agent_request"];
    assert_eq!(request["kind"], "question");
    assert_eq!(request["pane_id"], "w1:p6");
    assert_eq!(request["session_id"], SESSION);
    assert_eq!(request["agent_request_id"].as_str().unwrap().len(), 32);
    assert!(request.get("permission").is_none());
    let questions = request["question"]["questions"].as_array().unwrap();
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0]["question"], "Which fruits?");
    assert_eq!(questions[0]["header"], "Fruit");
    assert_eq!(questions[0]["multi_select"], true);
    assert_eq!(questions[1]["multi_select"], false);
    let options = questions[0]["options"].as_array().unwrap();
    assert_eq!(options.len(), 3);
    assert_eq!(options[1]["label"], "Banana");
    assert_eq!(options[1]["description"], "yellow");
    assert_eq!(options[1]["preview"], "```\nbanana\n```");
    assert!(options[0].get("preview").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_did_not_ask_for_questions_only_sees_permission_requests() {
    let fixture = Fixture::start().await;
    let mut legacy = TestClient::connect(&fixture.service).await;
    handshake(&mut legacy).await;
    legacy
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "legacy"}))
        .await;

    // 訂了提問的觀察者:它收到提問的結束通知,就表示主機服務已處理完提問結束(也已決定要不要通知 legacy)。
    let mut watcher = fixture.device().await;
    let question = fixture.ask(&one_question("Ship it?")).await;
    let _permission = fixture.permission(json!({"command": "ls"})).await;

    let opened = next_message_of_type(&mut legacy, "agent_request.opened").await;
    assert_eq!(opened["agent_request"]["kind"], "permission", "提問不送給沒要求的訂閱");
    drop(question);
    let question_closed = next_message_of_type(&mut watcher, "agent_request.closed").await;
    assert_ne!(question_closed["agent_request_id"], opened["agent_request"]["agent_request_id"]);
    drop(_permission);
    let closed = next_message_of_type(&mut legacy, "agent_request.closed").await;
    assert_eq!(
        closed["agent_request_id"], opened["agent_request"]["agent_request_id"],
        "提問結束的通知也不送給沒要求的訂閱:先收到的結束通知必須屬於權限請求"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_is_still_waiting_shows_up_in_the_pending_list_of_a_later_subscription() {
    let fixture = Fixture::start().await;
    let _hook = fixture.ask(&one_question("Ship it?")).await;
    wait_until_registered(&fixture, 1, 0).await;

    let mut client = TestClient::connect(&fixture.service).await;
    handshake(&mut client).await;
    let reply = client
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "late", "kinds": ["question"]}))
        .await;

    let pending = reply["pending"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["kind"], "question");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_subscription_lists_only_the_waiting_permission_requests() {
    let fixture = Fixture::start().await;
    let _question = fixture.ask(&one_question("Ship it?")).await;
    let _permission = fixture.permission(json!({"command": "ls"})).await;
    wait_until_registered(&fixture, 1, 1).await;

    let mut client = TestClient::connect(&fixture.service).await;
    handshake(&mut client).await;
    let reply = client
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "plain"}))
        .await;

    let pending = reply["pending"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["kind"], "permission");
}

// MARK: - 回答送回 hook，結果以對話紀錄為準

#[tokio::test(flavor = "multi_thread")]
async fn a_full_answer_with_multi_select_goes_back_to_the_hook_as_updated_input() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;
    fixture.append_transcript(&answered_line("toolu_Q1", &fruit_and_tea_answers()));

    let reply = answer(&mut device, &id, fruit_and_tea()).await;

    assert_eq!(reply["type"], "question.answer.result", "{reply}");
    assert_eq!(reply["agent_request_id"], id);
    let (status, body) = hook.response().await;
    assert_eq!(status, 200);
    let decision = hook_decision(&body);
    assert_eq!(decision["behavior"], "allow");
    assert_eq!(decision["updatedInput"]["answers"], fruit_and_tea_answers());
    assert_eq!(decision["updatedInput"]["questions"], tool_input["questions"], "原本的題目原樣帶回");
}

#[tokio::test(flavor = "multi_thread")]
async fn adopted_is_only_reported_after_the_transcript_shows_the_result() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;
    device.send(answer_message(&id, fruit_and_tea())).await;
    // hook 拿到決定,代表回答已經處理、主機正在等對話紀錄。
    let (status, _) = hook.response().await;
    assert_eq!(status, 200);
    device.send(json!({"type": "agents.list", "request_id": "probe"})).await;
    let first = loop {
        let message = device.receive().await;
        if message["request_id"] == "probe" || message["request_id"] == "q1" {
            break message;
        }
    };
    assert_eq!(first["request_id"], "probe", "對話紀錄還沒有結果前不能回已採用:{first}");

    fixture.append_transcript(&answered_line("toolu_Q1", &fruit_and_tea_answers()));
    let reply = loop {
        let message = device.receive().await;
        if message["request_id"] == "q1" {
            break message;
        }
    };
    assert_eq!(reply["outcome"], "adopted", "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_result_in_the_transcript_the_answer_is_unconfirmed_not_adopted() {
    let fixture = Fixture::start_with(Duration::from_secs(3600), Duration::from_millis(500)).await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let _hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;

    let reply = answer(&mut device, &id, fruit_and_tea()).await;

    assert_eq!(reply["type"], "question.answer.result", "{reply}");
    assert_eq!(reply["outcome"], "unconfirmed");
    assert!(reply.get("actual_answers").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_different_result_in_the_transcript_means_someone_else_answered_and_carries_the_actual_answers() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let _hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;
    fixture.append_transcript(&answered_line("toolu_Q1", &json!({"Which fruits?": "Banana", "Which drink?": "Coffee"})));

    let reply = answer(&mut device, &id, fruit_and_tea()).await;

    assert_eq!(reply["outcome"], "answered_elsewhere", "{reply}");
    assert_eq!(
        reply["actual_answers"],
        json!([{"question": "Which fruits?", "answer": "Banana"}, {"question": "Which drink?", "answer": "Coffee"}])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_without_answers_means_the_question_is_gone() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let _hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;
    fixture.append_transcript(&declined_line("toolu_Q1"));

    let reply = answer(&mut device, &id, fruit_and_tea()).await;

    assert_eq!(reply["outcome"], "gone", "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_of_another_tool_use_is_not_taken_for_this_question() {
    let fixture = Fixture::start_with(Duration::from_secs(3600), Duration::from_millis(500)).await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let _hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;
    fixture.append_transcript(&answered_line("toolu_OTHER", &fruit_and_tea_answers()));

    let reply = answer(&mut device, &id, fruit_and_tea()).await;

    assert_eq!(reply["outcome"], "unconfirmed", "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_tool_use_id_the_result_is_matched_by_its_question_text_and_old_results_do_not_count() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.append_transcript(&json!({
        "type": "user", "uuid": "old",
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_OLD", "content": "x"}]},
        "toolUseResult": {"questions": tool_input["questions"], "answers": {"Which fruits?": "Banana", "Which drink?": "Coffee"}},
    }));
    let _hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;
    fixture.append_transcript(&json!({
        "type": "user", "uuid": "new",
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_NEW", "content": "x"}]},
        "toolUseResult": {"questions": tool_input["questions"], "answers": fruit_and_tea_answers()},
    }));

    let reply = answer(&mut device, &id, fruit_and_tea()).await;

    assert_eq!(reply["outcome"], "adopted", "{reply}");
}

// MARK: - 自訂文字與回答檢查

#[tokio::test(flavor = "multi_thread")]
async fn custom_text_replaces_the_pick_for_single_select_and_joins_the_picks_for_multi_select() {
    let fixture = Fixture::start_with(Duration::from_secs(3600), Duration::from_millis(300)).await;
    let mut device = fixture.device().await;
    let hook = fixture.ask(&two_questions()).await;
    let id = opened_id(&mut device).await;

    let reply = answer(
        &mut device,
        &id,
        json!([{"selected": ["Apple", "Banana"], "text": "dragon fruit, \"quoted\""}, {"text": "Matcha latte"}]),
    )
    .await;

    assert_eq!(reply["type"], "question.answer.result", "{reply}");
    let decision = hook_decision(&hook.response().await.1);
    assert_eq!(
        decision["updatedInput"]["answers"],
        json!({"Which fruits?": "Apple, Banana, dragon fruit, \"quoted\"", "Which drink?": "Matcha latte"})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_that_would_read_as_not_answered_are_rejected_before_reaching_claude() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let _hook = fixture.ask(&two_questions()).await;
    let id = opened_id(&mut device).await;
    let rejected = [
        ("缺一題", json!([{"selected": ["Apple"]}])),
        ("沒有任何答案", json!([])),
        ("多選一題空白", json!([{"selected": []}, {"selected": ["Tea"]}])),
        ("單選空字串", json!([{"selected": ["Apple"]}, {"text": ""}])),
        ("單選只有空白字", json!([{"selected": ["Apple"]}, {"text": "   "}])),
        ("選項不存在", json!([{"selected": ["Durian"]}, {"selected": ["Tea"]}])),
        ("單選選兩個", json!([{"selected": ["Apple"]}, {"selected": ["Tea", "Coffee"]}])),
        ("單選又選又寫", json!([{"selected": ["Apple"]}, {"selected": ["Tea"], "text": "Matcha"}])),
        ("重複選同一個", json!([{"selected": ["Apple", "Apple"]}, {"selected": ["Tea"]}])),
        ("多餘的答案", json!([{"selected": ["Apple"]}, {"selected": ["Tea"]}, {"selected": ["x"]}])),
    ];

    for (reason, answers) in rejected {
        let reply = answer(&mut device, &id, answers).await;
        assert_eq!(reply["code"], "invalid_message", "{reason}:{reply}");
    }

    // 全部被拒:請求仍在等(之後還答得進去;已被結束的請求會回 agent_request_unknown),Claude 什麼都沒收到。
    let accepted = answer(&mut device, &id, fruit_and_tea()).await;
    assert_eq!(accepted["type"], "question.answer.result", "{accepted}");
}

// MARK: - 先討論、取消提問

#[tokio::test(flavor = "multi_thread")]
async fn discuss_denies_without_interrupting_and_carries_the_note_and_the_picks_so_far() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;
    fixture.append_transcript(&declined_line("toolu_Q1"));

    let reply = reply_to(
        &mut device,
        "q1",
        json!({
            "type": "question.answer", "request_id": "q1", "agent_request_id": id, "action": "discuss",
            "answers": [{"selected": ["Apple"]}], "note": "I want to talk about the drink first",
        }),
    )
    .await;

    assert_eq!(reply["outcome"], "adopted", "{reply}");
    let decision = hook_decision(&hook.response().await.1);
    assert_eq!(decision["behavior"], "deny");
    assert!(decision.get("interrupt").is_none() || decision["interrupt"] == false, "先討論不中斷這一輪");
    let message = decision["message"].as_str().unwrap();
    assert!(message.contains("I want to talk about the drink first"), "{message}");
    assert!(message.contains("Which fruits?") && message.contains("Apple"), "{message}");
}

#[tokio::test(flavor = "multi_thread")]
async fn discuss_works_without_a_note_and_without_any_pick() {
    let fixture = Fixture::start_with(Duration::from_secs(3600), Duration::from_millis(300)).await;
    let mut device = fixture.device().await;
    let hook = fixture.ask(&two_questions()).await;
    let id = opened_id(&mut device).await;

    let reply = reply_to(
        &mut device,
        "q1",
        json!({"type": "question.answer", "request_id": "q1", "agent_request_id": id, "action": "discuss", "answers": []}),
    )
    .await;

    assert_eq!(reply["type"], "question.answer.result", "{reply}");
    assert_eq!(hook_decision(&hook.response().await.1)["behavior"], "deny");
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_denies_with_interrupt_to_stop_the_whole_turn() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;
    fixture.append_transcript(&declined_line("toolu_Q1"));

    let reply = reply_to(
        &mut device,
        "q1",
        json!({"type": "question.answer", "request_id": "q1", "agent_request_id": id, "action": "cancel", "answers": []}),
    )
    .await;

    assert_eq!(reply["outcome"], "adopted", "{reply}");
    let decision = hook_decision(&hook.response().await.1);
    assert_eq!(decision["behavior"], "deny");
    assert_eq!(decision["interrupt"], true);
}

// MARK: - TUI 先答、Esc、逾時、平行提問

#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_cannot_be_parsed_is_terminal_only_and_never_becomes_a_permission_card() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = json!({"questions": [
        {"question": "Which one?", "options": "not-a-list"},
        {"question": "Sure?", "options": [{"label": "Yes"}, {"description": "no label"}]},
    ]});
    fixture.event("PreToolUse", "toolu_Q9", Some(&tool_input)).await;
    let hook = fixture.ask(&tool_input).await;

    let opened = next_message_of_type(&mut device, "agent_request.opened").await;

    let request = &opened["agent_request"];
    assert_eq!(request["kind"], "question", "解析失敗不能退成允許／拒絕的權限卡:{opened}");
    assert_eq!(request["question"]["terminal_only"], true);
    assert!(request.get("permission").is_none());
    let id = request["agent_request_id"].as_str().unwrap();
    let rejected = answer(&mut device, id, json!([{"selected": ["Yes"]}])).await;
    assert_eq!(rejected["code"], "agent_request_terminal_only", "{rejected}");
    fixture.event("PostToolUse", "toolu_Q9", None).await;
    let closed = next_message_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "answered_on_terminal");
    assert_eq!(hook.response().await.0, 204);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_only_question_answered_by_an_app_older_than_0_56_0_gets_invalid_message() {
    for app_version in [None, Some("0.55.2")] {
        let fixture = Fixture::start().await;
        let mut device = fixture.device_with_app_version(app_version).await;
        let tool_input = json!({"questions": [{"question": "Which one?", "options": "not-a-list"}]});
        fixture.event("PreToolUse", "toolu_Q10", Some(&tool_input)).await;
        let _hook = fixture.ask(&tool_input).await;
        let opened = next_message_of_type(&mut device, "agent_request.opened").await;
        let id = opened["agent_request"]["agent_request_id"].as_str().unwrap();

        let rejected = answer(&mut device, id, json!([{"selected": ["Yes"]}])).await;

        assert_eq!(rejected["code"], "invalid_message", "{app_version:?}:{rejected}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_well_formed_question_is_not_marked_terminal_only() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let _hook = fixture.ask(&one_question("Ship it?")).await;

    let opened = next_message_of_type(&mut device, "agent_request.opened").await;

    assert!(opened["agent_request"]["question"].get("terminal_only").is_none(), "{opened}");
}

#[tokio::test(flavor = "multi_thread")]
async fn answering_in_the_tui_first_closes_the_question_and_the_hook_lets_go() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;

    fixture.event("PostToolUse", "toolu_Q1", None).await;

    let closed = next_message_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "answered_on_terminal");
    let (status, body) = hook.response().await;
    assert_eq!((status, body.trim()), (204, ""), "hook 放手:不輸出，不放行");
    assert_eq!(answer(&mut device, &id, fruit_and_tea()).await["code"], "agent_request_unknown");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hook_that_receives_sigterm_closes_the_question_as_gone() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let hook = fixture.ask(&two_questions()).await;
    let id = opened_id(&mut device).await;

    drop(hook);

    let closed = next_message_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "gone");
    assert_eq!(answer(&mut device, &id, fruit_and_tea()).await["code"], "agent_request_unknown");
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_too_long_never_answers_and_hands_back_to_the_terminal() {
    let fixture = Fixture::start_with(Duration::from_millis(400), Duration::from_secs(10)).await;
    let mut device = fixture.device().await;
    let hook = fixture.ask(&two_questions()).await;
    let id = opened_id(&mut device).await;

    let closed = next_message_of_type(&mut device, "agent_request.closed").await;

    assert_eq!(closed["outcome"], "timed_out");
    let (status, body) = hook.response().await;
    assert_eq!((status, body.trim()), (204, ""), "逾時不放行，TUI 照常問");
    assert_eq!(answer(&mut device, &id, fruit_and_tea()).await["code"], "agent_request_unknown");
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_questions_are_answered_independently_and_each_is_matched_by_its_own_tool_use() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let first_input = one_question("First question?");
    let second_input = one_question("Second question?");
    fixture.event("PreToolUse", "toolu_A", Some(&first_input)).await;
    fixture.event("PreToolUse", "toolu_B", Some(&second_input)).await;
    let first = fixture.ask(&first_input).await;
    let second = fixture.ask(&second_input).await;
    let mut ids = std::collections::HashMap::new();
    for _ in 0..2 {
        let opened = next_message_of_type(&mut device, "agent_request.opened").await;
        let question = opened["agent_request"]["question"]["questions"][0]["question"].as_str().unwrap().to_owned();
        ids.insert(question, opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned());
    }
    fixture.append_transcript(&answered_line("toolu_B", &json!({"Second question?": "No"})));

    let second_reply = answer(&mut device, &ids["Second question?"], json!([{"selected": ["No"]}])).await;

    assert_eq!(second_reply["outcome"], "adopted", "{second_reply}");
    assert_eq!(
        hook_decision(&second.response().await.1)["updatedInput"]["answers"],
        json!({"Second question?": "No"})
    );
    fixture.event("PostToolUse", "toolu_B", None).await;
    fixture.append_transcript(&answered_line("toolu_A", &json!({"First question?": "Yes"})));
    let first_reply = answer(&mut device, &ids["First question?"], json!([{"selected": ["Yes"]}])).await;
    assert_eq!(first_reply["outcome"], "adopted", "{first_reply}");
    assert_eq!(
        hook_decision(&first.response().await.1)["updatedInput"]["answers"],
        json!({"First question?": "Yes"})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tui_answering_one_of_two_parallel_questions_leaves_the_other_waiting() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let first_input = one_question("First question?");
    let second_input = one_question("Second question?");
    fixture.event("PreToolUse", "toolu_A", Some(&first_input)).await;
    fixture.event("PreToolUse", "toolu_B", Some(&second_input)).await;
    let first = fixture.ask(&first_input).await;
    let _second = fixture.ask(&second_input).await;
    next_message_of_type(&mut device, "agent_request.opened").await;
    let second_id = opened_id(&mut device).await;

    fixture.event("PostToolUse", "toolu_A", None).await;

    assert_eq!(first.response().await.0, 204);
    // 另一題仍在等:它還答得進去(被結束的會回 agent_request_unknown),不靠 sleep 猜(#354)。
    let accepted = answer(&mut device, &second_id, json!([{"selected": ["Yes"]}])).await;
    assert_eq!(accepted["type"], "question.answer.result", "{accepted}");
}

// MARK: - 識別碼、唯讀、隱私

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_or_already_answered_id_is_rejected_and_touches_nothing() {
    let fixture = Fixture::start_with(Duration::from_secs(3600), Duration::from_millis(300)).await;
    let mut device = fixture.device().await;
    let hook = fixture.ask(&two_questions()).await;
    let id = opened_id(&mut device).await;

    let unknown = answer(&mut device, "00000000000000000000000000000000", fruit_and_tea()).await;
    let prompt_style = answer(&mut device, SESSION, fruit_and_tea()).await;

    assert_eq!(unknown["code"], "agent_request_unknown");
    assert_eq!(prompt_style["code"], "agent_request_unknown");
    // 請求仍在等:兩次被拒之後它還答得進去(被結束的會回 agent_request_unknown)。
    assert_eq!(answer(&mut device, &id, fruit_and_tea()).await["type"], "question.answer.result");
    drop(hook);
    assert_eq!(
        answer(&mut device, &id, fruit_and_tea()).await["code"],
        "agent_request_unknown",
        "答過的識別碼就是舊的"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_permission_answer_cannot_be_used_on_a_question_and_a_question_answer_cannot_be_used_on_a_permission() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let question = fixture.ask(&two_questions()).await;
    let question_id = opened_id(&mut device).await;
    let permission = fixture.permission(json!({"command": "ls"})).await;
    let permission_id = opened_id(&mut device).await;

    let allow_on_question = reply_to(
        &mut device,
        "a1",
        json!({"type": "permission.answer", "request_id": "a1", "agent_request_id": question_id, "decision": "allow_once"}),
    )
    .await;
    let answer_on_permission = answer(&mut device, &permission_id, fruit_and_tea()).await;

    assert_eq!(allow_on_question["code"], "invalid_message", "{allow_on_question}");
    assert_eq!(answer_on_permission["code"], "invalid_message", "{answer_on_permission}");
    // 兩個請求都還在等:各自用對的種類答,都答得進去(被結束的會回 agent_request_unknown),不靠 sleep 猜(#354)。
    assert_eq!(answer(&mut device, &question_id, fruit_and_tea()).await["type"], "question.answer.result");
    let allowed = reply_to(
        &mut device,
        "a2",
        json!({"type": "permission.answer", "request_id": "a2", "agent_request_id": permission_id, "decision": "allow_once"}),
    )
    .await;
    assert_eq!(allowed["type"], "permission.answer.result", "{allowed}");
    drop((question, permission));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_device_can_watch_but_cannot_answer_a_question() {
    let fixture = Fixture::start().await;
    let read_only = fixture.service.pair_device("唯讀裝置", true);
    let mut watcher = TestClient::connect_with_token(&fixture.service, Some(&read_only.device_token)).await;
    handshake(&mut watcher).await;
    watcher
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "ro", "kinds": ["question"]}))
        .await;
    let hook = fixture.ask(&two_questions()).await;
    let id = opened_id(&mut watcher).await;

    let rejected = answer(&mut watcher, &id, fruit_and_tea()).await;

    assert_eq!(rejected["code"], "read_only_device");
    // 請求仍在等:有寫入權限的裝置還答得進去(被結束的會回 agent_request_unknown),不靠 sleep 猜(#354)。
    let mut writer = fixture.device().await;
    let accepted = answer(&mut writer, &id, fruit_and_tea()).await;
    assert_eq!(accepted["type"], "question.answer.result", "{accepted}");
    drop(hook);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_question_and_the_answer_never_land_in_any_file_of_the_state_directory() {
    let fixture = Fixture::start_with(Duration::from_secs(3600), Duration::from_millis(300)).await;
    let mut device = fixture.device().await;
    let tool_input = one_question(SECRET_QUESTION);
    let hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;

    answer(&mut device, &id, json!([{"text": SECRET_ANSWER}])).await;
    hook.response().await;

    let stored = fixture.service.stored_files();
    assert!(!stored.contains("secret-garden"), "題目不進紀錄檔");
    assert!(!stored.contains(SECRET_ANSWER), "答案不進紀錄檔");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_is_not_lost_when_the_device_is_slow_to_read() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let mut hooks = Vec::new();
    for number in 0..300 {
        hooks.push(fixture.ask(&one_question(&format!("Question number {number}?"))).await);
    }

    let mut seen = std::collections::HashSet::new();
    while seen.len() < 300 {
        let opened = next_message_of_type(&mut device, "agent_request.opened").await;
        seen.insert(opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned());
    }

    assert_eq!(seen.len(), 300);
    drop(hooks);
}

/// 真 TUI 錄製(Claude Code 2.1.334):含逗號的自訂文字，TUI 會加雙引號再串起來。
#[tokio::test(flavor = "multi_thread")]
async fn a_tui_answer_that_quotes_a_custom_text_with_a_comma_matches_what_was_sent() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let _hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;
    fixture.append_transcript(&answered_line(
        "toolu_Q1",
        &json!({"Which fruits?": "Apple, Cherry, \"芒果, 還有 kiwi\"", "Which drink?": "Tea"}),
    ));

    let reply = answer(
        &mut device,
        &id,
        json!([{"selected": ["Apple", "Cherry"], "text": "芒果, 還有 kiwi"}, {"selected": ["Tea"]}]),
    )
    .await;

    assert_eq!(reply["outcome"], "adopted", "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_quoted_custom_text_that_differs_from_what_was_sent_is_answered_elsewhere_with_the_raw_answer() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let tool_input = two_questions();
    fixture.event("PreToolUse", "toolu_Q1", Some(&tool_input)).await;
    let _hook = fixture.ask(&tool_input).await;
    let id = opened_id(&mut device).await;
    fixture.append_transcript(&answered_line(
        "toolu_Q1",
        &json!({"Which fruits?": "Apple, \"別的, 文字\"", "Which drink?": "Tea"}),
    ));

    let reply = answer(
        &mut device,
        &id,
        json!([{"selected": ["Apple", "Cherry"], "text": "芒果, 還有 kiwi"}, {"selected": ["Tea"]}]),
    )
    .await;

    assert_eq!(reply["outcome"], "answered_elsewhere", "{reply}");
}
