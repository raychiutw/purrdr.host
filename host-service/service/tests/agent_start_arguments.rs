//! agent.start 的 args(raychiutw/purrdr.host#148、ADR-0023):只收協定 schema 依 Agent 列出的旗標，值單獨檢查。

use crate::support;

use std::time::SystemTime;

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service, start_service_with_transcripts};
use tempfile::TempDir;

fn hello(request_id: &str) -> Value {
    json!({"type": "hello", "request_id": request_id, "protocol_version": 1, "app_version": "0.56.0"})
}

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("agent.start", json!({"id": "", "result": {"type": "agent_started"}})),
    ])
    .await
}

async fn connected(herdr: &FakeHerdr) -> (TestHostService, TestClient) {
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello("r1")).await;
    (service, client)
}

fn start(kind: &str, args: Value) -> Value {
    json!({"type": "agent.start", "request_id": "r2", "pane_id": "w3:p1", "name": "garden", "kind": kind, "args": args})
}

fn forwarded_args(herdr: &FakeHerdr) -> Value {
    herdr
        .requests()
        .into_iter()
        .find(|request| request["method"] == "agent.start")
        .expect("有送出 agent.start")["params"]["args"]
        .clone()
}

#[tokio::test]
async fn claude_flags_from_the_allowlist_are_forwarded_in_order() {
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr).await;

    let reply = client
        .request(start(
            "claude",
            json!([
                "--model",
                "claude-opus-4-5",
                "--effort",
                "high",
                "--permission-mode",
                "acceptEdits",
                "--continue"
            ]),
        ))
        .await;

    assert_eq!(reply["type"], "agent.start.result", "{reply}");
    assert_eq!(
        forwarded_args(&herdr),
        json!([
            "--model",
            "claude-opus-4-5",
            "--effort",
            "high",
            "--permission-mode",
            "acceptEdits",
            "--continue"
        ])
    );
}

async fn rejected(request: Value, code: &str) {
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr).await;

    let reply = client.request(request.clone()).await;

    assert_eq!(reply["code"], code, "{request} → {reply}");
    assert_eq!(reply["request_id"], "r2");
    assert_eq!(herdr.methods(), ["ping"], "{request}");
}

#[tokio::test]
async fn flags_outside_the_allowlist_of_that_agent_reject_the_whole_request() {
    for (kind, args) in [
        ("claude", json!(["--model", "opus", "--verbose"])),
        ("claude", json!(["--model=opus"])),
        ("claude", json!(["--mode", "plan"])),
        ("claude", json!(["-c"])),
        ("codex", json!(["--model", "gpt-5"])),
        ("codex", json!(["--no-daemon"])),
        ("agy", json!(["--resume", "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f"])),
        ("agy", json!(["--permission-mode", "plan"])),
        ("opencode", json!(["--model", "opus"])),
        ("claude", json!(["opus"])),
    ] {
        rejected(start(kind, args), "agent_argument_not_allowed").await;
    }
}

#[tokio::test]
async fn flags_that_are_never_accepted_are_rejected_for_every_agent() {
    for (kind, flag) in [
        ("claude", "--dangerously-skip-permissions"),
        ("claude", "--allow-dangerously-skip-permissions"),
        ("claude", "--settings"),
        ("claude", "--mcp-config"),
        ("claude", "--plugin-dir"),
        ("claude", "--add-dir"),
        ("claude", "--system-prompt"),
        ("claude", "--append-system-prompt"),
        ("claude", "--remote-control"),
        ("agy", "--yolo"),
        ("agy", "--add-dir"),
        ("codex", "-c"),
        ("codex", "--config"),
        ("codex", "--dangerously-bypass-approvals-and-sandbox"),
    ] {
        rejected(start(kind, json!([flag, "value"])), "agent_argument_not_allowed").await;
        rejected(start(kind, json!([flag])), "agent_argument_not_allowed").await;
    }
}

#[tokio::test]
async fn values_that_a_shell_would_interpret_or_need_quoting_are_rejected() {
    for value in [
        "opus;rm -rf ~",
        "opus`id`",
        "$(id)",
        "${HOME}",
        "opus\nid",
        "opus\r",
        "it's",
        "\"opus\"",
        "opus*",
        "opus?",
        "opus[1m]",
        "opus|id",
        "opus&id",
        "opus>out",
        "opus<in",
        "%PATH%",
        "opus^id",
        "opus!",
        "opus id",
        "~/model",
        "opus(1)",
        "opus{a,b}",
        "opus#x",
        "--settings",
        "-x",
        "",
        "a\\b",
        "a/b",
        &"x".repeat(65),
    ] {
        rejected(start("claude", json!(["--model", value])), "agent_argument_not_allowed").await;
        rejected(start("agy", json!(["--effort", value])), "agent_argument_not_allowed").await;
    }
}

#[tokio::test]
async fn enumerated_values_and_session_ids_are_checked_on_their_own() {
    for (kind, args) in [
        ("claude", json!(["--permission-mode", "yolo"])),
        ("claude", json!(["--effort", "extreme"])),
        ("claude", json!(["--resume", "../../etc/passwd"])),
        ("claude", json!(["--resume", "-abc"])),
        ("claude", json!(["--resume"])),
        ("claude", json!(["--model"])),
        ("agy", json!(["--mode", "bypass"])),
        ("agy", json!(["--conversation", "a;b"])),
        ("agy", json!(["--conversation", "conversation.1"])),
        ("claude", json!(["--resume", "session_1"])),
        ("codex", json!(["resume", "$(id)"])),
    ] {
        rejected(start(kind, args), "agent_argument_not_allowed").await;
    }
}

#[tokio::test]
async fn repeated_flags_and_conflicting_resumes_are_rejected() {
    let mut with_permission_mode = start("claude", json!(["--permission-mode", "plan"]));
    with_permission_mode["permission_mode"] = json!("plan");
    let mut with_resume_session = start("claude", json!(["--continue"]));
    with_resume_session["resume_session"] = json!("0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f");
    for request in [
        start("claude", json!(["--model", "opus", "--model", "sonnet"])),
        start("claude", json!(["--continue", "--resume", "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f"])),
        start("agy", json!(["-c", "--conversation", "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f"])),
        start("claude", json!(["--resume", "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f", "--continue"])),
        start("agy", json!(["--conversation", "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f", "-c"])),
        with_permission_mode,
        with_resume_session,
    ] {
        rejected(request, "agent_argument_not_allowed").await;
    }
}

#[tokio::test]
async fn args_must_be_strings() {
    rejected(start("claude", json!(["--model", 5])), "invalid_message").await;
}

const CONVERSATION: &str = "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f";

/// 暫存家目錄裡有一段 Antigravity CLI 的對話紀錄。
fn antigravity_home() -> TempDir {
    let home = TempDir::new().unwrap();
    let transcript = home
        .path()
        .join(".gemini")
        .join("antigravity-cli")
        .join("brain")
        .join(CONVERSATION)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, "{}\n").unwrap();
    home
}

async fn connected_with_home(herdr: &FakeHerdr, home: &TempDir) -> (TestHostService, TestClient) {
    let transcripts = TranscriptEnvironment {
        home: Some(home.path().to_owned()),
        ..TranscriptEnvironment::default()
    };
    let service = start_service_with_transcripts(herdr.socket.clone(), transcripts).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello("r1")).await;
    (service, client)
}

#[tokio::test]
async fn antigravity_resumes_an_existing_conversation() {
    let home = antigravity_home();
    let herdr = herdr().await;
    let (_service, mut client) = connected_with_home(&herdr, &home).await;

    let reply = client
        .request(start(
            "agy",
            json!(["--conversation", CONVERSATION, "--mode", "accept-edits", "--model", "gemini-3-pro"]),
        ))
        .await;

    assert_eq!(reply["type"], "agent.start.result", "{reply}");
    assert_eq!(
        forwarded_args(&herdr),
        json!(["--conversation", CONVERSATION, "--mode", "accept-edits", "--model", "gemini-3-pro"])
    );
}

#[tokio::test]
async fn resuming_a_conversation_that_is_not_on_this_host_is_not_started() {
    for (kind, args) in [
        ("agy", json!(["--conversation", "00000000-0000-0000-0000-00000000dead"])),
        ("claude", json!(["--resume", CONVERSATION])),
        ("codex", json!(["resume", CONVERSATION])),
    ] {
        let home = antigravity_home();
        let herdr = herdr().await;
        let (_service, mut client) = connected_with_home(&herdr, &home).await;

        let reply = client.request(start(kind, args)).await;

        assert_eq!(reply["code"], "transcript_absent", "{kind} {reply}");
        assert_eq!(herdr.methods(), ["ping"]);
    }
}

#[tokio::test]
async fn bypass_permissions_is_allowed_unless_the_host_turned_it_off() {
    let herdr = herdr().await;
    let (service, mut client) = connected(&herdr).await;
    let mut legacy = start("claude", json!([]));
    legacy["permission_mode"] = json!("bypassPermissions");

    let allowed = client.request(start("claude", json!(["--permission-mode", "bypassPermissions"]))).await;
    assert_eq!(allowed["type"], "agent.start.result", "{allowed}");

    management_command("bypass-permissions deny", &service);
    for request in [start("claude", json!(["--permission-mode", "bypassPermissions"])), legacy.clone()] {
        let reply = client.request(request).await;
        assert_eq!(reply["code"], "bypass_permissions_disabled", "{reply}");
    }
    let other_mode = client.request(start("claude", json!(["--permission-mode", "plan"]))).await;
    assert_eq!(other_mode["type"], "agent.start.result", "{other_mode}");

    management_command("bypass-permissions allow", &service);
    let allowed_again = client.request(legacy).await;
    assert_eq!(allowed_again["type"], "agent.start.result", "{allowed_again}");
}

#[tokio::test]
async fn an_unreadable_host_policy_turns_bypass_permissions_off() {
    let herdr = herdr().await;
    let (service, mut client) = connected(&herdr).await;
    std::fs::write(service.state_path.join("host-policy.json"), "not json").unwrap();

    let reply = client.request(start("claude", json!(["--permission-mode", "bypassPermissions"]))).await;

    assert_eq!(reply["code"], "bypass_permissions_disabled", "{reply}");
}

#[tokio::test]
async fn a_host_policy_that_cannot_be_read_turns_bypass_permissions_off() {
    let herdr = herdr().await;
    let (service, mut client) = connected(&herdr).await;
    std::fs::create_dir(service.state_path.join("host-policy.json")).unwrap();

    let reply = client.request(start("claude", json!(["--permission-mode", "bypassPermissions"]))).await;

    assert_eq!(reply["code"], "bypass_permissions_disabled", "{reply}");
}

#[tokio::test]
async fn the_bypass_permissions_switch_cannot_be_changed_from_the_app() {
    let herdr = herdr().await;
    let (_service, mut client) = connected(&herdr).await;

    let reply = client
        .request(json!({"type": "host_service.set_bypass_permissions", "request_id": "r2", "allowed": false}))
        .await;

    assert_eq!(reply["code"], "invalid_message", "{reply}");
}

#[tokio::test]
async fn a_read_only_device_cannot_start_an_agent_with_arguments() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let read_only = service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(&service, Some(&read_only.device_token)).await;
    client.request(hello("r1")).await;

    let reply = client.request(start("claude", json!(["--model", "opus"]))).await;

    assert_eq!(reply["code"], "read_only_device");
    assert_eq!(herdr.methods(), ["ping"]);
}

#[tokio::test]
async fn the_audit_log_records_flag_names_but_not_their_values() {
    let herdr = herdr().await;
    let (service, mut client) = connected(&herdr).await;

    client
        .request(start(
            "claude",
            json!(["--model", "secret-model-name", "--continue", "--settings", "/secret/path.json"]),
        ))
        .await;
    client
        .request(start("claude", json!(["--model", "secret-model-name", "--effort", "high"])))
        .await;

    let audit = service.audit_log();
    assert!(audit.contains(r#""arguments":["--model","--continue","--settings","?"]"#), "{audit}");
    assert!(audit.contains(r#""arguments":["--model","--effort"]"#), "{audit}");
    assert!(!audit.contains("secret"), "{audit}");
    assert!(!audit.contains("high"), "{audit}");
}

fn schema() -> Value {
    serde_json::from_str(include_str!("../../../protocol/host-service.schema.json")).unwrap()
}

#[test]
fn the_schema_allowlist_is_the_one_decided_in_adr_0023() {
    let allowed = &schema()["x-agent-start-arguments"];
    let flags = |kind: &str| -> Vec<String> {
        let mut names: Vec<String> = allowed[kind].as_object().unwrap().keys().cloned().collect();
        names.sort();
        names
    };

    assert_eq!(flags("claude"), ["--continue", "--effort", "--model", "--permission-mode", "--resume"]);
    assert_eq!(flags("codex"), ["resume"]);
    assert_eq!(flags("agy"), ["--conversation", "--effort", "--mode", "--model", "-c"]);
    assert_eq!(allowed["agy"]["--mode"], json!(["accept-edits", "auto", "plan"]));
    assert_eq!(allowed.as_object().unwrap().len(), 3);
}

#[test]
fn bypass_permissions_only_takes_allow_or_deny() {
    let state = TempDir::new().unwrap();
    for text in ["bypass-permissions", "bypass-permissions yes", "bypass-permissions allow deny"] {
        let mut arguments: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
        arguments.extend(["--state-dir".to_owned(), state.path().to_string_lossy().into_owned()]);

        let outcome = management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now());

        assert!(outcome.is_err(), "{text}");
    }
}

pub(crate) fn management_command(text: &str, service: &TestHostService) {
    let mut arguments: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    arguments.extend(["--state-dir".to_owned(), service.state_path.to_string_lossy().into_owned()]);
    management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now()).expect("管理指令成功");
}
