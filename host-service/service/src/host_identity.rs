//! 主機身分金鑰(raychiutw/purrdr.host#204):主機服務資料夾裡的 `host-identity.json`，第一次啟動產生，之後沿用。
//!
//! 兩把互相獨立的金鑰:
//! - Noise 靜態金鑰(X25519，Curve25519):之後 Relay Mode 的 Noise NK 響應端靜態金鑰，與 Rust `snow` 相容。
//! - 簽章金鑰(Ed25519):對 app 給的挑戰簽章，簽章綁定 Noise 公鑰，證明「這把 Noise 公鑰是這台主機自己宣告的」。
//!
//! 私鑰只存在這個檔案(只有本人可讀)，不進 welcome、紀錄或錯誤訊息。檔案壞了不重新產生(身分會悄悄換掉)，
//! 回傳錯誤，welcome 就省略身分。

use std::io;
use std::path::Path;

use ring::signature::{Ed25519KeyPair, KeyPair};
use serde::{Deserialize, Serialize};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::protocol::HostIdentity as PublicIdentity;
use crate::text_format::hex;

const IDENTITY_FILE: &str = "host-identity.json";
const SECRET_BYTES: usize = 32;
/// 簽章的訊息前綴(含結尾 NUL):網域分隔，避免這把金鑰的簽章被拿去當別種訊息。
const SIGNED_PREFIX: &[u8] = b"purrdr-host-identity-v1\0";
/// 挑戰的位元組數範圍(十六進位字串長度是兩倍)。
const CHALLENGE_BYTES: std::ops::RangeInclusive<usize> = 16..=64;

/// 存在檔案裡的私鑰(十六進位)。
#[derive(Serialize, Deserialize)]
struct SavedKeys {
    noise_secret: String,
    signing_seed: String,
}

pub(crate) struct HostIdentity {
    /// Noise 靜態私鑰:只給中繼通道的 Noise NKpsk0 響應端用(ADR-0027)，絕不輸出。
    noise_secret: [u8; SECRET_BYTES],
    noise_public: [u8; SECRET_BYTES],
    signing: Ed25519KeyPair,
}

// 手寫 Debug:不讓私鑰有機會進 log。
impl std::fmt::Debug for HostIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("HostIdentity").finish_non_exhaustive()
    }
}

impl HostIdentity {
    fn from_secrets(noise_secret: [u8; SECRET_BYTES], signing_seed: [u8; SECRET_BYTES]) -> io::Result<Self> {
        let noise_public = PublicKey::from(&StaticSecret::from(noise_secret)).to_bytes();
        let signing = Ed25519KeyPair::from_seed_unchecked(&signing_seed).map_err(|_| io::Error::other("invalid signing seed"))?;
        Ok(Self {
            noise_secret,
            noise_public,
            signing,
        })
    }

    /// Noise 靜態公鑰(32 bytes);配對 QR 帶它的 SHA-256 指紋(ADR-0030)。
    pub(crate) fn noise_public(&self) -> &[u8; SECRET_BYTES] {
        &self.noise_public
    }

    /// Noise 響應端的靜態私鑰(中繼模式,ADR-0027)。
    pub(crate) fn noise_secret(&self) -> &[u8; SECRET_BYTES] {
        &self.noise_secret
    }

    /// 給 welcome 的公開部分;有挑戰就簽(訊息 = 前綴 ∥ 挑戰位元組 ∥ Noise 公鑰)。
    pub(crate) fn public(&self, challenge: Option<&[u8]>) -> PublicIdentity {
        let challenge_signature = challenge.map(|challenge| {
            let mut message = SIGNED_PREFIX.to_vec();
            message.extend_from_slice(challenge);
            message.extend_from_slice(&self.noise_public);
            hex(self.signing.sign(&message).as_ref())
        });
        PublicIdentity {
            noise_public_key: hex(&self.noise_public),
            signing_public_key: hex(self.signing.public_key().as_ref()),
            challenge_signature,
        }
    }
}

/// 唯讀載入身分金鑰:沒有檔案回 `None`,**不會建立**(`purrdr pair` 這類只讀的指令用;身分由主機服務啟動時建立)。
pub(crate) fn load(state_directory: &Path) -> io::Result<Option<HostIdentity>> {
    match std::fs::read_to_string(state_directory.join(IDENTITY_FILE)) {
        Ok(saved) => parse(&saved).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// 讀主機服務資料夾裡的身分金鑰;沒有檔案時產生並存成只有本人可讀的檔案。
pub(crate) fn load_or_create(state_directory: &Path) -> io::Result<HostIdentity> {
    let path = state_directory.join(IDENTITY_FILE);
    match std::fs::read_to_string(&path) {
        Ok(saved) => return parse(&saved),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let (noise_secret, signing_seed) = (random_secret()?, random_secret()?);
    let saved = SavedKeys {
        noise_secret: hex(&noise_secret),
        signing_seed: hex(&signing_seed),
    };
    let identity = HostIdentity::from_secrets(noise_secret, signing_seed)?;
    crate::device_store::create_private_directory(state_directory)?;
    let temporary = state_directory.join(format!("{IDENTITY_FILE}.tmp"));
    crate::device_store::write_private_file(&temporary, &serde_json::to_vec(&saved).expect("私鑰可序列化"))?;
    std::fs::rename(&temporary, &path)?;
    Ok(identity)
}

fn parse(saved: &str) -> io::Result<HostIdentity> {
    // 錯誤只說哪裡壞，不帶檔案內容。
    let invalid = || io::Error::other("host identity file is malformed");
    let saved: SavedKeys = serde_json::from_str(saved).map_err(|_| invalid())?;
    let noise_secret = decode_secret(&saved.noise_secret).ok_or_else(invalid)?;
    let signing_seed = decode_secret(&saved.signing_seed).ok_or_else(invalid)?;
    HostIdentity::from_secrets(noise_secret, signing_seed)
}

fn random_secret() -> io::Result<[u8; SECRET_BYTES]> {
    let mut random = [0u8; SECRET_BYTES];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(random)
}

fn decode_secret(text: &str) -> Option<[u8; SECRET_BYTES]> {
    decode_hex(text)?.try_into().ok()
}

/// 小寫十六進位字串轉位元組;長度為奇數、含非小寫十六進位字元回 None。
fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).ok())
        .collect()
}

/// hello 的 challenge:小寫十六進位，16 到 64 位元組;不合格回 None。
pub(crate) fn decode_challenge(text: &str) -> Option<Vec<u8>> {
    decode_hex(text).filter(|bytes| CHALLENGE_BYTES.contains(&bytes.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7748 第 6.1 節:Alice 的私鑰與對應公鑰(X25519 與 Noise 使用同一曲線與編碼)。
    #[test]
    fn noise_public_key_matches_the_rfc_7748_vector() {
        let secret = decode_secret("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a").unwrap();
        let identity = HostIdentity::from_secrets(secret, [7; SECRET_BYTES]).unwrap();
        assert_eq!(hex(&identity.noise_public), "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
    }

    #[test]
    fn challenge_must_be_lowercase_hex_of_16_to_64_bytes() {
        assert!(decode_challenge(&"a".repeat(32)).is_some());
        assert!(decode_challenge(&"a".repeat(128)).is_some());
        assert!(decode_challenge(&"a".repeat(30)).is_none());
        assert!(decode_challenge(&"a".repeat(130)).is_none());
        assert!(decode_challenge(&"A".repeat(32)).is_none());
        assert!(decode_challenge(&"g".repeat(32)).is_none());
        assert!(decode_challenge(&"a".repeat(33)).is_none());
    }
}
