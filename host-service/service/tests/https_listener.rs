//! 主機服務的 TLS 對外監聽(raychiutw/purrdr.host#421、ADR-0036):以釘公鑰指紋的 rustls 用戶端連線,
//! 驗證握手、`hello`、配對、本機路由 404、橋接標頭不受理、沒設定不監聽、重啟指紋不變、`set` 後重新載入。

use crate::support;
use crate::support::HANG_LIMIT;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use purrdr_host_service::device_store::ApprovalDecision;
use purrdr_host_service::https::{HelloClock, HttpsOptions};
use purrdr_host_service::rate_limit::{AttemptLimiterConfig, FailureBudgetConfig};
use rustls::DigitallySignedStruct;
use rustls::SignatureScheme;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::{Duration, SystemTime};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_https, start_service_with_https_options};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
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
    handshake(TcpStream::connect(address).await?, expected_fingerprint).await
}

/// 在已建立的 TCP 連線上做 TLS 握手(釘指紋)。
async fn handshake(tcp: TcpStream, expected_fingerprint: &str) -> std::io::Result<TlsStream<TcpStream>> {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedFingerprint {
            expected: expected_fingerprint.to_owned(),
        }))
        .with_no_client_auth();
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

/// 對外監聽也開放揭露;綁定的是連結帶的位址與 app 釘選的指紋(ADR-0043)。
#[tokio::test]
async fn an_app_reveals_over_the_tls_listener_and_gets_its_own_code_approved() {
    let started = start(true).await;
    let listener = started.service.service.wait_for_https_listener().await[0];
    let fingerprint = fingerprint(started.state.path());
    let mut approver = crate::relay_pairing_flow::Approver::connect(&started.service).await;
    let state = started.state.path().to_string_lossy().into_owned();
    let output = purrdr_host_service::management::run(
        &["pair", "--state-dir", &state].map(str::to_owned),
        purrdr_host_service::herdr_socket::Platform::current(),
        &purrdr_host_service::herdr_socket::SocketEnvironment::default(),
        std::time::SystemTime::now(),
    )
    .unwrap();
    let link = output.lines().find_map(|line| line.strip_prefix("  Link:         ")).unwrap();
    let app = crate::support::https_app::HttpsApp::open(link, [0x99; 32]);
    let (_, paired) = https_request(listener, &fingerprint, "POST", "/v1/pair", "", Some(app.request("iPhone"))).await;
    let (reveal, code) = app.answer(&paired["approval"]).unwrap();
    let authorization = format!("Authorization: Bearer {}\r\n", paired["device_token"].as_str().unwrap());

    let (status, _) = https_request(listener, &fingerprint, "POST", "/v1/pair/reveal", &authorization, Some(reveal)).await;

    assert_eq!(status, 200);
    let approval_id = approver.opened().await;
    assert_eq!(approver.answer(&approval_id, true, Some(&code)).await["outcome"], "approved");
}

#[tokio::test]
async fn pairing_through_the_tls_listener_is_https_even_with_the_real_bridge_token() {
    let started = start(true).await;
    let address = started.service.service.wait_for_https_listener().await[0];
    let fingerprint = fingerprint(started.state.path());
    let bridge_token = std::fs::read_to_string(started.state.path().join("bridge-token")).unwrap();
    let code = started.service.pairing_code(false);
    let app = crate::support::https_app::HttpsApp::at("https://203.0.113.5:47821", Some(&fingerprint), &code, [0x99; 32]);

    let bridge_header = format!("X-Purrdr-Bridge: {}\r\n", bridge_token.trim());
    let (_, paired) = https_request(address, &fingerprint, "POST", "/v1/pair", &bridge_header, Some(app.request("iPhone"))).await;
    let device_token = paired["device_token"].as_str().unwrap();
    let (reveal, verification_code) = app.answer(&paired["approval"]).unwrap();
    let headers = format!("Authorization: Bearer {device_token}\r\n{bridge_header}");
    https_request(address, &fingerprint, "POST", "/v1/pair/reveal", &headers, Some(reveal)).await;
    let approval = ApprovalDecision::Approve { verification_code };
    let approved = started
        .service
        .store()
        .answer_approval(paired["device_id"].as_str().unwrap(), &approval, SystemTime::now());
    assert!(approved.is_ok(), "{approved:?}");

    let mut client = websocket(address, &fingerprint, device_token, None).await;
    client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    let list = client.request(json!({"type": "devices.list", "request_id": "l"})).await;
    let listed = list["devices"].as_array().unwrap().iter().find(|device| device["current"] == true).unwrap();
    assert_eq!(listed["authorized_transport"], "https", "{list}");
    assert!(listed["last_connected_at"].is_string(), "{list}");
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

// ---- #423:對外監聽的防護(hello 時限、依來源 IP 限速、連線上限、稽核來源 IP) ----

/// `hello` 時限的虛擬長度;時間由 [`ManualClock`] 推進,與機器快慢無關。
const HELLO_AFTER: Duration = Duration::from_secs(10);

/// 手動推進的 `hello` 時鐘:接受連線時定下到期的虛擬時間,`advance` 到那裡才到期。
struct ManualClock {
    now: watch::Sender<Duration>,
    accepted: mpsc::UnboundedReceiver<()>,
}

impl ManualClock {
    fn new() -> (HelloClock, ManualClock) {
        let now = watch::Sender::new(Duration::ZERO);
        let (started, accepted) = mpsc::unbounded_channel();
        let source = now.clone();
        let clock = HelloClock(Arc::new(move |timeout| {
            let mut now = source.subscribe();
            let due = *now.borrow() + timeout;
            let _ = started.send(());
            Box::pin(async move {
                let _ = now.wait_for(|now| *now >= due).await;
            })
        }));
        (clock, ManualClock { now, accepted })
    }

    /// 等伺服器接受下一條連線(時限從這一刻起算)。
    async fn accepted(&mut self) {
        self.accepted.recv().await.expect("監聽還在");
    }

    fn advance(&self, by: Duration) {
        self.now.send_modify(|now| *now += by);
    }
}

async fn start_with_manual_clock() -> (Started, ManualClock, SocketAddr) {
    let (hello_clock, clock) = ManualClock::new();
    let started = start_with_options(HttpsOptions {
        hello_timeout: HELLO_AFTER,
        hello_clock,
        ..loopback_options()
    })
    .await;
    let address = started.service.service.wait_for_https_listener().await[0];
    (started, clock, address)
}

async fn start_with_options(options: HttpsOptions) -> Started {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let state = tempfile::tempdir().unwrap();
    purrdr_host_service::https::set(state.path(), "https://203.0.113.5:47821", 0).unwrap();
    let service = start_service_with_https_options(herdr.socket.clone(), state.path().to_owned(), options).await;
    Started { _herdr: herdr, service, state }
}

fn loopback_options() -> HttpsOptions {
    HttpsOptions {
        bind: vec![Ipv4Addr::LOCALHOST.into()],
        reload_interval: Duration::from_millis(50),
        ..Default::default()
    }
}

#[test]
fn the_default_protections_are_ten_seconds_and_sixty_four_connections() {
    let defaults = HttpsOptions::default();

    assert_eq!(defaults.hello_timeout, Duration::from_secs(10));
    assert_eq!(defaults.max_connections, 64);
}

#[tokio::test]
async fn a_connection_that_sends_no_hello_is_closed_after_the_deadline() {
    let (started, mut clock, address) = start_with_manual_clock().await;
    let mut silent = connect(address, &fingerprint(started.state.path())).await.unwrap();
    clock.accepted().await;
    // 用戶端的握手比伺服器早完成;伺服器收到用戶端的 Finished 後才送 TLS 1.3 的 session ticket。
    // 看得到它(只偷看、不讀走)代表伺服器握手已完成,推進時鐘走的是「沒有 hello」而不是握手逾時。
    let arrived = tokio::time::timeout(HANG_LIMIT, silent.get_ref().0.peek(&mut [0_u8; 1])).await;
    assert_eq!(arrived.expect("伺服器沒有送 session ticket").unwrap(), 1);

    clock.advance(HELLO_AFTER);

    assert!(closed_within(&mut silent, HANG_LIMIT).await, "沒有 hello 的連線沒有在時限後被關閉");
}

#[tokio::test]
async fn a_connection_that_said_hello_is_still_open_after_the_deadline() {
    let (started, mut clock, address) = start_with_manual_clock().await;
    let mut client = websocket(address, &fingerprint(started.state.path()), &started.service.device_token, None).await;
    clock.accepted().await;
    client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;

    clock.advance(HELLO_AFTER * 2);

    let reply = client.request(json!({"type": "hello", "request_id": "h2", "protocol_version": 1})).await;
    assert_eq!(reply["request_id"], "h2");
}

/// 讀一則 HTTP/1.1 回應(依 Content-Length),連線保持開著。
async fn read_keep_alive_response(stream: &mut TlsStream<TcpStream>) -> u16 {
    let mut received = Vec::new();
    let mut byte = [0u8; 1];
    while !received.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).await.expect("連線被關閉");
        received.push(byte[0]);
    }
    let head = String::from_utf8(received).unwrap();
    let length: usize = head
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|value| value.trim().parse().unwrap())
        })
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).await.unwrap();
    head.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// 等伺服器關閉連線(讀到結尾或錯誤);`limit` 內沒關回 false。
async fn closed_within<S: tokio::io::AsyncRead + Unpin>(stream: &mut S, limit: Duration) -> bool {
    let mut received = Vec::new();
    tokio::time::timeout(limit, stream.read_to_end(&mut received)).await.is_ok()
}

#[tokio::test]
async fn a_connection_that_only_sent_unauthenticated_requests_is_closed_at_the_deadline() {
    let (started, mut clock, address) = start_with_manual_clock().await;
    let mut stream = connect(address, &fingerprint(started.state.path())).await.unwrap();
    clock.accepted().await;
    let pairing = r#"{"pairing_code":"000000","device_name":"iPhone"}"#;
    let pair = format!(
        "POST /v1/pair HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{pairing}",
        pairing.len()
    );
    stream.write_all(pair.as_bytes()).await.unwrap();
    assert_eq!(read_keep_alive_response(&mut stream).await, 401);
    let status = "GET /v1/pair/status HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer not-a-device-token\r\n\r\n";
    stream.write_all(status.as_bytes()).await.unwrap();
    assert_eq!(read_keep_alive_response(&mut stream).await, 401);

    clock.advance(HELLO_AFTER);

    assert!(closed_within(&mut stream, HANG_LIMIT).await, "未驗證的請求不能讓連線躲過 hello 時限");
}

#[tokio::test]
async fn the_hello_deadline_counts_from_the_tcp_accept_and_includes_the_tls_handshake() {
    let (started, mut clock, address) = start_with_manual_clock().await;
    let tcp = TcpStream::connect(address).await.unwrap();
    clock.accepted().await;
    clock.advance(HELLO_AFTER / 2);
    let mut tls = handshake(tcp, &fingerprint(started.state.path())).await.expect("時限內完成握手");
    // 有回應代表伺服器端的握手已完成,之後的推進落在握手之後。
    let status = "GET /v1/pair/status HTTP/1.1\r\nHost: localhost\r\n\r\n";
    tls.write_all(status.as_bytes()).await.unwrap();
    assert_eq!(read_keep_alive_response(&mut tls).await, 401);

    // 從接受 TCP 起剛好滿時限;若握手後重新起算,還要再一個 HELLO_AFTER / 2。
    clock.advance(HELLO_AFTER / 2);

    assert!(closed_within(&mut tls, HANG_LIMIT).await, "時限沒有從接受 TCP 起算");
}

/// 這台機器能不能綁 `::1`(有些 CI／容器沒有 IPv6 回送)。
fn ipv6_loopback_available() -> bool {
    std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_ok()
}

#[tokio::test]
async fn one_source_ip_cannot_hold_more_than_its_share_of_the_connection_slots() {
    let with_ipv6 = ipv6_loopback_available();
    if !with_ipv6 {
        eprintln!("這台機器無法綁定 ::1,略過「另一個來源仍連得上」的部分");
    }
    let mut bind = vec![Ipv4Addr::LOCALHOST.into()];
    if with_ipv6 {
        bind.push(Ipv6Addr::LOCALHOST.into());
    }
    let started = start_with_options(HttpsOptions {
        bind,
        // 比 `HANG_LIMIT` 長:超過上限的連線若沒被直接關閉,不能靠 hello 時限蒙混。
        hello_timeout: Duration::from_secs(3600),
        max_connections: 4,
        max_connections_per_source: 2,
        ..loopback_options()
    })
    .await;
    let addresses = started.service.service.wait_for_https_listener().await;
    let from_first_ip = addresses[0];
    // 只連 TCP、不握手:模擬故意拖住握手的來源。
    let _held = [
        TcpStream::connect(from_first_ip).await.unwrap(),
        TcpStream::connect(from_first_ip).await.unwrap(),
    ];

    let mut over_its_share = TcpStream::connect(from_first_ip).await.unwrap();

    assert!(closed_within(&mut over_its_share, HANG_LIMIT).await, "同一個來源超過上限的連線要直接關閉");
    if with_ipv6 {
        let from_second_ip = addresses[1];
        assert!(connect(from_second_ip, &fingerprint(started.state.path())).await.is_ok(), "另一個來源仍連得上");
    }
}

#[tokio::test]
async fn wrong_pairing_codes_spread_over_source_ips_share_one_budget() {
    if !ipv6_loopback_available() {
        eprintln!("這台機器無法綁定 ::1,略過(需要兩個來源 IP)");
        return;
    }
    let started = start_with_options(HttpsOptions {
        bind: vec![Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()],
        pairing_failure_budget: FailureBudgetConfig {
            max_failures: 2,
            window: Duration::from_secs(600),
        },
        ..loopback_options()
    })
    .await;
    let addresses = started.service.service.wait_for_https_listener().await;
    let fingerprint = fingerprint(started.state.path());
    let wrong_code = || Some(json!({"pairing_code": "000000", "device_name": "iPhone"}));

    let (first, _) = https_request(addresses[0], &fingerprint, "POST", "/v1/pair", "", wrong_code()).await;
    let (second, _) = https_request(addresses[1], &fingerprint, "POST", "/v1/pair", "", wrong_code()).await;
    let (third, _) = https_request(addresses[0], &fingerprint, "POST", "/v1/pair", "", wrong_code()).await;

    assert_eq!([first, second, third], [401, 401, 429], "每個來源都還沒被限速,但合計的錯誤額度用完了");
}

#[tokio::test]
async fn an_app_that_must_be_updated_is_refused_without_using_up_the_wrong_code_budget() {
    let started = start_with_options(HttpsOptions {
        pairing_failure_budget: FailureBudgetConfig {
            max_failures: 1,
            window: Duration::from_secs(600),
        },
        ..loopback_options()
    })
    .await;
    let address = started.service.service.wait_for_https_listener().await[0];
    let fingerprint = fingerprint(started.state.path());
    let mut request = json!({"pairing_code": started.service.pairing_code(false), "device_name": "舊 app"});

    for _ in 0..2 {
        let (status, _) = https_request(address, &fingerprint, "POST", "/v1/pair", "", Some(request.clone())).await;
        assert_eq!(status, 426);
    }
    request["device_approval"] = json!(true);
    let (status, _) = https_request(address, &fingerprint, "POST", "/v1/pair", "", Some(request)).await;

    assert_eq!(status, 200, "配對碼還能用");
}

#[tokio::test]
async fn a_listener_that_could_not_bind_every_address_is_retried() {
    if !ipv6_loopback_available() {
        eprintln!("這台機器無法綁定 ::1,略過(需要兩個綁定位址)");
        return;
    }
    let blocker = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = blocker.local_addr().unwrap().port();
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let state = tempfile::tempdir().unwrap();
    purrdr_host_service::https::set(state.path(), "https://203.0.113.5", port).unwrap();
    let options = HttpsOptions {
        bind: vec![Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()],
        ..loopback_options()
    };
    let reload_interval = options.reload_interval;
    let service = start_service_with_https_options(herdr.socket.clone(), state.path().to_owned(), options).await;
    tokio::time::sleep(reload_interval * 10).await;

    drop(blocker);

    let ipv4 = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port);
    let rebound = async {
        while !service.service.https_addresses().contains(&ipv4) {
            tokio::time::sleep(reload_interval).await;
        }
    };
    tokio::time::timeout(HANG_LIMIT, rebound)
        .await
        .expect("IPv4 綁不到時要在下個輪詢重試,不能只留 IPv6");
}

#[tokio::test]
async fn a_throttled_source_ip_is_refused_while_another_source_ip_is_not() {
    if !ipv6_loopback_available() {
        eprintln!("這台機器無法綁定 ::1,略過(需要兩個來源 IP)");
        return;
    }
    // 第一次失敗後下一次要等 60 秒;同時只處理 1 個、不排隊。
    let started = start_with_options(HttpsOptions {
        bind: vec![Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()],
        hello_timeout: Duration::from_secs(120),
        attempt_limiter: AttemptLimiterConfig {
            max_concurrent: 1,
            max_queued: 0,
            free_failures: 0,
            base_backoff: Duration::from_secs(60),
            max_backoff: Duration::from_secs(60),
            reset_window: Duration::from_secs(600),
        },
        ..loopback_options()
    })
    .await;
    let addresses = started.service.service.wait_for_https_listener().await;
    let (from_first_ip, from_second_ip) = (addresses[0], addresses[1]);
    let fingerprint = fingerprint(started.state.path());
    let wrong_code = || Some(json!({"pairing_code": "000000", "device_name": "iPhone"}));
    let (status, _) = https_request(from_first_ip, &fingerprint, "POST", "/v1/pair", "", wrong_code()).await;
    assert_eq!(status, 401);

    // 同一來源的兩個請求:先拿到名額的在退避裡等 60 秒,另一個不論先後都立刻被拒。
    let mut same_source = tokio::task::JoinSet::new();
    for _ in 0..2 {
        let fingerprint = fingerprint.clone();
        same_source.spawn(async move { https_request(from_first_ip, &fingerprint, "POST", "/v1/pair", "", wrong_code()).await.0 });
    }
    let first_answer = tokio::time::timeout(HANG_LIMIT, same_source.join_next())
        .await
        .expect("被拒的那個要立刻回應")
        .unwrap()
        .unwrap();
    let (other_ip_status, _) = https_request(from_second_ip, &fingerprint, "POST", "/v1/pair", "", wrong_code()).await;

    assert_eq!(first_answer, 429, "同一來源 IP 在退避中又並發的請求被拒");
    assert_eq!(other_ip_status, 401, "另一個來源 IP 不受影響");
    same_source.abort_all();
}

#[tokio::test]
async fn the_connection_over_the_limit_is_closed_and_existing_connections_are_not() {
    let started = start_with_options(HttpsOptions {
        max_connections: 3,
        // 理由同上:被關閉只能是因為超過上限。
        hello_timeout: Duration::from_secs(3600),
        ..loopback_options()
    })
    .await;
    let address = started.service.service.wait_for_https_listener().await[0];
    let fingerprint = fingerprint(started.state.path());
    let mut existing = websocket(address, &fingerprint, &started.service.device_token, None).await;
    existing.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
    let second = connect(address, &fingerprint).await.unwrap();
    let third = connect(address, &fingerprint).await.unwrap();

    let over_the_limit = tokio::time::timeout(HANG_LIMIT, connect(address, &fingerprint)).await;

    assert!(over_the_limit.expect("超過上限的連線沒有被關閉").is_err());
    let reply = existing.request(json!({"type": "hello", "request_id": "h2", "protocol_version": 1})).await;
    assert_eq!(reply["request_id"], "h2");
    drop((second, third));
}

#[tokio::test]
async fn a_closed_connection_gives_its_slot_back() {
    let started = start_with_options(HttpsOptions {
        max_connections: 1,
        // 名額只能因為連線關閉而歸還。
        hello_timeout: Duration::from_secs(3600),
        ..loopback_options()
    })
    .await;
    let address = started.service.service.wait_for_https_listener().await[0];
    let fingerprint = fingerprint(started.state.path());
    drop(connect(address, &fingerprint).await.unwrap());

    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    loop {
        if connect(address, &fingerprint).await.is_ok() {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "連線關閉後名額沒有還回來");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn audit_events(service: &TestHostService, event: &str) -> Vec<Value> {
    service
        .audit_log()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry["event"] == event)
        .collect()
}

#[tokio::test]
async fn audit_events_of_tls_connections_carry_the_source_ip_and_local_ones_do_not() {
    let started = start_with_options(loopback_options()).await;
    let address = started.service.service.wait_for_https_listener().await[0];
    let fingerprint = fingerprint(started.state.path());
    let mut over_tls = websocket(address, &fingerprint, &started.service.device_token, None).await;
    over_tls.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    https_request(
        address,
        &fingerprint,
        "POST",
        "/v1/pair",
        "",
        Some(json!({"pairing_code": "000000", "device_name": "iPhone"})),
    )
    .await;
    let mut local = TestClient::connect(&started.service).await;
    local.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;

    let connected = audit_events(&started.service, "connected");
    let tls_connection = connected.iter().find(|entry| entry["transport"] == "https" && entry.get("source_ip").is_some());
    assert_eq!(tls_connection.expect("TLS 連線的稽核有來源 IP")["source_ip"], "127.0.0.1");
    assert_eq!(connected.len(), 2);
    let local_connection = connected.iter().find(|entry| entry.get("source_ip").is_none());
    assert!(local_connection.is_some(), "本機連線不記來源 IP");
    assert_eq!(audit_events(&started.service, "pairing_failed")[0]["source_ip"], "127.0.0.1");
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
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let address = tokio::time::timeout(HANG_LIMIT, switched).await.expect("新指紋的用戶端要連得上");
    assert!(connect(address, &old_fingerprint).await.is_err(), "舊指紋的用戶端要失敗");
}

#[tokio::test]
async fn turning_https_off_while_the_service_runs_stops_the_listener() {
    let started = start(true).await;
    started.service.service.wait_for_https_listener().await;

    purrdr_host_service::https::off(started.state.path()).unwrap();

    let stopped = async {
        while !started.service.service.https_addresses().is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(HANG_LIMIT, stopped).await.expect("監聽要停");
}

async fn hello_over_tls(started: &Started) -> TestClient {
    let address = started.service.service.wait_for_https_listener().await[0];
    let mut client = websocket(address, &fingerprint(started.state.path()), &started.service.device_token, None).await;
    let welcome = client.request(json!({"type": "hello", "request_id": "h", "protocol_version": 1})).await;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    client
}

#[tokio::test]
async fn rotating_the_key_closes_connections_made_with_the_old_key() {
    let started = start(true).await;
    let mut client = hello_over_tls(&started).await;

    purrdr_host_service::https::rotate(started.state.path()).unwrap();

    client.closed().await;
}

#[tokio::test]
async fn turning_https_off_closes_existing_tls_connections() {
    let started = start(true).await;
    let mut client = hello_over_tls(&started).await;

    purrdr_host_service::https::off(started.state.path()).unwrap();

    client.closed().await;
}

#[tokio::test]
async fn adding_or_removing_an_address_keeps_existing_tls_connections_open() {
    let options = loopback_options();
    let reload_interval = options.reload_interval;
    let started = start_with_options(options).await;
    let mut client = hello_over_tls(&started).await;

    purrdr_host_service::https::set(started.state.path(), "https://192.168.1.20:47821", 0).unwrap();
    tokio::time::sleep(reload_interval * 10).await;
    purrdr_host_service::https::remove(started.state.path(), "https://203.0.113.5:47821").unwrap();
    tokio::time::sleep(reload_interval * 10).await;

    let reply = client.request(json!({"type": "hello", "request_id": "h2", "protocol_version": 1})).await;
    assert_eq!(reply["request_id"], "h2");
}
