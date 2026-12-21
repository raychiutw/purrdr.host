//! HTTPS 對外監聽(ADR-0036):`purrdr https set` 與主機服務的 TLS 監聽。
//!
//! 狀態資料夾裡:`https.json` 是設定紀錄,`https-key.pem` 是 ECDSA P-256 私鑰(只有本人可讀)。
//! 憑證不落地:監聽啟動時以私鑰即時自簽;app 釘的是公鑰(SPKI)指紋,所以換憑證或位址不影響配對。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256, PublicKeyData};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod command;
pub(crate) mod guard;
pub(crate) mod listener;

/// TLS 監聽的預設埠。
pub const DEFAULT_LISTEN_PORT: u16 = 47_821;

const RECORD_FILE: &str = "https.json";
const KEY_FILE: &str = "https-key.pem";

/// TLS 監聽的綁定位址、重讀設定的間隔與防護參數(ADR-0036);測試縮短時間並綁回送位址。
#[derive(Debug, Clone)]
pub struct HttpsOptions {
    pub bind: Vec<IpAddr>,
    pub reload_interval: Duration,
    /// 握手後這麼久沒有有效 `hello`(或配對請求)就斷線。
    pub hello_timeout: Duration,
    /// TLS 監聽同時連線上限,超過的直接關閉。
    pub max_connections: usize,
    /// 未驗證請求(配對、配對狀態)依來源 IP 分桶的限速參數。
    pub attempt_limiter: crate::rate_limit::AttemptLimiterConfig,
}

impl Default for HttpsOptions {
    fn default() -> Self {
        HttpsOptions {
            bind: vec![IpAddr::V6(Ipv6Addr::UNSPECIFIED), IpAddr::V4(Ipv4Addr::UNSPECIFIED)],
            reload_interval: Duration::from_secs(2),
            hello_timeout: Duration::from_secs(10),
            max_connections: 64,
            attempt_limiter: crate::rate_limit::AttemptLimiterConfig::default(),
        }
    }
}

/// HTTPS 設定紀錄(`https.json`)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HttpsRecord {
    /// 寫進 `config.json` 的 HTTPS 位址(app 連的位址;`off` 只在 `config.json` 仍是這個值時才清)。
    pub https_address: String,
    /// 主機實際監聽的埠。
    pub listen_port: u16,
    /// 只存位址、不開 TLS 監聽(使用者自己的反向代理負責 TLS)。
    #[serde(default)]
    pub public_ca: bool,
}

impl HttpsRecord {
    pub(crate) fn load(state_directory: &Path) -> Result<Option<HttpsRecord>, String> {
        let path = state_directory.join(RECORD_FILE);
        let text = match std::fs::read_to_string(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", path.display())),
            Ok(text) => text,
        };
        serde_json::from_str(&text).map(Some).map_err(|error| format!("{}: {error}", path.display()))
    }

    fn save(&self, state_directory: &Path) -> Result<(), String> {
        let path = state_directory.join(RECORD_FILE);
        let text = serde_json::to_string_pretty(self).expect("可序列化");
        crate::atomic_file::write_atomically(&path, text.as_bytes()).map_err(|error| format!("{}: {error}", path.display()))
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

/// 讀私鑰;沒有檔案時產生並存成只有本人可讀(損毀的檔案是錯誤,不覆蓋)。
pub(crate) fn load_or_create_key(state_directory: &Path) -> Result<KeyPair, String> {
    let path = key_file(state_directory);
    match std::fs::read_to_string(&path) {
        Ok(pem) => return KeyPair::from_pem(&pem).map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {error}", path.display())),
        Err(_) => {}
    }
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|error| format!("cannot generate a TLS key: {error}"))?;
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

/// 設定 HTTPS 位址並開啟 TLS 監聽:產生(或沿用)金鑰、寫 `https.json` 與 `config.json` 的 HTTPS 位址。位址不合格時不改任何東西。
pub fn set(state_directory: &Path, address: &str, listen_port: u16) -> Result<SetOutcome, String> {
    let address = parse_address(address)?;
    crate::install::service_config::read(state_directory)?;
    let key = load_or_create_key(state_directory)?;
    HttpsRecord {
        https_address: address.text.clone(),
        listen_port,
        public_ca: false,
    }
    .save(state_directory)?;
    crate::install::service_config::update(state_directory, |config| {
        config.insert("https_address".to_owned(), serde_json::Value::String(address.text.clone()));
    })?;
    Ok(SetOutcome {
        https_address: address.text,
        listen_port,
        fingerprint: fingerprint_of(&key),
    })
}

/// 配對連結要帶的 TLS 指紋;沒有 TLS 監聽(沒有設定、或 `--public-ca`)時 None。
pub fn tls_fingerprint(state_directory: &Path) -> Result<Option<String>, String> {
    match HttpsRecord::load(state_directory)? {
        Some(record) if !record.public_ca => Ok(Some(fingerprint_of(&load_key(state_directory)?))),
        _ => Ok(None),
    }
}

/// 連結的位址就是 TLS 監聽服務的位址時才帶指紋(用 `--address` 換成別的位址,例如 Tailscale,走公共 CA)。
pub(crate) fn pinned_fingerprint(state_directory: &Path, address: &str) -> Result<Option<String>, String> {
    match HttpsRecord::load(state_directory)? {
        Some(record) if record.https_address == address => tls_fingerprint(state_directory),
        _ => Ok(None),
    }
}
