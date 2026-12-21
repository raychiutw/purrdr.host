//! 純中繼配對的線上格式(raychiutw/purrdr.host#255、ADR-0030):QR／連結的中繼欄位、加密訊息種類 11 與 12 的 JSON、配對碼猜測的限流時序。
//! 只有格式與純計算,沒有連線處理(那是下一張票);共用向量在 `fixtures/relay-pairing/`,格式說明在該資料夾的 README.md。
//!
//! 訊息明文是 `[種類 1 byte][UTF-8 JSON]`(Noise 加密之前),JSON 一律帶 `"v":1` 且排第一,比照 ADR-0029 的種類 6／7。
//! 解碼忽略不認得的額外欄位(只增不改);版本不是 1 回 `UnsupportedVersion`。

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::frame::{KIND_PAIRING_REQUEST, KIND_PAIRING_STATUS};
use crate::text_format::hex;

pub const RELAY_KEY_HASH_PARAMETER: &str = "relay_key_hash";
pub const HOST_FINGERPRINT_PARAMETER: &str = "host_fingerprint";
pub const RELAY_URL_PARAMETER: &str = "relay_url";
pub const PAIRING_APP_KEY_PARAMETER: &str = "pairing_app_key";
const VERSION: u64 = 1;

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

const TLS_FINGERPRINT_PARAMETER: &str = "tf";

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
fn query_value(text: &str) -> String {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRequest {
    pub pairing_code: String,
    pub device_name: String,
    /// 解碼時必填(格式契約):true 表示 app 認得待核准流程。目前主機**不依它分支**:純中繼配對永遠走待核准、不自動核准(ADR-0030)。
    pub device_approval: bool,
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
}

pub fn encode_request(request: &PairingRequest) -> Vec<u8> {
    let wire = WireRequest {
        v: VERSION,
        pairing_code: &request.pairing_code,
        device_name: &request.device_name,
        device_approval: request.device_approval,
    };
    let mut bytes = vec![KIND_PAIRING_REQUEST];
    bytes.extend(serde_json::to_vec(&wire).expect("可序列化"));
    bytes
}

pub fn decode_request(plaintext: &[u8]) -> Result<PairingRequest, DecodeError> {
    serde_json::from_value(decode(KIND_PAIRING_REQUEST, plaintext)?).map_err(|_| DecodeError::Malformed)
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingStatus {
    /// 待核准:驗證碼只顯示在新裝置上;`expires_at` 是 RFC 3339 UTC(到秒)。
    Pending {
        verification_code: String,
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

/// 欄位順序固定:v、status、device_token、app_key、reason、verification_code、expires_at、approval_id、retry_after_ms。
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

const FREE_FAILURES: u32 = 3;
const INITIAL_DELAY_MS: u64 = 500;
const MAX_DELAY_MS: u64 = 5000;
const RESET_AFTER_MS: u64 = 60_000;

/// 配對碼猜測的全域限流:前 3 次失敗免費,之後最近一次失敗後要等 500 ms,每多一次失敗倍增、上限 5 秒;
/// 距離最近一次失敗滿 60 秒沒有再失敗就歸零;不永久鎖定。時間由呼叫端以毫秒傳入(單調時鐘)。
#[derive(Debug, Default)]
pub struct PairingThrottle {
    failures: u32,
    last_failure_ms: u64,
    /// 已放行、結果還沒回來的嘗試數(0 或 1;`reserve` 加、`release` 減):並行連線不能各拿一次免費猜碼。
    in_flight: u32,
    last_reserve_ms: u64,
}

impl PairingThrottle {
    fn expire(&mut self, now_ms: u64) {
        if self.failures > 0 && now_ms.saturating_sub(self.last_failure_ms) >= RESET_AFTER_MS {
            self.failures = 0;
        }
    }

    pub fn record_failure(&mut self, now_ms: u64) {
        self.expire(now_ms);
        self.failures = self.failures.saturating_add(1);
        self.last_failure_ms = now_ms;
    }

    /// 此刻還要等幾毫秒才能再試一次;0 表示可以。
    pub fn wait_ms(&mut self, now_ms: u64) -> u64 {
        self.expire(now_ms);
        self.wait_for(self.failures, self.last_failure_ms, now_ms)
    }

    fn wait_for(&self, failures: u32, anchor_ms: u64, now_ms: u64) -> u64 {
        if failures <= FREE_FAILURES {
            return 0;
        }
        let doublings = (failures - FREE_FAILURES - 1).min(10);
        let delay = (INITIAL_DELAY_MS << doublings).min(MAX_DELAY_MS);
        (anchor_ms + delay).saturating_sub(now_ms)
    }

    /// 檢查並保留一次嘗試(同一次操作,呼叫端持同一把鎖):同一時間只放行一次(結果還沒回來的嘗試占住窗口),
    /// 其他並行請求立即被限流、不排隊,所以 N 條並行連線合計只有一次猜碼。回 0 表示已放行並保留;
    /// 否則是要等的毫秒(沒有保留),至少 1。窗口占住時的等待以「再失敗一次」的延遲估算,從放行那一刻起算。
    pub fn reserve(&mut self, now_ms: u64) -> u64 {
        self.expire(now_ms);
        if self.in_flight > 0 {
            let next_failures = (self.failures + 1).max(FREE_FAILURES + 1);
            return self.wait_for(next_failures, self.last_reserve_ms, now_ms).max(1);
        }
        let wait = self.wait_for(self.failures, self.last_failure_ms, now_ms);
        if wait == 0 {
            self.in_flight = 1;
            self.last_reserve_ms = now_ms;
        }
        wait
    }

    /// 歸還一次 `reserve` 的名額;`failed` 為真才記一次失敗。
    pub fn release(&mut self, now_ms: u64, failed: bool) {
        self.in_flight = self.in_flight.saturating_sub(1);
        if failed {
            self.record_failure(now_ms);
        }
    }
}
