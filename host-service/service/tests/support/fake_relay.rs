//! 行程內的假 relay(raychiutw/purrdr.host#219、#331):模擬中繼服務的 WebSocket
//! (線格式同 purrdr.server 的 `relay/src/room.ts`:主機收到的資料前接 16 bytes 連線 id、通知是 JSON 文字)。
//! 不碰網路;時間由 tokio 的暫停時鐘決定。
//! app 那一側(raychiutw/purrdr.host#457)實作 client 的連線接點:依房間與主機送來的 `app_keys` 清單放行,不在清單上回 401;清單拿掉長期金鑰就以 4001 斷線,配對用的不斷;
//! 同一把金鑰再連就以 4000 取代舊的;主機離線或重新連上時通知 app(同 `room.ts`)。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use purrdr_host_service::relay::link::BoxFuture;
use purrdr_host_service::relay::{ConnectError, Pairing, RelayBackend, RelayConnector, RelayLink, WireIn, WireOut};
use purrdr_relay_client::test_support::{Connector, Dial, DialError, Incoming, Wire};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::Instant;

/// 連線 id(16 bytes)的十六進位字串。
pub fn id_hex(id: [u8; 16]) -> String {
    hex(&id)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 64 位 hex 金鑰(解成 32 bytes)的 SHA-256。
fn key_hash(key: &str) -> String {
    let bytes: Vec<u8> = (0..key.len() / 2)
        .map(|index| u8::from_str_radix(&key[index * 2..index * 2 + 2], 16).unwrap())
        .collect();
    hex(&Sha256::digest(bytes))
}

#[derive(Clone)]
pub struct FakeRelay {
    inner: Arc<Inner>,
}

struct Inner {
    connects: Mutex<VecDeque<Result<(), ConnectError>>>,
    connect_attempts: Mutex<Vec<Instant>>,
    keys_presented: Mutex<Vec<String>>,
    urls_dialed: Mutex<Vec<String>>,
    connections: Mutex<Vec<FakeConnection>>,
    arrived: Notify,
    auto_pong: AtomicBool,
    apps_admitted: AtomicUsize,
    app_keys_presented: Mutex<Vec<String>>,
}

impl FakeRelay {
    pub fn new() -> Self {
        FakeRelay {
            inner: Arc::new(Inner {
                connects: Mutex::default(),
                connect_attempts: Mutex::default(),
                keys_presented: Mutex::default(),
                urls_dialed: Mutex::default(),
                connections: Mutex::default(),
                arrived: Notify::new(),
                auto_pong: AtomicBool::new(true),
                apps_admitted: AtomicUsize::new(0),
                app_keys_presented: Mutex::default(),
            }),
        }
    }

    pub fn backend(&self) -> RelayBackend {
        RelayBackend {
            connector: Arc::new(self.clone()),
        }
    }

    /// 下一次連線的結果(先進先出;用完回到預設:接受)。
    pub fn script_connect(&self, result: Result<(), ConnectError>) {
        self.inner.connects.lock().unwrap().push_back(result);
    }

    /// 新連線的協定 ping 要不要自動回 pong(預設要)。
    pub fn set_auto_pong(&self, enabled: bool) {
        self.inner.auto_pong.store(enabled, Ordering::SeqCst);
    }

    pub fn connect_attempts(&self) -> Vec<Instant> {
        self.inner.connect_attempts.lock().unwrap().clone()
    }

    /// 連線時出示過的主機中繼金鑰(依序)。
    pub fn keys_presented(&self) -> Vec<String> {
        self.inner.keys_presented.lock().unwrap().clone()
    }

    /// client 連線時出示過的 app 金鑰(依序,含被拒絕的)。
    pub fn app_keys_presented(&self) -> Vec<String> {
        self.inner.app_keys_presented.lock().unwrap().clone()
    }

    /// 連線時撥的中繼服務網址(依序;只有網址,不含金鑰)。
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

impl RelayConnector for FakeRelay {
    fn connect<'a>(&'a self, pairing: &'a Pairing) -> BoxFuture<'a, Result<RelayLink, ConnectError>> {
        Box::pin(async move {
            self.inner.connect_attempts.lock().unwrap().push(Instant::now());
            self.inner.keys_presented.lock().unwrap().push(pairing.key.as_str().to_owned());
            self.inner.urls_dialed.lock().unwrap().push(pairing.relay_url.clone());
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
                texts: Arc::default(),
                closed_by_host: Arc::new(AtomicBool::new(false)),
                room: key_hash(pairing.key.as_str()),
                apps: Arc::default(),
                pairings_gone: Arc::default(),
                app_messages: Arc::default(),
                keys_changed: Arc::new(Notify::new()),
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
                            if !pump.deliver_to_app(&bytes).await {
                                let _ = data_sender.send(bytes);
                            }
                        }
                        WireOut::Text(text) => {
                            pump.texts.lock().unwrap().push(text);
                            pump.drop_unlisted_apps().await;
                            pump.keys_changed.notify_waiters();
                        }
                        WireOut::Close => {
                            pump.closed_by_host.store(true, Ordering::SeqCst);
                        }
                    }
                }
                // 主機放掉連線(沒有 Close 也算)。
                pump.closed_by_host.store(true, Ordering::SeqCst);
                pump.tell_apps(HOST_DOWN);
            });
            {
                let mut connections = self.inner.connections.lock().unwrap();
                for replaced in connections.iter().filter(|other| other.room == connection.room) {
                    replaced.tell_apps(HOST_UP);
                }
                connections.push(connection);
            }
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
    texts: Arc<Mutex<Vec<String>>>,
    closed_by_host: Arc<AtomicBool>,
    room: String,
    apps: Arc<Mutex<HashMap<[u8; 16], AppConnection>>>,
    pairings_gone: Arc<watch::Sender<usize>>,
    app_messages: Arc<Mutex<Vec<Vec<u8>>>>,
    keys_changed: Arc<Notify>,
}

/// 經 client 連進來的一條 app 連線。
struct AppConnection {
    id: [u8; 16],
    key_hash: String,
    scope: String,
    to_app: mpsc::Sender<Incoming>,
}

const HOST_UP: &str = r#"{"type":"peer","state":"up"}"#;
const HOST_DOWN: &str = r#"{"type":"peer","state":"down"}"#;

fn app_up_notice(id: [u8; 16], scope: &str) -> String {
    format!(r#"{{"type":"app","state":"up","id":"{}","scope":"{scope}"}}"#, id_hex(id))
}

/// 清單裡這把 app 金鑰的用途;不在清單上回 `None`。
fn scope_in(list: &serde_json::Value, key_hash: &str) -> Option<String> {
    let entry = list["keys"].as_array()?.iter().find(|entry| entry["hash"] == key_hash)?;
    entry["scope"].as_str().map(str::to_owned)
}

impl Connector for FakeRelay {
    fn connect(&self, dial: Dial) -> purrdr_relay_client::test_support::BoxFuture<'_, Result<Wire, DialError>> {
        Box::pin(async move {
            self.inner.app_keys_presented.lock().unwrap().push(dial.app_key.clone());
            let in_room: Vec<FakeConnection> = self
                .inner
                .connections
                .lock()
                .unwrap()
                .iter()
                .rev()
                .filter(|connection| connection.room == dial.room)
                .cloned()
                .collect();
            let key_hash = key_hash(&dial.app_key);
            let listed = in_room.iter().find_map(FakeConnection::app_keys);
            let Some(scope) = listed.and_then(|list| scope_in(&list, &key_hash)) else {
                return Err(DialError::Rejected(401));
            };
            let number = self.inner.apps_admitted.fetch_add(1, Ordering::SeqCst) as u8;
            let id = [0xa0 + number; 16];
            let (to_app, incoming) = mpsc::channel(64);
            let (outgoing, mut from_app) = mpsc::channel::<Vec<u8>>(64);
            let Some(connection) = in_room
                .into_iter()
                .find(|connection| !connection.host_gone() && !connection.to_host.is_closed())
            else {
                to_app.send(Incoming::Text(HOST_DOWN.to_owned())).await.unwrap();
                tokio::spawn(async move {
                    while from_app.recv().await.is_some() {}
                    drop(to_app);
                });
                return Ok(Wire { incoming, outgoing });
            };
            connection.disconnect_apps(Some(4000), |app| app.key_hash == key_hash).await;
            to_app.send(Incoming::Text(HOST_UP.to_owned())).await.unwrap();
            let _ = connection.to_host.send(WireIn::Text(app_up_notice(id, &scope))).await;
            connection.apps.lock().unwrap().insert(id, AppConnection { id, key_hash, scope, to_app });
            tokio::spawn(async move {
                while let Some(message) = from_app.recv().await {
                    connection.app_messages.lock().unwrap().push(message.clone());
                    if connection.apps.lock().unwrap().contains_key(&id) {
                        let _ = connection.to_host.send(WireIn::Binary([&id[..], &message].concat())).await;
                    }
                }
                connection.disconnect_apps(None, |app| app.id == id).await;
            });
            Ok(Wire { incoming, outgoing })
        })
    }
}

impl FakeConnection {
    /// 主機最後送來的 app 金鑰清單。
    fn app_keys(&self) -> Option<serde_json::Value> {
        let texts = self.texts.lock().unwrap();
        let mut messages = texts.iter().rev().filter_map(|text| serde_json::from_str::<serde_json::Value>(text).ok());
        messages.find(|message| message["type"] == "app_keys")
    }

    fn app_key_scope(&self, key_hash: &str) -> Option<String> {
        scope_in(&self.app_keys()?, key_hash)
    }

    /// 等主機的清單列出(或拿掉)這把 app 金鑰。
    pub async fn wait_until_app_key_is_listed(&self, app_key: &str, listed: bool) {
        let key_hash = key_hash(app_key);
        loop {
            let changed = self.keys_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.app_key_scope(&key_hash).is_some() == listed {
                return;
            }
            changed.await;
        }
    }

    /// client 送過的所有訊息(依序)。
    pub fn app_messages(&self) -> Vec<Vec<u8>> {
        self.app_messages.lock().unwrap().clone()
    }

    async fn deliver_to_app(&self, framed: &[u8]) -> bool {
        let (id, payload) = framed.split_first_chunk::<16>().expect("資料前有連線 id");
        let to_app = self.apps.lock().unwrap().get(id).map(|app| app.to_app.clone());
        match to_app {
            Some(to_app) => {
                let _ = to_app.send(Incoming::Binary(payload.to_vec())).await;
                true
            }
            None => false,
        }
    }

    async fn drop_unlisted_apps(&self) {
        let unlisted = |app: &AppConnection| app.scope == "device" && self.app_key_scope(&app.key_hash).as_deref() != Some("device");
        self.disconnect_apps(Some(4001), unlisted).await;
    }

    /// 中繼服務切斷所有 app 連線(帶關閉碼;`None` 是沒有說明就斷),並通知主機。
    pub async fn drop_apps(&self, code: Option<u16>) {
        self.disconnect_apps(code, |_| true).await;
    }

    async fn disconnect_apps(&self, code: Option<u16>, matches: impl Fn(&AppConnection) -> bool) {
        let gone: Vec<AppConnection> = self.apps.lock().unwrap().extract_if(|_, app| matches(app)).map(|(_, app)| app).collect();
        for app in gone {
            let _ = app.to_app.try_send(Incoming::Closed(code));
            let notice = format!(r#"{{"type":"app","state":"down","id":"{}"}}"#, id_hex(app.id));
            let _ = self.to_host.send(WireIn::Text(notice)).await;
            if app.scope == "pairing" {
                self.pairings_gone.send_modify(|gone| *gone += 1);
            }
        }
    }

    /// 已經告訴主機離開了的配對連線有幾條。
    pub fn pairings_gone(&self) -> watch::Receiver<usize> {
        self.pairings_gone.subscribe()
    }

    fn tell_apps(&self, notice: &str) {
        for app in self.apps.lock().unwrap().values() {
            let _ = app.to_app.try_send(Incoming::Text(notice.to_owned()));
        }
    }

    pub async fn app_up(&self, id: [u8; 16]) {
        let notice = format!(r#"{{"type":"app","state":"up","id":"{}"}}"#, id_hex(id));
        self.to_host.send(WireIn::Text(notice)).await.unwrap();
    }

    /// app 連上,通知帶金鑰用途(`device` 或 `pairing`,ADR-0032)。
    pub async fn app_up_with_scope(&self, id: [u8; 16], scope: &str) {
        self.to_host.send(WireIn::Text(app_up_notice(id, scope))).await.unwrap();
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

    /// 主機送給中繼服務的控制訊息(文字,依序)。
    pub fn texts(&self) -> Vec<String> {
        self.texts.lock().unwrap().clone()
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
