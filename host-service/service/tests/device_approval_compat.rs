//! 新裝置待核准(raychiutw/purrdr.host#205)與舊 app 的相容:它們不認得「待核准」狀態、不送 `device_approval`。
//! 沒帶的一律不能新配對(ADR-0043),回它們認得的錯誤;已經配對的照常使用。
//! 凍結的協定在 protocol/compat/0.56/(不改);規則見 docs/protocol-compatibility.md。

use crate::support;

use std::time::{Duration, SystemTime};

use purrdr_host_service::device_store::{DeviceStore, MAX_FAILED_PAIRING_ATTEMPTS};
use purrdr_host_service::legacy_app::{for_legacy_app, legacy_error_code};
use purrdr_host_service::protocol::{ErrorCode, ErrorMessage, ServerMessage};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::frozen_protocol::Frozen;
use support::{FakeHerdr, TestClient, TestHostService, http_request, http_request_over_bridge, recorded, start_service};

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
async fn an_app_without_the_approval_flow_cannot_pair_and_gets_an_error_it_knows() {
    let (_herdr, service) = service().await;
    let code = service.pairing_code(false);
    let frozen = frozen_pair_request(&code);
    let mut explicit_false = frozen.clone();
    explicit_false["device_approval"] = json!(false);
    let paired_before = service.store().devices().unwrap();

    for request in [&frozen, &explicit_false] {
        let answers = [
            http_request(&service, "POST", "/v1/pair", None, Some(request.clone())).await,
            http_request_over_bridge(&service, "POST", "/v1/pair", Some(request.clone())).await,
        ];
        for (status, refused) in answers {
            assert_eq!((status, &refused["code"]), (426, &json!("protocol_version_unsupported")), "{refused}");
            FROZEN.assert_app_can_decode(&refused, "error");
        }
    }

    assert_eq!(service.store().devices().unwrap(), paired_before);
    let log = service.audit_log();
    assert!(log.contains("app_too_old") && !log.contains("\"paired\""), "{log}");
    let mut updated = frozen;
    updated["device_approval"] = json!(true);
    let (status, _) = http_request(&service, "POST", "/v1/pair", None, Some(updated)).await;
    assert_eq!(status, 200, "拒絕不消耗配對碼");
}

#[tokio::test]
async fn wrong_codes_from_an_app_without_the_approval_flow_still_count() {
    let (_herdr, service) = service().await;
    let code = service.pairing_code(false);
    for _ in 0..MAX_FAILED_PAIRING_ATTEMPTS {
        let (status, refused) = http_request(&service, "POST", "/v1/pair", None, Some(frozen_pair_request("ZZZZ-ZZZZ"))).await;
        assert_eq!((status, &refused["code"]), (401, &json!("pairing_code_invalid")), "{refused}");
    }

    let (status, refused) = http_request(&service, "POST", "/v1/pair", None, Some(frozen_pair_request(&code))).await;

    assert_eq!((status, &refused["code"]), (401, &json!("pairing_code_invalid")), "{refused}");
}

#[tokio::test]
async fn an_expired_code_from_an_app_without_the_approval_flow_is_reported_as_expired() {
    let (_herdr, service) = service().await;
    let issued_long_ago = SystemTime::now() - Duration::from_secs(10 * 60);
    let code = service.store().create_pairing_code(false, issued_long_ago).unwrap().code;

    let (status, refused) = http_request(&service, "POST", "/v1/pair", None, Some(frozen_pair_request(&code))).await;

    assert_eq!((status, &refused["code"]), (401, &json!("pairing_code_expired")), "{refused}");
}

#[tokio::test]
async fn a_0_56_app_paired_before_keeps_working_and_stays_listed() {
    let (_herdr, service) = service().await;
    let paired = service.pair_device("Ray 的 iPhone", false);
    let mut client = TestClient::connect_with_token(&service, Some(&paired.device_token)).await;
    let welcome = client.request(FROZEN.example("client.hello.json")).await;
    assert_eq!((&welcome["type"], &welcome["read_only"]), (&json!("welcome"), &json!(false)));
    FROZEN.assert_app_can_decode(&welcome, "welcome");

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
async fn a_0_56_app_that_was_given_a_read_only_token_before_still_reads_and_still_cannot_write() {
    let (_herdr, service) = service().await;
    let paired = service.pair_device("以前降成唯讀的手機", true);
    let mut client = TestClient::connect_with_token(&service, Some(&paired.device_token)).await;
    client.request(FROZEN.example("client.hello.json")).await;

    let list = client.request(json!({"type": "devices.list", "request_id": "r1"})).await;
    let shell = client
        .request(json!({"type": "shell.open", "request_id": "r2", "columns": 80, "rows": 24}))
        .await;

    assert_eq!(list["type"], "devices.list.result", "讀取類可用");
    assert_eq!((&shell["type"], &shell["code"]), (&json!("error"), &json!("read_only_device")), "{shell}");
    FROZEN.assert_app_can_decode(&shell, "error");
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
        herdr_state: None,
        may_have_reached_herdr: None,
        open_worktrees: None,
        code_attempts_exceeded: None,
        reason: None,
        file_size: None,
        request_id: Some("r1".to_owned()),
        code: ErrorCode::DeviceApprovalClosed,
        message: "x".to_owned(),
        herdr_code: None,
        supported_protocol_versions: None,
        minimum_herdr_version: None,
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
