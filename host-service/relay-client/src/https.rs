//! 直接以 HTTPS 連主機服務:TLS 認哪一把公鑰、送一個請求、開 WebSocket。
//! 有指紋就只認那把公鑰,不看憑證的名稱與日期;沒有就走公共 CA,和連中繼服務用同一份清單。

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::select_ok;
use http_body_util::{BodyExt, Full, Limited};
use hyper::Request;
use hyper::body::Bytes;
use hyper::header::{AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST, RETRY_AFTER, USER_AGENT};
use hyper_util::rt::TokioIo;
use purrdr_relay_wire::device_link::LinkAddress;
use purrdr_relay_wire::direct;
use purrdr_relay_wire::https_pairing::canonical_address;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use yawc::{Frame, HttpRequestBuilder, Options, WebSocket, WebSocketError};

use crate::cloudflare::{self, Web, WebAnswer, WebFailure, WebRequest};
use crate::connector::{BoxFuture, DIAL_TIMEOUT, Wire, carry};
use crate::error::Error;
use crate::traffic::TrafficCounter;

const ANSWER_LIMIT: usize = 64 << 10;

/// 給主機服務的一個請求;本文是 JSON。`Debug` 不印權杖與本文。
#[derive(Clone, PartialEq, Eq)]
pub struct HttpsRequest {
    pub method: &'static str,
    pub path: &'static str,
    pub device_token: Option<String>,
    pub body: Option<String>,
}

impl std::fmt::Debug for HttpsRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "HttpsRequest({} {})", self.method, self.path)
    }
}

/// 收到的回應,不論狀態碼;轉址也只是一個回應,不跟隨。`Debug` 不印本文。
#[derive(Clone, PartialEq, Eq)]
pub struct HttpsAnswer {
    pub status: u16,
    pub body: String,
    pub retry_after: Option<Duration>,
}

impl std::fmt::Debug for HttpsAnswer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "HttpsAnswer({})", self.status)
    }
}

/// 沒有收到回應的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpsFailure {
    /// 連不到,或回應之前就斷了。
    Unreachable,
    /// 沒有指紋,而系統不信任它的憑證;帶它的公鑰指紋。什麼都沒送出。
    Untrusted([u8; 32]),
    /// 公鑰和指紋不同。什麼都沒送出。
    Changed,
}

impl From<HttpsFailure> for Error {
    fn from(failure: HttpsFailure) -> Self {
        match failure {
            HttpsFailure::Unreachable => Error::HostUnreachable,
            HttpsFailure::Untrusted(_) => Error::CertificateUntrusted,
            HttpsFailure::Changed => Error::CertificateChanged,
        }
    }
}

/// 反向代理說後面的主機服務沒有回應。
pub(crate) fn is_host_down(status: u16) -> bool {
    matches!(status, 502..=504)
}

/// 兩個位址是不是同一台:都有指紋時比公鑰,否則比位址。
pub(crate) fn is_same_host(one: &LinkAddress, another: &LinkAddress) -> bool {
    match (one.tls_fingerprint, another.tls_fingerprint) {
        (Some(one), Some(another)) => one == another,
        _ => canonical_address(&one.address) == canonical_address(&another.address),
    }
}

/// 對外連線的 TLS 設定。
pub(crate) struct Https {
    roots: Arc<RootCertStore>,
    provider: Arc<CryptoProvider>,
}

impl Default for Https {
    fn default() -> Self {
        Https::trusting(webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect())
    }
}

impl Https {
    fn trusting(roots: RootCertStore) -> Self {
        Https {
            roots: Arc::new(roots),
            provider: Arc::new(rustls::crypto::ring::default_provider()),
        }
    }

    pub(crate) async fn request(&self, server: &LinkAddress, request: HttpsRequest) -> Result<HttpsAnswer, HttpsFailure> {
        let place = Authority::of(server).ok_or(HttpsFailure::Unreachable)?;
        let stream = self.connect(server, &place).await?;
        let mut asking = Request::builder()
            .method(request.method)
            .uri(request.path)
            .header(HOST, place.header())
            .header(CONNECTION, "close");
        if let Some(device_token) = &request.device_token {
            asking = asking.header(AUTHORIZATION, format!("Bearer {device_token}"));
        }
        if request.body.is_some() {
            asking = asking.header(CONTENT_TYPE, "application/json");
        }
        let body = Full::new(Bytes::from(request.body.unwrap_or_default()));
        let asking = asking.body(body).map_err(|_| HttpsFailure::Unreachable)?;
        exchange(stream, asking).await.ok_or(HttpsFailure::Unreachable)
    }

    /// 送給網際網路上的服務。
    async fn ask(&self, request: WebRequest) -> Result<WebAnswer, WebFailure> {
        let server = LinkAddress {
            address: format!("https://{}", request.host),
            tls_fingerprint: None,
        };
        let place = Authority::of(&server).ok_or(WebFailure::NotSent)?;
        let mut asking = Request::builder()
            .method(request.method)
            .uri(request.path)
            .header(HOST, place.header())
            .header(USER_AGENT, "purrdr")
            .header(CONNECTION, "close");
        if let Some(token) = &request.token {
            asking = asking.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        let mut content = Vec::new();
        if let Some(body) = request.body {
            asking = asking.header(CONTENT_TYPE, body.content_type);
            content = body.content;
        }
        let asking = asking.body(Full::new(Bytes::from(content))).map_err(|_| WebFailure::NotSent)?;
        let connected = timeout(DIAL_TIMEOUT, self.connect(&server, &place)).await;
        let stream = connected.map_err(|_| WebFailure::NotSent)?.map_err(|_| WebFailure::NotSent)?;
        let (status, _, body) = answered(stream, asking, cloudflare::ANSWER_LIMIT).await.ok_or(WebFailure::NoAnswer)?;
        Ok(WebAnswer { status, body: body.to_vec() })
    }

    /// 連上主機服務的 WebSocket。
    pub(crate) async fn open(&self, server: &LinkAddress, device_token: &str, traffic: TrafficCounter) -> Result<Wire<String>, Error> {
        let place = Authority::of(server).ok_or(Error::HostUnreachable)?;
        let url = format!("wss://{}/v1/ws", place.header()).parse().map_err(|_| Error::HostUnreachable)?;
        let request = HttpRequestBuilder::new().header(AUTHORIZATION, format!("Bearer {device_token}"));
        let options = Options::default().with_limits(direct::MESSAGE_LIMIT, direct::MESSAGE_LIMIT);
        let greeting = async {
            let stream = self.connect(server, &place).await?;
            WebSocket::handshake_with_request(url, stream, options, request)
                .await
                .map_err(|error| match error {
                    WebSocketError::InvalidStatusCode(status) if is_host_down(status) => Error::HostNotRunning,
                    _ => Error::HostUnreachable,
                })
        };
        let socket = timeout(DIAL_TIMEOUT, greeting).await.map_err(|_| Error::HostUnreachable)??;
        Ok(carry(socket, Frame::text, (), traffic))
    }

    async fn connect(&self, server: &LinkAddress, place: &Authority) -> Result<TlsStream<TcpStream>, HttpsFailure> {
        let refused = Arc::new(OnceLock::new());
        let verifier = Verifier {
            pinned: server.tls_fingerprint,
            system: WebPkiServerVerifier::builder_with_provider(self.roots.clone(), self.provider.clone())
                .build()
                .map_err(|_| HttpsFailure::Unreachable)?,
            refused: refused.clone(),
        };
        let mut config = ClientConfig::builder_with_provider(self.provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|_| HttpsFailure::Unreachable)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let name = ServerName::try_from(place.host.clone()).map_err(|_| HttpsFailure::Unreachable)?;
        let stream = dial(place).await.ok_or(HttpsFailure::Unreachable)?;
        let connected = TlsConnector::from(Arc::new(config)).connect(name, stream).await;
        connected.map_err(|_| match (refused.get(), server.tls_fingerprint) {
            (None, _) => HttpsFailure::Unreachable,
            (Some(_), Some(_)) => HttpsFailure::Changed,
            (Some(presented), None) => HttpsFailure::Untrusted(*presented),
        })
    }
}

impl Web for Https {
    fn send(&self, request: WebRequest) -> BoxFuture<'_, Result<WebAnswer, WebFailure>> {
        self.ask(request).boxed()
    }
}

struct Authority {
    /// IPv6 不含方括號。
    host: String,
    port: u16,
}

impl Authority {
    fn of(server: &LinkAddress) -> Option<Self> {
        let address = canonical_address(&server.address)?;
        let (host, port) = address.strip_prefix("https://")?.rsplit_once(':')?;
        Some(Authority {
            host: host.trim_matches(['[', ']']).to_owned(),
            port: port.parse().ok()?,
        })
    }

    fn header(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == 443 { host } else { format!("{host}:{}", self.port) }
    }
}

/// 名稱有好幾個 IP 時同時連,用先連上的那個:其中一個不通時不必等它逾時。
async fn dial(place: &Authority) -> Option<TcpStream> {
    let addresses = lookup_host((place.host.as_str(), place.port)).await.ok()?;
    let dialing: Vec<_> = addresses.map(|address| TcpStream::connect(address).boxed()).collect();
    if dialing.is_empty() {
        return None;
    }
    let (stream, _) = select_ok(dialing).await.ok()?;
    let _ = stream.set_nodelay(true);
    Some(stream)
}

async fn exchange(stream: TlsStream<TcpStream>, request: Request<Full<Bytes>>) -> Option<HttpsAnswer> {
    let (status, retry_after, body) = answered(stream, request, ANSWER_LIMIT).await?;
    Some(HttpsAnswer {
        status,
        body: String::from_utf8_lossy(&body).into_owned(),
        retry_after,
    })
}

/// 狀態碼、要等多久再試與本文;本文超過 `limit` 就不要。
async fn answered(stream: TlsStream<TcpStream>, request: Request<Full<Bytes>>, limit: usize) -> Option<(u16, Option<Duration>, Bytes)> {
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.ok()?;
    tokio::spawn(connection);
    let answer = sender.send_request(request).await.ok()?;
    let status = answer.status().as_u16();
    let seconds = answer.headers().get(RETRY_AFTER).and_then(|value| value.to_str().ok()?.parse().ok());
    let body = Limited::new(answer.into_body(), limit).collect().await.ok()?.to_bytes();
    Some((status, seconds.map(Duration::from_secs), body))
}

/// 有指紋就只認那把公鑰,沒有就走系統 CA;握手的簽章一律要驗。
#[derive(Debug)]
struct Verifier {
    pinned: Option<[u8; 32]>,
    system: Arc<WebPkiServerVerifier>,
    /// 不接受的憑證帶的公鑰指紋。
    refused: Arc<OnceLock<[u8; 32]>>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let presented: [u8; 32] = Sha256::digest(ParsedCertificate::try_from(end_entity)?.subject_public_key_info()).into();
        let verified = match self.pinned {
            Some(pinned) if pinned == presented => Ok(ServerCertVerified::assertion()),
            Some(_) => Err(CertificateError::ApplicationVerificationFailure.into()),
            None => self.system.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now),
        };
        if verified.is_err() {
            let _ = self.refused.set(presented);
        }
        verified
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.system.verify_tls12_signature(message, certificate, signed)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.system.verify_tls13_signature(message, certificate, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.system.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;
    use std::sync::Mutex;

    use rcgen::{CertificateParams, KeyPair, PublicKeyData};
    use rustls::ServerConfig;
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use rustls::server::{ClientHello, ResolvesServerCert};
    use rustls::sign::CertifiedKey;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::*;
    use crate::cloudflare::WebBody;

    /// 一律用這張憑證與這把私鑰,不檢查兩者是不是一對。
    #[derive(Debug)]
    struct Presents(Arc<CertifiedKey>);

    impl ResolvesServerCert for Presents {
        fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            Some(self.0.clone())
        }
    }

    struct Server {
        address: String,
        heard: Arc<Mutex<Vec<String>>>,
    }

    /// 以 `certificate` 自稱、以 `signing` 簽握手的伺服器;每條連線讀一個請求,回 `answer`。
    async fn serve(certificate: CertificateDer<'static>, signing: &KeyPair, answer: &'static str) -> Server {
        let provider = rustls::crypto::ring::default_provider();
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(signing.serialize_der()));
        let certified = CertifiedKey::new(vec![certificate], provider.key_provider.load_private_key(key).unwrap());
        let config = ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(Presents(Arc::new(certified))));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("https://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let heard = Arc::new(Mutex::new(Vec::new()));
        let hearing = heard.clone();
        tokio::spawn(async move {
            let acceptor = TlsAcceptor::from(Arc::new(config));
            while let Ok((stream, _)) = listener.accept().await {
                let Ok(mut stream) = acceptor.accept(stream).await else { continue };
                let mut request = Vec::new();
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    let mut byte = [0];
                    if stream.read_exact(&mut byte).await.is_err() {
                        break;
                    }
                    request.push(byte[0]);
                }
                if !request.is_empty() {
                    hearing.lock().unwrap().push(String::from_utf8(request).unwrap());
                    let _ = stream.write_all(answer.as_bytes()).await;
                    let _ = stream.shutdown().await;
                }
            }
        });
        Server { address, heard }
    }

    const OK: &str = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";

    const STILL_VALID: Range<i32> = 2026..4096;
    const EXPIRED: Range<i32> = 2001..2002;

    fn certificate(key: &KeyPair, name: &str, years: Range<i32>) -> CertificateDer<'static> {
        let mut parameters = CertificateParams::new(vec![name.to_owned()]).unwrap();
        parameters.not_before = rcgen::date_time_ymd(years.start, 1, 1);
        parameters.not_after = rcgen::date_time_ymd(years.end, 1, 1);
        parameters.self_signed(key).unwrap().der().clone()
    }

    fn fingerprint(key: &KeyPair) -> [u8; 32] {
        Sha256::digest(key.subject_public_key_info()).into()
    }

    fn at(server: &Server, tls_fingerprint: Option<[u8; 32]>) -> LinkAddress {
        LinkAddress {
            address: server.address.clone(),
            tls_fingerprint,
        }
    }

    fn asking() -> HttpsRequest {
        HttpsRequest {
            method: "GET",
            path: "/v1/pair/status",
            device_token: Some("device-token-value".to_owned()),
            body: None,
        }
    }

    #[tokio::test]
    async fn a_pinned_key_is_accepted_whatever_the_name_and_dates_and_no_other_key_is() {
        let key = KeyPair::generate().unwrap();
        let server = serve(certificate(&key, "someone-else.example", EXPIRED), &key, OK).await;

        let answer = Https::default().request(&at(&server, Some(fingerprint(&key))), asking()).await.unwrap();
        assert_eq!((answer.status, answer.body.as_str()), (200, "ok"));
        let request = server.heard.lock().unwrap().pop().unwrap().to_lowercase();
        assert!(request.starts_with("get /v1/pair/status http/1.1\r\n"), "{request}");
        assert!(request.contains("authorization: bearer device-token-value\r\n"), "{request}");

        let other = fingerprint(&KeyPair::generate().unwrap());
        assert_eq!(Https::default().request(&at(&server, Some(other)), asking()).await, Err(HttpsFailure::Changed));
        assert_eq!(server.heard.lock().unwrap().len(), 0, "什麼都沒送出");
    }

    #[tokio::test]
    async fn without_a_fingerprint_only_the_system_authorities_count_and_the_key_is_told() {
        let key = KeyPair::generate().unwrap();
        let certificate = certificate(&key, "127.0.0.1", STILL_VALID);
        let server = serve(certificate.clone(), &key, OK).await;
        assert_eq!(
            Https::default().request(&at(&server, None), asking()).await,
            Err(HttpsFailure::Untrusted(fingerprint(&key)))
        );
        assert_eq!(server.heard.lock().unwrap().len(), 0, "什麼都沒送出");
        assert_eq!(
            Https::default()
                .open(&at(&server, None), "device-token-value", TrafficCounter::default())
                .await
                .err(),
            Some(Error::CertificateUntrusted)
        );

        let mut roots = RootCertStore::empty();
        roots.add(certificate).unwrap();
        let trusting = Https::trusting(roots);
        assert_eq!(trusting.request(&at(&server, None), asking()).await.unwrap().status, 200);
        let other = fingerprint(&KeyPair::generate().unwrap());
        assert_eq!(
            trusting.request(&at(&server, Some(other)), asking()).await,
            Err(HttpsFailure::Changed),
            "有指紋就不看系統信不信任"
        );
    }

    #[tokio::test]
    async fn showing_the_right_certificate_without_its_key_is_not_enough() {
        let (key, stolen) = (KeyPair::generate().unwrap(), KeyPair::generate().unwrap());
        let server = serve(certificate(&key, "127.0.0.1", STILL_VALID), &stolen, OK).await;
        let refused = Https::default().request(&at(&server, Some(fingerprint(&key))), asking()).await;
        assert_eq!(refused, Err(HttpsFailure::Unreachable));
        assert_eq!(server.heard.lock().unwrap().len(), 0, "什麼都沒送出");
    }

    #[tokio::test]
    async fn a_service_on_the_internet_needs_a_trusted_certificate_and_gets_the_body_as_it_is() {
        let key = KeyPair::generate().unwrap();
        let certificate = certificate(&key, "127.0.0.1", STILL_VALID);
        let server = serve(certificate.clone(), &key, OK).await;
        let asked = || WebRequest {
            method: "PUT",
            host: at(&server, None).address.trim_start_matches("https://").to_owned(),
            path: "/client/v4/scripts".to_owned(),
            token: Some("api-token-value".to_owned()),
            body: Some(WebBody {
                content_type: "multipart/form-data; boundary=b".to_owned(),
                content: b"--b--".to_vec(),
            }),
        };
        assert_eq!(Https::default().send(asked()).await, Err(WebFailure::NotSent));
        assert_eq!(server.heard.lock().unwrap().len(), 0, "什麼都沒送出");

        let mut roots = RootCertStore::empty();
        roots.add(certificate).unwrap();
        let answer = Https::trusting(roots).send(asked()).await.unwrap();
        assert_eq!((answer.status, answer.body.as_slice()), (200, &b"ok"[..]));
        let request = server.heard.lock().unwrap().pop().unwrap().to_lowercase();
        assert!(request.starts_with("put /client/v4/scripts http/1.1\r\n"), "{request}");
        assert!(request.contains("authorization: bearer api-token-value\r\n"), "{request}");
        assert!(request.contains("content-type: multipart/form-data; boundary=b\r\n"), "{request}");
        assert!(!format!("{:?}", asked()).contains("api-token-value"));
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let key = KeyPair::generate().unwrap();
        let elsewhere = "HTTP/1.1 307 Temporary Redirect\r\nlocation: /elsewhere\r\ncontent-length: 0\r\n\r\n";
        let server = serve(certificate(&key, "127.0.0.1", STILL_VALID), &key, elsewhere).await;
        let there = at(&server, Some(fingerprint(&key)));
        assert_eq!(Https::default().request(&there, asking()).await.unwrap().status, 307);
        assert_eq!(
            Https::default().open(&there, "device-token-value", TrafficCounter::default()).await.err(),
            Some(Error::HostUnreachable)
        );
        let heard = server.heard.lock().unwrap();
        assert!(heard.len() == 2 && !heard.concat().contains("/elsewhere"), "{heard:?}");
    }

    #[tokio::test]
    async fn a_proxy_without_a_host_behind_it_means_the_host_is_not_running() {
        let key = KeyPair::generate().unwrap();
        let down = "HTTP/1.1 502 Bad Gateway\r\nretry-after: 7\r\ncontent-length: 0\r\n\r\n";
        let server = serve(certificate(&key, "127.0.0.1", STILL_VALID), &key, down).await;
        let there = at(&server, Some(fingerprint(&key)));
        assert_eq!(
            Https::default().open(&there, "device-token-value", TrafficCounter::default()).await.err(),
            Some(Error::HostNotRunning)
        );
        let answer = Https::default().request(&there, asking()).await.unwrap();
        assert_eq!((answer.status, answer.retry_after), (502, Some(Duration::from_secs(7))));
    }

    #[tokio::test]
    async fn nothing_listening_is_unreachable() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let nowhere = LinkAddress {
            address: format!("https://127.0.0.1:{}", listener.local_addr().unwrap().port()),
            tls_fingerprint: None,
        };
        drop(listener);
        assert_eq!(Https::default().request(&nowhere, asking()).await, Err(HttpsFailure::Unreachable));
    }

    #[test]
    fn debug_output_carries_no_secrets() {
        let mut request = asking();
        request.body = Some("K7QM-2XPA".to_owned());
        let answer = HttpsAnswer {
            status: 200,
            body: "device-token-value".to_owned(),
            retry_after: None,
        };
        let seen = format!("{request:?} {answer:?}");
        assert!(!seen.contains("K7QM") && !seen.contains("device-token-value"), "{seen}");
    }
}
