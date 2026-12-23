//! 主機關閉連線時的代碼與原因;直連與中繼相同。

/// 權杖無效或已撤銷時的 close code(4000–4999 由應用程式自訂)。
pub const UNAUTHORIZED_CLOSE_CODE: u16 = 4401;

/// 裝置撤銷自己後，這條連線的正常關閉碼與原因。
pub const SELF_REVOKED_CLOSE_CODE: u16 = 1000;
pub const SELF_REVOKED_CLOSE_REASON: &str = "device_revoked";
