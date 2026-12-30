//! 第一台裝置經 HTTPS 配對也在主機終端機輸入驗證碼(ADR-0043)。

use crate::support;

use std::time::SystemTime;

use purrdr_host_service::device_store::{Approval, DeviceStore, NewPairingCode, PairingFailure, TokenRejection};
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::frozen_protocol::Frozen;
use support::https_app::HttpsApp;
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, http_request, recorded, start_file_service, start_service};

use crate::pair_terminal_approval::Screen;
use crate::relay_pairing_flow::Approver;

const COMMAND: &str = "pair --wait --address https://studio.example.ts.net";
const DEVICE_NONCE: [u8; 32] = [0x99; 32];

/// 還沒有任何裝置的主機。
async fn new_host() -> (FakeHerdr, TestHostService) {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    std::fs::remove_file(service.state_path.join("devices.json")).unwrap();
    (herdr, service)
}

fn link(screen: &Screen) -> String {
    let text = screen.wait_for("Press Enter to close");
    text.lines().find_map(|line| line.strip_prefix("  Link:         ")).unwrap().to_owned()
}

async fn pair(service: &TestHostService, request: Value) -> (u16, Value) {
    http_request(service, "POST", "/v1/pair", None, Some(request)).await
}

async fn hello(service: &TestHostService, device_token: &str) -> Value {
    let mut client = TestClient::connect_with_token(service, Some(device_token)).await;
    client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await
}

fn commands(text: &str, service: &TestHostService) -> Vec<String> {
    let mut arguments: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    arguments.extend(["--state-dir".to_owned(), service.state_path.to_string_lossy().into_owned()]);
    arguments
}

#[tokio::test]
async fn the_first_device_waits_for_approval_like_any_other() {
    let (_herdr, service) = new_host().await;
    let screen = Screen::start(COMMAND, &service.state_path);
    let app = HttpsApp::open(&link(&screen), DEVICE_NONCE);
    let without_commitment = json!({"pairing_code": app.pairing_code, "device_name": "新裝置", "device_approval": true});

    let (_, body) = pair(&service, without_commitment).await;

    let token = body["device_token"].as_str().unwrap();
    assert_eq!(body["approval"]["status"], "pending", "{body}");
    assert_ne!(hello(&service, token).await["type"], "welcome");
    assert!(service.store().approvers().unwrap().is_empty());
    screen.close().0.unwrap();
}

#[tokio::test]
async fn a_first_device_without_the_approval_flow_is_refused() {
    let (_herdr, service) = new_host().await;
    let screen = Screen::start(COMMAND, &service.state_path);
    let app = HttpsApp::open(&link(&screen), DEVICE_NONCE);
    for device_approval in [json!({}), json!({"device_approval": false})] {
        let mut request = json!({"pairing_code": app.pairing_code, "device_name": "新裝置"});
        request.as_object_mut().unwrap().extend(device_approval.as_object().unwrap().clone());

        let (status, body) = pair(&service, request).await;

        assert_eq!((status, &body["code"]), (426, &json!("protocol_version_unsupported")), "{body}");
        assert!(service.store().devices().unwrap().is_empty());
    }
    assert!(service.audit_log().contains("app_too_old"));
    assert_eq!(pair(&service, app.request("Ray 的 iPhone")).await.0, 200, "拒絕舊 app 不消耗配對碼");
    screen.close().0.unwrap();
}

#[tokio::test]
async fn a_0_56_app_gets_an_error_it_can_show_when_it_would_be_the_first_device() {
    let (_herdr, service) = new_host().await;
    let frozen = Frozen("0.56");
    let screen = Screen::start(COMMAND, &service.state_path);
    let (_, mut request) = frozen
        .examples("examples/http")
        .into_iter()
        .find(|(name, _)| name == "pair-request.json")
        .unwrap();
    request["pairing_code"] = json!(screen.pairing_code());

    let (_, error) = pair(&service, request).await;

    frozen.assert_app_can_decode(&error, "error");
    assert_eq!(error["code"], "protocol_version_unsupported");
    assert_eq!(error.get("supported_protocol_versions"), None);
    screen.close().0.unwrap();
}

#[tokio::test]
async fn the_code_typed_in_the_terminal_approves_the_first_device_over_https() {
    let (_herdr, service) = new_host().await;
    let screen = Screen::start(COMMAND, &service.state_path);
    let app = HttpsApp::open(&link(&screen), DEVICE_NONCE);
    let (_, body) = pair(&service, app.request("Ray 的 iPhone")).await;
    let token = body["device_token"].as_str().unwrap();
    let (reveal, code) = app.answer(&body["approval"]).unwrap();
    assert!(!screen.text().contains("wants to pair"), "揭露之前不提示");
    let (status, _) = http_request(&service, "POST", "/v1/pair/reveal", Some(token), Some(reveal)).await;
    assert_eq!(status, 200);
    let prompt = screen.wait_for("wants to pair");
    assert!(prompt.contains("Ray 的 iPhone") && !prompt.contains(&code), "{prompt}");

    screen.type_line(&code);
    screen.wait_for("Approved \"Ray 的 iPhone\"");

    let welcome = hello(&service, token).await;
    assert_eq!((&welcome["type"], &welcome["read_only"]), (&json!("welcome"), &json!(false)));
    screen.close().0.unwrap();
    assert_eq!(hello(&service, token).await["type"], "welcome", "關掉畫面不影響已核准的裝置");
}

#[tokio::test]
async fn closing_the_screen_ends_an_unapproved_pairing() {
    let (_herdr, service) = new_host().await;
    let screen = Screen::start(COMMAND, &service.state_path);
    let app = HttpsApp::open(&link(&screen), DEVICE_NONCE);
    let (_, body) = pair(&service, app.request("Ray 的 iPhone")).await;
    let token = body["device_token"].as_str().unwrap();

    screen.close().0.unwrap();

    let (_, status) = http_request(&service, "GET", "/v1/pair/status", Some(token), None).await;
    assert_eq!(status["status"], "denied", "{status}");
}

#[tokio::test]
async fn a_code_nobody_can_approve_is_refused_without_using_it_up() {
    let (_herdr, service) = new_host().await;
    let code = service.pairing_code(false);
    let request = json!({"pairing_code": code, "device_name": "Ray 的 iPhone", "device_approval": true});

    let (status, body) = pair(&service, request.clone()).await;

    assert_eq!((status, &body["code"]), (401, &json!("pairing_code_invalid")), "{body}");
    assert!(body["message"].as_str().unwrap().contains("purrdr pair --wait"), "{body}");
    assert!(service.audit_log().contains("no_approved_device"));
    service.store().issue_device("讀取用", true, SystemTime::now()).unwrap();
    assert_eq!(pair(&service, request.clone()).await.0, 401, "唯讀裝置不能核准");
    assert!(service.audit_log().contains("no_approver_available"));
    service.store().issue_device("平板", false, SystemTime::now()).unwrap();
    assert_eq!(pair(&service, request).await.1["approval"]["status"], "pending");
}

#[tokio::test]
async fn devices_paired_before_keep_working() {
    let (_herdr, service) = new_host().await;
    let now = SystemTime::now();
    let code = service.store().create_pairing_code(false, now).unwrap().code;
    let paired = service.store().redeem_pairing_code(&code, "先前配對的第一台", now).unwrap();
    let screen = Screen::start(COMMAND, &service.state_path);
    link(&screen);

    let welcome = hello(&service, &paired.device_token).await;

    assert_eq!((&welcome["type"], &welcome["read_only"]), (&json!("welcome"), &json!(false)));
    screen.close().0.unwrap();
}

#[tokio::test]
async fn approving_in_the_terminal_closes_the_request_on_paired_devices() {
    let (_herdr, mut service) = new_host().await;
    let phone = service.store().issue_device("已配對的手機", false, SystemTime::now()).unwrap();
    service.device_token = phone.device_token;
    let mut approver = Approver::connect(&service).await;
    let screen = Screen::start(COMMAND, &service.state_path);
    let app = HttpsApp::open(&link(&screen), DEVICE_NONCE);
    let (_, body) = pair(&service, app.request("Ray 的 iPad")).await;
    let token = body["device_token"].as_str().unwrap();
    let (reveal, code) = app.answer(&body["approval"]).unwrap();
    http_request(&service, "POST", "/v1/pair/reveal", Some(token), Some(reveal)).await;
    approver.opened().await;

    screen.wait_for("wants to pair");
    screen.type_line(&code);
    screen.wait_for("Approved \"Ray 的 iPad\"");
    let (_, status) = http_request(&service, "GET", "/v1/pair/status", Some(token), None).await;

    assert_eq!(status["status"], "approved");
    assert_eq!(body["approval"]["approval_id"], approver.closed().await);
    screen.close().0.unwrap();
}

/// 有一台已配對裝置、`state` 重新啟動後還在的主機。
async fn host_at(herdr: &FakeHerdr, state: &std::path::Path) -> TestHostService {
    let options = FileServiceOptions {
        transcripts: TranscriptEnvironment::default(),
        temporary_directory: None,
        state_directory: Some(state.to_owned()),
    };
    start_file_service(herdr.socket.clone(), options).await
}

#[tokio::test]
async fn an_answer_in_the_terminal_after_a_restart_closes_the_request_on_paired_devices() {
    for approves in [true, false] {
        let state = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let service = host_at(&herdr, state.path()).await;
        let screen = Screen::start(COMMAND, state.path());
        let app = HttpsApp::open(&link(&screen), DEVICE_NONCE);
        let (_, body) = pair(&service, app.request("Ray 的 iPad")).await;
        let token = body["device_token"].as_str().unwrap();
        let (reveal, code) = app.answer(&body["approval"]).unwrap();
        http_request(&service, "POST", "/v1/pair/reveal", Some(token), Some(reveal)).await;
        screen.wait_for("wants to pair");

        drop(service);
        let service = host_at(&herdr, state.path()).await;
        let mut approver = Approver::connect(&service).await;
        if approves {
            screen.type_line(&code);
            screen.wait_for("Approved \"Ray 的 iPad\"");
            assert_eq!(hello(&service, token).await["type"], "welcome");
            screen.close().0.unwrap();
        } else {
            screen.close().0.unwrap();
        }
        let (_, status) = http_request(&service, "GET", "/v1/pair/status", Some(token), None).await;

        assert_eq!(status["status"], if approves { "approved" } else { "denied" });
        assert_eq!(body["approval"]["approval_id"], approver.closed().await);
    }
}

#[tokio::test]
async fn a_device_that_reveals_after_a_restart_is_announced() {
    let state = tempfile::tempdir().unwrap();
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = host_at(&herdr, state.path()).await;
    let screen = Screen::start(COMMAND, state.path());
    let app = HttpsApp::open(&link(&screen), DEVICE_NONCE);
    let (_, body) = pair(&service, app.request("Ray 的 iPad")).await;
    let (reveal, _) = app.answer(&body["approval"]).unwrap();

    drop(service);
    let service = host_at(&herdr, state.path()).await;
    let mut approver = Approver::connect(&service).await;
    http_request(&service, "POST", "/v1/pair/reveal", body["device_token"].as_str(), Some(reveal)).await;

    assert_eq!(body["approval"]["approval_id"], approver.opened().await);
    screen.close().0.unwrap();
}

#[tokio::test]
async fn pair_without_a_terminal_refuses_to_print_a_code_nobody_can_approve() {
    let (_herdr, service) = new_host().await;
    let arguments = commands("pair --address https://studio.example.ts.net", &service);
    let environment = SocketEnvironment::default();
    let run = || management::run(&arguments, Platform::current(), &environment, SystemTime::now());

    let error = run().unwrap_err();

    assert!(error.contains("purrdr pair --wait"), "{error}");
    assert!(!service.state_path.join("devices.json").exists(), "沒有發配對碼");
    service.store().issue_device("已配對的手機", false, SystemTime::now()).unwrap();
    assert!(run().unwrap().contains("Pairing code:"));
    assert!(!management::is_screen_command(&arguments, false));
    assert!(management::is_screen_command(&arguments, true));
    assert!(!management::is_screen_command(&commands("devices", &service), true));
}

#[tokio::test]
async fn plain_pair_on_a_new_host_shows_the_approval_screen() {
    let (_herdr, service) = new_host().await;

    let screen = Screen::start("pair --address https://studio.example.ts.net", &service.state_path);

    screen.wait_for("6-digit verification code");
    screen.close().0.unwrap();
}

#[test]
fn guessing_codes_on_a_new_host_still_uses_up_the_attempts() {
    let directory = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(directory.path());
    let now = SystemTime::now();
    store.touch_terminal_session("screen", now).unwrap();
    let options = NewPairingCode {
        terminal_session: Some("screen".to_owned()),
        ..NewPairingCode::default()
    };
    let code = store.create_pairing_code_with(&options, now).unwrap().code;
    for _ in 0..purrdr_host_service::device_store::MAX_FAILED_PAIRING_ATTEMPTS {
        let guess = store.redeem_pairing_code_for_approval("0000-0000", "新裝置", now, None);
        assert!(matches!(guess, Err(PairingFailure::Invalid)), "{guess:?}");
    }

    assert!(matches!(
        store.redeem_pairing_code_for_approval(&code, "手機", now, None),
        Err(PairingFailure::Invalid)
    ));
}

#[test]
fn a_device_approved_nowhere_cannot_authenticate() {
    let directory = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(directory.path());
    let now = SystemTime::now();
    store.touch_terminal_session("screen", now).unwrap();
    let options = NewPairingCode {
        terminal_session: Some("screen".to_owned()),
        ..NewPairingCode::default()
    };
    let code = store.create_pairing_code_with(&options, now).unwrap().code;

    let first = store.redeem_pairing_code_for_approval(&code, "手機", now, None).unwrap();

    assert_eq!(first.device.approval, Approval::Pending);
    assert!(matches!(store.authenticate(&first.device_token), Err(TokenRejection::PendingApproval(_))));
}
