//! 驗證碼綁定連線,至少有一側走 HTTPS(ADR-0043):位址、公鑰或連線方式不同,算出的承諾與碼就不能互用。
//! 使用者的 app 是 `support::https_app` 照規格獨立寫的一份;走中繼時是真的 client。

use crate::support;

use serde_json::{Value, json};
use support::http_request;
use support::https_app::HttpsApp;
use support::relay_app::lowercase_hex;

use crate::relay_client::{Env, waiting};
use crate::relay_pairing_code_exchange::{DEVICE_NONCE, NewDevice};
use crate::relay_pairing_flow::Approver;
use crate::relay_pairing_link_binding::{OTHER_DEVICE, OtherHost, assert_other_device_is_not_approved, user_types};

const USER_NONCE: [u8; 32] = [0x55; 32];
const HOST: &str = "https://studio.example.ts.net";
const OTHER_HOST: &str = "https://another.example.net";

async fn post(env: &Env, path: &str, device_token: Option<&str>, body: Value) -> (u16, Value) {
    http_request(&env.service, "POST", path, device_token, Some(body)).await
}

/// 另一台裝置以 HTTPS 配對;回 (裝置權杖, 核准狀態)。
async fn other_device_pairs(env: &Env, request: Value) -> (String, Value) {
    let (status, body) = post(env, "/v1/pair", None, request).await;
    assert_eq!(status, 200, "{body}");
    (body["device_token"].as_str().unwrap().to_owned(), body["approval"].clone())
}

/// 另一台裝置走完揭露;回它自己的驗證碼。
async fn code_of_another_device(env: &Env, link: &str) -> String {
    let other_device = HttpsApp::open(link, DEVICE_NONCE);
    let (token, pending) = other_device_pairs(env, other_device.request(OTHER_DEVICE)).await;
    let (reveal, code) = other_device.answer(&pending).expect("主機回自己的亂數");
    assert_eq!(post(env, "/v1/pair/reveal", Some(&token), reveal).await.0, 200);
    code
}

fn connected_to(link: &str, address: &str) -> HttpsApp {
    let replaced = link.replace(HOST, address);
    assert_ne!(replaced, link);
    HttpsApp::open(&replaced, USER_NONCE)
}

/// app 收到帶這些欄位的待核准狀態時顯示的碼。
fn shown_by(user: &HttpsApp, fields: Value) -> Option<String> {
    let mut pending = json!({"status": "pending", "expires_at": "2030-01-01T00:00:00Z"});
    pending.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    user.answer(&pending).map(|(_, code)| code)
}

#[tokio::test]
async fn a_code_from_https_does_not_approve_a_device_pairing_over_the_relay() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let mut other_device = NewDevice::connect(&env, &link, OTHER_DEVICE).await;
    let (_, code) = other_device.commit().await;
    other_device.reveal().await;

    let user = connected_to(&link, OTHER_HOST);
    assert_eq!(shown_by(&user, json!({"verification_code": code})), None, "只顯示自己算的碼");
    let shown = shown_by(&user, json!({"verification_code": code, "host_nonce": lowercase_hex(&DEVICE_NONCE)})).unwrap();

    user_types(&env, &mut approver, &shown).await;
}

#[tokio::test]
async fn an_https_commitment_is_refused_over_the_relay() {
    let env = Env::start().await;
    let _approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let user = connected_to(&link, OTHER_HOST);
    let mut other_device = NewDevice::connect(&env, &link, OTHER_DEVICE).await;

    let pending = other_device.request(Some(&user.commitment())).await;
    let (reveal, _) = user.answer(&pending).unwrap();
    other_device
        .send(13, &json!({"v": 1, "device_nonce": reveal["device_nonce"]}).to_string())
        .await;

    assert_eq!(other_device.status().await["status"], "failed");
    assert_other_device_is_not_approved(&env);
}

#[tokio::test]
async fn a_code_from_the_relay_does_not_approve_a_device_pairing_over_https() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let code = code_of_another_device(&env, &link).await;

    let (mut pairing, mut other_host) = OtherHost::connected(&link).await;
    other_host
        .send_pending(json!({"verification_code": code, "host_nonce": lowercase_hex(&DEVICE_NONCE)}))
        .await;

    let shown = waiting(&mut pairing).await;
    user_types(&env, &mut approver, &shown).await;
}

#[tokio::test]
async fn a_relay_commitment_is_refused_over_https() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let (mut pairing, mut other_host) = OtherHost::connected(&link).await;

    let pairing_code = HttpsApp::open(&link, DEVICE_NONCE).pairing_code;
    let request = json!({"pairing_code": pairing_code, "device_name": OTHER_DEVICE, "device_approval": true, "commitment": other_host.request["commitment"]});
    let (token, pending) = other_device_pairs(&env, request).await;
    other_host.send_pending(json!({"host_nonce": pending["host_nonce"]})).await;
    let reveal = other_host.receive(13).await;
    let (status, refused) = post(&env, "/v1/pair/reveal", Some(&token), json!({"device_nonce": reveal["device_nonce"]})).await;

    assert_eq!(status, 400, "{refused}");
    let shown = waiting(&mut pairing).await;
    let answered = approver.answer(pending["approval_id"].as_str().unwrap(), true, Some(&shown)).await;
    assert_eq!(answered["message"], "this approval is closed or unknown", "{answered}");
    assert_other_device_is_not_approved(&env);
}

#[tokio::test]
async fn a_code_from_another_address_does_not_approve_the_device() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let code = code_of_another_device(&env, &link).await;

    let user = connected_to(&link, OTHER_HOST);
    let shown = shown_by(&user, json!({"verification_code": code, "host_nonce": lowercase_hex(&DEVICE_NONCE)})).unwrap();

    user_types(&env, &mut approver, &shown).await;
}

#[tokio::test]
async fn the_code_an_app_computes_only_approves_that_app() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let user = connected_to(&link, OTHER_HOST);
    let mut request = user.request(OTHER_DEVICE);
    request.as_object_mut().unwrap().remove("commitment");
    let (_, pending) = other_device_pairs(&env, request).await;
    let code = pending["verification_code"].as_str().expect("舊版 app 照舊拿到碼");

    assert_eq!(shown_by(&user, json!({"verification_code": code})), None, "只顯示自己算的碼");
    let shown = shown_by(&user, json!({"verification_code": code, "host_nonce": lowercase_hex(&DEVICE_NONCE)})).unwrap();

    user_types(&env, &mut approver, &shown).await;
}

/// 沒帶承諾的 app 照舊以主機給的碼核准。
#[tokio::test]
async fn a_device_without_a_commitment_is_still_approved_with_the_code_the_host_gives() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let pairing_code = HttpsApp::open(&link, DEVICE_NONCE).pairing_code;
    let request = json!({"pairing_code": pairing_code, "device_name": OTHER_DEVICE, "device_approval": true});
    let (_, pending) = other_device_pairs(&env, request).await;

    let shown = pending["verification_code"].as_str().unwrap();
    let answered = approver.answer(pending["approval_id"].as_str().unwrap(), true, Some(shown)).await;

    assert_eq!(answered["outcome"], "approved", "{answered}");
}

/// `user_of` 的 app 對別的位址或公鑰做的承諾,主機不接受。
async fn commitment_is_refused(user_of: impl Fn(&str) -> HttpsApp) {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;
    let user = user_of(&link);

    let (token, pending) = other_device_pairs(&env, user.request(OTHER_DEVICE)).await;
    assert!(pending["host_nonce"].is_string(), "主機回自己的亂數:{pending}");
    let (reveal, shown) = user.answer(&pending).unwrap();
    let (status, refused) = post(&env, "/v1/pair/reveal", Some(&token), reveal).await;

    assert_eq!((status, &refused["code"]), (400, &json!("invalid_message")), "{refused}");
    let answered = approver.answer(pending["approval_id"].as_str().unwrap(), true, Some(&shown)).await;
    assert_eq!(answered["message"], "this approval is closed or unknown", "{answered}");
    assert_other_device_is_not_approved(&env);
}

#[tokio::test]
async fn a_commitment_to_another_address_is_refused() {
    commitment_is_refused(|link| connected_to(link, OTHER_HOST)).await;
}

#[tokio::test]
async fn a_commitment_to_another_tls_key_is_refused() {
    commitment_is_refused(|link| {
        let other_key = "A".repeat(43);
        HttpsApp::open(&format!("{link}&tf={other_key}"), USER_NONCE)
    })
    .await;
}
