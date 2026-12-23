//! 主機橋接(raychiutw/purrdr.host#119,purrdr.ios#ADR-0018):app 以 SSH exec 執行 `purrdr-host-service bridge`,
//! stdin／stdout 接到 127.0.0.1 的主機服務，上面照跑同一份 WebSocket 協定。

use crate::support;
use crate::support::{HANG_LIMIT, quiet_window};

use std::time::{Duration, SystemTime};

use purrdr_host_service::running_service;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, recorded, spawn_bridge, start_service};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn hello(request_id: &str) -> Value {
    json!({"type": "hello", "request_id": request_id, "protocol_version": 1})
}

fn send_keys(request_id: &str) -> Value {
    json!({"type": "pane.send_keys", "request_id": request_id, "pane_id": "w1:p6", "keys": ["enter"]})
}

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("pane.send_keys", json!({"id": "", "result": {"type": "ok"}})),
    ])
    .await
}

/// 等橋接程序結束，回傳結束碼;`limit` 內沒結束就失敗。
async fn exit_code_within(bridge: &mut tokio::process::Child, limit: Duration) -> Option<i32> {
    tokio::time::timeout(limit, bridge.wait()).await.expect("橋接沒有結束").unwrap().code()
}

/// 沒人在聽的埠。
fn unused_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[tokio::test]
async fn bridge_carries_the_same_handshake_as_websocket() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect_through_bridge(&service, Some(&service.device_token)).await;

    let welcome = client.request(hello("r1")).await;

    assert_eq!(welcome["type"], "welcome");
    assert_eq!(welcome["host_service_version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn bridge_finds_the_port_in_the_running_service_record() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let record_directory = tempfile::tempdir().unwrap();
    running_service::write(record_directory.path(), service.local_addr().port()).unwrap();
    let state_directory = record_directory.path().to_string_lossy().into_owned();
    let (bridge, byte_stream) = spawn_bridge(&["--state-dir", &state_directory]);
    let mut client = TestClient::handshake(&service, Some(&service.device_token), byte_stream, Some(bridge)).await;

    let welcome = client.request(hello("r1")).await;

    assert_eq!(welcome["type"], "welcome");
}

#[tokio::test]
async fn read_only_device_over_the_bridge_still_cannot_write() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let read_only = service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_through_bridge(&service, Some(&read_only.device_token)).await;
    client.request(hello("r1")).await;

    let reply = client.request(send_keys("r2")).await;

    assert_eq!(reply["code"], "read_only_device");
    assert_eq!(herdr.methods(), ["ping"]);
}

#[tokio::test]
async fn revoked_device_is_disconnected_and_the_bridge_exits() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let issued = service.pair_device("遺失的手機", false);
    let mut client = TestClient::connect_through_bridge(&service, Some(&issued.device_token)).await;
    client.request(hello("r1")).await;

    service.store().revoke(&issued.device.device_id, SystemTime::now()).unwrap();
    let reply = client.request(json!({"type": "agents.list", "request_id": "r2"})).await;

    assert_eq!(reply["code"], "device_token_revoked");
    assert_eq!(client.closed().await, Some((4401, "device_token_revoked".to_owned())));
    // 再讀一次讓 client 回 close;stdin 仍開著，主機服務關掉 TCP 後橋接要自己結束。
    client.read_for(quiet_window(Duration::from_millis(200))).await;
    let mut bridge = client.bridge.take().unwrap();
    assert_eq!(exit_code_within(&mut bridge, Duration::from_secs(3)).await, Some(0));
}

#[tokio::test]
async fn a_device_that_revokes_itself_over_the_bridge_gets_the_result_a_normal_close_and_the_bridge_exits() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let issued = service.pair_device("要刪除主機的手機", false);
    let mut client = TestClient::connect_through_bridge(&service, Some(&issued.device_token)).await;
    client.request(hello("r1")).await;

    let reply = client.request(json!({"type": "device.revoke_self", "request_id": "r2"})).await;
    let close = client.closed().await;

    assert_eq!(
        reply,
        json!({"type": "device.revoke_self.result", "request_id": "r2", "device_id": issued.device.device_id})
    );
    assert_eq!(close.map(|(code, _)| code), Some(1000));
    assert!(service.store().authenticate(&issued.device_token).is_err(), "權杖已撤銷");
    // 再讀一次讓 client 回 close;主機服務關掉 TCP 後橋接要自己結束。
    client.read_for(quiet_window(Duration::from_millis(200))).await;
    let mut bridge = client.bridge.take().unwrap();
    assert_eq!(exit_code_within(&mut bridge, Duration::from_secs(3)).await, Some(0));
}

#[tokio::test]
async fn bridge_exits_as_soon_as_the_app_closes_its_end() {
    let herdr = herdr().await;
    let service = start_service(herdr.socket.clone()).await;
    let port = service.local_addr().port().to_string();
    let mut bridge = tokio::process::Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .args(["bridge", "--port", &port])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    drop(bridge.stdin.take());

    assert_eq!(exit_code_within(&mut bridge, Duration::from_secs(3)).await, Some(0));
}

#[tokio::test]
async fn bridge_exits_when_the_app_closes_even_if_the_other_side_stays_open() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port().to_string();
    let (held_connection, accepted) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (connection, _) = silent.accept().await.unwrap();
        let _ = held_connection.send(connection);
    });
    let mut bridge = tokio::process::Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .args(["bridge", "--port", &port])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let _connection_kept_open = accepted.await.unwrap();

    drop(bridge.stdin.take());

    assert_eq!(exit_code_within(&mut bridge, Duration::from_secs(3)).await, Some(0));
}

#[tokio::test]
async fn bridge_reports_clearly_when_the_host_service_is_not_running() {
    let port = unused_port().to_string();
    let bridge = tokio::process::Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .args(["bridge", "--port", &port])
        .stdin(std::process::Stdio::piped())
        .output();

    let output = tokio::time::timeout(HANG_LIMIT, bridge).await.expect("橋接沒有結束").unwrap();

    let message = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{message}");
    assert!(output.stdout.is_empty(), "stdout 是 WebSocket 通道，錯誤只能寫 stderr");
    assert!(message.contains("host service is not running"), "{message}");
    assert!(message.contains(&format!("127.0.0.1:{port}")), "{message}");
}

#[tokio::test]
async fn bridge_without_a_running_service_record_reports_the_host_service_is_not_running() {
    let empty_state_directory = tempfile::tempdir().unwrap();
    let state_directory = empty_state_directory.path().to_string_lossy().into_owned();
    let bridge = tokio::process::Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .args(["bridge", "--state-dir", &state_directory])
        .stdin(std::process::Stdio::piped())
        .output();

    let output = tokio::time::timeout(HANG_LIMIT, bridge).await.expect("橋接沒有結束").unwrap();

    let message = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{message}");
    assert!(message.contains("host service is not running (no running.json"), "{message}");
}

#[tokio::test]
async fn bridge_passes_every_byte_value_through_unchanged() {
    let echo = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = echo.local_addr().unwrap().port().to_string();
    tokio::spawn(async move {
        let (mut connection, _) = echo.accept().await.unwrap();
        let (mut reader, mut writer) = connection.split();
        let _ = tokio::io::copy(&mut reader, &mut writer).await;
    });
    // 不吃本機真實的主機服務資料夾(那裡有橋接權杖時才會走標記請求標頭的路徑)。
    let state = tempfile::tempdir().unwrap();
    let (_bridge, mut byte_stream) = spawn_bridge(&["--port", &port, "--state-dir", &state.path().to_string_lossy()]);
    let every_byte: Vec<u8> = (0..=255u8).chain(*b"\r\n\x1a\x00\r\r\n\n").collect();

    byte_stream.write_all(&every_byte).await.unwrap();
    let mut echoed = vec![0u8; every_byte.len()];
    tokio::time::timeout(HANG_LIMIT, byte_stream.read_exact(&mut echoed))
        .await
        .expect("等回聲逾時")
        .unwrap();

    assert_eq!(echoed, every_byte);
}

#[tokio::test]
async fn bridge_rejects_unknown_arguments() {
    let bridge = tokio::process::Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"))
        .args(["bridge", "--host", "example.com"])
        .stdin(std::process::Stdio::piped())
        .output();

    let output = tokio::time::timeout(HANG_LIMIT, bridge).await.expect("橋接沒有結束").unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}
