//! 0.55.x app 的協定(主機服務 0.17.0,purrdr.host a6ccc31)凍結在 protocol/compat/0.55/。
//! 協定只增不改：新主機服務要讀得懂舊 app 送的訊息，送出的訊息舊 app 也要讀得懂。
//! 0.56 以後的凍結見 protocol_compatibility_0_56.rs;共用的檢查在 support/frozen_protocol.rs。

use crate::support;
use crate::support::HANG_LIMIT;

use std::path::PathBuf;
use std::time::Duration;

use purrdr_host_service::antigravity_models::AntigravityModels;
use purrdr_host_service::claude_cli::ClaudeCli;
use purrdr_host_service::legacy_app::legacy_error_code;
use purrdr_host_service::protocol::ErrorCode;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::frozen_protocol::{Frozen, breaking_changes, current_schema};
use support::{
    FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service, start_service, start_service_with_claude_cli,
    start_service_with_launch_sources,
};

const FROZEN: Frozen = Frozen("0.55");

fn assert_frozen_app_can_decode(message: &Value, context: &str) {
    FROZEN.assert_app_can_decode(message, context);
}

#[test]
fn frozen_client_examples_decode_with_current_types_without_losing_fields() {
    FROZEN.assert_client_examples_decode_without_losing_fields();
}

#[test]
fn frozen_server_examples_still_encode_every_field_the_old_app_reads() {
    FROZEN.assert_server_examples_still_encode_every_field_the_app_reads();
}

#[test]
fn frozen_http_examples_round_trip_without_losing_fields() {
    FROZEN.assert_http_examples_round_trip_without_losing_fields();
}

#[test]
fn current_schema_has_no_breaking_change_from_frozen_schema() {
    let changes = FROZEN.breaking_changes_in_current_schema();

    assert!(changes.is_empty(), "協定只增不改，以下改動會讓 0.55.x app 壞掉:\n{}", changes.join("\n"));
}

/// 0.55.x 的每個 client 範例實際送進服務：回覆與期間收到的推送都要讓 0.55.x app 解得開。
#[tokio::test]
async fn every_frozen_client_example_gets_replies_the_frozen_app_decodes() {
    FROZEN.assert_every_client_example_gets_replies_the_app_decodes("0.55.2").await;
}

#[test]
fn deleting_a_field_or_changing_its_type_is_a_breaking_change() {
    let frozen = FROZEN.schema();
    let mut deleted_field = frozen.clone();
    deleted_field["$defs"]["Welcome"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("host_service_version");
    let mut changed_type = frozen.clone();
    changed_type["$defs"]["Hello"]["properties"]["protocol_version"]["type"] = Value::from("string");

    assert_eq!(breaking_changes(&frozen, &deleted_field), ["Welcome.host_service_version:欄位被刪除"]);
    assert_eq!(
        breaking_changes(&frozen, &changed_type),
        [r#"Hello.protocol_version:型別從 {"type":"integer"} 改成 {"type":"string"}"#]
    );
}

#[tokio::test]
async fn service_answers_frozen_app_messages_in_a_shape_the_frozen_app_decodes() {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
    ])
    .await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;

    let welcome = client.request(FROZEN.example("client.hello.json")).await;
    let agents = client.request(FROZEN.example("client.agents-list.json")).await;
    let unsupported = client.request(serde_json::json!({"type": "agents.list"})).await;

    assert_eq!(welcome["type"], "welcome");
    assert_frozen_app_can_decode(&welcome, "welcome");
    assert_eq!(agents["type"], "agents.list.result");
    assert_frozen_app_can_decode(&agents, "agents.list.result");
    assert_eq!(unsupported["type"], "error");
    assert_frozen_app_can_decode(&unsupported, "error");
}

#[test]
fn every_current_error_code_has_a_counterpart_the_frozen_app_decodes() {
    let frozen_codes = FROZEN.schema()["$defs"]["ErrorCode"]["enum"].clone();
    for current_code in current_schema()["$defs"]["ErrorCode"]["enum"].as_array().unwrap() {
        let code: ErrorCode = serde_json::from_value(current_code.clone()).unwrap();
        let sent_to_frozen_app = serde_json::to_value(legacy_error_code(code)).unwrap();

        assert!(
            frozen_codes.as_array().unwrap().contains(&sent_to_frozen_app),
            "{current_code} 送給 0.55.x app 時變成 {sent_to_frozen_app},舊 app 不認得"
        );
    }
}

fn hello_as(app_version: Option<&str>) -> Value {
    let mut hello = json!({"type": "hello", "request_id": "h1", "protocol_version": 1});
    if let Some(app_version) = app_version {
        hello["app_version"] = json!(app_version);
    }
    hello
}

/// 觸發 0.55.x schema 沒有的錯誤碼：家目錄是空的、claude 不存在、主機政策壞了。
async fn error_paths_service() -> (FakeHerdr, tempfile::TempDir, TestHostService) {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("agent.start", json!({"id": "", "result": {"type": "agent_started"}})),
    ])
    .await;
    let home = tempfile::tempdir().unwrap();
    let service = start_service_with_claude_cli(
        herdr.socket.clone(),
        home.path().to_owned(),
        ClaudeCli::at_path(PathBuf::from("/nonexistent/claude"), Vec::new()),
    )
    .await;
    std::fs::write(service.state_path.join("host-policy.json"), "not json").unwrap();
    (herdr, home, service)
}

/// (預期錯誤碼的開頭, 回覆)。
async fn new_error_code_replies(app_version: Option<&str>) -> Vec<(&'static str, Value)> {
    let (_herdr, home, service) = error_paths_service().await;
    // 讓 codex_launcher.install 撞上使用者自己的東西:Unix 是自己的 codex,Windows 是不是 Purrdr 寫的標記區塊。
    std::fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    std::fs::write(
        home.path().join(".local/bin/codex"),
        "#!/bin/sh
echo my own codex
",
    )
    .unwrap();
    if cfg!(windows) {
        let profile_directory = home.path().join("Documents/PowerShell");
        std::fs::create_dir_all(&profile_directory).unwrap();
        std::fs::write(
            profile_directory.join("Microsoft.PowerShell_profile.ps1"),
            "# >>> Purrdr Codex launcher >>>\r\nmine\r\n# <<< Purrdr Codex launcher <<<\r\n",
        )
        .unwrap();
    }
    let mut client = TestClient::connect(&service).await;
    client.request(hello_as(app_version)).await;
    let mut replies = Vec::new();
    for (expected_code, request) in [
        ("claude_cli_not_found", json!({"type": "usage.claude", "request_id": "u1"})),
        ("antigravity_", json!({"type": "antigravity_usage.install", "request_id": "a1"})),
        ("codex_launcher_", json!({"type": "codex_launcher.install", "request_id": "c1"})),
        (
            "agent_argument_not_allowed",
            json!({"type": "agent.start", "request_id": "s1", "pane_id": "w3:p1", "name": "garden", "kind": "claude", "args": ["--verbose"]}),
        ),
        (
            "bypass_permissions_disabled",
            json!({"type": "agent.start", "request_id": "s2", "pane_id": "w3:p1", "name": "garden", "kind": "claude", "args": ["--permission-mode", "bypassPermissions"]}),
        ),
    ] {
        replies.push((expected_code, client.request(request).await));
    }
    replies
}

#[tokio::test]
async fn new_error_codes_reach_a_frozen_app_as_codes_it_decodes() {
    for app_version in [Some("0.55.2"), Some("0.9.0"), None] {
        for (expected_code, reply) in new_error_code_replies(app_version).await {
            assert_eq!(reply["type"], "error", "{expected_code}:{reply}");
            assert_frozen_app_can_decode(&reply, &format!("{app_version:?} {expected_code}"));
        }
    }
}

#[tokio::test]
async fn apps_from_0_56_0_keep_receiving_the_new_error_codes() {
    for app_version in ["0.56.0", "0.56.1", "1.0.0"] {
        for (expected_code, reply) in new_error_code_replies(Some(app_version)).await {
            let code = reply["code"].as_str().unwrap_or_default();
            assert!(code.starts_with(expected_code), "{app_version} {expected_code}:{reply}");
        }
    }
}

#[tokio::test]
async fn an_interrupted_resend_reaches_a_frozen_app_as_a_code_it_decodes() {
    let herdr = FakeHerdr::start_delayed(vec![
        ("ping", recorded("ping.ndjson"), Duration::ZERO),
        ("session.snapshot", recorded("session.snapshot.ndjson"), Duration::ZERO),
        (
            "agent.prompt",
            json!({"id": "", "result": {"type": "agent_prompted", "delivery": "written_to_pty"}}),
            Duration::from_secs(5),
        ),
    ])
    .await;
    let state_root = tempfile::tempdir().unwrap();
    let options = || FileServiceOptions {
        transcripts: Default::default(),
        temporary_directory: None,
        state_directory: Some(state_root.path().to_owned()),
    };
    let prompt = |request_id: &str| json!({"type": "agent.prompt", "request_id": request_id, "pane_id": "w1:p6", "text": "看一下", "idempotency_key": "key-1"});
    let before_restart = start_file_service(herdr.socket.clone(), options()).await;
    let mut client = TestClient::connect(&before_restart).await;
    client.request(hello_as(Some("0.55.2"))).await;
    client.send(prompt("p1")).await;
    client.receive().await;
    herdr.wait_until(|herdr| herdr.methods().contains(&"agent.prompt".to_owned())).await;
    let device_token = before_restart.device_token.clone();
    drop(client);
    drop(before_restart);

    let after_restart = start_file_service(herdr.socket.clone(), options()).await;
    let mut client = TestClient::connect_with_token(&after_restart, Some(&device_token)).await;
    client.request(hello_as(Some("0.55.2"))).await;
    client.send(prompt("p2")).await;
    client.receive().await;
    let reply = client.receive_within(HANG_LIMIT).await;

    assert_eq!(reply["type"], "error", "{reply}");
    assert_frozen_app_can_decode(&reply, "request_interrupted");
}

/// 模型與推理強度的兩個新錯誤碼:0.56.0 以前的 app 解不了,要對應成它認得的 invalid_message。
async fn launch_option_refusals(app_version: &str) -> (Value, Value) {
    let home = tempfile::tempdir().unwrap();
    let codex = home.path().join(".codex");
    std::fs::create_dir_all(&codex).unwrap();
    let cache = json!({"models": [{"slug": "gpt-5.6-luna", "display_name": "GPT", "visibility": "list", "priority": 1,
        "default_reasoning_level": "medium", "supported_reasoning_levels": [{"effort": "low", "description": "x"}]}]});
    std::fs::write(codex.join("models_cache.json"), cache.to_string()).unwrap();
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("agent.start", json!({"id": "", "result": {"type": "agent_started"}})),
    ])
    .await;
    let environment = TranscriptEnvironment {
        home: Some(home.path().to_owned()),
        ..TranscriptEnvironment::default()
    };
    let no_agy = AntigravityModels::at_path("purrdr-test-no-such-agy".into(), Vec::new());
    let service = start_service_with_launch_sources(herdr.socket.clone(), environment, no_agy).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello_as(Some(app_version))).await;
    let start = |request_id: &str, kind: &str| json!({"type": "agent.start", "request_id": request_id, "pane_id": "w3:p1", "name": "garden", "kind": kind, "model": "no-such-model"});
    let not_offered = client.request(start("s1", "codex")).await;
    let unsupported = client.request(start("s2", "agy")).await;
    (not_offered, unsupported)
}

#[tokio::test]
async fn model_refusals_reach_a_frozen_app_as_invalid_message() {
    for app_version in ["0.55.2", "0.9.0"] {
        let (not_offered, unsupported) = launch_option_refusals(app_version).await;
        assert_eq!(not_offered["code"], "invalid_message", "{app_version}:{not_offered}");
        assert_eq!(unsupported["code"], "invalid_message", "{app_version}:{unsupported}");
    }
}

#[tokio::test]
async fn apps_from_0_56_0_receive_the_model_refusal_codes() {
    let (not_offered, unsupported) = launch_option_refusals("0.56.0").await;
    assert_eq!(not_offered["code"], "value_not_offered", "{not_offered}");
    assert_eq!(unsupported["code"], "launch_options_unsupported", "{unsupported}");
}
