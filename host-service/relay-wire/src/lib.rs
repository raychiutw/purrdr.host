//! 中繼通道兩端(主機服務與 client)共用的線格式:訊息框、關閉碼、配對訊息、接回的線格式與規則、設定碼的格式、握手協商的常數與 prologue;另有 HTTPS 配對的驗證碼推導,直接連線的上限與結束碼,與識別碼的規則。
//! 沒有網路與檔案 I/O;握手本身、限流與裝置管理不在這裡。

pub mod close;
pub mod device_link;
pub mod direct;
pub mod frame;
pub mod https_pairing;
pub mod idempotency;
pub mod negotiation;
pub mod pairing_code;
pub mod pairing_wire;
pub mod resume;
pub mod setup_code;
