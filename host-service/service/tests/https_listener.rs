//! 主機服務的 TLS 對外監聽(raychiutw/purrdr.host#421、ADR-0036):以釘公鑰指紋的 rustls 用戶端連線,
//! 驗證握手、`hello`、配對、本機路由 404、橋接標頭不受理、沒設定不監聽、重啟指紋不變、`set` 後重新載入。

use crate::support;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustls::DigitallySignedStruct;
use rustls::SignatureScheme;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_https};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// 憑證 DER 裡的 SubjectPublicKeyInfo(整段 TLV)。只走到需要的欄位,不驗證其他內容。
fn subject_public_key_info(certificate: &[u8]) -> &[u8] {
    fn element(bytes: &[u8]) -> (&[u8], &[u8], &[u8]) {
        let length_byte = bytes[1] as usize;
        let (header, length) = if length_byte < 0x80 {
            (2, length_byte)
        } else {
            let count = length_byte & 0x7f;
            (2 + count, bytes[2..2 + count].iter().fold(0usize, |total, byte| (total << 8) | *byte as usize))
        };
        (&bytes[..header + length], &bytes[header..header + length], &bytes[header + length..])
    }
    let (_, certificate_body, _) = element(certificate);
    let (_, tbs_body, _) = element(certificate_body);
    let mut rest = tbs_body;
    if rest[0] == 0xa0 {
        rest = element(rest).2;
    }
    // serialNumber、signature、issuer、validity、subject
    for _ in 0..5 {
        rest = element(rest).2;
    }
    element(rest).0
}

fn pinned_fingerprint_of(certificate: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(subject_public_key_info(certificate)))
}

/// 只認 SPKI 指紋對得上的伺服器憑證(app 的釘選行為)。
#[derive(Debug)]
struct PinnedFingerprint {
    expected: String,
}

impl ServerCertVerifier for PinnedFingerprint {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if pinned_fingerprint_of(end_entity) == self.expected {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("TLS fingerprint mismatch".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            signed,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            signed,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
    }
}

async fn connect(address: SocketAddr, expected_fingerprint: &str) -> std::io::Result<TlsStream<TcpStream>> {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedFingerprint {
            expected: expected_fingerprint.to_owned(),
        }))
        .with_no_client_auth();
    let tcp = TcpStream::connect(address).await?;
    TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("203.0.113.5").unwrap(), tcp)
        .await
}

/// 以釘指紋的 TLS 連線送一個 HTTP/1.1 請求,回傳狀態碼與本文。
async fn https_request(address: SocketAddr, fingerprint: &str, method: &str, path: &str, headers: &str, body: Option<Value>) -> (u16, Value) {
    let mut stream = connect(address, fingerprint).await.expect("TLS 握手");
    let body = body.map(|body| body.to_string()).unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    let response = String::from_utf8(response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").expect("HTTP 回應有標頭");
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::String(body.to_owned())))
}

async fn websocket(address: SocketAddr, fingerprint: &str, device_token: &str, extra_header: Option<(&'static str, &str)>) -> TestClient {
    let stream = connect(address, fingerprint).await.expect("TLS 握手");
    let mut request = format!("ws://{address}/v1/ws").into_client_request().unwrap();
    request.headers_mut().insert("authorization", format!("Bearer {device_token}").parse().unwrap());
    if let Some((name, value)) = extra_header {
        request.headers_mut().insert(name, value.parse().unwrap());
    }
    let (socket, _) = tokio_tungstenite::client_async(request, Box::new(stream) as Box<dyn support::ByteStream>)
        .await
        .expect("WebSocket 升級");
    TestClient::from_stream(socket)
}

struct Started {
    _herdr: FakeHerdr,
    service: TestHostService,
    state: tempfile::TempDir,
}

async fn start(configured: bool) -> Started {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let state = tempfile::tempdir().unwrap();
    if configured {
        purrdr_host_service::https::set(state.path(), "https://203.0.113.5:47821", 0).unwrap();
    }
    let service = start_service_with_https(herdr.socket.clone(), state.path().to_owned()).await;
    Started { _herdr: herdr, service, state }
}

fn fingerprint(state: &Path) -> String {
    purrdr_host_service::https::tls_fingerprint(state).unwrap().expect("有 TLS 指紋")
}

#[tokio::test]
async fn a_client_pinning_the_fingerprint_completes_the_handshake_pairing_and_hello() {
    let started = start(true).await;
    let address = started.service.service.wait_for_https_listener().await[0];
    let fingerprint = fingerprint(started.state.path());
    let code = started.service.pairing_code(false);

    let (status, paired) = https_request(
        address,
        &fingerprint,
        "POST",
        "/v1/pair",
        "",
        Some(json!({"pairing_code": code, "device_name": "iPhone", "device_approval": true})),
    )
    .await;

    assert_eq!(status, 200, "{paired}");
    let device_token = paired["device_token"].as_str().unwrap();
    let mut client = websocket(address, &fingerprint, &started.service.device_token, None).await;
    let welcome = client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    let (status, _) = https_request(
        address,
        &fingerprint,
        "GET",
        "/v1/pair/status",
        &format!("Authorization: Bearer {device_token}\r\n"),
        None,
    )
    .await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn the_published_fingerprint_is_the_sha256_of_the_served_certificates_public_key() {
    let started = start(true).await;
    let address = started.service.service.wait_for_https_listener().await[0];
    let expected = fingerprint(started.state.path());

    let stream = connect(address, &expected).await.unwrap();

    let served = stream.get_ref().1.peer_certificates().unwrap()[0].clone();
    assert_eq!(pinned_fingerprint_of(&served), expected);
}

#[tokio::test]
async fn a_client_pinning_another_fingerprint_fails_the_tls_handshake() {
    let started = start(true).await;
    let address = started.service.service.wait_for_https_listener().await[0];

    let wrong = URL_SAFE_NO_PAD.encode(Sha256::digest(b"another key"));

    assert!(connect(address, &wrong).await.is_err());
}

#[tokio::test]
async fn local_only_routes_answer_404_over_tls() {
    let started = start(true).await;
    let address = started.service.service.wait_for_https_listener().await[0];
    let fingerprint = fingerprint(started.state.path());
    let hook_token = std::fs::read_to_string(started.state.path().join("hook-token")).unwrap();
    let bearer = format!("Authorization: Bearer {}\r\n", hook_token.trim());

    for path in ["/v1/hook", "/v1/hook/permission", "/v1/hook/antigravity"] {
        let (status, _) = https_request(address, &fingerprint, "POST", path, &bearer, Some(json!({}))).await;
        assert_eq!(status, 404, "{path}");
    }
    let (status, _) = https_request(address, &fingerprint, "GET", "/nothing-here", "", None).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn the_bridge_header_is_not_honoured_on_the_tls_listener() {
    let started = start(true).await;
    let address = started.service.service.wait_for_https_listener().await[0];
    let fingerprint = fingerprint(started.state.path());
    let bridge_token = std::fs::read_to_string(started.state.path().join("bridge-token")).unwrap();

    let mut client = websocket(
        address,
        &fingerprint,
        &started.service.device_token,
        Some(("x-purrdr-bridge", bridge_token.trim())),
    )
    .await;
    client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;

    let transports: Vec<String> = started
        .service
        .audit_log()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["event"] == "connected")
        .map(|event| event["transport"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(transports, ["https"]);
}

#[tokio::test]
async fn nothing_listens_externally_without_an_https_setting() {
    let started = start(false).await;

    assert!(started.service.service.https_addresses().is_empty());
    assert!(!started.state.path().join("https.json").exists());
}

#[tokio::test]
async fn the_fingerprint_is_the_same_after_a_restart() {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let state = tempfile::tempdir().unwrap();
    purrdr_host_service::https::set(state.path(), "https://203.0.113.5", 0).unwrap();
    let first = start_service_with_https(herdr.socket.clone(), state.path().to_owned()).await;
    let first_address = first.service.wait_for_https_listener().await[0];
    let served_before = connect(first_address, &fingerprint(state.path()))
        .await
        .unwrap()
        .get_ref()
        .1
        .peer_certificates()
        .unwrap()[0]
        .clone();
    drop(first);

    let second = start_service_with_https(herdr.socket.clone(), state.path().to_owned()).await;
    let second_address = second.service.wait_for_https_listener().await[0];
    let served_after = connect(second_address, &fingerprint(state.path()))
        .await
        .unwrap()
        .get_ref()
        .1
        .peer_certificates()
        .unwrap()[0]
        .clone();

    assert_eq!(pinned_fingerprint_of(&served_before), pinned_fingerprint_of(&served_after));
}

#[tokio::test]
async fn setting_the_address_while_the_service_runs_starts_the_listener() {
    let started = start(false).await;
    assert!(started.service.service.https_addresses().is_empty());

    purrdr_host_service::https::set(started.state.path(), "https://203.0.113.5", 0).unwrap();

    let address = started.service.service.wait_for_https_listener().await[0];
    let (status, _) = https_request(address, &fingerprint(started.state.path()), "GET", "/v1/pair/status", "", None).await;
    assert_eq!(status, 401, "未驗證的請求走到路由:沒有權杖是 401");
}

#[tokio::test]
async fn rotating_the_key_switches_the_running_listener_without_a_restart() {
    let started = start(true).await;
    started.service.service.wait_for_https_listener().await;
    let old_fingerprint = fingerprint(started.state.path());

    let outcome = purrdr_host_service::https::rotate(started.state.path()).unwrap();

    assert_ne!(outcome.fingerprint, old_fingerprint);
    // 測試埠是 0,換金鑰重開監聽會換一個埠,所以每輪重讀目前的綁定位址。
    let switched = async {
        loop {
            if let Some(current) = started.service.service.https_addresses().first().copied()
                && connect(current, &outcome.fingerprint).await.is_ok()
            {
                return current;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    let address = tokio::time::timeout(std::time::Duration::from_secs(10), switched)
        .await
        .expect("新指紋的用戶端要連得上");
    assert!(connect(address, &old_fingerprint).await.is_err(), "舊指紋的用戶端要失敗");
}

#[tokio::test]
async fn turning_https_off_while_the_service_runs_stops_the_listener() {
    let started = start(true).await;
    started.service.service.wait_for_https_listener().await;

    purrdr_host_service::https::off(started.state.path()).unwrap();

    let stopped = async {
        while !started.service.service.https_addresses().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), stopped).await.expect("監聽要停");
}
