//! 純中繼配對的驗證碼由雙方各自算出(ADR-0043):新裝置先承諾自己的亂數,主機回自己的亂數,新裝置再揭露。
//! 計算綁定這次握手的 handshake hash;規格與向量在 `fixtures/relay-pairing-code/`。

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const COMMITMENT_LABEL: &[u8] = b"purrdr-pair-commit-v1\0";
const CODE_LABEL: &[u8] = b"purrdr-pair-code-v1\0";
const CODE_VALUES: u64 = 1_000_000;

/// 完成後的 Noise handshake hash。
pub type HandshakeHash = [u8; 32];

/// 新裝置或主機為一次配對產生的亂數;每次配對都要是新的。線上是 64 位小寫 hex,`Debug` 不印內容。
#[derive(Clone, PartialEq, Eq)]
pub struct Nonce([u8; 32]);

impl Nonce {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Nonce(bytes)
    }

    /// 64 位小寫 hex;格式不合回 `None`。
    pub fn from_hex(text: &str) -> Option<Self> {
        bytes_of(text).map(Nonce)
    }

    pub fn to_hex(&self) -> String {
        hex_of(&self.0)
    }
}

impl std::fmt::Debug for Nonce {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Nonce(..)")
    }
}

/// 新裝置對自己亂數的承諾,綁定這次握手(HTTPS 配對綁定位址,見 [`crate::https_pairing`])。線上是 64 位小寫 hex。
#[derive(Clone, PartialEq, Eq)]
pub struct Commitment([u8; 32]);

impl Commitment {
    pub fn new(handshake_hash: &HandshakeHash, device_nonce: &Nonce) -> Self {
        Commitment::labelled(COMMITMENT_LABEL, handshake_hash, device_nonce)
    }

    pub(crate) fn labelled(label: &[u8], binding: &[u8; 32], device_nonce: &Nonce) -> Self {
        let digest = Sha256::new().chain_update(label).chain_update(binding).chain_update(device_nonce.0).finalize();
        Commitment(digest.into())
    }

    /// 揭露的亂數是不是當初承諾的那一個(定時比對)。
    pub fn matches(&self, handshake_hash: &HandshakeHash, device_nonce: &Nonce) -> bool {
        self.equals(&Commitment::new(handshake_hash, device_nonce))
    }

    /// 定時比對。
    pub fn equals(&self, other: &Commitment) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl std::fmt::Debug for Commitment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Commitment(..)")
    }
}

/// 6 位數驗證碼;新裝置與主機各自算,不經線上傳送。
pub fn verification_code(handshake_hash: &HandshakeHash, device_nonce: &Nonce, host_nonce: &Nonce) -> String {
    code(CODE_LABEL, handshake_hash, device_nonce, host_nonce)
}

pub(crate) fn code(label: &[u8], binding: &[u8; 32], device_nonce: &Nonce, host_nonce: &Nonce) -> String {
    let mac = Hmac::<Sha256>::new_from_slice(binding)
        .expect("HMAC 收任何長度的金鑰")
        .chain_update(label)
        .chain_update(device_nonce.0)
        .chain_update(host_nonce.0)
        .finalize()
        .into_bytes();
    let (first, _) = mac.split_first_chunk::<8>().expect("SHA-256 有 32 bytes");
    format!("{:06}", u64::from_be_bytes(*first) % CODE_VALUES)
}

pub(crate) fn serialize<S: Serializer>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&hex_of(bytes))
}

fn hex_of(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn bytes_of(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return None;
    }
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
    let text = String::deserialize(deserializer)?;
    bytes_of(&text).ok_or_else(|| serde::de::Error::custom("expected 64 lowercase hex digits"))
}

impl Serialize for Nonce {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize(&self.0, serializer)
    }
}

impl<'de> Deserialize<'de> for Nonce {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize(deserializer).map(Nonce)
    }
}

impl Serialize for Commitment {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize(&self.0, serializer)
    }
}

impl<'de> Deserialize<'de> for Commitment {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize(deserializer).map(Commitment)
    }
}
