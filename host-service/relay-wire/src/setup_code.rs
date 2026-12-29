//! 中繼設定碼(ADR-0032):`purrdr-relay-v1:<base64url(主機中繼金鑰 32 bytes ∥ 中繼服務網址 ∥ 檢查碼 4 bytes)>`。

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

pub const PREFIX: &str = "purrdr-relay-v1:";
pub const KEY_BYTES: usize = 32;
pub const CHECKSUM_BYTES: usize = 4;

/// `signed` 是金鑰接著網址。
pub fn checksum(signed: &[u8]) -> [u8; CHECKSUM_BYTES] {
    let digest = Sha256::digest(signed);
    std::array::from_fn(|index| digest[index])
}

/// 不檢查網址;呼叫的人先以 [`is_relay_url`](crate::pairing_wire::is_relay_url) 確認。
pub fn encode(key: &[u8; KEY_BYTES], relay_url: &str) -> String {
    let mut content = [key.as_slice(), relay_url.as_bytes()].concat();
    content.extend_from_slice(&checksum(&content));
    format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(content))
}
