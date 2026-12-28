//! HTTPS 對外監聽(ADR-0036):`purrdr https set` 與主機服務的 TLS 監聽。
//!
//! 狀態資料夾裡:`https.json` 是設定紀錄,`https-key.pem` 是 ECDSA P-256 私鑰(只有本人可讀)。
//! 憑證不落地:監聽啟動時以私鑰即時自簽;app 釘的是公鑰(SPKI)指紋,所以換憑證或位址不影響配對。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use purrdr_relay_wire::https_pairing::AddressBinding;
use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256, PublicKeyData};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod address_choice;
mod addresses;
pub mod command;
pub(crate) mod guard;
pub(crate) mod listener;

pub(crate) use addresses::{AddressList, first_address, pair_command};
pub use addresses::{AddressProvider, PublishedAddress, addresses};

/// TLS 監聽的預設埠。
pub const DEFAULT_LISTEN_PORT: u16 = 47_821;

const RECORD_FILE: &str = "https.json";
const KEY_FILE: &str = "https-key.pem";

/// 接受 TCP 連線時呼叫一次,回傳「時限到了」才完成的 future。
#[derive(Clone)]
pub struct HelloClock(pub std::sync::Arc<dyn Fn(Duration) -> futures_util::future::BoxFuture<'static, ()> + Send + Sync>);

impl std::fmt::Debug for HelloClock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("HelloClock")
    }
}

impl Default for HelloClock {
    fn default() -> Self {
        // `sleep` 在呼叫時就定下到期時間,所以從接受 TCP 起算。
        HelloClock(std::sync::Arc::new(|timeout| Box::pin(tokio::time::sleep(timeout))))
    }
}

/// TLS 監聽的綁定位址、重讀設定的間隔與防護參數(ADR-0036);測試縮短時間並綁回送位址。
#[derive(Debug, Clone)]
pub struct HttpsOptions {
    pub bind: Vec<IpAddr>,
    pub reload_interval: Duration,
    /// 從接受 TCP 起(含 TLS 握手)這麼久沒有以裝置權杖完成 `hello` 就斷線;配對等未驗證請求不延長。
    pub hello_timeout: Duration,
    /// `hello_timeout` 用的時鐘;測試換掉、手動推進。
    pub hello_clock: HelloClock,
    /// TLS 監聽同時連線上限,超過的直接關閉。
    pub max_connections: usize,
    /// 同一個來源(IPv6 以 /64 計)同時連線的上限,一個來源佔不滿全部名額。
    pub max_connections_per_source: usize,
    /// 未驗證請求(配對、配對狀態)依來源 IP 分桶的限速參數。
    pub attempt_limiter: crate::rate_limit::AttemptLimiterConfig,
    /// 不分來源的錯誤配對碼額度(分散到很多 IP 的猜碼)。
    pub pairing_failure_budget: crate::rate_limit::FailureBudgetConfig,
}

impl Default for HttpsOptions {
    fn default() -> Self {
        HttpsOptions {
            bind: vec![IpAddr::V6(Ipv6Addr::UNSPECIFIED), IpAddr::V4(Ipv4Addr::UNSPECIFIED)],
            reload_interval: Duration::from_secs(2),
            hello_timeout: Duration::from_secs(10),
            hello_clock: HelloClock::default(),
            max_connections: 64,
            max_connections_per_source: 8,
            attempt_limiter: crate::rate_limit::AttemptLimiterConfig::default(),
            pairing_failure_budget: crate::rate_limit::FailureBudgetConfig {
                max_failures: 30,
                window: Duration::from_secs(60),
            },
        }
    }
}

/// HTTPS 的兩種設定方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum HttpsMode {
    /// 主機服務自己做 TLS,監聽這個埠。
    Listener { listen_port: u16 },
    /// 只存位址、不開 TLS 監聽(使用者自己的反向代理負責 TLS)。
    PublicCa,
}

/// HTTPS 設定紀錄(`https.json`)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HttpsRecord {
    /// `https set` 加的第一個位址(有自己的 TLS 時是它的第一個);全部位址在 [`AddressList`],這裡給舊版讀。
    pub https_address: String,
    #[serde(flatten)]
    pub mode: HttpsMode,
}

impl HttpsRecord {
    pub(crate) fn load(state_directory: &Path) -> Result<Option<HttpsRecord>, String> {
        crate::install::service_config::read_record(&state_directory.join(RECORD_FILE))
    }

    fn save(&self, state_directory: &Path) -> Result<(), String> {
        crate::install::service_config::write_record(&state_directory.join(RECORD_FILE), self)
    }

    /// 自己做 TLS 時監聽的埠;`--public-ca` 是 None。
    pub(crate) fn listen_port(&self) -> Option<u16> {
        match self.mode {
            HttpsMode::Listener { listen_port } => Some(listen_port),
            HttpsMode::PublicCa => None,
        }
    }
}

/// 檢查過的 HTTPS 位址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HttpsAddress {
    /// `https://主機[:埠]`,主機名稱轉小寫、IPv6 帶方括號。
    pub text: String,
    /// 主機名稱或 IP(不含方括號),憑證的 SAN 用。
    pub host: String,
}

/// 把使用者輸入(`IP或網址[:埠]`,可有 `https://`)檢查成 HTTPS 位址;不可帶路徑、查詢、片段、帳號或其他協定。
pub(crate) fn parse_address(input: &str) -> Result<HttpsAddress, String> {
    let invalid = |reason: &str| format!("invalid HTTPS address {input:?}: {reason} (use https://<host or IP>[:<port>])");
    let trimmed = input.trim();
    let rest = match trimmed.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => rest,
        Some(_) => return Err(invalid("only https:// is supported")),
        None => trimmed,
    };
    if rest.is_empty() {
        return Err(invalid("the host is missing"));
    }
    if rest
        .chars()
        .any(|character| character.is_whitespace() || character.is_control() || matches!(character, '/' | '?' | '#' | '@' | '\\'))
    {
        return Err(invalid("no path, query, fragment or user name is allowed"));
    }
    let (host, port) = if let Some(bracketed) = rest.strip_prefix('[') {
        let (inside, after) = bracketed.split_once(']').ok_or_else(|| invalid("the IPv6 address needs a closing ]"))?;
        inside.parse::<Ipv6Addr>().map_err(|_| invalid("not an IPv6 address"))?;
        let port = match after {
            "" => None,
            after => Some(after.strip_prefix(':').ok_or_else(|| invalid("only a port may follow the IPv6 address"))?),
        };
        (inside.to_owned(), port)
    } else {
        match rest.split(':').collect::<Vec<_>>().as_slice() {
            [host] => (host.to_ascii_lowercase(), None),
            [host, port] => (host.to_ascii_lowercase(), Some(*port)),
            _ => return Err(invalid("an IPv6 address needs square brackets")),
        }
    };
    if !host.contains(':') && !is_host_name(&host) {
        return Err(invalid("not a host name or IP address"));
    }
    let port = match port {
        None => None,
        Some(port) => Some(
            port.parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| invalid("the port must be 1-65535"))?,
        ),
    };
    let authority = if host.contains(':') { format!("[{host}]") } else { host.clone() };
    let text = match port {
        Some(port) => format!("https://{authority}:{port}"),
        None => format!("https://{authority}"),
    };
    Ok(HttpsAddress { text, host })
}

/// 主機名稱(含 IPv4 的點分十進位):以點分隔的標籤,字元限英數與 `-`,不以 `-` 開頭或結尾。
fn is_host_name(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
}

fn key_file(state_directory: &Path) -> PathBuf {
    state_directory.join(KEY_FILE)
}

/// 讀私鑰;沒有檔案時產生一把(損毀的檔案是錯誤,不覆蓋)。
pub(crate) fn load_or_create_key(state_directory: &Path) -> Result<KeyPair, String> {
    let path = key_file(state_directory);
    match std::fs::read_to_string(&path) {
        Ok(pem) => KeyPair::from_pem(&pem).map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => generate_key(state_directory),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// 產生新私鑰並存成只有本人可讀。
/// Unix 設 0600;Windows 沒有檔案模式,和 `bridge-token` 一樣靠使用者設定檔資料夾繼承的 ACL。
fn generate_key(state_directory: &Path) -> Result<KeyPair, String> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|error| format!("cannot generate a TLS key: {error}"))?;
    let path = key_file(state_directory);
    crate::atomic_file::write_atomically_with_mode(&path, key.serialize_pem().as_bytes(), Some(0o600))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(key)
}

/// 讀私鑰(不產生)。
pub(crate) fn load_key(state_directory: &Path) -> Result<KeyPair, String> {
    let path = key_file(state_directory);
    let pem = std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    KeyPair::from_pem(&pem).map_err(|error| format!("{}: {error}", path.display()))
}

/// TLS 指紋:公鑰(SubjectPublicKeyInfo DER)的 SHA-256,base64url(無填充)。
pub(crate) fn fingerprint_of(key: &KeyPair) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(key.subject_public_key_info()))
}

/// `set` 成功的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetOutcome {
    pub https_address: String,
    pub listen_port: u16,
    pub fingerprint: String,
}

/// 新增(或更新)一個由自己的 TLS 監聽服務的位址,其他位址不變;金鑰沿用,沒有才產生。
/// 監聽的埠只有一個:沒指定時沿用目前的,沒有就用 [`DEFAULT_LISTEN_PORT`]。位址不合格時不改任何東西。
pub fn set(state_directory: &Path, address: &str, listen_port: impl Into<Option<u16>>) -> Result<SetOutcome, String> {
    let address = parse_address(address)?.text;
    let mut list = AddressList::load(state_directory)?;
    refuse_tailscale(&list, &address)?;
    let listen_port = listen_port_for(state_directory, listen_port.into())?;
    let key = load_or_create_key(state_directory)?;
    list.set(&address, AddressProvider::Listener);
    save(state_directory, &list, Some(listen_port))?;
    Ok(SetOutcome {
        https_address: address,
        listen_port,
        fingerprint: fingerprint_of(&key),
    })
}

/// `set` 會用的監聽埠:指定的,沒指定就沿用目前的,再沒有就是 [`DEFAULT_LISTEN_PORT`]。
fn listen_port_for(state_directory: &Path, requested: Option<u16>) -> Result<u16, String> {
    match requested {
        Some(port) => Ok(port),
        None => Ok(current_listen_port(state_directory)?.unwrap_or(DEFAULT_LISTEN_PORT)),
    }
}

fn current_listen_port(state_directory: &Path) -> Result<Option<u16>, String> {
    Ok(HttpsRecord::load(state_directory)?.and_then(|record| record.listen_port()))
}

/// Tailscale 提供的位址只由 `purrdr tailscale` 改。
fn refuse_tailscale(list: &AddressList, address: &str) -> Result<(), String> {
    match list.find(address) {
        Some(entry) if entry.provider == AddressProvider::Tailscale => {
            Err(format!("{} is provided by Tailscale; run `purrdr tailscale off` to remove it", entry.address))
        }
        _ => Ok(()),
    }
}

/// 寫回清單與 `https.json`;`https set` 加的位址都沒了就刪掉 `https.json`。
fn save(state_directory: &Path, list: &AddressList, listen_port: Option<u16>) -> Result<(), String> {
    let listener = list
        .first_from(AddressProvider::Listener)
        .zip(listen_port)
        .map(|(entry, listen_port)| (entry, HttpsMode::Listener { listen_port }));
    let own = listener.or_else(|| list.first_from(AddressProvider::PublicCa).map(|entry| (entry, HttpsMode::PublicCa)));
    if let Some((entry, mode)) = own {
        HttpsRecord {
            https_address: entry.address.clone(),
            mode,
        }
        .save(state_directory)?;
        return list.save(state_directory);
    }
    list.save(state_directory)?;
    let path = state_directory.join(RECORD_FILE);
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {error}", path.display())),
        _ => Ok(()),
    }
}

/// 配對連結要帶的 TLS 指紋;沒有 TLS 監聽(沒有設定、或 `--public-ca`)時 None。
pub fn tls_fingerprint(state_directory: &Path) -> Result<Option<String>, String> {
    match HttpsRecord::load(state_directory)? {
        Some(record) if record.listen_port().is_some() => Ok(Some(fingerprint_of(&load_key(state_directory)?))),
        _ => Ok(None),
    }
}

/// 連結的位址由自己的 TLS 監聽服務時才帶指紋(其他位址,例如 Tailscale,走公共 CA)。
pub(crate) fn pinned_fingerprint(state_directory: &Path, address: &str) -> Result<Option<String>, String> {
    match AddressList::load_readable(state_directory)?.find(address) {
        Some(entry) if entry.provider == AddressProvider::Listener => tls_fingerprint(state_directory),
        _ => Ok(None),
    }
}

fn binding(address: &str, tls_fingerprint: Option<String>) -> Option<AddressBinding> {
    let fingerprint = tls_fingerprint.and_then(|text| URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok());
    AddressBinding::new(address, fingerprint.as_ref())
}

/// 配對連結帶這個位址時,驗證碼要綁定的對象(ADR-0043);不能寫成標準形式的位址回 `None`。
pub(crate) fn address_binding(state_directory: &Path, address: &str) -> Result<Option<AddressBinding>, String> {
    Ok(binding(address, pinned_fingerprint(state_directory, address)?))
}

/// 清單裡每個位址的綁定對象:使用者手動輸入位址與配對碼時,app 用的是其中之一。
/// 移除的位址不算(ADR-0043、ADR-0044);設定讀不出來就沒有。
pub(crate) fn published_bindings(state_directory: &Path) -> Vec<AddressBinding> {
    let addresses = addresses(state_directory).unwrap_or_default();
    addresses
        .into_iter()
        .filter_map(|published| binding(&published.address, published.tls_fingerprint))
        .collect()
}

/// 新增(或更新)一個由使用者的反向代理負責 TLS 的位址(`--public-ca`),其他位址不變;不產生私鑰。
pub fn set_public_ca(state_directory: &Path, address: &str) -> Result<String, String> {
    let address = parse_address(address)?.text;
    let mut list = AddressList::load(state_directory)?;
    refuse_tailscale(&list, &address)?;
    list.set(&address, AddressProvider::PublicCa);
    save(state_directory, &list, current_listen_port(state_directory)?)?;
    Ok(address)
}

/// `remove` 的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveOutcome {
    pub removed: String,
    /// 剩下的位址,依順序。
    pub remaining: Vec<String>,
    /// 移除的是自己的 TLS 監聽最後一個位址,監聽跟著停。
    pub listener_stopped: bool,
}

/// 移除一個位址,其他不變;清單裡沒有、或由 Tailscale 提供時是錯誤。私鑰保留,再 `set` 時指紋不變。
pub fn remove(state_directory: &Path, address: &str) -> Result<RemoveOutcome, String> {
    let mut list = AddressList::load(state_directory)?;
    let address = match list.find(address.trim()) {
        Some(entry) => entry.address.clone(),
        None => parse_address(address)?.text,
    };
    refuse_tailscale(&list, &address)?;
    let Some(entry) = list.find(&address).cloned() else {
        return Err(format!(
            "{address} is not one of this computer's HTTPS addresses; run `purrdr https status` to see them"
        ));
    };
    list.remove(|candidate| *candidate == entry);
    save(state_directory, &list, current_listen_port(state_directory)?)?;
    Ok(RemoveOutcome {
        listener_stopped: entry.provider == AddressProvider::Listener && list.first_from(AddressProvider::Listener).is_none(),
        removed: entry.address,
        remaining: remaining(&list),
    })
}

fn remaining(list: &AddressList) -> Vec<String> {
    list.entries().iter().map(|entry| entry.address.clone()).collect()
}

/// 換新私鑰;執行中的服務下個輪詢週期就換用,用 HTTPS 的裝置要重新配對。沒有開 TLS 監聽時是錯誤。
pub fn rotate(state_directory: &Path) -> Result<SetOutcome, String> {
    let (record, listen_port) = HttpsRecord::load(state_directory)?
        .and_then(|record| record.listen_port().map(|listen_port| (record, listen_port)))
        .ok_or_else(|| "no TLS listener is set up; run `purrdr https set <address>` first".to_owned())?;
    let key = generate_key(state_directory)?;
    Ok(SetOutcome {
        https_address: record.https_address,
        listen_port,
        fingerprint: fingerprint_of(&key),
    })
}

/// `off` 的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffOutcome {
    /// 原本有 `https set` 的設定。
    pub was_set: bool,
    /// 移除的位址(`https set` 加的)。
    pub removed: Vec<String>,
    /// 保留的位址(Tailscale 或直接寫在 `config.json` 的)。
    pub remaining: Vec<String>,
}

/// 關閉 TLS 監聽並移除 `https set` 加的位址,其他位址不變。私鑰保留,再 `set` 時指紋不變。
pub fn off(state_directory: &Path) -> Result<OffOutcome, String> {
    let was_set = HttpsRecord::load(state_directory)?.is_some();
    let mut list = AddressList::load(state_directory)?;
    let removed = list.remove(addresses::Entry::is_own);
    if was_set {
        save(state_directory, &list, None)?;
    }
    Ok(OffOutcome {
        was_set,
        removed,
        remaining: remaining(&list),
    })
}

/// `status` 的內容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusReport {
    /// 全部位址,依順序;沒有設定時是空的。
    pub addresses: Vec<PublishedAddress>,
    /// 自己的 TLS 監聽的埠;沒有開時 None。
    pub listen_port: Option<u16>,
}

/// 讀目前的 HTTPS 設定。
pub fn status(state_directory: &Path) -> Result<StatusReport, String> {
    Ok(StatusReport {
        addresses: addresses(state_directory)?,
        listen_port: current_listen_port(state_directory)?,
    })
}

/// 本機的 TLS 埠有沒有人在聽(`status` 用;連回送位址,逾時 500 毫秒)。
pub(crate) fn is_listening(port: u16) -> bool {
    let address = std::net::SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port);
    std::net::TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_ok()
}
