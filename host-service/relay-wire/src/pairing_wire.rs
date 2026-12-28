//! 純中繼配對的線上格式(raychiutw/purrdr.host#255、ADR-0030):QR／連結的中繼欄位、加密訊息種類 11、12 與 13(ADR-0043)的 JSON。
//! 只有格式與純計算,沒有連線處理(那是下一張票);共用向量在 `fixtures/relay-pairing/`,格式說明在該資料夾的 README.md。
//!
//! 訊息明文是 `[種類 1 byte][UTF-8 JSON]`(Noise 加密之前),JSON 一律帶 `"v":1` 且排第一,比照 ADR-0029 的種類 6／7。
//! 解碼忽略不認得的額外欄位(只增不改);版本不是 1 回 `UnsupportedVersion`。

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::frame::{KIND_PAIRING_REQUEST, KIND_PAIRING_REVEAL, KIND_PAIRING_STATUS};
use super::pairing_code::{Commitment, Nonce};

pub const RELAY_KEY_HASH_PARAMETER: &str = "relay_key_hash";
pub const HOST_FINGERPRINT_PARAMETER: &str = "host_fingerprint";
pub const RELAY_URL_PARAMETER: &str = "relay_url";
pub const PAIRING_APP_KEY_PARAMETER: &str = "pairing_app_key";
const VERSION: u64 = 1;
const MAX_URL_LENGTH: usize = 2048;
const MAX_LINK_LENGTH: usize = 8192;
const MAX_PAIRING_CODE_LENGTH: usize = 32;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 主機 Noise 公鑰(32 bytes 原始位元組)的 SHA-256 指紋,小寫 hex。
pub fn host_fingerprint(noise_public_key: &[u8; 32]) -> String {
    hex(&Sha256::digest(noise_public_key))
}

/// 連結上要附加的中繼欄位(含開頭的 `&`;金鑰與指紋是 hex,網址百分比編碼);任一值為空就是空字串(沒有中繼)。
pub fn invitation_suffix(relay_key_hash: &str, host_fingerprint: &str, relay_url: &str, pairing_app_key: &str) -> String {
    if [relay_key_hash, host_fingerprint, relay_url, pairing_app_key]
        .iter()
        .any(|value| value.is_empty())
    {
        return String::new();
    }
    format!(
        "&{RELAY_KEY_HASH_PARAMETER}={relay_key_hash}&{HOST_FINGERPRINT_PARAMETER}={host_fingerprint}&{RELAY_URL_PARAMETER}={}&{PAIRING_APP_KEY_PARAMETER}={pairing_app_key}",
        percent_encoded(relay_url)
    )
}

/// 配對連結(QR 與「Link:」那行)。帶中繼欄位時用**精簡格式**:QR 的大小由連結長度決定,舊格式約 400 位元組(44 列 × 89 欄)
/// 比常見的終端機視窗還高,頂端被切掉就掃不了。精簡格式約 260 位元組:
/// `rk`、`hf`、`ak` 是 32 位元組的 base64url(無填充,43 字元,原本 64 位 hex),`ru` 是中繼服務網址省略 `https://`,
/// `address` 的 `:` `/` 不百分比編碼(query 裡合法)。`address` 與 `code` 的名稱與位置不變,所以舊 app 照樣只取這兩個。
/// 沒有中繼(或值不合規,退回舊格式)時與加這些欄位之前**逐字相同**。
pub fn pair_link(url_scheme: &str, address: &str, code: &str, relay: Option<(&str, &str, &str, &str)>) -> String {
    let Some((relay_key_hash, host_fingerprint, relay_url, pairing_app_key)) = relay else {
        return format!("{url_scheme}://pair?address={}&code={code}", percent_encoded(address));
    };
    match compact_fields(relay_key_hash, host_fingerprint, relay_url, pairing_app_key) {
        Some(fields) => format!("{url_scheme}://pair?address={}&code={code}{fields}", query_value(address)),
        None => format!(
            "{url_scheme}://pair?address={}&code={code}{}",
            percent_encoded(address),
            invitation_suffix(relay_key_hash, host_fingerprint, relay_url, pairing_app_key)
        ),
    }
}

/// 同 `pair_link`,另可帶主機 TLS 指紋(`tf`:SPKI 的 SHA-256,base64url 無填充 43 字元;對外 TLS 監聽用,ADR-0036),接在所有欄位最後;
/// 指紋不合規(不是 43 字元的 base64url)就不帶。
pub fn pair_link_with_tls(url_scheme: &str, address: &str, code: &str, relay: Option<(&str, &str, &str, &str)>, tls_fingerprint: Option<&str>) -> String {
    let link = pair_link(url_scheme, address, code, relay);
    match tls_fingerprint.filter(|fingerprint| is_tls_fingerprint(fingerprint)) {
        Some(fingerprint) => format!("{link}&{TLS_FINGERPRINT_PARAMETER}={fingerprint}"),
        None => link,
    }
}

pub(crate) const TLS_FINGERPRINT_PARAMETER: &str = "tf";

fn is_tls_fingerprint(text: &str) -> bool {
    text.len() == 43 && URL_SAFE_NO_PAD.decode(text).is_ok_and(|bytes| bytes.len() == 32)
}

fn compact_fields(relay_key_hash: &str, host_fingerprint: &str, relay_url: &str, pairing_app_key: &str) -> Option<String> {
    let host = relay_url
        .strip_prefix("https://")
        .filter(|host| !host.is_empty() && !host.contains(['/', '?', '#', '&', ' ']))?;
    Some(format!(
        "&{RK}={}&{HF}={}&{RU}={host}&{AK}={}",
        base64url_of_hex(relay_key_hash)?,
        base64url_of_hex(host_fingerprint)?,
        base64url_of_hex(pairing_app_key)?
    ))
}

const RK: &str = "rk";
const HF: &str = "hf";
const RU: &str = "ru";
const AK: &str = "ak";

/// 64 位 hex(32 bytes)轉 base64url(無填充,43 字元);長度或字元不對回 `None`。
fn base64url_of_hex(text: &str) -> Option<String> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let bytes: Vec<u8> = (0..32)
        .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16))
        .collect::<Result<_, _>>()
        .ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

/// query 的值:`:` `/` 保留(合法),其餘照 `percent_encoded`。
pub(crate) fn query_value(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b':' | b'/' => (byte as char).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn percent_encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (byte as char).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// 中繼服務網址格式:`https://<網域>`(可帶埠號),不帶路徑、query、fragment、帳密或空白。
pub fn is_relay_url(url: &str) -> bool {
    let Some(authority) = url.strip_prefix("https://") else { return false };
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    url.len() <= MAX_URL_LENGTH
        && host.split('.').all(is_dns_label)
        && port.is_none_or(|port| port.len() <= 5 && port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|port| port != 0))
}

/// DNS 標籤:1 到 63 個英數字或連字號,不以連字號開頭或結尾。
fn is_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// 配對連結裡只靠中繼配對需要的部分。`Debug` 不印內容:配對碼與配對用 app 金鑰是憑證。
#[derive(Clone, PartialEq, Eq)]
pub struct RelayInvitation {
    pub pairing_code: String,
    /// 房間 id,64 位小寫 hex。
    pub relay_key_hash: String,
    /// 主機 Noise 公鑰的 SHA-256,64 位小寫 hex。
    pub host_fingerprint: String,
    /// `https://<網域>[:<埠>]`。
    pub relay_url: String,
    /// 64 位小寫 hex。
    pub pairing_app_key: String,
}

impl std::fmt::Debug for RelayInvitation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RelayInvitation").finish_non_exhaustive()
    }
}

/// 解析配對連結(精簡與舊格式都收,前後空白不拘);不是配對連結、不完整、欄位重複或沒有中繼欄位都回 `None`。
/// 不認得的欄位忽略。
pub fn parse_pair_link(text: &str) -> Option<RelayInvitation> {
    let values = link_values(text)?;
    let value = |name: &str| values.get(name).map(String::as_str);
    let pairing_code = link_pairing_code(&values)?;
    let compact = || {
        Some((
            hex_of_base64url(value(RK)?)?,
            hex_of_base64url(value(HF)?)?,
            format!("https://{}", value(RU)?),
            hex_of_base64url(value(AK)?)?,
        ))
    };
    let legacy = || {
        Some((
            hex_key(value(RELAY_KEY_HASH_PARAMETER)?)?,
            hex_key(value(HOST_FINGERPRINT_PARAMETER)?)?,
            value(RELAY_URL_PARAMETER)?.to_owned(),
            hex_key(value(PAIRING_APP_KEY_PARAMETER)?)?,
        ))
    };
    let (relay_key_hash, host_fingerprint, relay_url, pairing_app_key) = compact().or_else(legacy)?;
    is_relay_url(&relay_url).then(|| RelayInvitation {
        pairing_code: pairing_code.to_owned(),
        relay_key_hash,
        host_fingerprint,
        relay_url,
        pairing_app_key,
    })
}

/// 配對連結的欄位(值已解開百分比編碼);不是配對連結、不完整或欄位重複回 `None`。
pub(crate) fn link_values(text: &str) -> Option<HashMap<&str, String>> {
    let text = text.trim();
    if text.len() > MAX_LINK_LENGTH || !text.bytes().all(|byte| byte.is_ascii_graphic()) {
        return None;
    }
    let query = ["purrdr://pair?", "purrdr-beta://pair?"].iter().find_map(|prefix| text.strip_prefix(prefix))?;
    let mut values = HashMap::new();
    for item in query.split('&') {
        let (name, value) = item.split_once('=')?;
        if values.insert(name, percent_decoded(value)?).is_some() {
            return None;
        }
    }
    Some(values)
}

pub(crate) fn link_pairing_code<'a>(values: &'a HashMap<&str, String>) -> Option<&'a str> {
    values
        .get("code")
        .map(String::as_str)
        .filter(|code| !code.is_empty() && code.len() <= MAX_PAIRING_CODE_LENGTH && code.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
}

/// 43 字元的 base64url(無填充、唯一編碼)解成 64 位小寫 hex。
fn hex_of_base64url(text: &str) -> Option<String> {
    let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
    (bytes.len() == 32).then(|| hex(&bytes))
}

fn hex_key(text: &str) -> Option<String> {
    (text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| text.to_ascii_lowercase())
}

fn percent_decoded(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte != b'%' {
            bytes.push(byte);
            rest = after;
            continue;
        }
        let (digits, after) = after.split_first_chunk::<2>()?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        bytes.push(u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?);
        rest = after;
    }
    String::from_utf8(bytes).ok()
}

/// `Debug` 不印配對碼。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRequest {
    pub pairing_code: String,
    pub device_name: String,
    /// 解碼時必填(格式契約):true 表示 app 認得待核准流程。目前主機**不依它分支**:純中繼配對永遠走待核准、不自動核准(ADR-0030)。
    pub device_approval: bool,
    /// 新裝置對自己亂數的承諾(ADR-0043);舊版裝置沒有。
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub commitment: Option<Commitment>,
}

/// 有這個鍵就必須是合法的值;`null` 不當成沒帶。
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

impl std::fmt::Debug for PairingRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PairingRequest")
            .field("device_name", &self.device_name)
            .field("device_approval", &self.device_approval)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// 第一個 byte 不是這種訊息的種類。
    WrongKind,
    UnsupportedVersion,
    /// 不是合法 JSON、缺欄位或值不認得。
    Malformed,
}

fn decode(kind: u8, plaintext: &[u8]) -> Result<Value, DecodeError> {
    let (first, body) = plaintext.split_first().ok_or(DecodeError::Malformed)?;
    if *first != kind {
        return Err(DecodeError::WrongKind);
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| DecodeError::Malformed)?;
    match value.get("v").and_then(Value::as_u64) {
        Some(VERSION) => Ok(value),
        Some(_) => Err(DecodeError::UnsupportedVersion),
        None => Err(DecodeError::Malformed),
    }
}

/// 欄位順序固定(結構體宣告的順序),向量以位元組為準。
#[derive(Serialize)]
struct WireRequest<'a> {
    v: u64,
    pairing_code: &'a str,
    device_name: &'a str,
    device_approval: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    commitment: Option<&'a Commitment>,
}

pub fn encode_request(request: &PairingRequest) -> Vec<u8> {
    let wire = WireRequest {
        v: VERSION,
        pairing_code: &request.pairing_code,
        device_name: &request.device_name,
        device_approval: request.device_approval,
        commitment: request.commitment.as_ref(),
    };
    let mut bytes = vec![KIND_PAIRING_REQUEST];
    bytes.extend(serde_json::to_vec(&wire).expect("可序列化"));
    bytes
}

pub fn decode_request(plaintext: &[u8]) -> Result<PairingRequest, DecodeError> {
    serde_json::from_value(decode(KIND_PAIRING_REQUEST, plaintext)?).map_err(|_| DecodeError::Malformed)
}

/// 種類 13(新裝置 → 主機,ADR-0043):揭露承諾過的亂數。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingReveal {
    pub device_nonce: Nonce,
}

#[derive(Serialize)]
struct WireReveal<'a> {
    v: u64,
    device_nonce: &'a Nonce,
}

pub fn encode_reveal(reveal: &PairingReveal) -> Vec<u8> {
    let wire = WireReveal {
        v: VERSION,
        device_nonce: &reveal.device_nonce,
    };
    let mut bytes = vec![KIND_PAIRING_REVEAL];
    bytes.extend(serde_json::to_vec(&wire).expect("可序列化"));
    bytes
}

pub fn decode_reveal(plaintext: &[u8]) -> Result<PairingReveal, DecodeError> {
    serde_json::from_value(decode(KIND_PAIRING_REVEAL, plaintext)?).map_err(|_| DecodeError::Malformed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    InvalidPairingCode,
    RateLimited,
    NoApprovedDevice,
    NoApproverAvailable,
    UnsupportedVersion,
    InvalidMessage,
    PairingUnavailable,
}

impl FailureReason {
    const ALL: [FailureReason; 7] = [
        FailureReason::InvalidPairingCode,
        FailureReason::RateLimited,
        FailureReason::NoApprovedDevice,
        FailureReason::NoApproverAvailable,
        FailureReason::UnsupportedVersion,
        FailureReason::InvalidMessage,
        FailureReason::PairingUnavailable,
    ];

    fn as_str(self) -> &'static str {
        match self {
            FailureReason::InvalidPairingCode => "invalid_pairing_code",
            FailureReason::RateLimited => "rate_limited",
            FailureReason::NoApprovedDevice => "no_approved_device",
            FailureReason::NoApproverAvailable => "no_approver_available",
            FailureReason::UnsupportedVersion => "unsupported_version",
            FailureReason::InvalidMessage => "invalid_message",
            FailureReason::PairingUnavailable => "pairing_unavailable",
        }
    }
}

/// `Debug` 不印驗證碼、裝置權杖與 app 金鑰。
#[derive(Clone, PartialEq, Eq)]
pub enum PairingStatus {
    /// 待核准,新裝置沒帶承諾(舊版裝置)或主機是舊版:驗證碼由主機產生,只顯示在新裝置上;`expires_at` 是 RFC 3339 UTC(到秒)。
    Pending {
        verification_code: String,
        expires_at: String,
        approval_id: Option<String>,
    },
    /// 待核准,新裝置帶了承諾(ADR-0043):等它揭露,驗證碼由雙方各自算,不在這則訊息裡。
    AwaitingReveal {
        host_nonce: Nonce,
        expires_at: String,
        approval_id: Option<String>,
    },
    Approved,
    /// 已核准並附上新裝置權杖(`approved` 多帶 `device_token`,只增不改):app 沒有別的管道拿到權杖(明文只在發出時出現一次),
    /// 所以主機在核准時經這條加密連線交給 app;app 之後以種類 5 重連。解碼端忽略不認得的欄位,舊實作仍把它讀成 `Approved`。
    ApprovedWithToken {
        device_token: String,
        /// 這台裝置的長期 app 金鑰(ADR-0032,只增不改):之後以它經中繼連線;舊解碼端忽略,沒帶(舊主機)是 `None`。
        app_key: Option<String>,
    },
    Denied,
    Expired,
    /// 配對沒有進行;`retry_after_ms` 只有 `RateLimited` 會帶。
    Failed {
        reason: FailureReason,
        retry_after_ms: Option<u64>,
    },
}

impl std::fmt::Debug for PairingStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PairingStatus::Pending { expires_at, approval_id, .. } => formatter
                .debug_struct("Pending")
                .field("expires_at", expires_at)
                .field("approval_id", approval_id)
                .finish_non_exhaustive(),
            PairingStatus::AwaitingReveal { expires_at, approval_id, .. } => formatter
                .debug_struct("AwaitingReveal")
                .field("expires_at", expires_at)
                .field("approval_id", approval_id)
                .finish_non_exhaustive(),
            PairingStatus::Approved => formatter.write_str("Approved"),
            PairingStatus::ApprovedWithToken { .. } => formatter.debug_struct("ApprovedWithToken").finish_non_exhaustive(),
            PairingStatus::Denied => formatter.write_str("Denied"),
            PairingStatus::Expired => formatter.write_str("Expired"),
            PairingStatus::Failed { reason, retry_after_ms } => formatter
                .debug_struct("Failed")
                .field("reason", reason)
                .field("retry_after_ms", retry_after_ms)
                .finish(),
        }
    }
}

/// 欄位順序固定:v、status、device_token、app_key、reason、verification_code、host_nonce、expires_at、approval_id、retry_after_ms。
#[derive(Serialize)]
struct WireStatus<'a> {
    v: u64,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_key: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verification_code: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host_nonce: Option<&'a Nonce>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approval_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after_ms: Option<u64>,
}

pub fn encode_status(status: &PairingStatus) -> Vec<u8> {
    let mut wire = WireStatus {
        v: VERSION,
        status: "",
        device_token: None,
        app_key: None,
        reason: None,
        verification_code: None,
        host_nonce: None,
        expires_at: None,
        approval_id: None,
        retry_after_ms: None,
    };
    match status {
        PairingStatus::Pending {
            verification_code,
            expires_at,
            approval_id,
        } => {
            wire.status = "pending";
            wire.verification_code = Some(verification_code);
            wire.expires_at = Some(expires_at);
            wire.approval_id = approval_id.as_deref();
        }
        PairingStatus::AwaitingReveal {
            host_nonce,
            expires_at,
            approval_id,
        } => {
            wire.status = "pending";
            wire.host_nonce = Some(host_nonce);
            wire.expires_at = Some(expires_at);
            wire.approval_id = approval_id.as_deref();
        }
        PairingStatus::Approved => wire.status = "approved",
        PairingStatus::ApprovedWithToken { device_token, app_key } => {
            wire.status = "approved";
            wire.device_token = Some(device_token);
            wire.app_key = app_key.as_deref();
        }
        PairingStatus::Denied => wire.status = "denied",
        PairingStatus::Expired => wire.status = "expired",
        PairingStatus::Failed { reason, retry_after_ms } => {
            wire.status = "failed";
            wire.reason = Some(reason.as_str());
            wire.retry_after_ms = *retry_after_ms;
        }
    }
    let mut bytes = vec![KIND_PAIRING_STATUS];
    bytes.extend(serde_json::to_vec(&wire).expect("可序列化"));
    bytes
}

pub fn decode_status(plaintext: &[u8]) -> Result<PairingStatus, DecodeError> {
    let value = decode(KIND_PAIRING_STATUS, plaintext)?;
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    match value.get("status").and_then(Value::as_str) {
        Some("pending") if value.get("host_nonce").is_some() => Ok(PairingStatus::AwaitingReveal {
            host_nonce: Nonce::deserialize(&value["host_nonce"]).map_err(|_| DecodeError::Malformed)?,
            expires_at: text("expires_at").ok_or(DecodeError::Malformed)?,
            approval_id: text("approval_id"),
        }),
        Some("pending") => Ok(PairingStatus::Pending {
            verification_code: text("verification_code").ok_or(DecodeError::Malformed)?,
            expires_at: text("expires_at").ok_or(DecodeError::Malformed)?,
            approval_id: text("approval_id"),
        }),
        Some("approved") => Ok(match text("device_token") {
            Some(device_token) => PairingStatus::ApprovedWithToken {
                device_token,
                app_key: text("app_key"),
            },
            None => PairingStatus::Approved,
        }),
        Some("denied") => Ok(PairingStatus::Denied),
        Some("expired") => Ok(PairingStatus::Expired),
        Some("failed") => {
            let reason = text("reason")
                .and_then(|name| FailureReason::ALL.into_iter().find(|reason| reason.as_str() == name))
                .ok_or(DecodeError::Malformed)?;
            Ok(PairingStatus::Failed {
                reason,
                retry_after_ms: value.get("retry_after_ms").and_then(Value::as_u64),
            })
        }
        _ => Err(DecodeError::Malformed),
    }
}
