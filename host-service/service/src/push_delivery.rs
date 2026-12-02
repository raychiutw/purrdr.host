//! 主機服務送推播給後台的唯一入口(raychiutw/purrdr.host#139):帶配對密鑰與到期時間，410 刪配對只在這裡處理。
//!
//! 去重身分是推播本文本身(後台以 event＋version、用量欄位、pane 等去重，沒有另開欄位);
//! 重送時本文相同就會被當成同一則。`expiresAt`(Unix 秒)讓過期的推播後台不送;舊後台不認得這個欄位會回 400，
//! 這時拿掉它重送一次，並記住這個 endpoint 之後不再帶。

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::update_push::{Pairing, PushTransport};

/// 後台：這支裝置的配對已撤銷。
pub(crate) const REVOKED: u16 = 410;
/// 舊後台不認得 `expiresAt`(未知欄位)時的回應。
const UNKNOWN_FIELD: u16 = 400;
/// Agent 狀態類(blocked／done／stuck 等)與測試通知:過了這段時間就不必再提醒(後台沒帶時的預設也是 10 分鐘)。
pub(crate) const STATUS_TTL: Duration = Duration::from_secs(10 * 60);
/// 用量與主機服務事件:晚一點送仍有意義(後台佇列上限 1 小時)。
pub(crate) const EVENT_TTL: Duration = Duration::from_secs(60 * 60);

/// 已知不認得 `expiresAt` 的 endpoint(只在本程序記憶，重啟後再試一次)。
static LEGACY_ENDPOINTS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

/// 送一則推播給一支配對:補上密鑰與 `expiresAt`(現在加 `ttl`);回狀態碼與回應本文。
/// 後台回 410 時刪掉這組配對(期間重新配對的不刪)。
pub(crate) fn deliver(transport: &mut dyn PushTransport, pairing: &Pairing, mut body: Value, ttl: Duration) -> Result<(u16, String), String> {
    body["key"] = Value::from(pairing.key.as_str());
    let knows_expiry = !LEGACY_ENDPOINTS.lock().expect("未中毒").contains(&pairing.endpoint);
    let reply = if knows_expiry {
        let mut with_expiry = body.clone();
        with_expiry["expiresAt"] = Value::from(unix_seconds_now() + ttl.as_secs());
        match transport.post_json_with_reply(&pairing.endpoint, &with_expiry.to_string()) {
            Ok((UNKNOWN_FIELD, _)) => resend_without_expiry(transport, pairing, &body),
            other => other,
        }
    } else {
        transport.post_json_with_reply(&pairing.endpoint, &body.to_string())
    };
    settle_revocation(pairing, reply)
}

/// 後台回 410(配對已撤銷)就刪掉這組配對(送出期間重新配對的不刪);回應原樣回傳。心跳也走這裡。
pub(crate) fn settle_revocation<E>(pairing: &Pairing, reply: Result<(u16, String), E>) -> Result<(u16, String), E> {
    if let Ok((REVOKED, _)) = reply {
        pairing.remove_if_unchanged();
    }
    reply
}

fn resend_without_expiry(transport: &mut dyn PushTransport, pairing: &Pairing, body: &Value) -> Result<(u16, String), String> {
    let reply = transport.post_json_with_reply(&pairing.endpoint, &body.to_string());
    if !matches!(reply, Ok((UNKNOWN_FIELD, _)) | Err(_)) {
        LEGACY_ENDPOINTS.lock().expect("未中毒").insert(pairing.endpoint.clone());
    }
    reply
}

fn unix_seconds_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs())
}
