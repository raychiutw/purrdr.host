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

use super::guard::{GuardedStream, HelloProof, PeerInfo, SourceLimiters};
use super::{HttpsOptions, HttpsRecord};
use crate::http::ServiceContext;

/// TLS 握手的時限,逾時直接放掉這條連線。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// 握手完成、等 HTTP 伺服器接手的連線佇列。
const HANDSHAKEN_QUEUE: usize = 64;

/// 依 `https.json` 開關 TLS 監聽;回傳常駐 task 與目前綁定位址的觀察端。
pub(crate) fn spawn(context: ServiceContext, options: HttpsOptions) -> (JoinHandle<()>, watch::Receiver<Vec<SocketAddr>>) {
    let (sender, receiver) = watch::channel(Vec::new());
    (tokio::spawn(reconcile(context, options, sender)), receiver)
}

/// 想要的監聽;和目前的不同就重開(換埠、換位址、換金鑰都算)。
#[derive(PartialEq, Eq)]
struct Wanted {
    listen_port: u16,
    host: String,
    key_pem: String,
}

fn wanted(state_directory: &std::path::Path) -> Result<Option<(Wanted, KeyPair)>, String> {
    let Some(record) = HttpsRecord::load(state_directory)?.filter(|record| !record.public_ca) else {
        return Ok(None);
    };
    let key = super::load_key(state_directory)?;
    let host = super::parse_address(&record.https_address)?.host;
    Ok(Some((
        Wanted {
            listen_port: record.listen_port,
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
        if active.as_ref().map(|(current, _)| current) == target.as_ref().map(|(wanted, _)| wanted) {
            continue;
        }
        active = None;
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

/// 正在監聽的 TLS 埠;drop 時全部停止。
struct Listening {
    addresses: Vec<SocketAddr>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Listening {
    async fn start(context: &ServiceContext, options: &HttpsOptions, wanted: &Wanted, key: &KeyPair) -> Result<Listening, String> {
        let acceptor = TlsAcceptor::from(Arc::new(server_config(key, &wanted.host)?));
        let (bound, bind_errors) = bind_all(&options.bind, wanted.listen_port).await;
        if bound.is_empty() {
            return Err(bind_errors.join("; "));
        }
        let mut listening = Listening {
            addresses: Vec::new(),
            tasks: Vec::new(),
        };
        let (handshaken, incoming) = mpsc::channel(HANDSHAKEN_QUEUE);
        let protection = Arc::new(Protection {
            slots: Arc::new(Semaphore::new(options.max_connections)),
            hello_timeout: options.hello_timeout,
            limiters: Arc::new(SourceLimiters::new(options.attempt_limiter)),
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

/// 依序綁定各位址;`::` 在雙堆疊的系統(Linux、macOS)已涵蓋 IPv4,之後的 `0.0.0.0` 會因位址已使用而失敗,算正常。
/// 埠 0(測試)時後面的位址沿用第一個綁到的埠。
async fn bind_all(addresses: &[IpAddr], port: u16) -> (Vec<TcpListener>, Vec<String>) {
    let mut bound: Vec<TcpListener> = Vec::new();
    let mut errors = Vec::new();
    let mut port = port;
    for address in addresses {
        match TcpListener::bind(SocketAddr::new(*address, port)).await {
            Ok(listener) => {
                if port == 0 {
                    port = listener.local_addr().map(|bound| bound.port()).unwrap_or(0);
                }
                bound.push(listener);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse && !bound.is_empty() => {}
            Err(error) => errors.push(format!("{address}:{port}: {error}")),
        }
    }
    (bound, errors)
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
    let year = 1970 + (SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs()) / 31_556_952) as i32;
    parameters.not_before = rcgen::date_time_ymd(year - 1, 1, 1);
    parameters.not_after = rcgen::date_time_ymd(year + 10, 12, 31);
    let certificate = parameters.self_signed(key).map_err(|error| error.to_string())?;
    Ok(certificate.der().clone())
}

/// 兩個 TCP 監聽共用的防護設定。
struct Protection {
    /// 同時連線的名額(握手中也算);連線結束時還回。
    slots: Arc<Semaphore>,
    hello_timeout: Duration,
    limiters: Arc<SourceLimiters>,
}

type Guarded = GuardedStream<TlsStream<TcpStream>>;

/// 接 TCP 連線(名額滿了直接關閉),各自在背景完成 TLS 握手後交給 HTTP 伺服器。
async fn accept_loop(listener: TcpListener, acceptor: TlsAcceptor, handshaken: mpsc::Sender<(Guarded, PeerInfo)>, protection: Arc<Protection>) {
    loop {
        let Ok((tcp, peer)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Ok(slot) = protection.slots.clone().try_acquire_owned() else {
            continue;
        };
        let acceptor = acceptor.clone();
        let handshaken = handshaken.clone();
        let protection = protection.clone();
        tokio::spawn(async move {
            if let Ok(Ok(tls)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await {
                let hello = HelloProof::default();
                let stream = GuardedStream::new(tls, slot, protection.hello_timeout, hello.clone());
                let info = PeerInfo {
                    source_ip: peer.ip().to_canonical(),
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
