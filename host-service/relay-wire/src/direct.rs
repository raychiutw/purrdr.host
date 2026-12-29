//! 不經中繼、直接連主機服務時兩端要一致的數字。

/// 主機收的一個 WebSocket frame 的上限。主機送的一則訊息就是一個 frame,client 收的上限是 [`MESSAGE_LIMIT`]。
pub const FRAME_LIMIT: usize = 16 << 20;
/// 一則訊息的上限。
pub const MESSAGE_LIMIT: usize = 64 << 20;
/// `bridge` 找不到執行中的主機服務時的結束碼。
pub const BRIDGE_NOT_RUNNING: u8 = 3;
