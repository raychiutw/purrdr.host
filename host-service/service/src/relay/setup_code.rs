//! 中繼設定碼(ADR-0032):`purrdr-relay-v1:<base64url(主機中繼金鑰 32 bytes ∥ 中繼服務網址 ∥ 檢查碼 4 bytes)>`。
//! 解析失敗只回固定原因,不含設定碼內容(內容含金鑰)。

use base64::Engine as _;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use sha2::{Digest, Sha256};

use super::pairing::{Pairing, RelayKey};
use super::pairing_wire::is_relay_url;

/// 容許尾端補 `=` 與不規範的尾端位元:截斷的設定碼要落到「檢查碼不符」而不是解碼失敗。
const DECODER: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);
const PREFIX: &str = "purrdr-relay-v1:";
const VERSIONED_PREFIX: &str = "purrdr-relay-v";
const KEY_BYTES: usize = 32;
const CHECKSUM_BYTES: usize = 4;
const MINIMUM_URL_LENGTH: usize = "https://x".len();

/// 設定碼解析失敗的原因;`Display` 是給使用者看的固定訊息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupCodeError {
    /// 不是設定碼(前綴不符、空的)。
    NotASetupCode,
    /// 版本比這個主機服務認得的新。
    NewerVersion,
    /// base64url 解不開或長度不足。
    Damaged,
    /// 檢查碼不符,多半是複製不完整。
    ChecksumMismatch,
    /// 中繼服務網址不合格。
    InvalidUrl,
}

impl std::fmt::Display for SetupCodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            SetupCodeError::NotASetupCode => "not a Purrdr relay setup code; copy the whole code from the app",
            SetupCodeError::NewerVersion => "this setup code is newer than this host service; update the host service",
            SetupCodeError::Damaged => "the setup code is damaged; copy the whole code from the app again",
            SetupCodeError::ChecksumMismatch => "the setup code checksum does not match; it was probably copied incompletely, copy the whole code again",
            SetupCodeError::InvalidUrl => "the setup code has an invalid relay service address",
        })
    }
}

impl std::error::Error for SetupCodeError {}

/// 解析設定碼成中繼配對設定(主機中繼金鑰與中繼服務網址)。
pub fn parse(text: &str) -> Result<Pairing, SetupCodeError> {
    let text = text.trim();
    let Some(payload) = text.strip_prefix(PREFIX) else {
        return Err(if is_newer_version(text) {
            SetupCodeError::NewerVersion
        } else {
            SetupCodeError::NotASetupCode
        });
    };
    let bytes = DECODER.decode(payload).map_err(|_| SetupCodeError::Damaged)?;
    if bytes.len() < KEY_BYTES + MINIMUM_URL_LENGTH + CHECKSUM_BYTES {
        return Err(SetupCodeError::Damaged);
    }
    let (signed, checksum) = bytes.split_at(bytes.len() - CHECKSUM_BYTES);
    if Sha256::digest(signed)[..CHECKSUM_BYTES] != *checksum {
        return Err(SetupCodeError::ChecksumMismatch);
    }
    let (key_bytes, url_bytes) = signed.split_at(KEY_BYTES);
    let relay_url = std::str::from_utf8(url_bytes).map_err(|_| SetupCodeError::InvalidUrl)?;
    if !is_relay_url(relay_url) {
        return Err(SetupCodeError::InvalidUrl);
    }
    let key = RelayKey::parse(&crate::text_format::hex(key_bytes)).map_err(|_| SetupCodeError::Damaged)?;
    Ok(Pairing {
        key,
        relay_url: relay_url.to_owned(),
    })
}

/// `purrdr-relay-v<N>:` 且 N 是不為 1 的數字。
fn is_newer_version(text: &str) -> bool {
    let Some(rest) = text.strip_prefix(VERSIONED_PREFIX) else { return false };
    let Some((version, _)) = rest.split_once(':') else { return false };
    !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit()) && version != "1"
}
