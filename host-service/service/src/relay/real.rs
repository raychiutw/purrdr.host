//! 正式版的對外實作:以 HTTP 向後台領憑證，以 WebSocket(yawc)連中繼服務。

use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use yawc::close::CloseCode;
use yawc::{Frame, HttpRequestBuilder, OpCode, WebSocket};

use super::link::{BoxFuture, ConnectError, RelayConnector, RelayLink, Ticket, TicketError, TicketSource, UpdateNotice, WireIn, WireOut};
use super::pairing::Pairing;
use crate::update_push::{HttpPushTransport, PushTransport};

/// 後台沒給到期時間(或看不懂)時假設的憑證有效期(ADR-0019:2 分鐘)。
const DEFAULT_TICKET_LIFETIME: Duration = Duration::from_secs(120);
/// 最低中繼版本的長度上限:超過視為不可信的內容,不顯示。
const MAX_MIN_RELAY_VERSION_LENGTH: usize = 64;
const LINK_QUEUE: usize = 128;
/// 連中繼服務(TCP、TLS、HTTP upgrade)的上限。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// 以 HTTP 向後台領憑證(重用推播的 HTTP transport:逾時 10 秒、不跟隨轉址)。
pub struct HttpTicketSource;

impl TicketSource for HttpTicketSource {
    fn fetch<'a>(&'a self, pairing: &'a Pairing) -> BoxFuture<'a, Result<Ticket, TicketError>> {
        let endpoint = pairing.ticket_endpoint.clone();
        let body = json!({ "key": pairing.key.as_str() }).to_string();
        Box::pin(async move {
            let reply = tokio::task::spawn_blocking(move || HttpPushTransport::default().post_json_with_reply(&endpoint, &body))
                .await
                .map_err(|_| TicketError::Unavailable(None))?;
            let (status, text) = reply.map_err(|_| TicketError::Unavailable(None))?;
            parse_reply(status, &text, SystemTime::now())
        })
    }
}

/// 後台回應 → 憑證或錯誤(固定的錯誤碼才轉成明確錯誤;其餘一律 `Unavailable`，不把後台任意內容帶出去)。
pub fn parse_reply(status: u16, text: &str, now: SystemTime) -> Result<Ticket, TicketError> {
    if (200..300).contains(&status) {
        let value: Value = serde_json::from_str(text).map_err(|_| TicketError::Unavailable(Some(status)))?;
        let token = value["ticket"]
            .as_str()
            .filter(|token| !token.is_empty())
            .ok_or(TicketError::Unavailable(Some(status)))?;
        let lifetime = value["expiresAt"]
            .as_str()
            .and_then(|expires| humantime::parse_rfc3339(expires).ok())
            // 到期時間在「現在」之前只可能是主機時鐘比後台快(剛發的憑證不會已過期):當成預設有效期,不然會被當成剩 0 秒而連續重領。
            .map_or(DEFAULT_TICKET_LIFETIME, |expires| {
                expires.duration_since(now).unwrap_or(DEFAULT_TICKET_LIFETIME)
            });
        let ticket = Ticket::new(token, lifetime);
        // `relayUrl` 選用(後台沒設或不合規格就省略);有給但不合格式則忽略;兩者都視為還沒開通。
        let ticket = match value.get("relayUrl") {
            None => ticket,
            Some(Value::String(url)) if is_relay_url(url) => ticket.with_relay_url(url.as_str()),
            Some(_) => ticket.with_relay_url_ignored(),
        };
        // 只認布林 true 且帶有效的最低版本;缺席、false、型別不對或沒有可用的版本都當成不需要更新。
        let min_relay_version = value["minRelayVersion"]
            .as_str()
            .filter(|version| !version.is_empty() && version.len() <= MAX_MIN_RELAY_VERSION_LENGTH);
        return Ok(match min_relay_version {
            Some(version) if value.get("updateRequired") == Some(&Value::Bool(true)) => ticket.with_update_notice(UpdateNotice {
                min_relay_version: version.to_owned(),
            }),
            _ => ticket,
        });
    }
    Err(match crate::push_plugin::backend_error_code(text).as_deref() {
        Some("relay_not_enabled") => TicketError::NotEnabled,
        Some("relay_quota_exhausted") => TicketError::QuotaExhausted,
        Some("relay_pairing_invalid") => TicketError::PairingInvalid,
        Some("relay_not_bound") => TicketError::NotProvisioned,
        _ => TicketError::Unavailable(Some(status)),
    })
}

/// 後台給的 `relayUrl` 格式:`wss://<網域>`(可帶埠號),不帶路徑、query、fragment、帳密或空白。
fn is_relay_url(url: &str) -> bool {
    let Some(authority) = url.strip_prefix("wss://") else { return false };
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    url.len() <= 2048
        && host.split('.').all(is_dns_label)
        && port.is_none_or(|port| port.len() <= 5 && port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|port| port != 0))
}

/// DNS 標籤:1 到 63 個英數字或連字號,不以連字號開頭或結尾(空標籤即 `..`、開頭或結尾的 `.` 都不合法)。
fn is_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// 以 WebSocket 連中繼服務(`Authorization: Bearer <憑證>`)。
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
    fn connect<'a>(&'a self, ticket: &'a Ticket) -> BoxFuture<'a, Result<RelayLink, ConnectError>> {
        Box::pin(async move {
            // 第二道防線:正常到不了,supervisor 已把缺席當還沒開通。
            // 只連後台下發的網址(直接連,不拼路徑);沒有就是還沒開通,不撥任何網址。
            let url = ticket.relay_url().ok_or(ConnectError::Network)?.parse().map_err(|_| ConnectError::Network)?;
            let request = HttpRequestBuilder::new().header("Authorization", format!("Bearer {}", ticket.token()));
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
