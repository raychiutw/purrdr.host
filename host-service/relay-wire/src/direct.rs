//! 不經中繼、直接連主機服務時兩端要一致的數字。

/// 一個 WebSocket frame 的上限。
pub const FRAME_LIMIT: usize = 16 << 20;
/// 一則訊息的上限。
pub const MESSAGE_LIMIT: usize = 64 << 20;
/// `bridge` 找不到執行中的主機服務時的結束碼。
pub const BRIDGE_NOT_RUNNING: u8 = 3;
