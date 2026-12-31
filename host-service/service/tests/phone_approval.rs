//! 手機核准(raychiutw/purrdr.host#129、purrdr.ios#ADR-0020):Claude 的 PermissionRequest hook 等主機服務回答，
//! 裝置經 `agent_requests.subscribe` 看到請求、以 `permission.answer` 回答，與 TUI 先答先贏。
//!
//! hook 以 HTTP 長連線等答案(測試直接扮演 hook 行程);回答、逾時、對方離開各是外部可見的行為。
//! 家目錄是暫存資料夾，herdr 與 hook 輸入都是假的。

use crate::support;
use crate::support::{HANG_LIMIT, quiet_window};

use std::path::PathBuf;
use std::time::Duration;

use purrdr_host_service::claude_hook::input_digest;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_host_service::work_signal::MarkKind;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_approval_service};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SESSION: &str = "00000000-0000-0000-0000-000000000001";
const PROJECT_FOLDER: &str = "-Users-demo-Projects-garden-journal";
const PERMISSION_PATH: &str = "/v1/hook/permission";
const EVENT_PATH: &str = "/v1/hook";
const COMMAND_SECRET: &str = "rm -rf ./secret-build-dir";

struct Fixture {
    home: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start() -> Fixture {
        Fixture::start_with_wait(Duration::from_secs(3600)).await
    }

    async fn start_with_wait(approval_wait: Duration) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await;
        let service = start_approval_service(
            herdr.socket.clone(),
            TranscriptEnvironment {
                home: Some(home.path().to_owned()),
                ..TranscriptEnvironment::default()
            },
            approval_wait,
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

    /// 扮演 PermissionRequest hook:送出請求後不等回應。
    async fn permission_request(&self, tool_input: Value, suggestions: Value) -> HookCall {
        self.permission_request_in("w1:p6", SESSION, "Bash", tool_input, suggestions).await
    }

    async fn permission_request_in(&self, pane_id: &str, session_id: &str, tool_name: &str, tool_input: Value, suggestions: Value) -> HookCall {
        let body = json!({
            "event": "PermissionRequest",
            "session_id": session_id,
            "transcript_path": self.transcript_path().to_string_lossy(),
            "cwd": "/Users/demo/Projects/garden-journal",
            "pane_id": pane_id,
            "tool_name": tool_name,
            "tool_input": tool_input,
            "permission_suggestions": suggestions,
        });
        HookCall::start(&self.service, Some(&self.hook_token()), PERMISSION_PATH, &body).await
    }

    async fn event(&self, event: &str, tool_use_id: Option<&str>, tool_input: Option<&Value>) -> u16 {
        self.event_in(event, SESSION, tool_use_id, tool_input).await
    }

    async fn event_in(&self, event: &str, session_id: &str, tool_use_id: Option<&str>, tool_input: Option<&Value>) -> u16 {
        let mut body = json!({
            "event": event,
            "session_id": session_id,
            "transcript_path": self.transcript_path().to_string_lossy(),
            "cwd": "/Users/demo/Projects/garden-journal",
            "pane_id": "w1:p6",
            "tool_name": "Bash",
        });
        if let Some(tool_use_id) = tool_use_id {
            body["tool_use_id"] = json!(tool_use_id);
        }
        if let Some(tool_input) = tool_input {
            body["tool_input_digest"] = json!(input_digest(tool_input));
        }
        HookCall::start(&self.service, Some(&self.hook_token()), EVENT_PATH, &body)
            .await
            .response()
            .await
            .0
    }

    /// 已完成握手並訂閱請求的裝置;回傳訂閱當下的待回答清單。
    async fn subscribed_device(&self) -> (TestClient, Vec<Value>) {
        let mut client = TestClient::connect(&self.service).await;
        let pending = subscribe(&mut client, "requests-1").await;
        (client, pending)
    }
}

async fn handshake(client: &mut TestClient) -> Value {
    client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await
}

async fn subscribe(client: &mut TestClient, stream_id: &str) -> Vec<Value> {
    handshake(client).await;
    let reply = client
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": stream_id}))
        .await;
    assert_eq!(reply["type"], "agent_requests.subscribe.result", "{reply}");
    reply["pending"].as_array().unwrap().clone()
}

/// 一個還沒收到回應的 hook 連線;drop 就是 hook 行程被結束(SIGTERM)。
struct HookCall {
    stream: TcpStream,
}

impl HookCall {
    async fn start(service: &TestHostService, token: Option<&str>, path: &str, body: &Value) -> HookCall {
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

    /// 等到有回應(狀態碼與本文)。
    async fn response(mut self) -> (u16, String) {
        self.response_within(HANG_LIMIT).await.expect("等 hook 的回應逾時")
    }

    /// 逾時沒有回應時回 None(連線仍開著，請求繼續等)。
    async fn response_within(&mut self, limit: Duration) -> Option<(u16, String)> {
        let mut bytes = Vec::new();
        tokio::time::timeout(limit, self.stream.read_to_end(&mut bytes)).await.ok()?.unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").expect("HTTP 回應有標頭");
        Some((head.split_whitespace().nth(1).unwrap().parse().unwrap(), body.to_owned()))
    }
}

fn hook_decision(body: &str) -> Value {
    let output: Value = serde_json::from_str(body).unwrap_or_else(|error| panic!("hook 輸出不是 JSON:{error}:{body}"));
    assert_eq!(output["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
    output["hookSpecificOutput"]["decision"].clone()
}

fn allow_suggestion() -> Value {
    json!({"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "rm:*"}], "behavior": "allow", "destination": "localSettings"})
}

fn mode_suggestion() -> Value {
    json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"})
}

async fn next_message_of_type(client: &mut TestClient, wanted: &str) -> Value {
    loop {
        let message = client.receive().await;
        if message["type"] == wanted {
            return message;
        }
    }
}

async fn answer(client: &mut TestClient, agent_request_id: &str, decision: &str, option_index: Option<u64>) -> Value {
    answer_with_message(client, agent_request_id, decision, option_index, None).await
}

async fn answer_with_message(client: &mut TestClient, agent_request_id: &str, decision: &str, option_index: Option<u64>, message: Option<&str>) -> Value {
    let mut message_json = json!({"type": "permission.answer", "request_id": "a1", "agent_request_id": agent_request_id, "decision": decision});
    if let Some(message) = message {
        message_json["message"] = json!(message);
    }
    let mut message = message_json;
    if let Some(option_index) = option_index {
        message["option_index"] = json!(option_index);
    }
    loop {
        let reply = client.request(message.clone()).await;
        if reply["request_id"] == "a1" {
            return reply;
        }
    }
}

// MARK: - 能力宣告

#[tokio::test(flavor = "multi_thread")]
async fn welcome_declares_the_agent_requests_feature() {
    let fixture = Fixture::start().await;
    let mut client = TestClient::connect(&fixture.service).await;

    let welcome = handshake(&mut client).await;

    assert_eq!(welcome["type"], "welcome");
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

// MARK: - 請求送到裝置、回答送回 hook

#[tokio::test(flavor = "multi_thread")]
async fn a_permission_request_reaches_a_subscribed_device_and_allow_once_goes_back_to_the_hook() {
    let fixture = Fixture::start().await;
    let (mut device, pending) = fixture.subscribed_device().await;
    assert!(pending.is_empty());

    let hook = fixture
        .permission_request(json!({"command": COMMAND_SECRET}), json!([allow_suggestion(), mode_suggestion()]))
        .await;

    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    assert_eq!(opened["stream_id"], "requests-1");
    let request = &opened["agent_request"];
    assert_eq!(request["kind"], "permission");
    assert_eq!(request["pane_id"], "w1:p6");
    assert_eq!(request["session_id"], SESSION);
    assert_eq!(request["agent_request_id"].as_str().unwrap().len(), 32);
    assert_eq!(request["permission"]["tool_name"], "Bash");
    let tool_input: Value = serde_json::from_str(request["permission"]["tool_input_json"].as_str().unwrap()).unwrap();
    assert_eq!(tool_input["command"], COMMAND_SECRET);
    let options = request["permission"]["options"].as_array().unwrap();
    assert_eq!(options.len(), 2);
    assert_eq!(options[1]["index"], 1);
    assert_eq!(
        serde_json::from_str::<Value>(options[1]["suggestion_json"].as_str().unwrap()).unwrap(),
        mode_suggestion()
    );

    let reply = answer(&mut device, request["agent_request_id"].as_str().unwrap(), "allow_once", None).await;
    assert_eq!(reply["type"], "permission.answer.result", "{reply}");
    assert_eq!(reply["agent_request_id"], request["agent_request_id"]);

    let (status, body) = hook.response().await;
    assert_eq!(status, 200);
    assert_eq!(hook_decision(&body), json!({"behavior": "allow"}));
    let closed = next_message_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], request["agent_request_id"]);
    assert_eq!(closed["outcome"], "answered");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_permission_request_carries_the_preview_the_host_formatted() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;

    let _hook = fixture.permission_request(json!({"command": COMMAND_SECRET}), json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;

    assert_eq!(
        opened["agent_request"]["permission"]["preview"],
        json!({"state": "found", "kind": "command", "text": COMMAND_SECRET}),
        "{opened}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn deny_goes_back_to_the_hook_as_a_deny_decision() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "ls"}), json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;

    answer(&mut device, opened["agent_request"]["agent_request_id"].as_str().unwrap(), "deny", None).await;

    let (status, body) = hook.response().await;
    assert_eq!(status, 200);
    let decision = hook_decision(&body);
    assert_eq!(decision["behavior"], "deny");
    assert!(decision["message"].as_str().is_some_and(|message| !message.is_empty()));
    assert!(decision.get("interrupt").is_none(), "只拒絕這一次，不中斷整輪");
}

#[tokio::test(flavor = "multi_thread")]
async fn deny_with_a_message_uses_it_as_the_deny_message() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "ls"}), json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;

    let reply = answer_with_message(
        &mut device,
        opened["agent_request"]["agent_request_id"].as_str().unwrap(),
        "deny",
        None,
        Some("請改用 git mv,不要直接刪檔"),
    )
    .await;

    assert_eq!(reply["type"], "permission.answer.result", "{reply}");
    let decision = hook_decision(&hook.response().await.1);
    assert_eq!(decision["behavior"], "deny");
    assert_eq!(decision["message"], "請改用 git mv,不要直接刪檔");
}

/// 拒絕理由有長度上限 2000 字元(#211):超過回 invalid_message,請求還在等,可以改用短一點的理由再答。
#[tokio::test(flavor = "multi_thread")]
async fn a_deny_message_over_the_limit_is_rejected_and_the_request_keeps_waiting() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "ls"}), json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();

    let too_long = "字".repeat(2001);
    let rejected = answer_with_message(&mut device, &id, "deny", None, Some(&too_long)).await;

    assert_eq!(rejected["code"], "invalid_message", "{rejected}");
    let at_limit = "字".repeat(2000);
    let accepted = answer_with_message(&mut device, &id, "deny", None, Some(&at_limit)).await;
    assert_eq!(
        accepted["type"], "permission.answer.result",
        "剛好 2000 字元可以,被拒的那次沒有把請求結束:{accepted}"
    );
    assert_eq!(hook_decision(&hook.response().await.1)["message"], at_limit);
}

/// 上限算的是去掉前後空白之後的字元數(不是 bytes),而且只有拒絕才看理由,其他回答忽略。
#[tokio::test(flavor = "multi_thread")]
async fn the_limit_counts_trimmed_characters_and_only_applies_to_deny() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "ls"}), json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();

    let padded = format!("  {}  ", "a".repeat(2000));
    let ignored_on_allow = answer_with_message(&mut device, &id, "allow_once", None, Some(&"字".repeat(5000))).await;

    assert_eq!(ignored_on_allow["type"], "permission.answer.result", "{ignored_on_allow}");
    assert_eq!(hook_decision(&hook.response().await.1)["behavior"], "allow");

    let second = fixture.permission_request(json!({"command": "pwd"}), json!([])).await;
    let reopened = next_message_of_type(&mut device, "agent_request.opened").await;
    let second_id = reopened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();
    let accepted = answer_with_message(&mut device, &second_id, "deny", None, Some(&padded)).await;
    assert_eq!(accepted["type"], "permission.answer.result", "前後空白不算:{accepted}");
    assert_eq!(hook_decision(&second.response().await.1)["message"], "a".repeat(2000));
}

#[tokio::test(flavor = "multi_thread")]
async fn deny_with_a_blank_message_keeps_the_default_text() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "ls"}), json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;

    answer_with_message(
        &mut device,
        opened["agent_request"]["agent_request_id"].as_str().unwrap(),
        "deny",
        None,
        Some("  \n "),
    )
    .await;

    assert_eq!(hook_decision(&hook.response().await.1)["message"], "Denied from Purrdr on the phone");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_on_allow_once_is_ignored() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "ls"}), json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;

    let reply = answer_with_message(
        &mut device,
        opened["agent_request"]["agent_request_id"].as_str().unwrap(),
        "allow_once",
        None,
        Some("不該出現"),
    )
    .await;

    assert_eq!(reply["type"], "permission.answer.result", "{reply}");
    assert_eq!(hook_decision(&hook.response().await.1), json!({"behavior": "allow"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_option_goes_back_as_the_chosen_updated_permission() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture
        .permission_request(json!({"command": "rm x"}), json!([allow_suggestion(), mode_suggestion()]))
        .await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;

    let reply = answer(
        &mut device,
        opened["agent_request"]["agent_request_id"].as_str().unwrap(),
        "claude_option",
        Some(1),
    )
    .await;

    assert_eq!(reply["type"], "permission.answer.result", "{reply}");
    let (_, body) = hook.response().await;
    assert_eq!(hook_decision(&body), json!({"behavior": "allow", "updatedPermissions": [mode_suggestion()]}));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_option_that_does_not_exist_is_rejected_and_the_request_keeps_waiting() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "x"}), json!([allow_suggestion()])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();

    let out_of_range = answer(&mut device, &id, "claude_option", Some(5)).await;
    let missing_index = answer(&mut device, &id, "claude_option", None).await;

    assert_eq!(out_of_range["code"], "invalid_message");
    assert_eq!(missing_index["code"], "invalid_message");
    assert_eq!(answer(&mut device, &id, "deny", None).await["type"], "permission.answer.result");
    assert_eq!(hook_decision(&hook.response().await.1)["behavior"], "deny");
}

// MARK: - 綁請求識別碼、先答先贏、唯讀

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_or_old_request_id_is_rejected_without_touching_the_waiting_request() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let first = fixture.permission_request(json!({"command": "first"}), json!([])).await;
    let first_opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let first_id = first_opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();
    answer(&mut device, &first_id, "allow_once", None).await;
    first.response().await;
    let second = fixture.permission_request(json!({"command": "second"}), json!([])).await;
    let second_opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let second_id = second_opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();
    assert_ne!(first_id, second_id, "每次等待各有新的識別碼");

    let old = answer(&mut device, &first_id, "deny", None).await;
    let invented = answer(&mut device, &"0".repeat(32), "allow_once", None).await;

    assert_eq!(old["code"], "agent_request_unknown");
    assert_eq!(invented["code"], "agent_request_unknown");
    assert_eq!(answer(&mut device, &second_id, "allow_once", None).await["type"], "permission.answer.result");
    assert_eq!(hook_decision(&second.response().await.1), json!({"behavior": "allow"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_device_to_answer_wins_and_the_other_sees_it_closed() {
    let fixture = Fixture::start().await;
    let (mut first_device, _) = fixture.subscribed_device().await;
    let (mut second_device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "x"}), json!([])).await;
    let opened = next_message_of_type(&mut first_device, "agent_request.opened").await;
    next_message_of_type(&mut second_device, "agent_request.opened").await;
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();

    assert_eq!(answer(&mut first_device, &id, "allow_once", None).await["type"], "permission.answer.result");
    let closed = next_message_of_type(&mut second_device, "agent_request.closed").await;
    let late = answer(&mut second_device, &id, "deny", None).await;

    assert_eq!(closed["outcome"], "answered");
    assert_eq!(late["code"], "agent_request_unknown");
    assert_eq!(hook_decision(&hook.response().await.1), json!({"behavior": "allow"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_device_can_watch_but_cannot_answer() {
    let fixture = Fixture::start().await;
    let read_only = fixture.service.pair_device("唯讀裝置", true);
    let mut watcher = TestClient::connect_with_token(&fixture.service, Some(&read_only.device_token)).await;
    subscribe(&mut watcher, "requests-1").await;
    let hook = fixture.permission_request(json!({"command": "x"}), json!([])).await;
    let opened = next_message_of_type(&mut watcher, "agent_request.opened").await;
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();

    let rejected = answer(&mut watcher, &id, "allow_once", None).await;

    assert_eq!(rejected["code"], "read_only_device");
    // 請求仍在等:有寫入權限的裝置還答得進去,hook 收到的就是它的答案(不靠 sleep 猜,#354)。
    let (mut writer, _) = fixture.subscribed_device().await;
    assert_eq!(answer(&mut writer, &id, "allow_once", None).await["type"], "permission.answer.result");
    assert_eq!(hook_decision(&hook.response().await.1)["behavior"], "allow");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_subscribes_later_sees_requests_that_are_still_waiting() {
    let fixture = Fixture::start().await;
    // 先讓另一台裝置看著:它收到兩個 `agent_request.opened` 就代表主機服務登記好兩個請求了
    // (以事件為條件,不輪詢、不重複建立裝置,也不靠 sleep 猜,#354);晚訂閱的那一台一次訂閱就看得到兩個。
    let (mut watcher, _) = fixture.subscribed_device().await;
    let first = fixture.permission_request(json!({"command": "one"}), json!([])).await;
    let second = fixture.permission_request(json!({"command": "two"}), json!([])).await;
    next_message_of_type(&mut watcher, "agent_request.opened").await;
    next_message_of_type(&mut watcher, "agent_request.opened").await;
    let (_device, pending) = fixture.subscribed_device().await;

    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|request| request["kind"] == "permission"));
    drop((first, second));
}

#[tokio::test(flavor = "multi_thread")]
async fn several_requests_are_answered_independently() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let first = fixture
        .permission_request_in("w1:p6", SESSION, "Bash", json!({"command": "one"}), json!([]))
        .await;
    let second = fixture
        .permission_request_in("w2:p1", "00000000-0000-0000-0000-000000000002", "Write", json!({"file_path": "/x"}), json!([]))
        .await;
    let mut ids = std::collections::HashMap::new();
    for _ in 0..2 {
        let opened = next_message_of_type(&mut device, "agent_request.opened").await;
        ids.insert(
            opened["agent_request"]["permission"]["tool_name"].as_str().unwrap().to_owned(),
            opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned(),
        );
    }

    answer(&mut device, &ids["Write"], "deny", None).await;
    answer(&mut device, &ids["Bash"], "allow_once", None).await;

    assert_eq!(hook_decision(&first.response().await.1)["behavior"], "allow");
    assert_eq!(hook_decision(&second.response().await.1)["behavior"], "deny");
}

#[tokio::test(flavor = "multi_thread")]
async fn after_unsubscribing_the_device_gets_no_more_requests() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let reply = device
        .request(json!({"type": "agent_requests.unsubscribe", "request_id": "u1", "stream_id": "requests-1"}))
        .await;
    assert_eq!(reply["type"], "agent_requests.unsubscribe.result");

    let hook = fixture.permission_request(json!({"command": "x"}), json!([])).await;

    let (frames, _) = device.read_for(quiet_window(Duration::from_millis(400))).await;
    assert!(
        frames.iter().all(|frame| !frame.to_string().contains("agent_request.opened")),
        "取消訂閱後不再收到請求"
    );
    drop(hook);
}

// MARK: - TUI 先答、hook 離開、逾時:都不放行

#[tokio::test(flavor = "multi_thread")]
async fn answering_in_the_tui_first_closes_the_request_and_releases_the_hook_quietly() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let tool_input = json!({"command": "ls"});
    assert_eq!(fixture.event("PreToolUse", Some("toolu_01"), Some(&tool_input)).await, 204);
    let hook = fixture.permission_request(tool_input, json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();

    assert_eq!(fixture.event("PostToolUse", Some("toolu_01"), None).await, 204);

    let closed = next_message_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "answered_on_terminal");
    let (status, body) = hook.response().await;
    assert_eq!((status, body.trim()), (204, ""), "hook 放手:不輸出、不放行");
    assert_eq!(answer(&mut device, &id, "allow_once", None).await["code"], "agent_request_unknown");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tool_use_can_arrive_after_the_permission_request() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let tool_input = json!({"command": "ls -la"});
    let hook = fixture.permission_request(tool_input.clone(), json!([])).await;
    next_message_of_type(&mut device, "agent_request.opened").await;

    fixture.event("PreToolUse", Some("toolu_07"), Some(&tool_input)).await;
    fixture.event("PostToolUse", Some("toolu_07"), None).await;

    let closed = next_message_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "answered_on_terminal");
    assert_eq!(hook.response().await.0, 204);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_that_finishes_elsewhere_does_not_close_an_unrelated_request() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let waiting_input = json!({"command": "waiting"});
    fixture.event("PreToolUse", Some("toolu_wait"), Some(&waiting_input)).await;
    let hook = fixture.permission_request(waiting_input, json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;

    fixture.event("PreToolUse", Some("toolu_other"), Some(&json!({"command": "other"}))).await;
    fixture.event("PostToolUse", Some("toolu_other"), None).await;
    fixture
        .event_in("PostToolUse", "00000000-0000-0000-0000-000000000002", Some("toolu_wait"), None)
        .await;

    // 別的工具完成不影響這個請求:它還答得進去,hook 收到的是這個答案(不靠 sleep 猜,#354)。
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap();
    assert_eq!(answer(&mut device, id, "allow_once", None).await["type"], "permission.answer.result");
    assert_eq!(hook_decision(&hook.response().await.1)["behavior"], "allow");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_the_turn_means_the_agent_no_longer_waits() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "x"}), json!([])).await;
    next_message_of_type(&mut device, "agent_request.opened").await;

    fixture.event("Stop", None, None).await;

    let closed = next_message_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "gone");
    assert_eq!(hook.response().await.0, 204);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hook_that_is_killed_closes_its_request_as_gone() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "x"}), json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();

    drop(hook);

    let closed = next_message_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "gone");
    assert_eq!(answer(&mut device, &id, "allow_once", None).await["code"], "agent_request_unknown");
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_too_long_never_approves_and_hands_back_to_the_screen() {
    let fixture = Fixture::start_with_wait(Duration::from_millis(400)).await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "x"}), json!([])).await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();

    let closed = next_message_of_type(&mut device, "agent_request.closed").await;

    assert_eq!(closed["outcome"], "timed_out");
    let (status, body) = hook.response().await;
    assert_eq!((status, body.trim()), (204, ""), "逾時不放行:hook 什麼都不輸出，TUI 照常問");
    assert_eq!(answer(&mut device, &id, "allow_once", None).await["code"], "agent_request_unknown");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_stays_open_after_the_device_disconnects_and_a_new_connection_can_answer() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture.permission_request(json!({"command": "x"}), json!([])).await;
    // 請求登記好了(裝置收到 opened)才斷線,否則斷線可能發生在登記之前,「斷線後仍在」就沒測到。
    next_message_of_type(&mut device, "agent_request.opened").await;
    // 等主機服務真的處理完這條連線的結束(不靠 sleep 猜,#354),請求還在才算「連線斷了之後仍在」:先取基準再斷線。
    let signal = fixture.service.work_signal();
    let closed_before = signal.finished(MarkKind::ConnectionClosed);
    drop(device);
    signal.reached(MarkKind::ConnectionClosed, closed_before + 1).await;

    let (mut reconnected, pending) = fixture.subscribed_device().await;

    assert_eq!(pending.len(), 1);
    let id = pending[0]["agent_request_id"].as_str().unwrap().to_owned();
    assert_eq!(answer(&mut reconnected, &id, "allow_once", None).await["type"], "permission.answer.result");
    assert_eq!(hook_decision(&hook.response().await.1)["behavior"], "allow");
}

// MARK: - hook 入口的驗證與隱私

#[tokio::test(flavor = "multi_thread")]
async fn the_permission_endpoint_rejects_a_wrong_token_and_a_foreign_transcript() {
    let fixture = Fixture::start().await;
    let body = json!({
        "event": "PermissionRequest", "session_id": SESSION, "pane_id": "w1:p6", "tool_name": "Bash",
        "transcript_path": fixture.transcript_path().to_string_lossy(), "tool_input": {"command": "x"},
    });
    let foreign = json!({
        "event": "PermissionRequest", "session_id": SESSION, "pane_id": "w1:p6", "tool_name": "Bash",
        "transcript_path": "/etc/passwd", "tool_input": {"command": "x"},
    });

    let wrong_token = HookCall::start(&fixture.service, Some("wrong"), PERMISSION_PATH, &body).await.response().await;
    let no_token = HookCall::start(&fixture.service, None, PERMISSION_PATH, &body).await.response().await;
    let foreign_transcript = HookCall::start(&fixture.service, Some(&fixture.hook_token()), PERMISSION_PATH, &foreign)
        .await
        .response()
        .await;

    assert_eq!(wrong_token.0, 401);
    assert_eq!(no_token.0, 401);
    assert_eq!(foreign_transcript.0, 400);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_command_and_the_answer_never_land_in_any_file_of_the_state_directory() {
    let fixture = Fixture::start().await;
    let (mut device, _) = fixture.subscribed_device().await;
    let hook = fixture
        .permission_request(json!({"command": COMMAND_SECRET}), json!([allow_suggestion()]))
        .await;
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    answer(
        &mut device,
        opened["agent_request"]["agent_request_id"].as_str().unwrap(),
        "claude_option",
        Some(0),
    )
    .await;
    hook.response().await;

    let stored = fixture.service.stored_files();

    assert!(!stored.contains(COMMAND_SECRET), "指令不進紀錄檔");
    assert!(!stored.contains("secret-build-dir"));
}
