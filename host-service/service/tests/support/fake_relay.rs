//! 行程內的假 relay(raychiutw/purrdr.host#219):同時模擬後台的領憑證 API 與中繼服務的 WebSocket
//! (線格式同 purrdr.server 的 `relay/src/room.ts`:主機收到的資料前接 16 bytes 連線 id、通知是 JSON 文字)。
//! 不碰網路;時間由 tokio 的暫停時鐘決定。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use purrdr_host_service::relay::link::BoxFuture;
use purrdr_host_service::relay::{ConnectError, Pairing, RelayBackend, RelayConnector, RelayLink, Ticket, TicketError, TicketSource, WireIn, WireOut};
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

/// 預設發的憑證附的中繼網址(後台下發;主機沒有別的來源)。
pub const DEFAULT_RELAY_URL: &str = "wss://relay.example";
pub const TICKET_LIFETIME: Duration = Duration::from_secs(120);

/// 連線 id(16 bytes)的十六進位字串。
pub fn id_hex(id: [u8; 16]) -> String {
    id.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Clone)]
pub struct FakeRelay {
    inner: Arc<Inner>,
}

struct Inner {
    tickets: Mutex<VecDeque<Result<Ticket, TicketError>>>,
    ticket_requests: AtomicUsize,
    issued: AtomicUsize,
    connects: Mutex<VecDeque<Result<(), ConnectError>>>,
    connect_attempts: Mutex<Vec<Instant>>,
    tokens_presented: Mutex<Vec<String>>,
    urls_dialed: Mutex<Vec<String>>,
    connections: Mutex<Vec<FakeConnection>>,
    arrived: Notify,
    auto_pong: AtomicBool,
}

impl FakeRelay {
    pub fn new() -> Self {
        FakeRelay {
            inner: Arc::new(Inner {
                tickets: Mutex::default(),
                ticket_requests: AtomicUsize::new(0),
                issued: AtomicUsize::new(0),
                connects: Mutex::default(),
                connect_attempts: Mutex::default(),
                tokens_presented: Mutex::default(),
                urls_dialed: Mutex::default(),
                connections: Mutex::default(),
                arrived: Notify::new(),
                auto_pong: AtomicBool::new(true),
            }),
        }
    }

    pub fn backend(&self) -> RelayBackend {
        RelayBackend {
            tickets: Arc::new(self.clone()),
            connector: Arc::new(self.clone()),
        }
    }

    /// 下一次領憑證回這個結果(先進先出;用完回到預設:發一張 2 分鐘的新憑證)。
    pub fn script_ticket(&self, result: Result<Ticket, TicketError>) {
        self.inner.tickets.lock().unwrap().push_back(result);
    }

    /// 下一次連線的結果(先進先出;用完回到預設:接受)。
    pub fn script_connect(&self, result: Result<(), ConnectError>) {
        self.inner.connects.lock().unwrap().push_back(result);
    }

    /// 新連線的協定 ping 要不要自動回 pong(預設要)。
    pub fn set_auto_pong(&self, enabled: bool) {
        self.inner.auto_pong.store(enabled, Ordering::SeqCst);
    }

    pub fn ticket_requests(&self) -> usize {
        self.inner.ticket_requests.load(Ordering::SeqCst)
    }

    pub fn connect_attempts(&self) -> Vec<Instant> {
        self.inner.connect_attempts.lock().unwrap().clone()
    }

    /// 連線時出示過的憑證內容(依序)。
    pub fn tokens_presented(&self) -> Vec<String> {
        self.inner.tokens_presented.lock().unwrap().clone()
    }

    /// 連線時撥的中繼網址(依序;只有網址,不含憑證)。
    pub fn urls_dialed(&self) -> Vec<String> {
        self.inner.urls_dialed.lock().unwrap().clone()
    }

    /// 等到第 `count` 條連線出現(之後可用 `connection(count - 1)`);用暫停時鐘時虛擬時間會前進。
    pub async fn wait_for_connection(&self, count: usize) -> FakeConnection {
        loop {
            let notified = self.inner.arrived.notified();
            if let Some(connection) = self.inner.connections.lock().unwrap().get(count - 1).cloned() {
                return connection;
            }
            notified.await;
        }
    }

    pub fn connection_count(&self) -> usize {
        self.inner.connections.lock().unwrap().len()
    }
}

impl TicketSource for FakeRelay {
    fn fetch<'a>(&'a self, _pairing: &'a Pairing) -> BoxFuture<'a, Result<Ticket, TicketError>> {
        Box::pin(async move {
            self.inner.ticket_requests.fetch_add(1, Ordering::SeqCst);
            if let Some(scripted) = self.inner.tickets.lock().unwrap().pop_front() {
                return scripted;
            }
            let number = self.inner.issued.fetch_add(1, Ordering::SeqCst);
            Ok(Ticket::new(format!("TICKET-SECRET-{number}"), TICKET_LIFETIME).with_relay_url(DEFAULT_RELAY_URL))
        })
    }
}

impl RelayConnector for FakeRelay {
    fn connect<'a>(&'a self, _pairing: &'a Pairing, ticket: &'a Ticket) -> BoxFuture<'a, Result<RelayLink, ConnectError>> {
        Box::pin(async move {
            self.inner.connect_attempts.lock().unwrap().push(Instant::now());
            self.inner.tokens_presented.lock().unwrap().push(ticket.token().to_owned());
            self.inner.urls_dialed.lock().unwrap().push(ticket.relay_url().unwrap_or_default().to_owned());
            if let Some(Err(error)) = self.inner.connects.lock().unwrap().pop_front() {
                return Err(error);
            }
            let (to_host, incoming) = mpsc::channel(256);
            let (outgoing, from_host) = mpsc::channel(256);
            let (data_sender, data) = mpsc::unbounded_channel();
            let connection = FakeConnection {
                to_host,
                data: Arc::new(tokio::sync::Mutex::new(data)),
                pings: Arc::new(AtomicUsize::new(0)),
                closed_by_host: Arc::new(AtomicBool::new(false)),
            };
            let pump = connection.clone();
            let auto_pong = self.inner.auto_pong.load(Ordering::SeqCst);
            tokio::spawn(async move {
                let mut from_host: mpsc::Receiver<WireOut> = from_host;
                while let Some(out) = from_host.recv().await {
                    match out {
                        WireOut::Ping => {
                            pump.pings.fetch_add(1, Ordering::SeqCst);
                            if auto_pong {
                                let _ = pump.to_host.send(WireIn::Pong).await;
                            }
                        }
                        WireOut::Binary(bytes) => {
                            let _ = data_sender.send(bytes);
                        }
                        WireOut::Close => {
                            pump.closed_by_host.store(true, Ordering::SeqCst);
                        }
                    }
                }
                // 主機放掉連線(沒有 Close 也算)。
                pump.closed_by_host.store(true, Ordering::SeqCst);
            });
            self.inner.connections.lock().unwrap().push(connection);
            self.inner.arrived.notify_waiters();
            Ok(RelayLink { incoming, outgoing })
        })
    }
}

/// 假 relay 上的一條主機連線。
#[derive(Clone)]
pub struct FakeConnection {
    to_host: mpsc::Sender<WireIn>,
    data: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>>,
    pings: Arc<AtomicUsize>,
    closed_by_host: Arc<AtomicBool>,
}

impl FakeConnection {
    pub async fn app_up(&self, id: [u8; 16]) {
        let notice = format!(r#"{{"type":"app","state":"up","id":"{}"}}"#, id_hex(id));
        self.to_host.send(WireIn::Text(notice)).await.unwrap();
    }

    pub async fn app_down(&self, id: [u8; 16]) {
        let notice = format!(r#"{{"type":"app","state":"down","id":"{}"}}"#, id_hex(id));
        self.to_host.send(WireIn::Text(notice)).await.unwrap();
    }

    /// app 送來的資料:前面接連線 id。
    pub async fn app_sends(&self, id: [u8; 16], payload: &[u8]) {
        let mut framed = id.to_vec();
        framed.extend_from_slice(payload);
        self.to_host.send(WireIn::Binary(framed)).await.unwrap();
    }

    /// 主機送給 app 的下一筆資料(連線 id, 內容)。
    pub async fn app_receives(&self) -> ([u8; 16], Vec<u8>) {
        let bytes = self.data.lock().await.recv().await.expect("主機連線結束");
        let (id, payload) = bytes.split_first_chunk::<16>().expect("資料前有連線 id");
        (*id, payload.to_vec())
    }

    /// 中繼服務關閉這條連線(帶 close code),或平台回收(None)。
    pub async fn close(&self, code: Option<u16>) {
        let _ = self.to_host.send(WireIn::Close(code)).await;
    }

    pub fn pings(&self) -> usize {
        self.pings.load(Ordering::SeqCst)
    }

    /// 主機端已經放掉這條連線(關閉或不再使用)。
    pub fn host_gone(&self) -> bool {
        self.closed_by_host.load(Ordering::SeqCst)
    }
}

/// 讓其他 task 跑完手上能做的事(暫停時鐘下不前進時間)。
pub async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}
