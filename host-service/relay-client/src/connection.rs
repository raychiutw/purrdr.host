//! 核准之後的連線:以長期 app 金鑰與裝置權杖連上主機,在同一條連線上送請求、收回應。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use purrdr_protocol::{AgentsList, ClientMessage, Hello, PROTOCOL_VERSION, ServerMessage};
use purrdr_relay_wire::frame::Frame;
use serde::Deserialize;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use crate::chats::{Chat, chats};
use crate::connector::{Connector, Dial};
use crate::error::Error;
use crate::pairing::{Credentials, Session, binary, handshake_error};

/// 從開始連線到主機接受這台裝置的上限。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// 一個請求等回應的上限。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const REQUESTS: usize = 16;

/// 已連上主機的連線;放掉它就中斷。
pub struct Connection {
    requests: mpsc::Sender<Request>,
    next_id: AtomicU64,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Connection").finish_non_exhaustive()
    }
}

struct Request {
    id: String,
    text: String,
    reply: oneshot::Sender<String>,
}

impl Connection {
    pub(crate) async fn open(connector: &dyn Connector, credentials: &Credentials) -> Result<Self, Error> {
        timeout(CONNECT_TIMEOUT, connect(connector, credentials))
            .await
            .map_err(|_| Error::ConnectionFailed)?
    }

    /// 主機上現在的聊天;沒有聊天是空的列表。
    pub async fn chats(&self) -> Result<Vec<Chat>, Error> {
        match self.request(|request_id| ClientMessage::AgentsList(AgentsList { request_id })).await? {
            ServerMessage::AgentsListResult(result) => Ok(chats(result)),
            _ => Err(Error::ConnectionFailed),
        }
    }

    async fn request(&self, message: impl FnOnce(String) -> ClientMessage) -> Result<ServerMessage, Error> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let text = serde_json::to_string(&message(id.clone())).map_err(|_| Error::ConnectionFailed)?;
        let (reply, answer) = oneshot::channel();
        let exchange = async {
            self.requests.send(Request { id, text, reply }).await.ok()?;
            answer.await.ok()
        };
        let answer = timeout(REQUEST_TIMEOUT, exchange).await.ok().flatten().ok_or(Error::ConnectionFailed)?;
        serde_json::from_str(&answer).map_err(|_| Error::ConnectionFailed)
    }
}

async fn connect(connector: &dyn Connector, credentials: &Credentials) -> Result<Connection, Error> {
    let dial = Dial {
        relay_url: credentials.relay_url.clone(),
        room: credentials.room.clone(),
        app_key: credentials.app_key.clone(),
    };
    let wire = connector.connect(dial).await.map_err(|_| Error::ConnectionFailed)?;
    let mut session = Session::open(wire, &credentials.host_fingerprint).await?;
    session.send(&Frame::Auth(credentials.device_token.clone())).await?;

    let (requests, queue) = mpsc::channel(REQUESTS);
    tokio::spawn(serve(session, queue));
    let connection = Connection {
        requests,
        next_id: AtomicU64::new(1),
    };
    let hello = |request_id| {
        ClientMessage::Hello(Hello {
            request_id,
            protocol_version: PROTOCOL_VERSION,
            app_version: None,
            challenge: None,
            accepts_herdr_state: None,
        })
    };
    match connection.request(hello).await? {
        ServerMessage::Welcome(_) => Ok(connection),
        _ => Err(Error::ConnectionFailed),
    }
}

#[derive(Deserialize)]
struct Envelope {
    request_id: Option<String>,
}

/// 送出請求、把回應交給等它的人、回主機的 ping,直到 `Connection` 放掉或連線結束。
/// 只在等下一件事時可以被打斷:加密與送出要一次做完,計數器才不會錯開。
async fn serve(mut session: Session, mut requests: mpsc::Receiver<Request>) -> Result<(), Error> {
    let mut waiting: HashMap<String, oneshot::Sender<String>> = HashMap::new();
    loop {
        tokio::select! {
            request = requests.recv() => {
                let Some(Request { id, text, reply }) = request else {
                    return Ok(());
                };
                waiting.retain(|_, reply| !reply.is_closed());
                waiting.insert(id, reply);
                session.send(&Frame::Text(text)).await?;
            }
            message = binary(&mut session.wire) => match session.channel.open(&message?).map_err(handshake_error)? {
                None | Some(Frame::Pong) => {}
                Some(Frame::Ping) => session.send(&Frame::Pong).await?,
                Some(Frame::Text(text)) => {
                    if let Ok(Envelope { request_id: Some(id) }) = serde_json::from_str(&text)
                        && let Some(reply) = waiting.remove(&id)
                    {
                        let _ = reply.send(text);
                    }
                }
                Some(_) => return Err(Error::ConnectionFailed),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use purrdr_relay_wire::pairing_wire::host_fingerprint;
    use serde_json::{Value, json};
    use tokio::time::Instant;

    use super::*;
    use crate::connector::Incoming;
    use crate::pairing::tests::{HostChannel, HostKeys, UP, client, host_keys, wire};

    const APP_KEY: &str = "b0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";
    const TOKEN: &str = "device-token-value";

    fn credentials(fingerprint: String) -> Credentials {
        Credentials {
            relay_url: "https://relay.example".to_owned(),
            room: "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd".to_owned(),
            host_fingerprint: fingerprint,
            app_key: APP_KEY.to_owned(),
            device_token: TOKEN.to_owned(),
        }
    }

    async fn request(host: &mut HostChannel) -> Value {
        match host.receive().await {
            Frame::Text(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("應該是文字訊息:{other:?}"),
        }
    }

    async fn reply(host: &mut HostChannel, message: Value) {
        host.send(Frame::Text(message.to_string())).await;
    }

    fn welcome(request_id: &Value) -> Value {
        json!({
            "type": "welcome", "request_id": request_id, "protocol_version": 1, "host_service_version": "0.30.0",
            "herdr": {"version": "0.9.5", "protocol": 1, "capabilities": []}, "read_only": false
        })
    }

    /// 開始連線,走到主機收到 `hello`。
    async fn greeted(keys: &HostKeys) -> (tokio::task::JoinHandle<Result<Connection, Error>>, HostChannel, Value) {
        let (near, far) = wire();
        let credentials = credentials(host_fingerprint(&keys.public));
        let connecting = tokio::spawn(async move { client(Some(Ok(near))).connect(&credentials).await });
        let mut host = far.accept(keys).await;
        assert!(host.receive().await == Frame::Auth(TOKEN.to_owned()), "第一個加密訊息是裝置權杖");
        let hello = request(&mut host).await;
        (connecting, host, hello)
    }

    async fn connected() -> (Connection, HostChannel) {
        let (connecting, mut host, hello) = greeted(&host_keys()).await;
        reply(&mut host, welcome(&hello["request_id"])).await;
        (connecting.await.unwrap().unwrap(), host)
    }

    #[tokio::test]
    async fn the_greeting_does_not_claim_support_for_a_host_without_herdr() {
        let (_connecting, _host, hello) = greeted(&host_keys()).await;
        assert_eq!(hello, json!({"type": "hello", "request_id": hello["request_id"], "protocol_version": 1}));
    }

    #[tokio::test]
    async fn pings_are_answered_while_idle_and_answers_reach_the_request_they_belong_to() {
        let (connection, mut host) = connected().await;
        host.send(Frame::Ping).await;
        assert!(host.receive().await == Frame::Pong);

        let answer = async {
            let (first, second) = (request(&mut host).await, request(&mut host).await);
            reply(&mut host, json!({"type": "from.a.newer.host"})).await;
            for (asked, status) in [(second, "done"), (first, "idle")] {
                let agent = json!({"pane_id": "p", "workspace_id": "w", "tab_id": "t", "status": status});
                reply(
                    &mut host,
                    json!({"type": "agents.list.result", "request_id": asked["request_id"], "workspaces": [], "agents": [agent]}),
                )
                .await;
            }
        };
        let (first, second, ()) = tokio::join!(connection.chats(), connection.chats(), answer);
        assert_eq!(first.unwrap()[0].status, crate::ChatStatus::Idle);
        assert_eq!(second.unwrap()[0].status, crate::ChatStatus::Done);
    }

    #[tokio::test]
    async fn another_host_never_sees_the_device_token() {
        let keys = host_keys();
        let (near, mut far) = wire();
        let connecting = tokio::spawn(async move { client(Some(Ok(near))).connect(&credentials("ab".repeat(32))).await });
        far.text(UP).await;
        assert!(far.from_client.recv().await.is_some());
        let public: String = keys.public.iter().map(|byte| format!("{byte:02x}")).collect();
        let answer = json!({"v": 1, "suite": "mlkem768-nkpsk0", "kem_ciphertext": "", "host_public_key": public});
        far.to_client.send(Incoming::Binary(answer.to_string().into_bytes())).await.unwrap();
        assert_eq!(connecting.await.unwrap().err(), Some(Error::HostMismatch));
        assert!(far.from_client.recv().await.is_none(), "協商之後什麼都沒送");
    }

    #[tokio::test]
    async fn a_host_that_refuses_or_closes_ends_the_connection() {
        let refused = |request_id: &Value| json!({"type": "error", "request_id": request_id, "code": "herdr_unavailable", "message": "x"});
        let (connecting, mut host, hello) = greeted(&host_keys()).await;
        reply(&mut host, refused(&hello["request_id"])).await;
        assert_eq!(connecting.await.unwrap().err(), Some(Error::ConnectionFailed));

        let (connection, mut host) = connected().await;
        let (chats, ()) = tokio::join!(connection.chats(), async {
            let asked = request(&mut host).await;
            reply(&mut host, refused(&asked["request_id"])).await;
        });
        assert_eq!(chats, Err(Error::ConnectionFailed));

        let close = Frame::Close {
            code: 4401,
            reason: "device_token_revoked".to_owned(),
        };
        let (chats, ()) = tokio::join!(connection.chats(), async {
            request(&mut host).await;
            host.send(close).await;
        });
        assert_eq!(chats, Err(Error::ConnectionFailed));
        assert_eq!(connection.chats().await, Err(Error::ConnectionFailed), "結束後不再送出");
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_never_answers_is_given_up_after_the_timeouts() {
        let started = Instant::now();
        let stuck = client(None);
        assert_eq!(stuck.connect(&credentials("ab".repeat(32))).await.err(), Some(Error::ConnectionFailed));
        assert_eq!(started.elapsed().as_secs(), 30);

        let (connection, _host) = connected().await;
        let started = Instant::now();
        assert_eq!(connection.chats().await, Err(Error::ConnectionFailed));
        assert_eq!(started.elapsed().as_secs(), 20);
    }

    #[tokio::test]
    async fn dropping_the_connection_closes_it_and_debug_output_carries_no_secrets() {
        let (connection, mut host) = connected().await;
        assert_eq!(format!("{connection:?}"), "Connection { .. }");
        drop(connection);
        assert!(host.far.from_client.recv().await.is_none());
    }
}
