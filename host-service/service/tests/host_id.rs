//! 主機 ID(raychiutw/purrdr.host#120):第一次啟動產生的隨機值，存在主機服務資料夾，app 用它認出同一台主機。

use crate::support;

use std::path::Path;

use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, http_request, recorded, start_file_service};

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await
}

async fn service_in(herdr: &FakeHerdr, state_directory: &Path) -> TestHostService {
    start_file_service(
        herdr.socket.clone(),
        FileServiceOptions {
            transcripts: Default::default(),
            temporary_directory: None,
            state_directory: Some(state_directory.to_owned()),
        },
    )
    .await
}

async fn welcome(service: &TestHostService) -> Value {
    let mut client = TestClient::connect(service).await;
    client.request(json!({"type": "hello", "request_id": "r1", "protocol_version": 1})).await
}

#[tokio::test]
async fn welcome_carries_the_same_host_id_after_the_service_restarts() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();
    let first_run = service_in(&herdr, state_directory.path()).await;
    let first_host_id = welcome(&first_run).await["host_id"].clone();
    drop(first_run);

    let second_run = service_in(&herdr, state_directory.path()).await;
    let second_host_id = welcome(&second_run).await["host_id"].clone();

    assert!(first_host_id.as_str().is_some_and(|host_id| host_id.len() == 32), "{first_host_id}");
    assert_eq!(second_host_id, first_host_id);
}

#[tokio::test]
async fn first_start_saves_the_host_id_where_only_the_owner_can_read_it() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();

    let service = service_in(&herdr, state_directory.path()).await;

    let saved = std::fs::read_to_string(state_directory.path().join("host-id")).unwrap();
    assert_eq!(welcome(&service).await["host_id"], saved.trim());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(state_directory.path().join("host-id")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn two_hosts_get_different_host_ids() {
    let herdr = herdr().await;
    let first_directory = tempfile::tempdir().unwrap();
    let second_directory = tempfile::tempdir().unwrap();

    let first_host = service_in(&herdr, first_directory.path()).await;
    let second_host = service_in(&herdr, second_directory.path()).await;

    assert_ne!(welcome(&first_host).await["host_id"], welcome(&second_host).await["host_id"]);
}

#[tokio::test]
async fn host_id_does_not_open_a_connection_as_a_device_token() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();
    let service = service_in(&herdr, state_directory.path()).await;
    let host_id = welcome(&service).await["host_id"].as_str().unwrap().to_owned();
    let methods_before = herdr.methods().len();

    for device_token in [host_id.clone(), format!("purrdr_dt_{host_id}")] {
        let mut client = TestClient::connect_with_token(&service, Some(&device_token)).await;
        client.try_send(json!({"type": "hello", "request_id": "r2", "protocol_version": 1})).await;
        let reply = client.receive().await;

        assert_eq!(reply["code"], "device_token_invalid", "{device_token}");
        assert_eq!(client.closed().await, Some((4401, "device_token_invalid".to_owned())));
    }
    assert_eq!(herdr.methods().len(), methods_before);
}

#[tokio::test]
async fn host_id_is_not_accepted_as_a_pairing_code() {
    let herdr = herdr().await;
    let state_directory = tempfile::tempdir().unwrap();
    let service = service_in(&herdr, state_directory.path()).await;
    service.pairing_code(false);
    let host_id = welcome(&service).await["host_id"].as_str().unwrap().to_owned();

    let (status, body) = http_request(
        &service,
        "POST",
        "/v1/pair",
        None,
        Some(json!({"pairing_code": host_id, "device_name": "猜到主機 ID 的人"})),
    )
    .await;

    assert_eq!(status, 401, "{body}");
    assert!(body.get("device_token").is_none(), "{body}");
}
