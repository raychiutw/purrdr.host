//! SSH 登入後自動換裝置權杖(raychiutw/purrdr.host#119,purrdr.ios#ADR-0018):app 以 SSH exec 執行
//! `purrdr-host-service ssh-pair`,stdin 送 `SshPairRequest`,stdout 收 `PairResponse`;不必掃 QR code。

use crate::support;

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, recorded, start_service};

/// 執行 `ssh-pair --state-dir <資料夾>`,stdin 寫入 `request` 後關閉。
fn ssh_pair(state_directory: &Path, request: &str) -> Output {
    let mut pairing = Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .arg("ssh-pair")
        .arg("--state-dir")
        .arg(state_directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    pairing.stdin.take().unwrap().write_all(request.as_bytes()).unwrap();
    pairing.wait_with_output().unwrap()
}

fn printed_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("stdout 不是 JSON({error}):{}", String::from_utf8_lossy(&output.stdout)))
}

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("pane.send_keys", json!({"id": "", "result": {"type": "ok"}})),
    ])
    .await
}

#[tokio::test]
async fn ssh_pair_issues_a_device_token_the_bridge_accepts() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;

    let output = ssh_pair(&service.state_path, r#"{"device_name": "Ray 的 iPhone"}"#);

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let issued = printed_json(&output);
    assert_eq!(issued["read_only"], false);
    let device_token = issued["device_token"].as_str().unwrap();
    let mut client = TestClient::connect_through_bridge(&service, Some(device_token)).await;
    let welcome = client.request(json!({"type": "hello", "request_id": "r1", "protocol_version": 1})).await;
    assert_eq!(welcome["type"], "welcome");
    let paired = service.store().devices().unwrap();
    let device = paired.iter().find(|device| device.device_id == issued["device_id"]).expect("裝置已存檔");
    assert_eq!(device.name, "Ray 的 iPhone");
    assert!(device.last_connected_at.is_some());
    let list = client.request(json!({"type": "devices.list", "request_id": "r2"})).await;
    let devices = list["devices"].as_array().unwrap();
    let listed = devices.iter().find(|device| device["device_id"] == issued["device_id"]).unwrap();
    assert_eq!(listed["authorized_transport"], "ssh");
    assert!(service.audit_log().contains(r#""event":"paired_over_ssh""#), "{}", service.audit_log());
}

#[tokio::test]
async fn ssh_pair_on_a_host_with_an_approved_device_opens_no_approval_request() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;

    let output = ssh_pair(&service.state_path, r#"{"device_name": "Ray 的 iPhone"}"#);

    let issued = printed_json(&output);
    assert!(issued.get("approval").is_none(), "SSH 換到的權杖立刻可用,沒有待核准:{issued}");
    let mut approver = TestClient::connect_with_token(&service, Some(&service.device_token)).await;
    approver
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
        .await;
    let subscribed = approver
        .request(json!({"type": "device_approvals.subscribe", "request_id": "s1", "stream_id": "approvals-1"}))
        .await;
    assert_eq!(subscribed["pending"], json!([]), "{subscribed}");
}

#[tokio::test]
async fn ssh_pair_can_issue_a_read_only_device() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;

    let output = ssh_pair(&service.state_path, r#"{"device_name": "借出的 iPad", "read_only": true}"#);

    let issued = printed_json(&output);
    assert_eq!(issued["read_only"], true);
    let mut client = TestClient::connect_through_bridge(&service, issued["device_token"].as_str()).await;
    client.request(json!({"type": "hello", "request_id": "r1", "protocol_version": 1})).await;
    let reply = client
        .request(json!({"type": "pane.send_keys", "request_id": "r2", "pane_id": "w1:p6", "keys": ["enter"]}))
        .await;
    assert_eq!(reply["code"], "read_only_device");
}

#[tokio::test]
async fn ssh_pair_strips_control_characters_from_the_device_name() {
    let service = start_service(support::unique_socket()).await;

    let output = ssh_pair(&service.state_path, "{\"device_name\": \"  \\u001b[31mRay\\u0007 \"}\n");

    let issued = printed_json(&output);
    let paired = service.store().devices().unwrap();
    let device = paired.iter().find(|device| device.device_id == issued["device_id"]).unwrap();
    assert_eq!(device.name, "[31mRay");
}

#[tokio::test]
async fn ssh_pair_rejects_a_request_that_is_not_json_and_adds_no_device() {
    let service = start_service(support::unique_socket()).await;
    let devices_before = service.store().devices().unwrap();

    let output = ssh_pair(&service.state_path, "Ray 的 iPhone");

    assert_eq!(output.status.code(), Some(2));
    let rejected = printed_json(&output);
    assert_eq!(rejected["type"], "error");
    assert_eq!(rejected["code"], "invalid_message");
    assert_eq!(service.store().devices().unwrap(), devices_before);
}

#[test]
fn ssh_pair_rejects_unknown_arguments() {
    let output = Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .args(["ssh-pair", "--name", "Ray"])
        .stdin(Stdio::null())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}
