//! 連上中繼服務 `/v1/app` 的 WebSocket。金鑰只放 header,不放網址。

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;
use yawc::close::CloseCode;
use yawc::{Frame, HttpRequestBuilder, OpCode, Options, WebSocket, WebSocketError};

const QUEUE: usize = 128;
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
const MAXIMUM_MESSAGE_BYTES: usize = 1024 * 1024;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 連到哪個中繼服務、哪個房間、用哪把 app 金鑰。`Debug` 不印內容。
pub struct Dial {
    pub relay_url: String,
    pub room: String,
    pub app_key: String,
}

impl std::fmt::Debug for Dial {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Dial").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialError {
    /// 中繼服務拒絕升級(HTTP 狀態碼)。
    Rejected(u16),
    Network,
}

pub enum Incoming {
    /// 中繼服務自己的通知(JSON),不是主機送的。
    Text(String),
    /// 主機送的資料。
    Binary(Vec<u8>),
}

/// 一條中繼連線;`incoming` 結束代表斷線,放掉 `outgoing` 就關閉。
pub struct Wire {
    pub incoming: mpsc::Receiver<Incoming>,
    pub outgoing: mpsc::Sender<Vec<u8>>,
}

pub trait Connector: Send + Sync {
    fn connect(&self, dial: Dial) -> BoxFuture<'_, Result<Wire, DialError>>;
}

#[derive(Default)]
pub(crate) struct WebSocketConnector {
    #[cfg(test)]
    plaintext: bool,
}

impl WebSocketConnector {
    fn url(&self, relay_url: &str) -> Option<String> {
        #[cfg(test)]
        if self.plaintext {
            return Some(format!("ws://{}/v1/app", relay_url.strip_prefix("https://")?));
        }
        Some(format!("wss://{}/v1/app", relay_url.strip_prefix("https://")?))
    }
}

impl Connector for WebSocketConnector {
    fn connect(&self, dial: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
        Box::pin(async move {
            let url = self.url(&dial.relay_url).and_then(|url| url.parse().ok()).ok_or(DialError::Network)?;
            let request = HttpRequestBuilder::new()
                .header("Purrdr-Room", dial.room.as_str())
                .header("Purrdr-Relay-Key", dial.app_key.as_str());
            let socket = WebSocket::connect(url)
                .with_options(Options::default().with_max_payload_read(MAXIMUM_MESSAGE_BYTES))
                .with_request(request)
                .await
                .map_err(|error| match error {
                    WebSocketError::InvalidStatusCode(status) => DialError::Rejected(status),
                    _ => DialError::Network,
                })?;
            let (mut sink, mut stream) = socket.split();
            let (received, incoming) = mpsc::channel(QUEUE);
            let (outgoing, mut to_send) = mpsc::channel::<Vec<u8>>(QUEUE);
            tokio::spawn(async move {
                while let Some(frame) = stream.next().await {
                    let event = match frame.opcode() {
                        OpCode::Text => String::from_utf8(frame.payload().to_vec()).ok().map(Incoming::Text),
                        OpCode::Binary => Some(Incoming::Binary(frame.payload().to_vec())),
                        OpCode::Close => return,
                        _ => None,
                    };
                    if let Some(event) = event
                        && received.send(event).await.is_err()
                    {
                        return;
                    }
                }
            });
            tokio::spawn(async move {
                let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
                keepalive.set_missed_tick_behavior(MissedTickBehavior::Delay);
                keepalive.tick().await;
                loop {
                    let frame = tokio::select! {
                        message = to_send.recv() => match message {
                            Some(bytes) => Frame::binary(bytes),
                            None => break,
                        },
                        _ = keepalive.tick() => Frame::ping(Vec::new()),
                    };
                    if sink.send(frame).await.is_err() {
                        return;
                    }
                }
                let _ = sink.send(Frame::close(CloseCode::Normal, "")).await;
            });
            Ok(Wire { incoming, outgoing })
        })
    }
}

#[cfg(test)]
// tungstenite 的握手 callback 簽名固定回大的 ErrorResponse，不是我們能改的。
#[allow(clippy::result_large_err)]
mod tests {
    use std::sync::Arc;

    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::http::StatusCode;

    use super::*;

    const ROOM: &str = "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd";
    const KEY: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";

    fn dial(port: u16) -> Dial {
        Dial {
            relay_url: format!("https://127.0.0.1:{port}"),
            room: ROOM.to_owned(),
            app_key: KEY.to_owned(),
        }
    }

    async fn listen() -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    #[tokio::test]
    async fn dials_the_app_path_with_the_room_and_key_headers_and_carries_both_directions() {
        let (listener, port) = listen().await;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut seen = None;
            let mut socket = tokio_tungstenite::accept_hdr_async(stream, |request: &Request, response: Response| {
                let header = |name: &str| request.headers().get(name).map(|value| value.to_str().unwrap().to_owned());
                seen = Some((
                    request.uri().to_string(),
                    header("purrdr-room"),
                    header("purrdr-relay-key"),
                    header("authorization"),
                ));
                Ok(response)
            })
            .await
            .unwrap();
            socket.send(Message::text(r#"{"type":"peer","state":"up"}"#)).await.unwrap();
            socket.send(Message::binary(vec![1, 2, 3])).await.unwrap();
            let received = socket.next().await.unwrap().unwrap();
            let closed = socket.next().await.unwrap().unwrap();
            (seen, received, closed)
        });

        let mut wire = WebSocketConnector { plaintext: true }.connect(dial(port)).await.unwrap();
        assert!(matches!(wire.incoming.recv().await, Some(Incoming::Text(text)) if text.contains("up")));
        assert!(matches!(wire.incoming.recv().await, Some(Incoming::Binary(bytes)) if bytes == [1, 2, 3]));
        wire.outgoing.send(vec![9, 8]).await.unwrap();
        drop(wire.outgoing);

        let (seen, received, closed) = server.await.unwrap();
        assert_eq!(seen, Some(("/v1/app".to_owned(), Some(ROOM.to_owned()), Some(KEY.to_owned()), None)));
        assert_eq!(received, Message::binary(vec![9, 8]));
        assert!(matches!(closed, Message::Close(_)), "放掉送出端就關閉連線");
    }

    #[tokio::test]
    async fn a_refused_upgrade_gives_the_status_code() {
        for status in [401, 409] {
            let (listener, port) = listen().await;
            tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let refuse = |_: &Request, _: Response| {
                    let mut response = ErrorResponse::new(None);
                    *response.status_mut() = StatusCode::from_u16(status).unwrap();
                    Err(response)
                };
                let _ = tokio_tungstenite::accept_hdr_async(stream, refuse).await;
            });
            let result = WebSocketConnector { plaintext: true }.connect(dial(port)).await;
            assert_eq!(result.err(), Some(DialError::Rejected(status)));
        }
    }

    #[tokio::test]
    async fn an_untrusted_certificate_is_refused_before_any_header_is_sent() {
        let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let key = tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
        let config = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certified.cert.der().clone()], key.into())
            .unwrap();
        let (listener, port) = listen().await;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            tokio_rustls::TlsAcceptor::from(Arc::new(config)).accept(stream).await.is_ok()
        });
        let result = WebSocketConnector::default().connect(dial(port)).await;
        assert_eq!(result.err(), Some(DialError::Network));
        assert!(!server.await.unwrap(), "TLS 沒有建立,伺服器拿不到 header");
    }

    #[test]
    fn only_https_addresses_become_wss() {
        let connector = WebSocketConnector::default();
        assert_eq!(connector.url("https://relay.example:8443").as_deref(), Some("wss://relay.example:8443/v1/app"));
        for url in ["http://relay.example", "ws://relay.example", "relay.example"] {
            assert_eq!(connector.url(url), None);
        }
    }
}
