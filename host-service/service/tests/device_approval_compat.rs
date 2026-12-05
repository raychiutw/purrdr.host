//! 新裝置待核准(raychiutw/purrdr.host#205)與 0.56.x app 的相容:0.56.x app 不認得「待核准」狀態，
//! 所以待核准只給明確帶 `device_approval: true` 的 app;沒帶的(0.56.x 以前)走原本的流程，配對完權杖立刻可用，回應形狀不變。
//! 凍結的協定在 protocol/compat/0.56/(不改);規則見 docs/protocol-compatibility.md。

mod support;

use std::time::SystemTime;

use purrdr_host_service::device_store::DeviceStore;
use purrdr_host_service::legacy_app::{for_legacy_app, legacy_error_code};
use purrdr_host_service::protocol::{ErrorCode, ErrorMessage, ServerMessage};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::frozen_protocol::{Frozen, violations_against};
use support::{FakeHerdr, TestClient, TestHostService, http_request, recorded, start_service};

const FROZEN: Frozen = Frozen("0.56");

async fn service() -> (FakeHerdr, TestHostService) {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    (herdr, service)
}

/// 0.56.x app 送的配對請求(凍結的範例，換成這台主機真的配對碼)。
fn frozen_pair_request(pairing_code: &str) -> Value {
    let mut request = FROZEN
        .examples("examples/http")
        .into_iter()
        .find(|(name, _)| name == "pair-request.json")
        .unwrap()
        .1;
    request["pairing_code"] = json!(pairing_code);
    request
}

#[tokio::test]
async fn a_0_56_app_pairing_gets_a_usable_token_at_once_even_when_other_devices_exist() {
    let (_herdr, service) = service().await;
    let frozen_response = FROZEN
        .examples("examples/http")
        .into_iter()
        .find(|(name, _)| name == "pair-response.json")
        .unwrap()
        .1;
    let code = service.pairing_code(false);

    let (status, body) = http_request(&service, "POST", "/v1/pair", None, Some(frozen_pair_request(&code))).await;

    assert_eq!(status, 200, "{body}");
    // 回應 0.56.x app 讀得懂:凍結的必填欄位都在、型別對，也沒有它不認得的 approval。
    let schema = FROZEN.schema();
    assert_eq!(violations_against(&schema, &schema["$defs"]["PairResponse"], &body, ""), Vec::<String>::new());
    for key in frozen_response.as_object().unwrap().keys() {
        assert!(body.get(key).is_some(), "0.56 的 pair-response 有 {key}，新回應不能少");
    }
    assert!(body.get("approval").is_none(), "沒帶 device_approval 的 app 不會收到待核准的資訊");
    // 權杖立刻可用(不是待核准):用 0.56.x 的 hello 握手拿得到 welcome。
    let mut client = TestClient::connect_with_token(&service, body["device_token"].as_str()).await;
    let welcome = client.request(FROZEN.example("client.hello.json")).await;
    assert_eq!(welcome["type"], "welcome");
    FROZEN.assert_app_can_decode(&welcome, "welcome");
    assert!(service.store().pending_approvals(SystemTime::now()).unwrap().is_empty());
}

#[tokio::test]
async fn a_0_56_app_paired_before_and_after_the_upgrade_keeps_working_and_stays_listed() {
    let (_herdr, service) = service().await;
    let (_, body) = http_request(&service, "POST", "/v1/pair", None, Some(frozen_pair_request(&service.pairing_code(false)))).await;
    let mut client = TestClient::connect_with_token(&service, body["device_token"].as_str()).await;
    client.request(FROZEN.example("client.hello.json")).await;

    // 之後有別支帶 device_approval 的新 app 排隊等核准，不影響 0.56.x app 的任何請求。
    http_request(
        &service,
        "POST",
        "/v1/pair",
        None,
        Some(json!({"pairing_code": service.pairing_code(false), "device_name": "新 app", "device_approval": true})),
    )
    .await;
    let list = client.request(json!({"type": "devices.list", "request_id": "r9"})).await;

    assert_eq!(list["type"], "devices.list.result");
    FROZEN.assert_app_can_decode(&list, "devices.list.result");
    let names: Vec<&str> = list["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|device| device["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["測試裝置", "Ray 的 iPhone"], "待核准的新裝置不出現在 0.56.x app 看到的已配對裝置");
}

#[tokio::test]
async fn an_explicit_false_flag_is_the_same_as_no_flag() {
    let (_herdr, service) = service().await;
    let code = service.pairing_code(false);

    let (_, body) = http_request(
        &service,
        "POST",
        "/v1/pair",
        None,
        Some(json!({"pairing_code": code, "device_name": "舊 app", "device_approval": false})),
    )
    .await;

    assert!(body.get("approval").is_none());
    let mut client = TestClient::connect_with_token(&service, body["device_token"].as_str()).await;
    assert_eq!(client.request(FROZEN.example("client.hello.json")).await["type"], "welcome");
}

#[tokio::test]
async fn welcome_announces_device_approval_so_a_new_app_knows_the_host_supports_it() {
    let (_herdr, service) = service().await;
    let mut client = TestClient::connect(&service).await;

    let welcome = client.request(FROZEN.example("client.hello.json")).await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("device_approval")));
}

#[tokio::test]
async fn host_service_old_enough_to_ignore_the_flag_is_modelled_by_a_response_without_approval() {
    // 新 app 對舊版主機服務:舊主機忽略 device_approval、回應沒有 approval。新型別必須把「沒有 approval」解成合法回應，
    // 才能視為已核准——這裡驗證凍結的 0.56 回應(沒有 approval)能被現在的型別解開。
    let frozen_response = FROZEN
        .examples("examples/http")
        .into_iter()
        .find(|(name, _)| name == "pair-response.json")
        .unwrap()
        .1;

    let decoded: purrdr_host_service::protocol::PairResponse = serde_json::from_value(frozen_response).unwrap();

    assert!(decoded.approval.is_none());
}

#[test]
fn new_error_codes_become_codes_a_pre_0_56_app_knows() {
    assert_eq!(legacy_error_code(ErrorCode::DevicePendingApproval), ErrorCode::DeviceTokenInvalid);
    assert_eq!(legacy_error_code(ErrorCode::DeviceApprovalClosed), ErrorCode::InvalidMessage);
    assert_eq!(legacy_error_code(ErrorCode::DeviceApprovalCodeMismatch), ErrorCode::InvalidMessage);
    let message = ServerMessage::ErrorMessage(ErrorMessage {
        request_id: Some("r1".to_owned()),
        code: ErrorCode::DeviceApprovalClosed,
        message: "x".to_owned(),
        herdr_code: None,
        supported_protocol_versions: None,
    });
    let ServerMessage::ErrorMessage(mapped) = for_legacy_app(message) else {
        panic!("不是 error")
    };
    assert_eq!(mapped.code, ErrorCode::InvalidMessage);
}

#[test]
fn devices_saved_before_the_upgrade_have_no_approval_field_and_stay_approved() {
    let directory = tempfile::tempdir().unwrap();
    let token = format!("purrdr_dt_{}", "ab".repeat(32));
    let token_sha256 = Sha256::digest(token.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let old_format = json!({
        "devices": [{"device_id": "a07c55e19d3b6f21", "name": "升級前配對的手機", "token_sha256": token_sha256, "read_only": false, "paired_at": 1_700_000_000}],
        "pairing_codes": [],
        "failed_pairing_attempts": 0
    });
    std::fs::write(directory.path().join("devices.json"), old_format.to_string()).unwrap();

    let device = DeviceStore::new(directory.path()).authenticate(&token).expect("升級前的裝置仍可用");

    assert_eq!(device.name, "升級前配對的手機");
}
