//! 中繼通道握手協商兩端共用的線格式(ADR-0027):版本、suite、明文錯誤碼與 prologue 的編碼。握手本身不在這裡。

/// 協商格式的版本。
pub const VERSION: u32 = 1;

/// 目前唯一的 suite:ML-KEM-768 的 shared secret 當 `Noise_NKpsk0_25519_ChaChaPoly_SHA256` 的 PSK。
/// suite id 與 Noise 協定名稱一一對應(`protocol_name`)，日後加 suite 是新增 id 與名稱，不是破壞性變更。
pub const SUITE_MLKEM768_NKPSK0: &str = "mlkem768-nkpsk0-x25519-chachapoly-sha256-v1";
const NOISE_NAME_MLKEM768_NKPSK0: &str = "Noise_NKpsk0_25519_ChaChaPoly_SHA256";

/// 明文回給 app 的錯誤碼。握手失敗一律是同一個通用碼，不洩漏哪一步失敗(ML-KEM 是隱式拒絕，解封裝失敗只會讓 Noise 失敗)。
pub const ERROR_INVALID_HELLO: &str = "relay_invalid_hello";
pub const ERROR_UNSUPPORTED_VERSION: &str = "relay_unsupported_version";
pub const ERROR_UNSUPPORTED_SUITE: &str = "relay_unsupported_suite";
pub const ERROR_HANDSHAKE_FAILED: &str = "relay_handshake_failed";
pub const ERROR_DEVICE_LIMIT: &str = "relay_device_limit";
/// 這條連線的待處理資料塞滿(主機處理不及),主機丟掉它;app 收到這個就該關掉 WebSocket 連線重連。
pub const ERROR_OVERLOADED: &str = "relay_overloaded";

const PROLOGUE_PREFIX: &[u8] = b"purrdr-relay-prologue-v1\0";

/// Suite id 對應的 Noise 協定名稱;不認得的 suite 回 None。
pub fn protocol_name(suite: &str) -> Option<&'static str> {
    (suite == SUITE_MLKEM768_NKPSK0).then_some(NOISE_NAME_MLKEM768_NKPSK0)
}

/// prologue 的編碼(app 端要算出一模一樣的位元組):前綴 ∥ 版本 ∥ suites 個數 ∥ 每個 suite ∥ 選定 suite ∥ kem 公鑰 ∥ kem 密文,
/// 數字一律 u32 大端，每個變長欄位前面接 u32 大端長度(避免串接歧義)。suites 是 app 送出的原樣(順序、重複都不變)。
pub fn prologue(version: u32, offered: &[String], selected: &str, kem_public_key: &[u8], kem_ciphertext: &[u8]) -> Vec<u8> {
    fn field(bytes: &mut Vec<u8>, content: &[u8]) {
        bytes.extend_from_slice(&u32::try_from(content.len()).unwrap_or(u32::MAX).to_be_bytes());
        bytes.extend_from_slice(content);
    }
    let mut bytes = PROLOGUE_PREFIX.to_vec();
    bytes.extend_from_slice(&version.to_be_bytes());
    bytes.extend_from_slice(&u32::try_from(offered.len()).unwrap_or(u32::MAX).to_be_bytes());
    for suite in offered {
        field(&mut bytes, suite.as_bytes());
    }
    field(&mut bytes, selected.as_bytes());
    field(&mut bytes, kem_public_key);
    field(&mut bytes, kem_ciphertext);
    bytes
}

/// 握手失敗(prologue 不符、PSK 不符、金鑰不對、訊息被改動或格式不對);對外一律是同一個通用碼。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeFailed;
