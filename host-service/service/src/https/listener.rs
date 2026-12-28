//! 主機服務的 TLS 對外監聽:依 `https.json` 開關,設定變了就重新載入(比照中繼的輪詢,不靠訊號)。

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rcgen::{CertificateParams, DnType, KeyPair};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use super::guard::{ConnectionSlot, GuardedStream, HelloProof, PeerInfo, SourceConnections, SourceLimiters};
use super::{HttpsOptions, HttpsRecord};
use crate::http::ServiceContext;

/// 公曆的平均一年(365.2425 天)秒數,算憑證有效期的年份用。
const SECONDS_PER_YEAR: u64 = 31_556_952;
/// 握手完成、等 HTTP 伺服器接手的連線佇列。
const HANDSHAKEN_QUEUE: usize = 64;

/// 依 `https.json` 開關 TLS 監聽;回傳常駐 task 與目前綁定位址的觀察端。
pub(crate) fn spawn(context: ServiceContext, options: HttpsOptions) -> (JoinHandle<()>, watch::Receiver<Vec<SocketAddr>>) {
    let (sender, receiver) = watch::channel(Vec::new());
    (tokio::spawn(reconcile(context, options, sender)), receiver)
}

/// 想要的監聽。
struct Wanted {
    listen_port: u16,
    /// 放進自簽憑證的名稱;app 只認公鑰,所以換了也不必重開。
    host: String,
    key_pem: String,
}

impl Wanted {
    /// 換埠、換金鑰才重開;增減位址不中斷既有的連線(ADR-0044)。
    fn is_served_by(&self, current: &Wanted) -> bool {
        self.listen_port == current.listen_port && self.key_pem == current.key_pem
    }
}

fn wanted(state_directory: &std::path::Path) -> Result<Option<(Wanted, KeyPair)>, String> {
    let Some((record, listen_port)) = HttpsRecord::load(state_directory)?.and_then(|record| record.listen_port().map(|port| (record, port))) else {
        return Ok(None);
    };
    let key = super::load_key(state_directory)?;
    let host = super::parse_address(&record.https_address)?.host;
    Ok(Some((
        Wanted {
            listen_port,
            host,
            key_pem: key.serialize_pem(),
        },
        key,
    )))
}

async fn reconcile(context: ServiceContext, options: HttpsOptions, sender: watch::Sender<Vec<SocketAddr>>) {
    let state_directory = context.files.state_directory.clone();
    let mut active: Option<(Wanted, Listening)> = None;
    let mut last_error = String::new();
    let mut ticks = tokio::time::interval(options.reload_interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let directory = state_directory.clone();
        let read = crate::http::blocking(move || wanted(&directory)).await;
        let target = match read {
            Ok(target) => target,
            Err(error) => {
                report(&context, &mut last_error, &format!("https settings are not usable: {error}"));
                continue;
            }
        };
        let unchanged = match (&active, &target) {
            (Some((current, _)), Some((wanted, _))) => wanted.is_served_by(current),
            (None, None) => true,
            _ => false,
        };
        if unchanged {
            continue;
        }
        if let Some((_, listening)) = active.take() {
            listening.stop().await;
        }
        sender.send_replace(Vec::new());
        let Some((wanted, key)) = target else {
            last_error.clear();
            continue;
        };
        match Listening::start(&context, &options, &wanted, &key).await {
            Ok(listening) => {
                last_error.clear();
                context
                    .log
                    .record(&format!("https listener on {:?} (port {})", listening.addresses, wanted.listen_port));
                sender.send_replace(listening.addresses.clone());
                active = Some((wanted, listening));
            }
            Err(error) => report(&context, &mut last_error, &format!("https listener did not start: {error}")),
        }
    }
}

/// 同一則錯誤只記一次(每個輪詢週期都會重試)。
fn report(context: &ServiceContext, last_error: &mut String, message: &str) {
    if last_error != message {
        context.log.record(message);
        message.clone_into(last_error);
    }
}

/// 正在監聽的 TLS 埠;drop 時全部停止,既有的連線(含升級後的 WebSocket)也跟著關閉。
struct Listening {
    addresses: Vec<SocketAddr>,
    tasks: Vec<JoinHandle<()>>,
    /// 每條連線各拿一個接收端;這個發送端 drop 時連線就關閉。
    _connections_stop: watch::Sender<()>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Listening {
    /// 停止並等監聽 task 真的結束(socket 釋放了才能在同一個埠重新綁定)。
    async fn stop(mut self) {
        let tasks = std::mem::take(&mut self.tasks);
        for task in &tasks {
            task.abort();
        }
        for task in tasks {
            let _ = task.await;
        }
    }

    async fn start(context: &ServiceContext, options: &HttpsOptions, wanted: &Wanted, key: &KeyPair) -> Result<Listening, String> {
        let acceptor = TlsAcceptor::from(Arc::new(server_config(key, &wanted.host)?));
        let bound = bind_all(&options.bind, wanted.listen_port).await?;
        let (connections_stop, stop) = watch::channel(());
        let mut listening = Listening {
            addresses: Vec::new(),
            tasks: Vec::new(),
            _connections_stop: connections_stop,
        };
        let (handshaken, incoming) = mpsc::channel(HANDSHAKEN_QUEUE);
        let protection = Arc::new(Protection {
            slots: Arc::new(Semaphore::new(options.max_connections)),
            per_source: SourceConnections::new(options.max_connections_per_source),
            hello_timeout: options.hello_timeout,
            hello_clock: options.hello_clock.clone(),
            limiters: Arc::new(SourceLimiters::new(options.attempt_limiter, options.pairing_failure_budget)),
            stop,
        });
        for listener in bound {
            listening.addresses.push(listener.local_addr().map_err(|error| error.to_string())?);
            listening
                .tasks
                .push(tokio::spawn(accept_loop(listener, acceptor.clone(), handshaken.clone(), protection.clone())));
        }
        let served = HandshakenListener {
            incoming,
            local: PeerInfo {
                source_ip: listening.addresses[0].ip(),
                hello: HelloProof::default(),
                limiters: protection.limiters.clone(),
            },
        };
        let router = crate::http::external_router(context.clone());
        let log = context.log.clone();
        listening.tasks.push(tokio::spawn(async move {
            if let Err(error) = axum::serve(served, router.into_make_service_with_connect_info::<PeerInfo>()).await {
                log.record(&format!("https listener stopped: {error}"));
            }
        }));
        Ok(listening)
    }
}

/// 依序綁定各位址,要全部成功(或只是這台機器沒有 IPv6)才算數;否則全部放掉,下個輪詢週期重試。
/// 埠 0(測試)時後面的位址沿用第一個綁到的埠。
async fn bind_all(addresses: &[IpAddr], port: u16) -> Result<Vec<TcpListener>, String> {
    let mut bound: Vec<TcpListener> = Vec::new();
    let mut port = port;
    for address in addresses {
        match TcpListener::bind(SocketAddr::new(*address, port)).await {
            Ok(listener) => {
                if port == 0 {
                    port = listener.local_addr().map(|bound| bound.port()).unwrap_or(0);
                }
                bound.push(listener);
            }
            Err(error) if address.is_ipv6() && ipv6_unavailable(&error) => {}
            Err(error) if covered_by_dual_stack(*address, &bound, &error) => {}
            Err(error) => return Err(format!("{address}:{port}: {error}")),
        }
    }
    if bound.is_empty() {
        return Err(format!("no address could be bound on port {port}"));
    }
    Ok(bound)
}

/// 這台機器沒有(或關掉了)IPv6。
fn ipv6_unavailable(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    const ADDRESS_FAMILY_NOT_SUPPORTED: i32 = libc::EAFNOSUPPORT;
    #[cfg(windows)]
    const ADDRESS_FAMILY_NOT_SUPPORTED: i32 = windows_sys::Win32::Networking::WinSock::WSAEAFNOSUPPORT;
    error.kind() == std::io::ErrorKind::AddrNotAvailable || error.raw_os_error() == Some(ADDRESS_FAMILY_NOT_SUPPORTED)
}

/// Linux、macOS 的 `::` 預設是雙堆疊,已涵蓋 IPv4,之後綁 `0.0.0.0` 的「位址已使用」算正常。
/// Windows 的 `::` 只收 IPv6,這時的「位址已使用」是真的被占用。
fn covered_by_dual_stack(address: IpAddr, bound: &[TcpListener], error: &std::io::Error) -> bool {
    cfg!(not(windows))
        && address == IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)
        && error.kind() == std::io::ErrorKind::AddrInUse
        && bound.iter().any(|listener| {
            listener
                .local_addr()
                .is_ok_and(|local| local.ip() == IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED))
        })
}

fn server_config(key: &KeyPair, host: &str) -> Result<rustls::ServerConfig, String> {
    let certificate = self_signed_certificate(key, host)?;
    let private_key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], private_key)
        .map_err(|error| error.to_string())?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// 以私鑰自簽的憑證(SAN 放位址的主機名稱或 IP,有效期前後各抓寬;app 釘公鑰,不看這些)。
fn self_signed_certificate(key: &KeyPair, host: &str) -> Result<rustls::pki_types::CertificateDer<'static>, String> {
    let mut parameters = CertificateParams::new(vec![host.to_owned()]).map_err(|error| error.to_string())?;
    parameters.distinguished_name.push(DnType::CommonName, "Purrdr host");
    let year = 1970 + (SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs()) / SECONDS_PER_YEAR) as i32;
    parameters.not_before = rcgen::date_time_ymd(year - 1, 1, 1);
    parameters.not_after = rcgen::date_time_ymd(year + 10, 12, 31);
    let certificate = parameters.self_signed(key).map_err(|error| error.to_string())?;
    Ok(certificate.der().clone())
}

/// 兩個 TCP 監聽共用的防護設定。
struct Protection {
    /// 同時連線的名額(握手中也算);連線結束時還回。
    slots: Arc<Semaphore>,
    /// 同一個來源的連線名額,一個來源佔不滿 `slots`。
    per_source: Arc<SourceConnections>,
    /// 從接受 TCP 起算(含 TLS 握手)到證明 `hello` 的時限。
    hello_timeout: Duration,
    hello_clock: super::HelloClock,
    limiters: Arc<SourceLimiters>,
    stop: watch::Receiver<()>,
}

type Guarded = GuardedStream<TlsStream<TcpStream>>;

/// 接 TCP 連線(全域或該來源名額滿了直接關閉),各自在背景完成 TLS 握手後交給 HTTP 伺服器。
async fn accept_loop(listener: TcpListener, acceptor: TlsAcceptor, handshaken: mpsc::Sender<(Guarded, PeerInfo)>, protection: Arc<Protection>) {
    loop {
        let Ok((tcp, peer)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let mut hello_deadline = (protection.hello_clock.0)(protection.hello_timeout);
        let source_ip = peer.ip().to_canonical();
        let Some(source_slot) = protection.per_source.try_acquire(source_ip) else {
            continue;
        };
        let Ok(global_slot) = protection.slots.clone().try_acquire_owned() else {
            continue;
        };
        let slot = ConnectionSlot {
            _global: global_slot,
            _source: source_slot,
        };
        let acceptor = acceptor.clone();
        let handshaken = handshaken.clone();
        let protection = protection.clone();
        tokio::spawn(async move {
            // 握手與之後的 `hello` 共用同一個時限。
            let accepted = tokio::select! {
                biased;
                accepted = acceptor.accept(tcp) => accepted,
                () = &mut hello_deadline => return,
            };
            if let Ok(tls) = accepted {
                let hello = HelloProof::default();
                let stream = GuardedStream::new(tls, slot, hello_deadline, hello.clone(), protection.stop.clone());
                let info = PeerInfo {
                    source_ip,
                    hello,
                    limiters: protection.limiters.clone(),
                };
                let _ = handshaken.send((stream, info)).await;
            }
        });
    }
}

/// 握手完成的連線佇列,給 `axum::serve` 當 Listener。
struct HandshakenListener {
    incoming: mpsc::Receiver<(Guarded, PeerInfo)>,
    local: PeerInfo,
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, HandshakenListener>> for PeerInfo {
    fn connect_info(stream: axum::serve::IncomingStream<'_, HandshakenListener>) -> Self {
        stream.remote_addr().clone()
    }
}

impl axum::serve::Listener for HandshakenListener {
    type Io = Guarded;
    type Addr = PeerInfo;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.incoming.recv().await {
            Some(connection) => connection,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.local.clone())
    }
}
