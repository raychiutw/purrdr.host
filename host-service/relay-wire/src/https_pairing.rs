//! HTTPS 配對的驗證碼由雙方各自算出(ADR-0043):計算綁定 app 實際連線的位址與它釘選的 TLS 公鑰。
//! 規格與向量在 `fixtures/https-pairing-code/`。

use std::net::{Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::pairing_code::{Commitment, Nonce, code, deserialize, serialize};

const BINDING_LABEL: &[u8] = b"purrdr-pair-https-v1\0";
const COMMITMENT_LABEL: &[u8] = b"purrdr-pair-https-commit-v1\0";
const CODE_LABEL: &[u8] = b"purrdr-pair-https-code-v1\0";
const DEFAULT_PORT: u16 = 443;

/// 位址的標準形式 `https://<主機>:<埠>`,兩端必須逐位元組相同;不能綁定的位址(非 HTTPS、帶路徑、非 ASCII 的網域…)回 `None`。
pub fn canonical_address(address: &str) -> Option<String> {
    if !address.is_ascii() {
        return None;
    }
    let lower = address.to_ascii_lowercase();
    let authority = lower.strip_prefix("https://")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    let (host, port) = match authority.strip_prefix('[') {
        Some(rest) => {
            let (inside, port) = rest.split_once(']')?;
            let groups = inside.parse::<Ipv6Addr>().ok()?.segments();
            (format!("[{}]", groups.map(|group| format!("{group:04x}")).join(":")), port)
        }
        None => {
            let (host, port) = authority.split_at(authority.find(':').unwrap_or(authority.len()));
            (canonical_host(host)?.to_owned(), port)
        }
    };
    let port = match port.strip_prefix(':') {
        Some(digits) if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) => digits.parse::<u16>().ok().filter(|port| *port != 0)?,
        Some(_) => return None,
        None if port.is_empty() => DEFAULT_PORT,
        None => return None,
    };
    Some(format!("https://{host}:{port}"))
}

/// 小寫的主機名稱或嚴格的 IPv4;看起來像數字位址(`127.1`、`0x7f000001`)卻不是嚴格 IPv4 的不收,各系統解讀不同。
fn canonical_host(host: &str) -> Option<&str> {
    let is_label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    if host.len() > 253 || !host.split('.').all(is_label) {
        return None;
    }
    let last = host.rsplit('.').next().unwrap_or(host);
    let looks_numeric = last.bytes().all(|byte| byte.is_ascii_digit())
        || last
            .strip_prefix("0x")
            .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()));
    (!looks_numeric || host.parse::<Ipv4Addr>().is_ok()).then_some(host)
}

/// 一次 HTTPS 配對綁定的對象:位址與釘選的 TLS 公鑰指紋(SPKI 的 SHA-256;走公共 CA 時沒有)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressBinding([u8; 32]);

impl AddressBinding {
    pub fn new(address: &str, tls_fingerprint: Option<&[u8; 32]>) -> Option<Self> {
        let digest = Sha256::new()
            .chain_update(BINDING_LABEL)
            .chain_update(canonical_address(address)?)
            .chain_update([0, u8::from(tls_fingerprint.is_some())])
            .chain_update(tls_fingerprint.map_or(&[][..], |fingerprint| fingerprint));
        Some(AddressBinding(digest.finalize().into()))
    }

    pub fn commitment(&self, device_nonce: &Nonce) -> Commitment {
        Commitment::labelled(COMMITMENT_LABEL, &self.0, device_nonce)
    }

    /// 6 位數驗證碼;app 與主機各自算,不經線上傳送。
    pub fn verification_code(&self, device_nonce: &Nonce, host_nonce: &Nonce) -> String {
        code(CODE_LABEL, &self.0, device_nonce, host_nonce)
    }
}

impl Serialize for AddressBinding {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize(&self.0, serializer)
    }
}

impl<'de> Deserialize<'de> for AddressBinding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize(deserializer).map(AddressBinding)
    }
}
