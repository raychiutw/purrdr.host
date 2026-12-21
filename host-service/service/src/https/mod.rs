//! HTTPS 對外監聽(ADR-0036):`purrdr https set` 與主機服務的 TLS 監聽。

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

pub mod command;
pub(crate) mod listener;

/// TLS 監聽的預設埠。
pub const DEFAULT_LISTEN_PORT: u16 = 47_821;

/// TLS 監聽的綁定位址與重讀設定的間隔;測試縮短間隔並綁回送位址。
#[derive(Debug, Clone)]
pub struct HttpsOptions {
    pub bind: Vec<IpAddr>,
    pub reload_interval: Duration,
}

impl Default for HttpsOptions {
    fn default() -> Self {
        HttpsOptions {
            bind: vec![IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED), IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)],
            reload_interval: Duration::from_secs(2),
        }
    }
}

/// `set` 成功的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetOutcome {
    pub https_address: String,
    pub listen_port: u16,
    pub fingerprint: String,
}

/// 設定 HTTPS 位址並開啟 TLS 監聽的紀錄。
pub fn set(_state_directory: &Path, _address: &str, _listen_port: u16) -> Result<SetOutcome, String> {
    Err("not implemented".to_owned())
}

/// 配對連結要帶的 TLS 指紋(SPKI 的 SHA-256,base64url);沒有 TLS 監聽時 None。
pub fn tls_fingerprint(_state_directory: &Path) -> Result<Option<String>, String> {
    Ok(None)
}

/// 目前綁定的位址。
pub type BoundAddresses = Vec<SocketAddr>;
