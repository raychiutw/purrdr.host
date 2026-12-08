//! 0.56.x app 的協定凍結在 protocol/compat/0.56/:主機服務 0.22.0 發行時(tag host-service-v0.22.0,e630681)的 schema 與範例。
//! 這是 0.56.x app 建置時對應的協定,不是之後 master 的;0.23.0 起的新欄位(例如 update_channel)不在裡面。
//! 協定只增不改:新主機服務要讀得懂 0.56.x app 送的訊息,送出的訊息 0.56.x app 也要讀得懂。
//! 規則與背景見 docs/protocol-compatibility.md;共用的檢查在 support/frozen_protocol.rs。

use crate::support;

use serde_json::{Value, json};
use support::frozen_protocol::{Frozen, breaking_changes};
use support::{FakeHerdr, TestClient, recorded, start_service};

const FROZEN: Frozen = Frozen("0.56");

/// 0.22.0 的 `welcome.features` 說明裡列的功能名稱:0.56.x app 靠名稱判斷能不能用,不能消失。
const FROZEN_FEATURES: [&str; 14] = [
    "conversation_channel",
    "codex_launcher",
    "herdr_theme",
    "agent_requests",
    "agent_questions",
    "workflow_parsed",
    "agent_integration",
    "directory_list_files",
    "you_should_know_actions",
    "folder_upload",
    "pane_presence",
    "slash_list_context",
    "authorized_key_restore",
    "device_revoke_self",
];

#[test]
fn frozen_client_examples_decode_with_current_types_without_losing_fields() {
    FROZEN.assert_client_examples_decode_without_losing_fields();
}

#[test]
fn frozen_server_examples_still_encode_every_field_the_app_reads() {
    FROZEN.assert_server_examples_still_encode_every_field_the_app_reads();
}

#[test]
fn frozen_http_examples_round_trip_without_losing_fields() {
    FROZEN.assert_http_examples_round_trip_without_losing_fields();
}

#[test]
fn current_schema_has_no_breaking_change_from_frozen_schema() {
    let changes = FROZEN.breaking_changes_in_current_schema();

    assert!(
        changes.is_empty(),
        "協定只增不改(不刪欄位、不改型別、不新增 required)，以下改動會讓 0.56.x app 壞掉:\n{}",
        changes.join("\n")
    );
}

/// schema 稽核:舊 app 會送的訊息(從 ClientMessage 走得到的定義)新增 required 欄位,舊 app 沒送就被拒。
#[test]
fn adding_a_required_field_to_a_message_the_app_sends_is_a_breaking_change() {
    let frozen = FROZEN.schema();
    let mut added_required = frozen.clone();
    added_required["$defs"]["AgentsList"]["properties"]["scope"] = json!({"type": "string"});
    added_required["$defs"]["AgentsList"]["required"].as_array_mut().unwrap().push(json!("scope"));

    assert_eq!(breaking_changes(&frozen, &added_required), ["AgentsList.scope:新版必填，舊 app 不一定會送"]);
}

#[test]
fn an_optional_field_added_to_a_message_the_app_sends_is_compatible() {
    let frozen = FROZEN.schema();
    let mut added_optional = frozen.clone();
    added_optional["$defs"]["AgentsList"]["properties"]["scope"] = json!({"type": "string"});

    assert!(breaking_changes(&frozen, &added_optional).is_empty());
}

/// 推播「帶內容」(#215):0.56.x app 解得開帶 include_preview 的 push.status.result;
/// 它送的 push.update_muted 沒有 include_preview,新主機服務解成「沒給」(保留原設定，不會關掉)。
#[test]
fn push_preview_fields_stay_compatible_with_the_frozen_app() {
    let status =
        support::frozen_protocol::read_json(support::frozen_protocol::protocol_directory().join("examples/server.push-status-result-include-preview.json"));
    FROZEN.assert_app_can_decode(&status, "push.status.result 帶 include_preview");

    let muted: purrdr_host_service::protocol::ClientMessage = serde_json::from_value(FROZEN.example("client.push-update-muted.json")).unwrap();
    let purrdr_host_service::protocol::ClientMessage::PushUpdateMuted(request) = muted else {
        panic!("不是 push.update_muted:{muted:?}");
    };
    assert_eq!(request.include_preview, None);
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

    assert_eq!(welcome["type"], "welcome");
    FROZEN.assert_app_can_decode(&welcome, "welcome");
    assert_eq!(agents["type"], "agents.list.result");
    FROZEN.assert_app_can_decode(&agents, "agents.list.result");
}

#[tokio::test]
async fn welcome_keeps_every_feature_the_frozen_app_checks_by_name() {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;

    let welcome = client.request(FROZEN.example("client.hello.json")).await;

    let features: Vec<&str> = welcome["features"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let missing: Vec<&str> = FROZEN_FEATURES.into_iter().filter(|name| !features.contains(name)).collect();
    assert!(missing.is_empty(), "welcome.features 少了 0.56.x app 會檢查的功能:{missing:?}");
}

/// 0.56.x 的每個 client 範例實際送進服務:回覆與期間收到的推送都要讓 0.56.x app 解得開。
#[tokio::test]
async fn every_frozen_client_example_gets_replies_the_frozen_app_decodes() {
    FROZEN.assert_every_client_example_gets_replies_the_app_decodes("0.56.1").await;
}
