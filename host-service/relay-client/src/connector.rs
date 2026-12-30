//! 建立通道的接點:經中繼服務 `/v1/app` 的 WebSocket,或直接連主機服務的 WebSocket。金鑰與權杖只放 header,不放網址。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{Sink, SinkExt, Stream, StreamExt};
use purrdr_relay_wire::device_link::LinkAddress;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior, timeout};
use yawc::close::CloseCode;
use yawc::{Frame, HttpRequestBuilder, OpCode, Options, WebSocket, WebSocketError};

use crate::deadline::Deadline;
use crate::error::Error;
use crate::host_setup::{HostTask, TaskOutput};
use crate::https::{Https, HttpsAnswer, HttpsFailure, HttpsRequest};
use crate::ssh::{SshPlace, SshReach, SshSettings};
use crate::ssh_destination::SshDestination;
use crate::ssh_host_key::SshHostKey;
use crate::tailscale_sign_in::Caller;
use crate::this_computer::{HostInstallation, ThisComputer};
use crate::traffic::TrafficCounter;

const QUEUE: usize = 128;
/// 撥號的上限。
pub(crate) const DIAL_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
/// 一次寫入卡住多久就當連線已死。
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// 放掉之後,送完剩下的資料與 Close 的時限。
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// yawc 拒絕「大於等於」上限的訊息。
const MESSAGE_LIMIT: usize = 65_535 + 1;
/// `PING_WINDOW` 之內收到更多協定 ping 就斷線。
const MAXIMUM_PINGS: u32 = 20;
const PING_WINDOW: Duration = Duration::from_secs(10);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 連到哪個中繼服務、哪個房間、用哪把 app 金鑰。`Debug` 不印內容。
pub struct Dial {
    pub relay_url: String,
    pub room: String,
    pub app_key: String,
    /// 收送的位元組記在這裡。
    pub traffic: TrafficCounter,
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
    /// 經中繼時是中繼服務自己的通知(JSON),不是主機送的;直接連線時是主機送的協定訊息。
    Text(String),
    /// 主機送的資料。
    Binary(Vec<u8>),
    /// 另一端的心跳,說明它還在。
    Ping,
    /// 另一端(中繼服務,或直接連線時的主機)關閉了連線,帶它給的關閉碼;之後不會再有東西。
    Closed(Option<u16>),
}

/// 不經中繼、直接連的主機在哪裡。
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Place {
    ThisComputer,
    Ssh(SshPlace),
    /// 有指紋就只認那把公鑰。
    Https(LinkAddress),
}

/// 一條連線:經中繼時送出密文,直接連線時送出協定訊息(JSON);`incoming` 結束或給 [`Incoming::Closed`] 代表斷線,放掉任一端就關閉。
pub struct Wire<T = Vec<u8>> {
    pub incoming: mpsc::Receiver<Incoming>,
    pub outgoing: mpsc::Sender<T>,
}

/// 怎麼建立一條通道;連上之後的事與它無關。只實作 [`Connector::connect`] 就是只有中繼。
pub trait Connector: Send + Sync {
    /// 連上中繼服務。
    fn connect(&self, dial: Dial) -> BoxFuture<'_, Result<Wire, DialError>>;

    /// 這台電腦上的主機服務能不能加入。
    fn this_computer(&self) -> BoxFuture<'_, ThisComputer> {
        Box::pin(async { ThisComputer::NotInstalled })
    }

    /// 以 SSH 登入主機看看;主機金鑰沒見過時不登入,交出指紋。
    fn reach_ssh(&self, _destination: SshDestination) -> BoxFuture<'_, Result<SshReach, Error>> {
        Box::pin(async { Err(Error::SshNotInstalled) })
    }

    /// 使用者確認過指紋,記住這把主機金鑰。
    fn trust_ssh(&self, _host_key: SshHostKey) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async { Err(Error::SshNotInstalled) })
    }

    /// 在以 SSH 登入的主機上執行一項固定的指令,等它做完。
    fn run_on_host(&self, _place: SshPlace, _task: HostTask) -> BoxFuture<'_, Result<TaskOutput, Error>> {
        Box::pin(async { Err(Error::SshNotInstalled) })
    }

    /// 以 SSH 登入的主機上,主機服務有沒有在執行。
    fn runs_on_host(&self, _place: SshPlace) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async { Err(Error::SshNotInstalled) })
    }

    /// 以那台電腦的登入身分換一個裝置權杖。`caller` 不等了就不再等使用者登入。
    fn join(&self, _place: Place, _device_name: String, _caller: Caller) -> BoxFuture<'_, Result<String, Error>> {
        Box::pin(async { Err(Error::HostNotInstalled) })
    }

    /// 對 HTTPS 位址上的主機服務送一個請求。
    fn https(&self, _server: LinkAddress, _request: HttpsRequest) -> BoxFuture<'_, Result<HttpsAnswer, HttpsFailure>> {
        Box::pin(async { Err(HttpsFailure::Unreachable) })
    }

    /// 直接連上主機服務。權杖不被接受時照樣連上,由主機說明原因後關閉。期限由呼叫端看,途中要等使用者登入時移動 `deadline`。收送的位元組記在 `traffic`。
    fn open(&self, _place: Place, _device_token: String, _deadline: Deadline, _traffic: TrafficCounter) -> BoxFuture<'_, Result<Wire<String>, Error>> {
        Box::pin(async { Err(Error::HostNotInstalled) })
    }
}

pub(crate) async fn dial(connector: &dyn Connector, target: Dial) -> Result<Wire, DialError> {
    timeout(DIAL_TIMEOUT, connector.connect(target)).await.unwrap_or(Err(DialError::Network))
}

/// 正式的通道。`installation` 是這台電腦的主機服務;找不到家目錄時沒有。`ssh` 沒設定就不能用 SSH。
#[derive(Default)]
pub(crate) struct WebSocketConnector {
    installation: Option<HostInstallation>,
    ssh: Option<SshSettings>,
    https: Https,
    #[cfg(test)]
    plaintext: bool,
}

impl WebSocketConnector {
    pub(crate) fn new(installation: Option<HostInstallation>, ssh: Option<SshSettings>) -> Self {
        WebSocketConnector {
            installation,
            ssh,
            ..WebSocketConnector::default()
        }
    }

    fn installed(&self) -> Result<&HostInstallation, Error> {
        self.installation.as_ref().ok_or(Error::HostNotInstalled)
    }

    fn ssh(&self) -> Result<&SshSettings, Error> {
        self.ssh.as_ref().ok_or(Error::ConnectionFailed)
    }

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
                .with_options(Options::default().with_limits(MESSAGE_LIMIT, MESSAGE_LIMIT))
                .with_request(request)
                .await
                .map_err(|error| match error {
                    WebSocketError::InvalidStatusCode(status) => DialError::Rejected(status),
                    _ => DialError::Network,
                })?;
            Ok(carry(socket, Frame::binary, (), dial.traffic))
        })
    }

    fn this_computer(&self) -> BoxFuture<'_, ThisComputer> {
        Box::pin(async move {
            match &self.installation {
                Some(installation) => installation.state().await,
                None => ThisComputer::NotInstalled,
            }
        })
    }

    fn reach_ssh(&self, destination: SshDestination) -> BoxFuture<'_, Result<SshReach, Error>> {
        Box::pin(async move { self.ssh()?.reach(&destination).await })
    }

    fn trust_ssh(&self, host_key: SshHostKey) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move { self.ssh()?.trust(&host_key).await })
    }

    fn run_on_host(&self, place: SshPlace, task: HostTask) -> BoxFuture<'_, Result<TaskOutput, Error>> {
        Box::pin(async move { self.ssh()?.run(&place, &task).await })
    }

    fn runs_on_host(&self, place: SshPlace) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move { self.ssh()?.is_running(&place).await })
    }

    fn join(&self, place: Place, device_name: String, caller: Caller) -> BoxFuture<'_, Result<String, Error>> {
        Box::pin(async move {
            match place {
                Place::ThisComputer => self.installed()?.join(&device_name).await,
                Place::Ssh(place) => self.ssh()?.join(&place, &device_name, caller).await,
                Place::Https(_) => Err(Error::ConnectionFailed),
            }
        })
    }

    fn https(&self, server: LinkAddress, request: HttpsRequest) -> BoxFuture<'_, Result<HttpsAnswer, HttpsFailure>> {
        Box::pin(async move { self.https.request(&server, request).await })
    }

    fn open(&self, place: Place, device_token: String, deadline: Deadline, traffic: TrafficCounter) -> BoxFuture<'_, Result<Wire<String>, Error>> {
        Box::pin(async move {
            match place {
                Place::ThisComputer => self.installed()?.open(&device_token, traffic).await,
                Place::Ssh(place) => self.ssh()?.open(&place, &device_token, deadline, traffic).await,
                Place::Https(server) => self.https.open(&server, &device_token, traffic).await,
            }
        })
    }
}

/// 在背景搬 WebSocket 的兩個方向;兩個方向都結束、放掉 `socket` 之後才放掉 `held`。
pub(crate) fn carry<S, T>(socket: WebSocket<S>, frame: fn(T) -> Frame, held: impl Send + Sync + 'static, traffic: TrafficCounter) -> Wire<T>
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    T: Send + 'static,
{
    let (sink, stream) = socket.split();
    let (received, incoming) = mpsc::channel(QUEUE);
    let (outgoing, to_send) = mpsc::channel(QUEUE);
    let (reading, reader_ended) = oneshot::channel::<()>();
    let (writing, writer_ended) = oneshot::channel::<()>();
    let held = Arc::new(held);
    let also_held = held.clone();
    let arrived = traffic.clone();
    tokio::spawn(async move {
        let _held = held;
        let _reading = reading;
        tokio::select! {
            () = read(stream, &received, &arrived) => {}
            () = received.closed() => {}
            _ = writer_ended => {}
        }
    });
    tokio::spawn(async move {
        let _held = also_held;
        let _writing = writing;
        let closing = async {
            let _ = reader_ended.await;
            tokio::time::sleep(CLOSE_TIMEOUT).await;
        };
        tokio::select! {
            () = write(sink, to_send, frame, &traffic) => {}
            () = closing => {}
        }
    });
    Wire { incoming, outgoing }
}

/// 把收到的訊息交出去,直到斷線、接收端放掉,或 ping 過量。
async fn read(mut stream: impl Stream<Item = Frame> + Unpin, received: &mpsc::Sender<Incoming>, traffic: &TrafficCounter) {
    let mut window = Instant::now();
    let mut pings = 0;
    while let Some(frame) = stream.next().await {
        if matches!(frame.opcode(), OpCode::Text | OpCode::Binary) {
            traffic.received(frame.payload().len());
        }
        let event = match frame.opcode() {
            OpCode::Text => String::from_utf8(frame.payload().to_vec()).ok().map(Incoming::Text),
            OpCode::Binary => Some(Incoming::Binary(frame.payload().to_vec())),
            OpCode::Close => {
                let _ = received.send(Incoming::Closed(frame.close_code().map(u16::from))).await;
                return;
            }
            OpCode::Ping => {
                if window.elapsed() >= PING_WINDOW {
                    window = Instant::now();
                    pings = 0;
                }
                pings += 1;
                if pings > MAXIMUM_PINGS {
                    return;
                }
                Some(Incoming::Ping)
            }
            _ => None,
        };
        if let Some(event) = event
            && received.send(event).await.is_err()
        {
            return;
        }
    }
}

/// 送出資料與定時 ping;送出端放掉後送 Close。
async fn write<T>(mut sink: impl Sink<Frame> + Unpin, mut to_send: mpsc::Receiver<T>, frame: fn(T) -> Frame, traffic: &TrafficCounter) {
    let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
    keepalive.set_missed_tick_behavior(MissedTickBehavior::Delay);
    keepalive.tick().await;
    loop {
        let (next, content) = tokio::select! {
            message = to_send.recv() => match message {
                Some(message) => {
                    let next = frame(message);
                    let content = next.payload().len();
                    (next, content)
                }
                None => break,
            },
            _ = keepalive.tick() => (Frame::ping(Vec::new()), 0),
        };
        if !matches!(timeout(SEND_TIMEOUT, sink.send(next)).await, Ok(Ok(()))) {
            return;
        }
        traffic.sent(content);
    }
    let _ = timeout(CLOSE_TIMEOUT, sink.send(Frame::close(CloseCode::Normal, ""))).await;
}

#[cfg(test)]
// tungstenite 的握手 callback 簽名固定回大的 ErrorResponse，不是我們能改的。
#[allow(clippy::result_large_err)]
pub(crate) mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::http::StatusCode;

    use super::*;

    /// 不帶內容、未遮罩的 ping 框。
    const PING: &[u8] = &[0x89, 0];
    const ROOM: &str = "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd";
    const KEY: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";

    fn dial(port: u16) -> Dial {
        Dial {
            relay_url: format!("https://127.0.0.1:{port}"),
            room: ROOM.to_owned(),
            app_key: KEY.to_owned(),
            traffic: TrafficCounter::default(),
        }
    }

    pub(crate) fn plaintext() -> WebSocketConnector {
        WebSocketConnector {
            plaintext: true,
            ..WebSocketConnector::default()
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

        let mut wire = plaintext().connect(dial(port)).await.unwrap();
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
            let result = plaintext().connect(dial(port)).await;
            assert_eq!(result.err(), Some(DialError::Rejected(status)));
        }
    }

    /// 完成 WebSocket 握手後交出底下的 TCP:之後由測試直接寫框,不會自動回 Close 或 pong。
    async fn connected() -> (Wire, TcpStream) {
        let (listener, port) = listen().await;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            tokio_tungstenite::accept_async(stream).await.unwrap().into_inner()
        });
        let wire = plaintext().connect(dial(port)).await.unwrap();
        (wire, server.await.unwrap())
    }

    async fn within<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(20), future).await.expect("連線沒有放掉")
    }

    /// 持續送 ping、不理會收到的東西,直到對方放掉 TCP。
    async fn ping_until_gone(relay: &mut TcpStream) {
        let mut buffer = [0; 4096];
        let mut pings = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                read = relay.read(&mut buffer) => if matches!(read, Ok(0) | Err(_)) {
                    return;
                },
                _ = pings.tick() => if relay.write_all(PING).await.is_err() {
                    return;
                },
            }
        }
    }

    #[tokio::test]
    async fn dropping_the_wire_releases_the_connection_even_if_the_relay_ignores_close() {
        let (wire, mut relay) = connected().await;
        drop(wire);
        within(ping_until_gone(&mut relay)).await;
    }

    #[tokio::test]
    async fn dropping_the_sending_half_alone_also_releases_the_connection() {
        let (Wire { incoming, outgoing }, mut relay) = connected().await;
        drop(outgoing);
        within(ping_until_gone(&mut relay)).await;
        drop(incoming);
    }

    #[tokio::test]
    async fn dropping_the_wire_releases_a_connection_whose_relay_stopped_reading() {
        let (wire, mut relay) = connected().await;
        let stuck = async {
            loop {
                wire.outgoing.send(vec![0; 60_000]).await.unwrap();
            }
        };
        tokio::time::timeout(Duration::from_secs(1), stuck).await.expect_err("送出端要先卡住");
        drop(wire);
        within(async {
            while relay.write_all(PING).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await;
    }

    #[tokio::test]
    async fn the_close_code_of_the_relay_is_reported_before_the_connection_ends() {
        for (frame, expected) in [(&[0x88, 2, 0x0f, 0xa0][..], Some(4000)), (&[0x88, 0], None)] {
            let (mut wire, mut relay) = connected().await;
            relay.write_all(frame).await.unwrap();
            assert!(matches!(within(wire.incoming.recv()).await, Some(Incoming::Closed(code)) if code == expected));
            assert!(within(wire.incoming.recv()).await.is_none());
        }
    }

    #[tokio::test]
    async fn a_flood_of_pings_ends_the_connection_but_a_few_do_not() {
        let (mut wire, mut relay) = connected().await;
        relay.write_all(&PING.repeat(5)).await.unwrap();
        relay.write_all(&[0x82, 1, 7]).await.unwrap();
        for _ in 0..5 {
            assert!(matches!(within(wire.incoming.recv()).await, Some(Incoming::Ping)));
        }
        assert!(matches!(within(wire.incoming.recv()).await, Some(Incoming::Binary(bytes)) if bytes == [7]));

        let flood = tokio::spawn(async move { while relay.write_all(&PING.repeat(1000)).await.is_ok() {} });
        within(async { while let Some(Incoming::Ping) = wire.incoming.recv().await {} }).await;
        within(flood).await.unwrap();
    }

    #[tokio::test]
    async fn the_largest_noise_message_is_accepted_and_one_byte_more_is_not() {
        let (mut wire, mut relay) = connected().await;
        let message = |length: usize| {
            let mut frame = vec![0x82, 127];
            frame.extend_from_slice(&(length as u64).to_be_bytes());
            frame.resize(frame.len() + length, 0);
            frame
        };
        relay.write_all(&message(65_535)).await.unwrap();
        assert!(matches!(within(wire.incoming.recv()).await, Some(Incoming::Binary(bytes)) if bytes.len() == 65_535));
        relay.write_all(&message(65_536)).await.unwrap();
        assert!(within(wire.incoming.recv()).await.is_none());
    }

    #[tokio::test]
    async fn what_arrived_is_counted_even_when_nobody_takes_it() {
        let (listener, port) = listen().await;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            tokio_tungstenite::accept_async(stream).await.unwrap().into_inner()
        });
        let target = dial(port);
        let traffic = target.traffic.clone();
        let wire = plaintext().connect(target).await.unwrap();
        let mut relay = server.await.unwrap();
        relay.write_all(&[0x89, 2, 1, 1]).await.unwrap();
        relay.write_all(&[0x82, 3, 7, 7, 7, 0x81, 2, b'{', b'}']).await.unwrap();
        drop(relay);
        within(wire.outgoing.closed()).await;
        assert_eq!((traffic.read().received, traffic.read().sent), (5, 0));
    }

    #[tokio::test]
    async fn only_what_was_written_is_counted_as_sent() {
        let (outgoing, to_send) = mpsc::channel(8);
        for length in [3, 40, 500] {
            outgoing.send(vec![0; length]).await.unwrap();
        }
        let breaks_at_the_third = futures_util::sink::unfold(0, |written, _: Frame| async move { if written < 2 { Ok(written + 1) } else { Err(()) } });
        let traffic = TrafficCounter::default();
        write(Box::pin(breaks_at_the_third), to_send, Frame::binary, &traffic).await;
        assert_eq!(traffic.read().sent, 43);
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
