//! 正式版的對外實作:以 WebSocket(yawc)連中繼服務。

use std::time::Duration;

use axum::body::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use yawc::close::CloseCode;
use yawc::{Frame, HttpRequestBuilder, OpCode, WebSocket};

use super::link::{BoxFuture, ConnectError, RelayConnector, RelayLink, WireIn, WireOut};
use super::pairing::Pairing;

const LINK_QUEUE: usize = 128;
/// 連中繼服務(TCP、TLS、HTTP upgrade)的上限。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// 以 WebSocket 連中繼服務的 `/v1/host`,金鑰放 `Purrdr-Relay-Key` header(不放 URL,網址會進請求紀錄)。
pub struct WebSocketConnector {
    timeout: Duration,
}

impl Default for WebSocketConnector {
    fn default() -> Self {
        WebSocketConnector::with_timeout(CONNECT_TIMEOUT)
    }
}

impl WebSocketConnector {
    pub fn with_timeout(timeout: Duration) -> Self {
        WebSocketConnector { timeout }
    }
}

impl RelayConnector for WebSocketConnector {
    fn connect<'a>(&'a self, pairing: &'a Pairing) -> BoxFuture<'a, Result<RelayLink, ConnectError>> {
        Box::pin(async move {
            let url = host_url(&pairing.relay_url).parse().map_err(|_| ConnectError::Network)?;
            let request = HttpRequestBuilder::new().header("Purrdr-Relay-Key", pairing.key.as_str());
            // TCP、TLS、HTTP upgrade 任何一步卡住(黑洞或半開的端點)都要有上限,否則監督者一直停在 connecting、不退避也不重試。
            let socket = tokio::time::timeout(self.timeout, WebSocket::connect(url).with_request(request))
                .await
                .map_err(|_| ConnectError::Network)?
                .map_err(|error| match error {
                    yawc::WebSocketError::InvalidStatusCode(status) => ConnectError::Rejected(status),
                    _ => ConnectError::Network,
                })?;
            let (mut sink, mut stream) = socket.split();
            let (incoming_tx, incoming) = mpsc::channel(LINK_QUEUE);
            let (outgoing, mut outgoing_rx) = mpsc::channel::<WireOut>(LINK_QUEUE);
            // 讀寫各一個 task;任一邊結束整條連線就結束(`incoming` 關閉)。
            tokio::spawn(async move {
                while let Some(frame) = stream.next().await {
                    let event = match frame.opcode() {
                        OpCode::Text => String::from_utf8(frame.payload().to_vec()).ok().map(WireIn::Text),
                        OpCode::Binary => Some(WireIn::Binary(frame.payload().to_vec())),
                        OpCode::Pong => Some(WireIn::Pong),
                        OpCode::Close => {
                            let code = frame.payload().get(..2).map(|code| u16::from_be_bytes([code[0], code[1]]));
                            let _ = incoming_tx.send(WireIn::Close(code)).await;
                            return;
                        }
                        _ => None,
                    };
                    if let Some(event) = event
                        && incoming_tx.send(event).await.is_err()
                    {
                        return;
                    }
                }
            });
            tokio::spawn(async move {
                while let Some(out) = outgoing_rx.recv().await {
                    let frame = match out {
                        WireOut::Binary(bytes) => Frame::binary(Bytes::from(bytes)),
                        WireOut::Text(text) => Frame::text(Bytes::from(text)),
                        WireOut::Ping => Frame::ping(Bytes::new()),
                        WireOut::Close => {
                            let _ = sink.send(Frame::close(CloseCode::Normal, "")).await;
                            return;
                        }
                    };
                    if sink.send(frame).await.is_err() {
                        return;
                    }
                }
                let _ = sink.send(Frame::close(CloseCode::Normal, "")).await;
            });
            Ok(RelayLink { incoming, outgoing })
        })
    }
}

/// 設定的 `https://` 網址 → 主機連線用的 `wss://…/v1/host`;`http://` 只給本機測試的假伺服器(設定檔驗證只收 https)。
fn host_url(relay_url: &str) -> String {
    let socket_url = relay_url
        .strip_prefix("https://")
        .map(|rest| format!("wss://{rest}"))
        .or_else(|| relay_url.strip_prefix("http://").map(|rest| format!("ws://{rest}")))
        .unwrap_or_else(|| relay_url.to_owned());
    format!("{socket_url}/v1/host")
}
