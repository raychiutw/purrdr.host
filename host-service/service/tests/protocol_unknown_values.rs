//! 協定的字串列舉遇到不認得的值時解成 `Unrecognized`,整則訊息不因此失敗(spec #116)。

use crate::support;

use purrdr_host_service::protocol::{AgentStatus, ClientMessage, ErrorCode, PaneReadSource, ServerMessage};
use serde_json::json;
use support::{FakeHerdr, TestClient, recorded, start_service};

#[test]
fn unknown_enum_value_decodes_as_unrecognized() {
    let status: AgentStatus = serde_json::from_str(r#""sleeping""#).unwrap();

    assert_eq!(status, AgentStatus::Unrecognized);
}

#[test]
fn known_enum_value_named_unknown_stays_unknown() {
    let status: AgentStatus = serde_json::from_str(r#""unknown""#).unwrap();

    assert_eq!(status, AgentStatus::Unknown);
}

#[test]
fn server_message_with_future_error_code_still_decodes() {
    let json = r#"{"type":"error","request_id":"r1","code":"future_error_code","message":"之後版本才有的錯誤"}"#;

    let message: ServerMessage = serde_json::from_str(json).unwrap();

    let ServerMessage::ErrorMessage(error) = message else {
        panic!("不是 error")
    };
    assert_eq!(error.code, ErrorCode::Unrecognized);
    assert_eq!(error.request_id.as_deref(), Some("r1"));
}

#[test]
fn client_message_with_future_enum_value_still_decodes() {
    let json = r#"{"type":"pane.read","request_id":"r2","pane_id":"w1:p1","source":"future_source"}"#;

    let message: ClientMessage = serde_json::from_str(json).unwrap();

    let ClientMessage::PaneRead(read) = message else { panic!("不是 pane.read") };
    assert_eq!(read.source, PaneReadSource::Unrecognized);
}

#[test]
fn unrecognized_value_is_never_sent() {
    assert!(serde_json::to_string(&AgentStatus::Unrecognized).is_err());
}

#[tokio::test]
async fn service_rejects_client_message_with_unrecognized_value_without_calling_herdr() {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("pane.read", recorded("pane.read.question.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(json!({"type": "hello", "request_id": "r1", "protocol_version": 1})).await;

    let reply = client
        .request(json!({"type": "pane.read", "request_id": "r2", "pane_id": "w9:p1", "source": "future_source"}))
        .await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["code"], "invalid_message");
    assert_eq!(reply["request_id"], "r2");
    assert_eq!(herdr.methods(), ["ping"]);
}
