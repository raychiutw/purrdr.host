//! HTTPS 配對的 app 端參考實作:照 `fixtures/https-pairing-code/README.md` 獨立寫的一份,不呼叫 `purrdr-relay-wire`。

use std::net::{Ipv4Addr, Ipv6Addr};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::relay_app::{lowercase_hex, nonce_from_hex};

/// 位址的標準形式;不能綁定的位址回 `None`。
pub fn canonical_address(address: &str) -> Option<String> {
    if !address.is_ascii() {
        return None;
    }
    let lower = address.to_ascii_lowercase();
    let authority = lower.strip_prefix("https://")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    let host_end = if authority.starts_with('[') {
        authority.find(']')? + 1
    } else {
        authority.find(':').unwrap_or(authority.len())
    };
    let (host, port) = authority.split_at(host_end);
    let port = match port {
        "" => 443,
        port => {
            let digits = port.strip_prefix(':')?;
            if digits.is_empty() || digits.chars().any(|digit| !digit.is_ascii_digit()) {
                return None;
            }
            digits.parse::<u16>().ok().filter(|port| *port > 0)?
        }
    };
    let host = if let Some(address) = host.strip_prefix('[') {
        let octets = address.strip_suffix(']')?.parse::<Ipv6Addr>().ok()?.octets();
        let groups: Vec<String> = octets.chunks(2).map(lowercase_hex).collect();
        format!("[{}]", groups.join(":"))
    } else {
        let labels: Vec<&str> = host.split('.').collect();
        let valid_label = |label: &&str| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|character| character == '-' || character.is_ascii_alphanumeric())
        };
        if host.len() > 253 || !labels.iter().all(valid_label) {
            return None;
        }
        let last = labels.last()?;
        let is_number = last.chars().all(|character| character.is_ascii_digit())
            || last
                .strip_prefix("0x")
                .is_some_and(|digits| digits.chars().all(|digit| digit.is_ascii_hexdigit()));
        if is_number && host.parse::<Ipv4Addr>().is_err() {
            return None;
        }
        host.to_owned()
    };
    Some(format!("https://{host}:{port}"))
}

/// 位址與釘選的 TLS 指紋(base64url;沒有釘選是 `None`)的綁定值。
pub fn context(address: &str, tls_fingerprint: Option<&str>) -> Option<[u8; 32]> {
    let pinned = match tls_fingerprint {
        None => vec![0],
        Some(text) => {
            let bytes = URL_SAFE_NO_PAD.decode(text).ok().filter(|bytes| bytes.len() == 32)?;
            [&[1], &bytes[..]].concat()
        }
    };
    let input = [b"purrdr-pair-https-v1\0", canonical_address(address)?.as_bytes(), b"\0", &pinned].concat();
    Some(Sha256::digest(input).into())
}

pub fn commitment(context: &[u8; 32], device_nonce: &[u8; 32]) -> String {
    lowercase_hex(&Sha256::digest([b"purrdr-pair-https-commit-v1\0", &context[..], device_nonce].concat()))
}

/// HMAC-SHA256 照 RFC 2104 展開(金鑰固定 32 bytes)。
pub fn verification_code(context: &[u8; 32], device_nonce: &[u8; 32], host_nonce: &[u8; 32]) -> String {
    let mut key = [0u8; 64];
    key[..32].copy_from_slice(context);
    let inner = Sha256::digest([&key.map(|byte| byte ^ 0x36)[..], b"purrdr-pair-https-code-v1\0", device_nonce, host_nonce].concat());
    let mac = Sha256::digest([&key.map(|byte| byte ^ 0x5c)[..], &inner[..]].concat());
    let number = mac[..8].iter().fold(0u64, |number, byte| (number << 8) | u64::from(*byte));
    format!("{:06}", number % 1_000_000)
}

/// 從配對連結開始配對的 app。
pub struct HttpsApp {
    context: [u8; 32],
    device_nonce: [u8; 32],
    pub pairing_code: String,
}

impl HttpsApp {
    /// 使用者掃到或點開 `link`。
    pub fn open(link: &str, device_nonce: [u8; 32]) -> Self {
        let parameter = |name: &str| {
            let query = link.split_once('?').unwrap().1;
            query.split('&').find_map(|item| item.strip_prefix(name)?.strip_prefix('='))
        };
        let address = parameter("address").unwrap().replace("%3A", ":").replace("%2F", "/");
        HttpsApp::at(&address, parameter("tf"), parameter("code").unwrap(), device_nonce)
    }

    /// 使用者自己輸入位址與配對碼。
    pub fn at(address: &str, tls_fingerprint: Option<&str>, pairing_code: &str, device_nonce: [u8; 32]) -> Self {
        HttpsApp {
            context: context(address, tls_fingerprint).expect("位址可以綁定"),
            device_nonce,
            pairing_code: pairing_code.to_owned(),
        }
    }

    pub fn commitment(&self) -> String {
        commitment(&self.context, &self.device_nonce)
    }

    /// `POST /v1/pair` 的本文。
    pub fn request(&self, name: &str) -> Value {
        json!({"pairing_code": self.pairing_code, "device_name": name, "device_approval": true, "commitment": self.commitment()})
    }

    /// 收到待核准:回要送的揭露與畫面上的驗證碼;主機沒給亂數就停止、什麼都不顯示。
    pub fn answer(&self, pending: &Value) -> Option<(Value, String)> {
        assert_eq!(pending["status"], "pending", "{pending}");
        let host_nonce = nonce_from_hex(pending.get("host_nonce")?.as_str()?);
        let reveal = json!({"device_nonce": lowercase_hex(&self.device_nonce)});
        Some((reveal, verification_code(&self.context, &self.device_nonce, &host_nonce)))
    }
}
