//! HTTPS 配對的驗證碼由雙方各自算出(ADR-0043):`POST /v1/pair` 帶承諾、主機回亂數、`POST /v1/pair/reveal` 揭露,之後才進入待核准。
//! app 這一側是 `support::https_app` 照規格獨立寫的一份。

use crate::support;

use std::time::{Duration, SystemTime};

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use serde_json::{Value, json};
#[cfg(unix)]
use support::HANG_LIMIT;
use support::https_app::HttpsApp;
use support::{FakeHerdr, TestClient, TestHostService, http_request, recorded, start_service};

use crate::relay_pairing_flow::Approver;

const ADDRESS: &str = "https://studio.example.ts.net";
const DEVICE_NONCE: [u8; 32] = [0x99; 32];

async fn service() -> (FakeHerdr, TestHostService) {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    (herdr, service)
}

/// 主機上 `purrdr pair` 印出的連結。
fn link(service: &TestHostService, address: &str) -> String {
    let state = service.state_path.to_string_lossy().into_owned();
    let arguments = ["pair", "--address", address, "--state-dir", &state].map(str::to_owned);
    let output = management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now()).unwrap();
    output.lines().find_map(|line| line.strip_prefix("  Link:         ")).unwrap().to_owned()
}

async fn post(service: &TestHostService, path: &str, device_token: Option<&str>, body: Value) -> (u16, Value) {
    http_request(service, "POST", path, device_token, Some(body)).await
}

async fn status_of(service: &TestHostService, device_token: &str) -> Value {
    http_request(service, "GET", "/v1/pair/status", Some(device_token), None).await.1
}

/// 送出承諾,回(裝置權杖, 核准狀態)。
async fn commit(service: &TestHostService, app: &HttpsApp) -> (String, Value) {
    let (status, body) = post(service, "/v1/pair", None, app.request("Ray 的 iPhone")).await;
    assert_eq!(status, 200, "{body}");
    (body["device_token"].as_str().unwrap().to_owned(), body["approval"].clone())
}

fn audited(service: &TestHostService, name: &str, value: &str) -> usize {
    let log = service.audit_log();
    let events = log.lines().map(|line| serde_json::from_str::<Value>(line).unwrap());
    events.filter(|event| event[name] == value).count()
}

/// 揭露並由已核准的裝置輸入 app 算出的碼,新權杖就能用。
async fn pairs_and_connects(service: &TestHostService, app: &HttpsApp) {
    let mut approver = Approver::connect(service).await;
    let (token, pending) = commit(service, app).await;
    let (reveal, code) = app.answer(&pending).expect("主機回自己的亂數");
    let (status, revealed) = post(service, "/v1/pair/reveal", Some(&token), reveal).await;
    assert_eq!((status, &revealed["status"]), (200, &json!("pending")), "{revealed}");
    let approval_id = approver.opened().await;
    assert_eq!(pending["approval_id"], approval_id);
    let answered = approver.answer(&approval_id, true, Some(&code)).await;
    assert_eq!(answered["outcome"], "approved", "{answered}");
    assert_eq!(status_of(service, &token).await["status"], "approved");
    let mut client = TestClient::connect_with_token(service, Some(&token)).await;
    let welcome = client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    assert_eq!((&welcome["type"], &welcome["read_only"]), (&json!("welcome"), &json!(false)));
}

#[tokio::test]
async fn the_code_both_sides_compute_gets_the_device_approved() {
    let (_herdr, service) = service().await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);

    pairs_and_connects(&service, &app).await;
}

#[tokio::test]
async fn the_code_and_the_nonces_never_reach_the_app_again_or_the_audit_log() {
    let (_herdr, service) = service().await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    let (token, pending) = commit(&service, &app).await;
    let (reveal, code) = app.answer(&pending).unwrap();
    let (_, revealed) = post(&service, "/v1/pair/reveal", Some(&token), reveal.clone()).await;

    for answer in [&pending, &revealed, &status_of(&service, &token).await] {
        assert_eq!(answer.get("verification_code"), None, "{answer}");
    }
    let log = service.audit_log();
    for secret in [&code, reveal["device_nonce"].as_str().unwrap(), pending["host_nonce"].as_str().unwrap()] {
        assert!(!log.contains(secret), "{log}");
    }
}

#[tokio::test]
async fn an_address_typed_by_hand_pairs_when_it_is_one_the_host_uses() {
    let (_herdr, service) = service().await;
    purrdr_host_service::https::set(&service.state_path, "https://203.0.113.5:47821", 0).unwrap();
    let fingerprint = purrdr_host_service::https::tls_fingerprint(&service.state_path).unwrap().unwrap();
    let code = service.pairing_code(false);

    let app = HttpsApp::at("https://203.0.113.5:47821/", Some(&fingerprint), &code, DEVICE_NONCE);

    pairs_and_connects(&service, &app).await;
}

#[tokio::test]
async fn every_address_of_the_host_pairs_and_a_removed_one_does_not() {
    use purrdr_host_service::https;

    let (_herdr, service) = service().await;
    let state = &service.state_path;
    https::set(state, "https://192.168.1.20:47821", 0).unwrap();
    https::set(state, "https://203.0.113.5:47821", 0).unwrap();
    https::set_public_ca(state, "https://purrdr.example.com").unwrap();
    let fingerprint = https::tls_fingerprint(state).unwrap().unwrap();
    let addresses = [
        ("https://192.168.1.20:47821", Some(fingerprint.as_str())),
        ("https://203.0.113.5:47821", Some(fingerprint.as_str())),
        ("https://purrdr.example.com", None),
    ];
    for (address, pinned) in addresses {
        let app = HttpsApp::at(address, pinned, &service.pairing_code(false), DEVICE_NONCE);
        pairs_and_connects(&service, &app).await;
    }

    for (address, pinned) in addresses {
        https::remove(state, address).unwrap();

        let app = HttpsApp::at(address, pinned, &service.pairing_code(false), DEVICE_NONCE);
        let (token, pending) = commit(&service, &app).await;
        let (reveal, _) = app.answer(&pending).unwrap();
        assert_eq!(post(&service, "/v1/pair/reveal", Some(&token), reveal).await.0, 400, "{address}");
        assert_eq!(status_of(&service, &token).await["status"], "denied", "{address}");
    }
}

#[tokio::test]
async fn a_code_issued_for_an_address_stops_working_once_the_address_is_removed() {
    use purrdr_host_service::https;

    let (_herdr, service) = service().await;
    let state = &service.state_path;
    let addresses = ["https://192.168.1.20:47821", "https://purrdr.example.com"];
    https::set(state, addresses[0], 0).unwrap();
    https::set_public_ca(state, addresses[1]).unwrap();
    for address in addresses {
        let app = HttpsApp::open(&link(&service, address), DEVICE_NONCE);
        https::remove(state, address).unwrap();

        let (token, pending) = commit(&service, &app).await;
        let (reveal, _) = app.answer(&pending).unwrap();
        let (status, refused) = post(&service, "/v1/pair/reveal", Some(&token), reveal).await;

        assert_eq!((status, &refused["code"]), (400, &json!("invalid_message")), "{address}: {refused}");
        assert_eq!(status_of(&service, &token).await["status"], "denied", "{address}");
    }
}

#[tokio::test]
async fn an_address_the_host_never_published_is_refused_without_reaching_the_approvers() {
    let (_herdr, service) = service().await;
    let shown = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    for (address, tls_fingerprint) in [
        ("https://other.example.ts.net", None),
        ("https://studio.example.ts.net:8443", None),
        (ADDRESS, Some("A".repeat(43))),
    ] {
        let code = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE).pairing_code;
        let app = HttpsApp::at(address, tls_fingerprint.as_deref(), &code, DEVICE_NONCE);
        let (token, pending) = commit(&service, &app).await;
        let (reveal, _) = app.answer(&pending).unwrap();

        let (status, refused) = post(&service, "/v1/pair/reveal", Some(&token), reveal).await;

        assert_eq!((status, &refused["code"]), (400, &json!("invalid_message")), "{address}: {refused}");
        assert_eq!(status_of(&service, &token).await["status"], "denied", "{address}");
    }
    assert_eq!(audited(&service, "reason", "pairing_reveal_mismatch"), 3);
    let stored = std::fs::read_to_string(service.state_path.join("devices.json")).unwrap();
    assert!(!stored.contains("commitment") && !stored.contains("host_nonce"), "作廢之後不留:{stored}");
    drop(shown);
}

#[tokio::test]
async fn an_address_the_host_no_longer_uses_is_refused() {
    let (_herdr, service) = service().await;
    purrdr_host_service::https::set_public_ca(&service.state_path, "https://old.example.com").unwrap();
    std::fs::write(
        service.state_path.join("tailscale.json"),
        json!({"https_port": 443, "port": 47820, "https_address": "https://old.example.ts.net"}).to_string(),
    )
    .unwrap();
    std::fs::write(service.state_path.join("config.json"), json!({"https_address": ADDRESS}).to_string()).unwrap();
    for address in ["https://old.example.ts.net", "https://old.example.com"] {
        let app = HttpsApp::at(address, None, &service.pairing_code(false), DEVICE_NONCE);
        let (token, pending) = commit(&service, &app).await;
        let (reveal, _) = app.answer(&pending).unwrap();

        let (status, refused) = post(&service, "/v1/pair/reveal", Some(&token), reveal).await;

        assert_eq!((status, &refused["code"]), (400, &json!("invalid_message")), "{address}: {refused}");
    }
    let app = HttpsApp::at(ADDRESS, None, &service.pairing_code(false), DEVICE_NONCE);
    pairs_and_connects(&service, &app).await;
}

#[tokio::test]
async fn nothing_can_be_approved_before_the_reveal() {
    let (_herdr, service) = service().await;
    let mut approver = Approver::connect(&service).await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    let (token, pending) = commit(&service, &app).await;
    let (_, code) = app.answer(&pending).unwrap();

    for guess in [code.as_str(), "", "000000"] {
        let answered = approver.answer(pending["approval_id"].as_str().unwrap(), true, Some(guess)).await;
        assert_eq!(answered["message"], "this approval is closed or unknown", "{answered}");
    }

    assert!(service.store().pending_approvals(SystemTime::now()).unwrap().is_empty());
    assert_eq!(status_of(&service, &token).await["status"], "pending");
}

#[tokio::test]
async fn revealing_the_same_nonce_again_changes_nothing_but_another_one_ends_the_pairing() {
    let (_herdr, service) = service().await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    let (token, pending) = commit(&service, &app).await;
    let (reveal, _) = app.answer(&pending).unwrap();
    for _ in 0..2 {
        assert_eq!(post(&service, "/v1/pair/reveal", Some(&token), reveal.clone()).await.0, 200);
    }
    assert_eq!(service.store().pending_approvals(SystemTime::now()).unwrap().len(), 1);

    let (status, _) = post(&service, "/v1/pair/reveal", Some(&token), json!({"device_nonce": "11".repeat(32)})).await;

    assert_eq!(status, 400);
    assert!(service.store().pending_approvals(SystemTime::now()).unwrap().is_empty());
    let (status, ended) = post(&service, "/v1/pair/reveal", Some(&token), reveal).await;
    assert_eq!((status, &ended["status"]), (200, &json!("denied")), "{ended}");
}

#[tokio::test]
async fn a_malformed_commitment_or_reveal_is_refused() {
    let (_herdr, service) = service().await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    let good = app.request("Ray 的 iPhone");
    for commitment in [Value::Null, json!(""), json!("ab"), json!("AB".repeat(32)), json!(7)] {
        let mut request = good.clone();
        request["commitment"] = commitment.clone();
        let (status, body) = post(&service, "/v1/pair", None, request).await;
        assert_eq!((status, &body["code"]), (400, &json!("invalid_message")), "{commitment}");
    }
    let mut without_approval = good.clone();
    without_approval.as_object_mut().unwrap().remove("device_approval");
    assert_eq!(post(&service, "/v1/pair", None, without_approval).await.0, 400);

    for reveal in [json!({}), json!({"device_nonce": null}), json!({"device_nonce": "ab"})] {
        let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
        let (token, _) = commit(&service, &app).await;
        assert_eq!(post(&service, "/v1/pair/reveal", Some(&token), reveal.clone()).await.0, 400, "{reveal}");
        assert_eq!(status_of(&service, &token).await["status"], "denied", "{reveal}");
    }
    assert!(service.store().pending_approvals(SystemTime::now()).unwrap().is_empty());
}

#[tokio::test]
async fn only_a_device_that_committed_can_reveal() {
    let (_herdr, service) = service().await;
    let reveal = json!({"device_nonce": "99".repeat(32)});
    let code = service.pairing_code(false);
    let old_app = json!({"pairing_code": code, "device_name": "舊 app", "device_approval": true});
    let (_, paired) = post(&service, "/v1/pair", None, old_app).await;
    let token = paired["device_token"].as_str().unwrap();
    let shown = paired["approval"]["verification_code"].clone();

    assert_eq!(post(&service, "/v1/pair/reveal", Some(token), reveal.clone()).await.0, 400);
    assert_eq!(status_of(&service, token).await["verification_code"], shown, "舊 app 的待核准不受影響");
    let (status, _) = post(&service, "/v1/pair/reveal", None, reveal.clone()).await;
    assert_eq!(status, 401);
    let unknown = format!("purrdr_dt_{}", "0".repeat(64));
    assert_eq!(post(&service, "/v1/pair/reveal", Some(&unknown), reveal).await.0, 401);
}

#[tokio::test]
async fn a_device_that_does_not_reveal_in_time_is_cancelled() {
    let (_herdr, service) = service().await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    commit(&service, &app).await;
    let store = service.store();

    assert!(store.cancel_unrevealed(SystemTime::now()).unwrap().is_empty());
    let cancelled = store.cancel_unrevealed(SystemTime::now() + Duration::from_secs(31)).unwrap();

    assert_eq!(cancelled.len(), 1);
}

/// 開始揭露之後,app 沒等回應就斷線:請求已經被主機丟掉,揭露才寫進裝置檔。
#[cfg(unix)]
async fn reveal_and_hang_up(service: &TestHostService, token: &str, reveal: &Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // 主機揭露時會讀的設定檔換成 FIFO:打得開寫入端,就是主機正在處理揭露,而且會等到這裡放開。
    let config = service.state_path.join("config.json");
    let _ = std::fs::remove_file(&config);
    assert!(std::process::Command::new("mkfifo").arg(&config).status().unwrap().success());
    let body = reveal.to_string();
    let head = format!(
        "POST /v1/pair/reveal HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(service.local_addr()).await.unwrap();
    stream.write_all(format!("{head}{body}").as_bytes()).await.unwrap();
    let path = config.clone();
    let opening = tokio::task::spawn_blocking(move || std::fs::OpenOptions::new().write(true).open(path));
    let held = tokio::time::timeout(HANG_LIMIT, opening).await.unwrap().unwrap().unwrap();
    std::fs::remove_file(&config).unwrap();
    stream.shutdown().await.unwrap();
    let mut response = Vec::new();
    let _ = tokio::time::timeout(HANG_LIMIT, stream.read_to_end(&mut response)).await.unwrap();
    assert!(response.is_empty(), "還沒回應就斷線");
    drop(held);
}

#[cfg(unix)]
#[tokio::test]
async fn an_app_that_hangs_up_during_the_reveal_is_still_put_before_the_approvers_once() {
    let (_herdr, service) = service().await;
    let mut approver = Approver::connect(&service).await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    let (token, pending) = commit(&service, &app).await;
    let (reveal, _) = app.answer(&pending).unwrap();

    reveal_and_hang_up(&service, &token, &reveal).await;

    assert_eq!(pending["approval_id"], approver.opened().await);
    assert_eq!(post(&service, "/v1/pair/reveal", Some(&token), reveal).await.0, 200);
    let next = approver.ask(json!({"type": "devices.list", "request_id": "l"})).await;
    assert_eq!(next["type"], "devices.list.result", "同一筆只通知一次:{next}");
}

async fn revoke(service: &TestHostService, token: &str) -> (u16, Value) {
    http_request(service, "POST", "/v1/revoke", Some(token), None).await
}

#[tokio::test]
async fn a_device_that_leaves_before_revealing_cancels_only_its_own_request() {
    let (_herdr, service) = service().await;
    let mut approver = Approver::connect(&service).await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    let (leaving, pending) = commit(&service, &app).await;
    let (reveal, _) = app.answer(&pending).unwrap();
    let (staying, _) = commit(&service, &HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE)).await;

    assert_eq!(revoke(&service, &leaving).await, (204, Value::Null));

    assert_eq!(status_of(&service, &leaving).await["status"], "denied");
    assert_eq!(status_of(&service, &staying).await["status"], "pending");
    assert_eq!(audited(&service, "result", "cancelled"), 1);
    let (status, late) = post(&service, "/v1/pair/reveal", Some(&leaving), reveal).await;
    assert_eq!((status, &late["status"]), (200, &json!("denied")), "{late}");
    let (status, again) = revoke(&service, &leaving).await;
    assert_eq!((status, &again["code"]), (401, &json!("device_token_revoked")), "{again}");
    let next = approver.ask(json!({"type": "devices.list", "request_id": "l"})).await;
    assert_eq!(next["type"], "devices.list.result", "沒看過的請求不必通知關閉:{next}");
}

#[tokio::test]
async fn a_device_that_leaves_while_waiting_closes_its_request_and_cannot_be_approved() {
    let (_herdr, service) = service().await;
    let mut approver = Approver::connect(&service).await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    let (token, pending) = commit(&service, &app).await;
    let (reveal, code) = app.answer(&pending).unwrap();
    post(&service, "/v1/pair/reveal", Some(&token), reveal).await;
    let approval_id = approver.opened().await;

    assert_eq!(revoke(&service, &token).await.0, 204);

    assert_eq!(approver.closed().await, approval_id);
    let answered = approver.answer(&approval_id, true, Some(&code)).await;
    assert_eq!(answered["message"], "this approval is closed or unknown", "{answered}");
    assert_eq!(status_of(&service, &token).await["status"], "denied");
    assert_eq!(audited(&service, "result", "cancelled"), 1);
}

/// 改寫裝置檔,同別的行程一樣先鎖住。
fn rewrite_devices(service: &TestHostService, change: impl Fn(&mut serde_json::Map<String, Value>)) {
    let lock = std::fs::OpenOptions::new().write(true).open(service.state_path.join("devices.lock")).unwrap();
    lock.lock().unwrap();
    let path = service.state_path.join("devices.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for device in state["devices"].as_array_mut().unwrap() {
        change(device.as_object_mut().unwrap());
    }
    let temporary = service.state_path.join("devices.json.tmp");
    std::fs::write(&temporary, state.to_string()).unwrap();
    std::fs::rename(temporary, path).unwrap();
}

/// 更新前就開著的配對畫面:不認得承諾,重寫裝置檔時丟掉它。
fn older_process_rewrites(service: &TestHostService) {
    rewrite_devices(service, |device| {
        device.remove("https_commitment");
    });
}

fn stored_commitments(service: &TestHostService) -> usize {
    let stored = std::fs::read_to_string(service.state_path.join("devices.json")).unwrap();
    stored.matches("https_commitment").count()
}

#[tokio::test]
async fn a_pairing_screen_left_open_across_an_update_does_not_break_the_pairing() {
    let (_herdr, service) = service().await;
    let mut approver = Approver::connect(&service).await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    let (token, pending) = commit(&service, &app).await;
    let (reveal, code) = app.answer(&pending).unwrap();

    for _ in 0..2 {
        older_process_rewrites(&service);
        let (status, revealed) = post(&service, "/v1/pair/reveal", Some(&token), reveal.clone()).await;
        assert_eq!((status, &revealed["status"]), (200, &json!("pending")), "{revealed}");
    }
    older_process_rewrites(&service);

    assert_eq!(status_of(&service, &token).await.get("verification_code"), None);
    let approval_id = approver_sees(&mut approver, &pending).await;
    let answered = approver.answer(&approval_id, true, Some(&code)).await;
    assert_eq!(answered["outcome"], "approved", "{answered}");
}

async fn approver_sees(approver: &mut Approver, pending: &Value) -> String {
    let approval_id = approver.opened().await;
    assert_eq!(pending["approval_id"], approval_id);
    approval_id
}

#[tokio::test]
async fn an_older_process_cannot_keep_a_finished_pairing_open() {
    let (_herdr, service) = service().await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    let (token, pending) = commit(&service, &app).await;
    let (reveal, _) = app.answer(&pending).unwrap();
    assert_eq!(revoke(&service, &token).await.0, 204);

    older_process_rewrites(&service);

    let (status, ended) = post(&service, "/v1/pair/reveal", Some(&token), reveal).await;
    assert_eq!((status, &ended["status"]), (200, &json!("denied")), "{ended}");
}

#[tokio::test]
async fn requests_with_unknown_tokens_do_not_hold_up_a_pairing_in_progress() {
    const FLOOD: usize = 60;
    let (_herdr, service) = service().await;
    let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
    let (token, pending) = commit(&service, &app).await;
    let (reveal, _) = app.answer(&pending).unwrap();
    let unknown = format!("purrdr_dt_{}", "0".repeat(64));
    for _ in 0..4 {
        assert_eq!(post(&service, "/v1/pair/reveal", Some(&unknown), reveal.clone()).await.0, 401);
    }

    let mut others = futures_util::stream::FuturesUnordered::new();
    for _ in 0..FLOOD {
        others.push(post(&service, "/v1/pair/reveal", Some(&unknown), reveal.clone()));
    }
    let mut refused = 0;
    while refused < FLOOD / 2 {
        let (status, _) = futures_util::StreamExt::next(&mut others).await.unwrap();
        refused += usize::from(status == 429);
    }

    for _ in 0..2 {
        let (status, revealed) = post(&service, "/v1/pair/reveal", Some(&token), reveal.clone()).await;
        assert_eq!((status, &revealed["status"]), (200, &json!("pending")), "{revealed}");
    }
}

#[tokio::test]
async fn a_finished_pairing_leaves_no_commitment_behind() {
    let (_herdr, service) = service().await;
    let mut approver = Approver::connect(&service).await;
    for ending in ["approved", "denied", "guessed"] {
        let app = HttpsApp::open(&link(&service, ADDRESS), DEVICE_NONCE);
        let (token, pending) = commit(&service, &app).await;
        let (reveal, code) = app.answer(&pending).unwrap();
        post(&service, "/v1/pair/reveal", Some(&token), reveal).await;
        let approval_id = approver_sees(&mut approver, &pending).await;
        assert_eq!(stored_commitments(&service), 1, "{ending}");
        match ending {
            "approved" => {
                approver.answer(&approval_id, true, Some(&code)).await;
            }
            "denied" => {
                approver.answer(&approval_id, false, None).await;
            }
            _ => {
                let wrong = if code == "000000" { "000001" } else { "000000" };
                for _ in 0..5 {
                    approver.answer(&approval_id, true, Some(wrong)).await;
                }
            }
        }

        assert_eq!(stored_commitments(&service), 0, "{ending}");
        let expected = if ending == "approved" { "approved" } else { "denied" };
        assert_eq!(status_of(&service, &token).await["status"], expected, "{ending}");
    }
}

#[tokio::test]
async fn commitments_left_by_an_earlier_version_are_removed() {
    let (_herdr, service) = service().await;
    let issued = service.pair_device("以前配對的 iPhone", false);
    rewrite_devices(&service, |device| {
        device.insert(
            "https_commitment".to_owned(),
            json!({"commitment": "ab".repeat(32), "host_nonce": "cd".repeat(32), "reveal_by": 1, "announced": true}),
        );
    });
    assert_ne!(stored_commitments(&service), 0);

    service.store().record_connection(&issued.device.device_id, SystemTime::now()).unwrap();

    assert_eq!(stored_commitments(&service), 0);
}
