//! 新裝置待核准(raychiutw/purrdr.host#205,父票 raychiutw/purrdr.ios#890)。
//!
//! 三個 seam:
//! 1. `DeviceStore` 的公開介面——授權邏輯(待核准權杖不能用、只能查狀態、拒絕與作廢立即失效、驗證碼比對),
//!    時間由呼叫端注入，不必真的等 10 分鐘。
//! 2. HTTP:`POST /v1/pair`(帶 `device_approval`)、`GET /v1/pair/status`、`POST /v1/revoke`(作廢自己),以及待核准權杖連 WebSocket 被拒。
//! 3. WebSocket:已核准且非唯讀的裝置訂閱與回答 `device_approval.*`,唯讀裝置不行;稽核紀錄。

use crate::support;

use std::time::{Duration, SystemTime};

use purrdr_host_service::device_store::{
    APPROVAL_LIFETIME, AnswerFailure, Approval, ApprovalDecision, DeviceStore, MAX_FAILED_APPROVAL_CODE_ATTEMPTS, PairingFailure, TokenRejection,
};
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, http_request, recorded, start_service};
use tempfile::TempDir;

const MINUTE: Duration = Duration::from_secs(60);

fn approve(code: &str) -> ApprovalDecision {
    ApprovalDecision::Approve {
        verification_code: code.to_owned(),
    }
}

/// 空的主機:裝置檔還沒有任何裝置。
fn empty_store() -> (TempDir, DeviceStore) {
    let directory = tempfile::tempdir().unwrap();
    let store = DeviceStore::new(directory.path());
    (directory, store)
}

/// 配對一支走待核准流程的裝置。
fn redeem(store: &DeviceStore, name: &str, read_only: bool, now: SystemTime) -> purrdr_host_service::device_store::IssuedDevice {
    let code = store.create_pairing_code(read_only, now).unwrap().code;
    store.redeem_pairing_code_for_approval(&code, name, now, None).unwrap()
}

/// 主機上已核准的第一支手機。
fn first_device(store: &DeviceStore, now: SystemTime) -> purrdr_host_service::device_store::IssuedDevice {
    store.issue_device("第一支手機", false, now).unwrap()
}

// ---- seam 1:DeviceStore ----

#[test]
fn second_device_is_pending_and_its_token_cannot_authenticate() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);

    let second = redeem(&store, "第二支手機", false, now);

    assert_eq!(second.device.approval, Approval::Pending);
    let code = second.device.verification_code.clone().expect("待核准有驗證碼");
    assert_eq!(code.len(), 6);
    assert!(code.chars().all(|character| character.is_ascii_digit()));
    assert!(matches!(store.authenticate(&second.device_token), Err(TokenRejection::PendingApproval(_))));
}

#[test]
fn pending_token_can_still_query_its_own_status() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let second = redeem(&store, "第二支手機", false, now);

    let status = store.approval_status(&second.device_token, now).unwrap();

    assert_eq!(status.approval, Approval::Pending);
    assert_eq!(status.verification_code, second.device.verification_code);
}

#[test]
fn approving_with_the_matching_code_makes_the_token_usable() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let second = redeem(&store, "第二支手機", false, now);
    let code = second.device.verification_code.clone().unwrap();

    let approved = store.answer_approval(&second.device.device_id, &approve(&code), now).unwrap();

    assert_eq!(approved.approval, Approval::Approved);
    assert!(store.authenticate(&second.device_token).is_ok());
    assert_eq!(
        store.approval_status(&second.device_token, now).unwrap().verification_code,
        None,
        "核准後驗證碼清掉"
    );
}

#[test]
fn approving_with_a_wrong_code_does_not_approve() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let second = redeem(&store, "第二支手機", false, now);
    let real = second.device.verification_code.clone().unwrap();
    let wrong = if real == "000000" { "000001" } else { "000000" };

    let outcome = store.answer_approval(&second.device.device_id, &approve(wrong), now);

    assert!(matches!(outcome, Err(AnswerFailure::CodeMismatch)));
    assert!(matches!(store.authenticate(&second.device_token), Err(TokenRejection::PendingApproval(_))));
}

#[test]
fn wrong_codes_void_the_approval_after_the_attempt_limit_even_if_the_real_code_follows() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let second = redeem(&store, "第二支手機", false, now);
    let real = second.device.verification_code.clone().unwrap();
    let wrong = if real == "000000" { "000001" } else { "000000" };

    for _ in 1..MAX_FAILED_APPROVAL_CODE_ATTEMPTS {
        assert!(matches!(
            store.answer_approval(&second.device.device_id, &approve(wrong), now),
            Err(AnswerFailure::CodeMismatch)
        ));
    }
    assert!(matches!(
        store.answer_approval(&second.device.device_id, &approve(wrong), now),
        Err(AnswerFailure::AttemptsExceeded)
    ));

    assert!(matches!(
        store.answer_approval(&second.device.device_id, &approve(&real), now),
        Err(AnswerFailure::Closed)
    ));
    assert!(matches!(store.authenticate(&second.device_token), Err(TokenRejection::Revoked(_))));
    assert_eq!(store.approval_status(&second.device_token, now).unwrap().approval, Approval::Denied);
}

#[test]
fn a_few_wrong_codes_below_the_limit_still_allow_the_real_code() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let second = redeem(&store, "第二支手機", false, now);
    let real = second.device.verification_code.clone().unwrap();
    let wrong = if real == "000000" { "000001" } else { "000000" };
    for _ in 1..MAX_FAILED_APPROVAL_CODE_ATTEMPTS {
        let _ = store.answer_approval(&second.device.device_id, &approve(wrong), now);
    }

    let approved = store.answer_approval(&second.device.device_id, &approve(&real), now).unwrap();

    assert_eq!(approved.approval, Approval::Approved);
}

#[test]
fn denying_invalidates_the_token_immediately_but_status_still_says_denied() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let second = redeem(&store, "第二支手機", false, now);

    store.answer_approval(&second.device.device_id, &ApprovalDecision::Deny, now).unwrap();

    assert!(matches!(store.authenticate(&second.device_token), Err(TokenRejection::Revoked(_))));
    assert_eq!(store.approval_status(&second.device_token, now).unwrap().approval, Approval::Denied);
    // 已經有結果的不能再回答(不能先拒絕再核准)。
    let code = second.device.verification_code.clone().unwrap();
    assert!(matches!(
        store.answer_approval(&second.device.device_id, &approve(&code), now),
        Err(AnswerFailure::Closed)
    ));
}

#[test]
fn revoking_a_pending_device_counts_as_denying_it() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let second = redeem(&store, "第二支手機", false, now);

    let revoked = store.revoke(&second.device.device_id, now).unwrap();

    assert_eq!(revoked.approval, Approval::Denied);
    let status = store.approval_status(&second.device_token, now).unwrap();
    assert_eq!(status.approval, Approval::Denied, "不能繼續回 pending");
    assert!(status.verification_code.is_none());
    assert!(matches!(store.authenticate(&second.device_token), Err(TokenRejection::Revoked(_))));
    assert!(store.pending_approvals(now).unwrap().is_empty());
    let code = second.device.verification_code.clone().unwrap();
    assert!(matches!(
        store.answer_approval(&second.device.device_id, &approve(&code), now),
        Err(AnswerFailure::Closed)
    ));
}

#[test]
fn pending_expires_after_ten_minutes() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let second = redeem(&store, "第二支手機", false, now);
    let code = second.device.verification_code.clone().unwrap();
    assert_eq!(APPROVAL_LIFETIME, 10 * MINUTE);

    let just_before = now + APPROVAL_LIFETIME - Duration::from_secs(1);
    assert!(matches!(
        store.authenticate_at(&second.device_token, just_before),
        Err(TokenRejection::PendingApproval(_))
    ));

    let at_deadline = now + APPROVAL_LIFETIME;
    assert!(matches!(
        store.authenticate_at(&second.device_token, at_deadline),
        Err(TokenRejection::Revoked(_))
    ));
    assert_eq!(store.approval_status(&second.device_token, at_deadline).unwrap().approval, Approval::Expired);
    assert!(matches!(
        store.answer_approval(&second.device.device_id, &approve(&code), at_deadline),
        Err(AnswerFailure::Closed)
    ));
    assert!(store.pending_approvals(at_deadline).unwrap().is_empty());
}

#[test]
fn a_pending_expired_long_after_its_deadline_still_reads_as_expired_right_after_the_sweep() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let second = redeem(&store, "第二支手機", false, now);

    // 主機睡過頭(超過紀錄保留的 24 小時)才掃到:作廢與清除不能在同一次,否則等結果的一方查不到而當成拒絕。
    let late = now + 25 * 60 * MINUTE;
    assert_eq!(store.expire_pending(late).unwrap().len(), 1);
    assert_eq!(store.approval_status(&second.device_token, late).unwrap().approval, Approval::Expired);
}

#[test]
fn expire_pending_reports_each_expired_device_once() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let second = redeem(&store, "第二支手機", false, now);

    assert!(store.expire_pending(now + 5 * MINUTE).unwrap().is_empty());
    let expired = store.expire_pending(now + 11 * MINUTE).unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].device_id, second.device.device_id);
    assert!(store.expire_pending(now + 12 * MINUTE).unwrap().is_empty(), "只回報一次");
    assert!(matches!(store.authenticate(&second.device_token), Err(TokenRejection::Revoked(_))));
}

#[test]
fn legacy_redeem_without_approval_support_is_approved_even_when_other_devices_exist() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    first_device(&store, now);
    let code = store.create_pairing_code(false, now).unwrap().code;

    let legacy = store.redeem_pairing_code(&code, "舊版 app", now).unwrap();

    assert_eq!(legacy.device.approval, Approval::Approved);
    assert!(store.authenticate(&legacy.device_token).is_ok());
}

#[test]
fn only_approved_non_read_only_unrevoked_devices_can_approve() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    let first = first_device(&store, now);
    let pending = redeem(&store, "待核准", false, now);
    let read_only_code = store.create_pairing_code(true, now).unwrap().code;
    let read_only = store.redeem_pairing_code(&read_only_code, "唯讀", now).unwrap();
    let lost = {
        let code = store.create_pairing_code(false, now).unwrap().code;
        store.redeem_pairing_code(&code, "遺失", now).unwrap()
    };
    store.revoke(&lost.device.device_id, now).unwrap();

    let approvers: Vec<String> = store.approvers().unwrap().into_iter().map(|device| device.device_id).collect();

    assert_eq!(approvers, std::slice::from_ref(&first.device.device_id));
    assert!(!approvers.contains(&pending.device.device_id));
    assert!(!approvers.contains(&read_only.device.device_id));
}

#[test]
fn nobody_is_approved_automatically_after_everything_is_revoked() {
    let (_directory, store) = empty_store();
    let now = SystemTime::now();
    let first = first_device(&store, now);
    store.revoke(&first.device.device_id, now).unwrap();

    let code = store.create_pairing_code(false, now).unwrap().code;
    let next = store.redeem_pairing_code_for_approval(&code, "新手機", now, None);

    assert!(matches!(next, Err(PairingFailure::NoApprovedDevice)), "{next:?}");
}

// ---- seam 2:HTTP ----

async fn service() -> (FakeHerdr, TestHostService) {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    (herdr, service)
}

async fn pair_with_approval(service: &TestHostService, name: &str) -> (u16, Value) {
    let code = service.pairing_code(false);
    http_request(
        service,
        "POST",
        "/v1/pair",
        None,
        Some(json!({"pairing_code": code, "device_name": name, "device_approval": true})),
    )
    .await
}

async fn status(service: &TestHostService, device_token: &str) -> (u16, Value) {
    http_request(service, "GET", "/v1/pair/status", Some(device_token), None).await
}

#[tokio::test]
async fn pairing_with_approval_support_gets_a_pending_token_when_a_device_already_exists() {
    let (_herdr, service) = service().await;

    let (http_status, body) = pair_with_approval(&service, "新手機").await;

    assert_eq!(http_status, 200, "{body}");
    assert_eq!(body["approval"]["status"], "pending");
    let code = body["approval"]["verification_code"].as_str().unwrap();
    assert_eq!(code.len(), 6);
    assert!(body["approval"]["expires_at"].is_string());
    let (status_code, polled) = status(&service, body["device_token"].as_str().unwrap()).await;
    assert_eq!(status_code, 200);
    assert_eq!(polled["status"], "pending");
    assert_eq!(polled["verification_code"], code);
}

#[tokio::test]
async fn pending_token_cannot_open_a_websocket() {
    let (_herdr, service) = service().await;
    let (_, body) = pair_with_approval(&service, "新手機").await;
    let token = body["device_token"].as_str().unwrap();

    // WebSocket:錯誤碼與 close code 4401。
    let mut client = TestClient::connect_with_token(&service, Some(token)).await;
    let reply = client.request(json!({"type": "hello", "request_id": "r1", "protocol_version": 1})).await;
    assert_eq!(reply["code"], "device_pending_approval");
    assert_eq!(client.closed().await, Some((4401, "device_pending_approval".to_owned())));
    // 仍然是待核准，沒被上面的請求改變。
    assert_eq!(status(&service, token).await.1["status"], "pending");
}

#[tokio::test]
async fn status_rejects_a_missing_or_unknown_token() {
    let (_herdr, service) = service().await;

    let (missing, _) = http_request(&service, "GET", "/v1/pair/status", None, None).await;
    let (unknown, body) = status(&service, &format!("purrdr_dt_{}", "0".repeat(64))).await;

    assert_eq!(missing, 401);
    assert_eq!(unknown, 401);
    assert_eq!(body["code"], "device_token_invalid");
}

#[tokio::test]
async fn pending_devices_do_not_show_up_in_the_paired_device_list() {
    let (_herdr, service) = service().await;
    pair_with_approval(&service, "待核准的手機").await;
    let mut client = TestClient::connect_with_token(&service, Some(&service.device_token)).await;
    client.request(json!({"type": "hello", "request_id": "r1", "protocol_version": 1})).await;

    let list = client.request(json!({"type": "devices.list", "request_id": "r2"})).await;

    let names: Vec<&str> = list["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|device| device["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["測試裝置"]);
}

// ---- seam 3:WebSocket(核准的裝置收事件、回答) ----

/// 0.58.0 的 app:認得新的錯誤碼(比 0.56.0 舊的 app 會被換成舊碼)。
fn hello() -> Value {
    json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"})
}

/// 已核准的裝置連線、握手並訂閱待核准;回傳 client 與訂閱結果。
async fn subscribed_approver(service: &TestHostService, device_token: &str) -> (TestClient, Value) {
    let mut client = TestClient::connect_with_token(service, Some(device_token)).await;
    client.request(hello()).await;
    let result = client
        .request(json!({"type": "device_approvals.subscribe", "request_id": "s1", "stream_id": "approvals-1"}))
        .await;
    (client, result)
}

fn answer(approval_id: &str, approve: bool, code: Option<&str>) -> Value {
    let mut message = json!({"type": "device_approval.answer", "request_id": "a1", "approval_id": approval_id, "approve": approve});
    if let Some(code) = code {
        message["verification_code"] = json!(code);
    }
    message
}

#[tokio::test]
async fn approver_sees_the_request_without_the_code_and_approves_by_typing_the_code_from_the_new_device() {
    let (_herdr, service) = service().await;
    let (mut approver, subscribed) = subscribed_approver(&service, &service.device_token).await;
    assert_eq!(subscribed["type"], "device_approvals.subscribe.result");
    assert_eq!(subscribed["pending"], json!([]));

    let (_, paired) = pair_with_approval(&service, "新手機").await;
    let device_token = paired["device_token"].as_str().unwrap();
    let code = paired["approval"]["verification_code"].as_str().unwrap();
    let opened = approver.receive().await;

    assert_eq!(opened["type"], "device_approval.opened");
    assert_eq!(opened["stream_id"], "approvals-1");
    assert_eq!(opened["approval"]["device_name"], "新手機");
    assert!(
        opened["approval"].get("verification_code").is_none(),
        "核准裝置不收驗證碼:碼只在新裝置畫面上，由使用者輸入"
    );
    assert!(!opened.to_string().contains(code), "事件裡任何地方都不含驗證碼");
    assert_eq!(opened["approval"]["read_only"], false);
    let approval_id = opened["approval"]["approval_id"].as_str().unwrap().to_owned();

    let result = approver.request(answer(&approval_id, true, Some(code))).await;
    assert_eq!(result["type"], "device_approval.answer.result");
    assert_eq!(result["outcome"], "approved");
    let closed = approver.receive().await;
    assert_eq!(closed["type"], "device_approval.closed");
    assert_eq!(closed["approval_id"], approval_id);
    assert_eq!(closed["outcome"], "approved");

    assert_eq!(status(&service, device_token).await.1["status"], "approved");
    let mut new_device = TestClient::connect_with_token(&service, Some(device_token)).await;
    assert_eq!(new_device.request(hello()).await["type"], "welcome");
}

#[tokio::test]
async fn pending_device_gets_the_same_approval_id_the_approver_sees_in_its_pair_response_and_status() {
    let (_herdr, service) = service().await;
    let (mut approver, _) = subscribed_approver(&service, &service.device_token).await;

    let (_, paired) = pair_with_approval(&service, "新手機").await;
    let opened = approver.receive().await;
    let approval_id = opened["approval"]["approval_id"].as_str().unwrap().to_owned();
    let device_token = paired["device_token"].as_str().unwrap();

    assert_eq!(paired["approval"]["approval_id"], approval_id.as_str(), "{paired}");
    let (_, polled) = status(&service, device_token).await;
    assert_eq!(polled["approval_id"], approval_id.as_str(), "{polled}");

    let code = paired["approval"]["verification_code"].as_str().unwrap();
    approver.request(answer(&approval_id, true, Some(code))).await;
    let (_, approved) = status(&service, device_token).await;
    assert_eq!(approved["status"], "approved");
    assert!(approved.get("approval_id").is_none(), "核准後不再帶 approval_id:{approved}");
}

#[tokio::test]
async fn denied_status_does_not_carry_the_approval_id() {
    let (_herdr, service) = service().await;
    let (mut approver, _) = subscribed_approver(&service, &service.device_token).await;

    let (_, paired) = pair_with_approval(&service, "新手機").await;
    let approval_id = approver.receive().await["approval"]["approval_id"].as_str().unwrap().to_owned();
    approver.request(answer(&approval_id, false, None)).await;

    let (_, denied) = status(&service, paired["device_token"].as_str().unwrap()).await;
    assert_eq!(denied["status"], "denied");
    assert!(denied.get("approval_id").is_none(), "{denied}");
}

#[tokio::test]
async fn subscribing_late_lists_the_requests_still_waiting() {
    let (_herdr, service) = service().await;
    let (_, paired) = pair_with_approval(&service, "先到的手機").await;

    let (_approver, subscribed) = subscribed_approver(&service, &service.device_token).await;

    let pending = subscribed["pending"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].get("verification_code").is_none(), "訂閱結果不帶驗證碼");
    assert!(!subscribed.to_string().contains(paired["approval"]["verification_code"].as_str().unwrap()));
}

#[tokio::test]
async fn approving_with_a_wrong_code_is_refused_and_the_request_keeps_waiting() {
    let (_herdr, service) = service().await;
    let (mut approver, _) = subscribed_approver(&service, &service.device_token).await;
    let (_, paired) = pair_with_approval(&service, "新手機").await;
    let opened = approver.receive().await;
    let approval_id = opened["approval"]["approval_id"].as_str().unwrap();
    let real = paired["approval"]["verification_code"].as_str().unwrap();
    let wrong = if real == "000000" { "000001" } else { "000000" };

    let refused = approver.request(answer(approval_id, true, Some(wrong))).await;
    let missing = approver.request(answer(approval_id, true, None)).await;

    assert_eq!(refused["code"], "device_approval_code_mismatch");
    assert_eq!(missing["code"], "invalid_message");
    assert_eq!(status(&service, paired["device_token"].as_str().unwrap()).await.1["status"], "pending");
    assert!(service.audit_log().contains("code_mismatch"));
}

#[tokio::test]
async fn too_many_wrong_codes_void_the_request_audit_it_and_tell_every_approver() {
    let (_herdr, service) = service().await;
    let (mut approver, _) = subscribed_approver(&service, &service.device_token).await;
    let (_, paired) = pair_with_approval(&service, "冒名的手機").await;
    let device_token = paired["device_token"].as_str().unwrap();
    let opened = approver.receive().await;
    let approval_id = opened["approval"]["approval_id"].as_str().unwrap();
    let real = paired["approval"]["verification_code"].as_str().unwrap();
    let wrong = if real == "000000" { "000001" } else { "000000" };

    for _ in 1..MAX_FAILED_APPROVAL_CODE_ATTEMPTS {
        assert_eq!(
            approver.request(answer(approval_id, true, Some(wrong))).await["code"],
            "device_approval_code_mismatch"
        );
    }
    let last = approver.request(answer(approval_id, true, Some(wrong))).await;
    let closed = approver.receive().await;
    let after = approver.request(answer(approval_id, true, Some(real))).await;

    assert_eq!(last["code"], "device_approval_closed");
    assert_eq!(last["code_attempts_exceeded"], true);
    assert_eq!(closed["type"], "device_approval.closed");
    assert_eq!(closed["outcome"], "denied");
    assert_eq!(after["code"], "device_approval_closed", "作廢後連對的碼也不行");
    assert_eq!(after.get("code_attempts_exceeded"), None, "只有作廢它的那一次");
    assert_eq!(status(&service, device_token).await.1["status"], "denied");
    assert!(service.audit_log().contains("code_attempts_exceeded"));
}

#[tokio::test]
async fn revoking_a_pending_device_tells_every_approver_it_is_closed() {
    let (_herdr, service) = service().await;
    let (mut approver, _) = subscribed_approver(&service, &service.device_token).await;
    let (_, paired) = pair_with_approval(&service, "要被撤銷的手機").await;
    let device_token = paired["device_token"].as_str().unwrap();
    let opened = approver.receive().await;
    let approval_id = opened["approval"]["approval_id"].as_str().unwrap();

    let result = approver
        .request(json!({"type": "devices.revoke", "request_id": "rv1", "device_id": approval_id}))
        .await;

    assert_eq!(result["type"], "devices.revoke.result", "{result}");
    let closed = approver.receive().await;
    assert_eq!(closed["type"], "device_approval.closed", "{closed}");
    assert_eq!(closed["outcome"], "denied");
    assert_eq!(status(&service, device_token).await.1["status"], "denied");
}

#[tokio::test]
async fn denying_makes_the_token_unusable_at_once() {
    let (_herdr, service) = service().await;
    let (mut approver, _) = subscribed_approver(&service, &service.device_token).await;
    let (_, paired) = pair_with_approval(&service, "陌生人的手機").await;
    let device_token = paired["device_token"].as_str().unwrap();
    let opened = approver.receive().await;
    let approval_id = opened["approval"]["approval_id"].as_str().unwrap();

    let result = approver.request(answer(approval_id, false, None)).await;

    assert_eq!(result["outcome"], "denied");
    assert_eq!(approver.receive().await["outcome"], "denied");
    assert_eq!(status(&service, device_token).await.1["status"], "denied");
    let mut stranger = TestClient::connect_with_token(&service, Some(device_token)).await;
    let rejected = stranger.request(hello()).await;
    assert_eq!(rejected["code"], "device_token_revoked");
    // 之後也不能再核准。
    let late = approver
        .request(answer(approval_id, true, paired["approval"]["verification_code"].as_str()))
        .await;
    assert_eq!(late["code"], "device_approval_closed");
}

#[tokio::test]
async fn unknown_approval_id_is_reported_as_closed() {
    let (_herdr, service) = service().await;
    let (mut approver, _) = subscribed_approver(&service, &service.device_token).await;

    let reply = approver.request(answer("no-such-id", false, None)).await;

    assert_eq!(reply["code"], "device_approval_closed");
}

#[tokio::test]
async fn read_only_device_cannot_subscribe_or_approve() {
    let (_herdr, service) = service().await;
    let read_only = service.pair_device("唯讀的 iPad", true);
    let (_, paired) = pair_with_approval(&service, "新手機").await;
    let device_token = paired["device_token"].as_str().unwrap();
    let approval_id = service.store().pending_approvals(SystemTime::now()).unwrap()[0].device_id.clone();
    let code = paired["approval"]["verification_code"].as_str().unwrap();

    let (mut client, subscribed) = subscribed_approver(&service, &read_only.device_token).await;
    let answered = client.request(answer(&approval_id, true, Some(code))).await;

    assert_eq!(subscribed["code"], "read_only_device");
    assert_eq!(answered["code"], "read_only_device");
    assert_eq!(status(&service, device_token).await.1["status"], "pending", "唯讀裝置核准不了");
    assert!(
        matches!(service.store().authenticate(device_token), Err(TokenRejection::PendingApproval(_))),
        "權杖仍不能用"
    );
}

#[tokio::test]
async fn expired_request_closes_for_approvers_and_the_token_dies() {
    let (_herdr, service) = service().await;
    let (mut approver, _) = subscribed_approver(&service, &service.device_token).await;
    // 11 分鐘前配對的待核准(直接寫裝置檔,模擬主機服務沒人理它)。
    let eleven_minutes_ago = SystemTime::now() - 11 * MINUTE;
    let stale = redeem(&service.store(), "沒人理的手機", false, eleven_minutes_ago);
    assert_eq!(stale.device.approval, Approval::Pending);

    // 裝置自己輪詢時，主機服務把它標成作廢並通知核准裝置。
    let (_, polled) = status(&service, &stale.device_token).await;
    let closed = approver.receive().await;

    assert_eq!(polled["status"], "expired");
    assert_eq!(closed["type"], "device_approval.closed");
    assert_eq!(closed["approval_id"], stale.device.device_id);
    assert_eq!(closed["outcome"], "expired");
    let mut client = TestClient::connect_with_token(&service, Some(&stale.device_token)).await;
    assert_eq!(client.request(hello()).await["code"], "device_token_revoked");
}

#[tokio::test]
async fn audit_log_records_pending_approved_denied_and_expired_with_who_decided() {
    let (_herdr, service) = service().await;
    let approver_id = service.store().authenticate(&service.device_token).unwrap().device_id;
    let (mut approver, _) = subscribed_approver(&service, &service.device_token).await;
    let (_, first) = pair_with_approval(&service, "會核准的手機").await;
    let first_opened = approver.receive().await;
    approver
        .request(answer(
            first_opened["approval"]["approval_id"].as_str().unwrap(),
            true,
            first["approval"]["verification_code"].as_str(),
        ))
        .await;
    approver.receive().await;
    pair_with_approval(&service, "會拒絕的手機").await;
    let second_opened = approver.receive().await;
    approver
        .request(answer(second_opened["approval"]["approval_id"].as_str().unwrap(), false, None))
        .await;
    approver.receive().await;
    let stale = redeem(&service.store(), "逾時的手機", false, SystemTime::now() - 11 * MINUTE);
    status(&service, &stale.device_token).await;

    let log = service.audit_log();
    let entries: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry["event"] == "device_approval")
        .collect();
    let results = |name: &str| -> Vec<(String, Option<String>)> {
        entries
            .iter()
            .filter(|entry| entry["device_name"] == name)
            .map(|entry| (entry["result"].as_str().unwrap().to_owned(), entry["by_device_id"].as_str().map(str::to_owned)))
            .collect()
    };

    assert_eq!(
        results("會核准的手機"),
        [("pending".to_owned(), None), ("approved".to_owned(), Some(approver_id.clone()))]
    );
    assert_eq!(
        results("會拒絕的手機"),
        [("pending".to_owned(), None), ("denied".to_owned(), Some(approver_id.clone()))]
    );
    assert_eq!(results("逾時的手機"), [("expired".to_owned(), None)]);
    assert!(!log.contains("verification_code"), "稽核不記驗證碼");
}

// ---- 推播:核准裝置不在線時 ----

mod push {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use purrdr_host_service::device_approval::ApprovalPush;
    use purrdr_host_service::update_push::PushTransport;
    use purrdr_relay_wire::https_pairing::AddressBinding;
    use purrdr_relay_wire::pairing_code::Nonce;
    use serde_json::Value;

    use super::*;
    use support::https_app::HttpsApp;
    use support::start_service_with_approval_push;

    const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<(String, Value)>>>);

    impl PushTransport for Recorder {
        fn post_json(&mut self, endpoint: &str, body: &str) -> Result<u16, String> {
            self.0.lock().unwrap().push((endpoint.to_owned(), serde_json::from_str(body).unwrap()));
            Ok(204)
        }
    }

    fn write_push_pairing(home: &Path, push_device_id: &str) {
        let directory = home.join(".purrdr").join(format!("push-{push_device_id}"));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("pairing"),
            format!("purrdr-push 1\nendpoint=https://{push_device_id}.example.test/v1/push\nkey={KEY}\n"),
        )
        .unwrap();
    }

    fn hostname() -> String {
        let output = std::process::Command::new("hostname").output().expect("hostname 指令");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    async fn start(home: &Path) -> (FakeHerdr, TestHostService, Recorder) {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let recorder = Recorder::default();
        let service = start_service_with_approval_push(herdr.socket.clone(), home.to_owned(), ApprovalPush::new(recorder.clone())).await;
        (herdr, service, recorder)
    }

    #[tokio::test]
    async fn offline_approver_is_notified_by_push_but_never_a_read_only_or_online_one() {
        let home = tempfile::tempdir().unwrap();
        let (_herdr, service, pushes) = start(home.path()).await;
        // 離線的核准裝置(start 預先配好的那支)、在線的核准裝置、唯讀裝置各有推播配對。
        let offline_id = service.store().authenticate(&service.device_token).unwrap().device_id;
        let online = service.pair_device("在線的平板", false);
        let read_only = service.pair_device("唯讀的平板", true);
        for (device, push_id) in [
            (&offline_id, "offline-phone"),
            (&online.device.device_id, "online-tablet"),
            (&read_only.device.device_id, "readonly-tablet"),
        ] {
            write_push_pairing(home.path(), push_id);
            service.store().set_push_device(device, Some(push_id)).unwrap();
        }
        let (_online_client, _) = subscribed_approver(&service, &online.device_token).await;

        let (status_code, paired) = pair_with_approval(&service, "新手機").await;

        assert_eq!(status_code, 200, "{paired}");
        let sent = pushes.0.lock().unwrap().clone();
        let endpoints: Vec<&str> = sent.iter().map(|(endpoint, _)| endpoint.as_str()).collect();
        assert_eq!(endpoints, ["https://offline-phone.example.test/v1/push"]);
        let body = &sent[0].1;
        assert_eq!(body["event"], "device_approval", "根層以 event 分流(raychiutw/purrdr.host#234)");
        assert!(body.get("status").is_none(), "不再送 status: device_approval");
        let mut fields: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
        fields.sort_unstable();
        assert_eq!(fields, ["event", "expiresAt", "key"], "只帶 event 與配對身分,不帶新裝置名稱等其他欄位");
        assert!(!body.to_string().contains("新手機"), "推播不帶新裝置名稱");
        assert!(!body.to_string().contains(&hostname()), "推播不帶主機名稱");
        assert_eq!(body["key"], KEY);
        assert!(body["expiresAt"].is_u64(), "推播有期限,過了就不必提醒");
        assert!(
            !body.to_string().contains(paired["approval"]["verification_code"].as_str().unwrap()),
            "推播不帶驗證碼"
        );
    }

    #[tokio::test]
    async fn an_approver_is_notified_from_a_host_without_herdr() {
        let home = tempfile::tempdir().unwrap();
        let recorder = Recorder::default();
        let service = start_service_with_approval_push(support::unique_socket(), home.path().to_owned(), ApprovalPush::new(recorder.clone())).await;
        let approver = service.store().authenticate(&service.device_token).unwrap();
        write_push_pairing(home.path(), "phone");
        service.store().set_push_device(&approver.device_id, Some("phone")).unwrap();

        let (status, paired) = pair_with_approval(&service, "新手機").await;

        assert_eq!(status, 200, "{paired}");
        let sent = recorder.0.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].1["event"], "device_approval");
    }

    /// 揭露寫進裝置檔、還沒通知核准者時主機服務就停了:重送揭露時補上,只推播一次。
    #[tokio::test]
    async fn a_reveal_nobody_was_told_about_is_announced_once_when_it_is_sent_again() {
        let home = tempfile::tempdir().unwrap();
        let (_herdr, service, pushes) = start(home.path()).await;
        let approver = service.store().authenticate(&service.device_token).unwrap();
        write_push_pairing(home.path(), "phone");
        service.store().set_push_device(&approver.device_id, Some("phone")).unwrap();
        let store = service.store();
        let address = "https://studio.example.ts.net";
        purrdr_host_service::https::set_public_ca(&service.state_path, address).unwrap();
        let app = HttpsApp::at(address, None, &service.pairing_code(false), [0x99; 32]);
        let (_, paired) = http_request(&service, "POST", "/v1/pair", None, Some(app.request("新手機"))).await;
        let token = paired["device_token"].as_str().unwrap();
        let (reveal, _) = app.answer(&paired["approval"]).unwrap();
        let nonce = Nonce::from_hex(reveal["device_nonce"].as_str().unwrap()).unwrap();
        let binding = AddressBinding::new(address, None).unwrap();
        store.reveal_over_https(token, Some(&nonce), &[binding], SystemTime::now()).unwrap();
        assert!(pushes.0.lock().unwrap().is_empty());

        for _ in 0..2 {
            let (status, _) = http_request(&service, "POST", "/v1/pair/reveal", Some(token), Some(reveal.clone())).await;
            assert_eq!(status, 200);
            assert_eq!(pushes.0.lock().unwrap().len(), 1);
        }
        let device_id = paired["device_id"].as_str().unwrap();
        assert!(!store.claim_announcement(device_id).unwrap(), "記在裝置檔,主機服務重新啟動也不重複");
    }

    #[tokio::test]
    async fn no_push_when_nobody_can_approve() {
        let home = tempfile::tempdir().unwrap();
        let (_herdr, service, pushes) = start(home.path()).await;
        let existing = service.store().authenticate(&service.device_token).unwrap();
        write_push_pairing(home.path(), "phone");
        service.store().set_push_device(&existing.device_id, Some("phone")).unwrap();
        service.store().revoke(&existing.device_id, SystemTime::now()).unwrap();

        let (status, _) = pair_with_approval(&service, "第一支").await;

        assert_eq!(status, 401);
        assert!(pushes.0.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn status_of_a_revoked_approved_device_is_refused_not_reported_as_approved() {
    let (_herdr, service) = service().await;
    let issued = service.pair_device("遺失的手機", false);
    service.store().revoke(&issued.device.device_id, SystemTime::now()).unwrap();

    let (status_code, body) = status(&service, &issued.device_token).await;

    assert_eq!(status_code, 401);
    assert_eq!(body["code"], "device_token_revoked");
}
